// SPDX-License-Identifier: MIT

use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

use kylver_compositor::{
    frame_pacing::{
        FIFO_HIDDEN_FALLBACK_INTERVAL, FIFO_STALL_FALLBACK_INTERVAL, FifoCachedState,
        FifoClearReason, FramePacingModel, NANOS_PER_SEC, TargetTimestamp,
        active_fifo_barrier_id_from_states, commit_timing_latch_cutoff,
    },
    presentation::{PendingPresentationFeedbacks, current_clock_duration},
    state::{ClientState, KylverState},
};
use smithay::{
    reexports::wayland_server::{Display, Resource},
    wayland::{
        compositor::{Barrier, Cacheable, add_blocker, with_states},
        security_context::SecurityContext,
    },
};
use wayland_protocols::wp::{
    commit_timing::v1::client::{wp_commit_timer_v1, wp_commit_timing_manager_v1},
    fifo::v1::client::{wp_fifo_manager_v1, wp_fifo_v1},
};

use super::{
    ProbeKind,
    engine::{ClientConn, commit_buffer, map_window, new_compositor, split_clock_wire},
};

type ProbeSrv = (Display<KylverState>, KylverState);

pub(super) fn run_probe(
    slot: &mut Option<ProbeSrv>,
    kind: ProbeKind,
) -> Result<(), (String, String)> {
    match kind {
        ProbeKind::CommitTimingPerSurfaceCutoff => return probe_commit_timing_per_surface_cutoff(),
        ProbeKind::CommitTimingFixedVsImmediateCutoff => {
            return probe_commit_timing_fixed_vs_immediate_cutoff();
        }
        ProbeKind::PureModelDifferential => return probe_pure_model_differential(),
        _ => {}
    }
    if slot.is_none() {
        *slot = Some(new_compositor("kylver-tear-fp-probe").map_err(|e| ("init".to_owned(), e))?);
    }
    let (display, state) = slot.as_mut().expect("initialized");
    let res = match kind {
        ProbeKind::SandboxVisibility => probe_sandbox_visibility(display, state),
        ProbeKind::FifoErrorAlreadyExists => probe_fifo_already_exists(display, state),
        ProbeKind::FifoErrorSurfaceDestroyedSet => {
            probe_fifo_surface_destroyed(display, state, false)
        }
        ProbeKind::FifoErrorSurfaceDestroyedWait => {
            probe_fifo_surface_destroyed(display, state, true)
        }
        ProbeKind::FifoDestroyOnDeadSurface => probe_fifo_destroy_on_dead_surface(display, state),
        ProbeKind::FifoManagerDestroyPreservesChild => {
            probe_fifo_mgr_destroy_preserves_child(display, state)
        }
        ProbeKind::TimerErrorCommitTimerExists => probe_timer_already_exists(display, state),
        ProbeKind::TimerErrorSurfaceDestroyed => probe_timer_surface_destroyed(display, state),
        ProbeKind::TimerErrorInvalidNsecBoundary => {
            probe_timer_invalid_nsec_boundary(display, state)
        }
        ProbeKind::TimerErrorTimestampExists => probe_timer_timestamp_exists(display, state, false),
        ProbeKind::TimerErrorTimestampExistsAfterReattach => {
            probe_timer_timestamp_exists(display, state, true)
        }
        ProbeKind::TimerManagerDestroyPreservesChild => {
            probe_timer_mgr_destroy_preserves_child(display, state)
        }
        ProbeKind::FifoReattachAndDoubleBuffer => {
            probe_fifo_reattach_and_double_buffer(display, state)
        }
        ProbeKind::FifoMergeIntoOrSemantics => probe_fifo_merge_into_or_semantics(display),
        ProbeKind::FifoSyncSubsurfaceIgnoresWait => {
            probe_sync_subsurface_ignores_wait(display, state)
        }
        ProbeKind::FifoSyncSubsurfaceMultipleSetBarriers => {
            probe_sync_subsurface_multiple_set_barriers(display, state)
        }
        ProbeKind::CommitTimingSyncobjOrdering => {
            probe_commit_timing_syncobj_ordering(display, state)
        }
        ProbeKind::CommitTimingShortRealWakeup => {
            probe_commit_timing_short_real_wakeup(display, state)
        }
        ProbeKind::FifoAndTimerStaleSnapshotSuperseded => {
            probe_stale_snapshot_after_superseded_barrier(display, state)
        }
        ProbeKind::CommitTimingPerSurfaceCutoff
        | ProbeKind::CommitTimingFixedVsImmediateCutoff
        | ProbeKind::PureModelDifferential => unreachable!(),
    };
    drain_and_assert_idle(display, state)?;
    res
}

fn drain_and_assert_idle(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) -> Result<(), (String, String)> {
    for _ in 0..3 {
        let _ = display.dispatch_clients(state);
        let _ = display.flush_clients();
    }
    check_eq(
        "probe-disconnect-fifo-idle",
        state.frame_pacing.active_fifo_count(),
        0,
    )?;
    check_eq(
        "probe-disconnect-timer-idle",
        state.frame_pacing.pending_timer_count(),
        0,
    )
}

fn check_eq<T: PartialEq + std::fmt::Debug>(
    name: &str,
    actual: T,
    expected: T,
) -> Result<(), (String, String)> {
    if actual != expected {
        return Err((
            name.to_owned(),
            format!("expected {expected:?}, got {actual:?}"),
        ));
    }
    Ok(())
}

fn check_true(name: &str, cond: bool, msg: &str) -> Result<(), (String, String)> {
    if !cond {
        return Err((name.to_owned(), msg.to_owned()));
    }
    Ok(())
}

fn connect_probe_client(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    cs: ClientState,
) -> Result<ClientConn, (String, String)> {
    ClientConn::connect(display, state, cs).map_err(|e| ("probe-connect".to_owned(), e))
}

fn probe_sandbox_visibility(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) -> Result<(), (String, String)> {
    let regular = connect_probe_client(display, state, ClientState::default())?;
    check_true(
        "regular-fifo-visible",
        regular.data.fifo_mgr.is_some() && regular.data.fifo_version == Some(1),
        "regular client must see wp_fifo_manager_v1 v1",
    )?;
    check_true(
        "regular-ct-visible",
        regular.data.commit_timing_mgr.is_some() && regular.data.commit_timing_version == Some(1),
        "regular client must see wp_commit_timing_manager_v1 v1",
    )?;

    let ctx = SecurityContext {
        sandbox_engine: Some("bwrap".to_owned()),
        app_id: Some("org.example.Sandbox".to_owned()),
        instance_id: Some("inst-fp".to_owned()),
        creator_client_id: regular._server_client.id(),
    };
    let mut sb = connect_probe_client(display, state, ClientState::sandboxed(ctx))?;
    check_true(
        "sandbox-fifo-visible",
        sb.data.fifo_mgr.is_some() && sb.data.fifo_version == Some(1),
        "sandboxed client must see wp_fifo_manager_v1 v1",
    )?;
    check_true(
        "sandbox-ct-visible",
        sb.data.commit_timing_mgr.is_some() && sb.data.commit_timing_version == Some(1),
        "sandboxed client must see wp_commit_timing_manager_v1 v1",
    )?;

    let (surface, _xdg, _top, _srv, _wid) =
        map_window(display, state, &mut sb).map_err(|e| ("sb-map".to_owned(), e))?;
    let qh = sb.qh();
    let fifo = sb
        .data
        .fifo_mgr
        .clone()
        .expect("fifo")
        .get_fifo(&surface, &qh, ());
    let timer = sb
        .data
        .commit_timing_mgr
        .clone()
        .expect("ct")
        .get_timer(&surface, &qh, ());
    let (_pool, buf, _f) = sb.make_buffer().map_err(|e| ("sb-buf".to_owned(), e))?;
    let past = current_clock_duration(state.presentation_clock_id());
    let (hi, lo, ns) = split_clock_wire(past);
    fifo.set_barrier();
    timer.set_timestamp(hi, lo, ns);
    commit_buffer(&surface, &buf);
    check_true(
        "sandbox-use-no-error",
        sb.pump(display, state).is_none(),
        "sandboxed client must use fifo and commit-timing without error",
    )?;
    check_eq(
        "sandbox-fifo-active",
        state.frame_pacing.active_fifo_count(),
        1,
    )
}

fn probe_fifo_already_exists(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) -> Result<(), (String, String)> {
    let mut c = connect_probe_client(display, state, ClientState::default())?;
    let qh = c.qh();
    let mgr = c.data.fifo_mgr.clone().expect("fifo_mgr");
    let surf = c
        .data
        .compositor
        .clone()
        .expect("comp")
        .create_surface(&qh, ());
    let _f1 = mgr.get_fifo(&surf, &qh, ());
    let _f2 = mgr.get_fifo(&surf, &qh, ());
    let err = c.pump(display, state).ok_or_else(|| {
        (
            "fifo-already-exists".to_owned(),
            "expected error".to_owned(),
        )
    })?;
    check_eq(
        "fifo-already-exists-code",
        err.code,
        wp_fifo_manager_v1::Error::AlreadyExists as u32,
    )
}

fn probe_fifo_surface_destroyed(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    is_wait: bool,
) -> Result<(), (String, String)> {
    let mut c = connect_probe_client(display, state, ClientState::default())?;
    let qh = c.qh();
    let mgr = c.data.fifo_mgr.clone().expect("fifo_mgr");
    let surf = c
        .data
        .compositor
        .clone()
        .expect("comp")
        .create_surface(&qh, ());
    let fifo = mgr.get_fifo(&surf, &qh, ());
    surf.destroy();
    if is_wait {
        fifo.wait_barrier();
    } else {
        fifo.set_barrier();
    }
    let err = c.pump(display, state).ok_or_else(|| {
        (
            "fifo-surf-destroyed".to_owned(),
            "expected error".to_owned(),
        )
    })?;
    check_eq(
        "fifo-surf-destroyed-code",
        err.code,
        wp_fifo_v1::Error::SurfaceDestroyed as u32,
    )
}

fn probe_fifo_destroy_on_dead_surface(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) -> Result<(), (String, String)> {
    let mut c = connect_probe_client(display, state, ClientState::default())?;
    let qh = c.qh();
    let mgr = c.data.fifo_mgr.clone().expect("fifo_mgr");
    let surf = c
        .data
        .compositor
        .clone()
        .expect("comp")
        .create_surface(&qh, ());
    let fifo = mgr.get_fifo(&surf, &qh, ());
    surf.destroy();
    fifo.destroy();
    check_true(
        "fifo-destroy-after-surface-ok",
        c.pump(display, state).is_none(),
        "wp_fifo_v1.destroy after wl_surface.destroy must not error",
    )
}

fn probe_fifo_mgr_destroy_preserves_child(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) -> Result<(), (String, String)> {
    let mut c = connect_probe_client(display, state, ClientState::default())?;
    let (surf, _xdg, _top, _srv, _wid) =
        map_window(display, state, &mut c).map_err(|e| ("map".to_owned(), e))?;
    let qh = c.qh();
    let mgr = c.data.fifo_mgr.clone().expect("fifo_mgr");
    let fifo = mgr.get_fifo(&surf, &qh, ());
    mgr.destroy();
    let (_pool, buf, _f) = c.make_buffer().map_err(|e| ("buf".to_owned(), e))?;
    fifo.set_barrier();
    commit_buffer(&surf, &buf);
    check_true(
        "fifo-mgr-destroy-no-err",
        c.pump(display, state).is_none(),
        "existing wp_fifo_v1 must remain valid after manager destroy",
    )?;
    check_eq(
        "fifo-mgr-destroy-active",
        state.frame_pacing.active_fifo_count(),
        1,
    )
}

fn probe_timer_already_exists(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) -> Result<(), (String, String)> {
    let mut c = connect_probe_client(display, state, ClientState::default())?;
    let qh = c.qh();
    let mgr = c.data.commit_timing_mgr.clone().expect("ct_mgr");
    let surf = c
        .data
        .compositor
        .clone()
        .expect("comp")
        .create_surface(&qh, ());
    let _t1 = mgr.get_timer(&surf, &qh, ());
    let _t2 = mgr.get_timer(&surf, &qh, ());
    let err = c.pump(display, state).ok_or_else(|| {
        (
            "timer-already-exists".to_owned(),
            "expected error".to_owned(),
        )
    })?;
    check_eq(
        "timer-already-exists-code",
        err.code,
        wp_commit_timing_manager_v1::Error::CommitTimerExists as u32,
    )
}

fn probe_timer_surface_destroyed(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) -> Result<(), (String, String)> {
    let mut c = connect_probe_client(display, state, ClientState::default())?;
    let qh = c.qh();
    let mgr = c.data.commit_timing_mgr.clone().expect("ct_mgr");
    let surf = c
        .data
        .compositor
        .clone()
        .expect("comp")
        .create_surface(&qh, ());
    let timer = mgr.get_timer(&surf, &qh, ());
    surf.destroy();
    timer.set_timestamp(0, 1, 0);
    let err = c.pump(display, state).ok_or_else(|| {
        (
            "timer-surf-destroyed".to_owned(),
            "expected error".to_owned(),
        )
    })?;
    check_eq(
        "timer-surf-destroyed-code",
        err.code,
        wp_commit_timer_v1::Error::SurfaceDestroyed as u32,
    )
}

fn probe_timer_invalid_nsec_boundary(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) -> Result<(), (String, String)> {
    for bad_nsec in [NANOS_PER_SEC, NANOS_PER_SEC + 1, u32::MAX] {
        let mut c = connect_probe_client(display, state, ClientState::default())?;
        let qh = c.qh();
        let mgr = c.data.commit_timing_mgr.clone().expect("ct_mgr");
        let surf = c
            .data
            .compositor
            .clone()
            .expect("comp")
            .create_surface(&qh, ());
        let timer = mgr.get_timer(&surf, &qh, ());
        timer.set_timestamp(0, 10, bad_nsec);
        let err = c.pump(display, state).ok_or_else(|| {
            (
                "timer-invalid-nsec".to_owned(),
                format!("expected InvalidTimestamp for tv_nsec={bad_nsec}"),
            )
        })?;
        check_eq(
            "timer-invalid-nsec-code",
            err.code,
            wp_commit_timer_v1::Error::InvalidTimestamp as u32,
        )?;
        drop(c);
        drain_and_assert_idle(display, state)?;
    }

    let mut c = connect_probe_client(display, state, ClientState::default())?;
    let qh = c.qh();
    let mgr = c.data.commit_timing_mgr.clone().expect("ct_mgr");
    let surf = c
        .data
        .compositor
        .clone()
        .expect("comp")
        .create_surface(&qh, ());
    let timer = mgr.get_timer(&surf, &qh, ());
    timer.set_timestamp(1, 5, NANOS_PER_SEC - 1);
    check_true(
        "timer-valid-max-nsec",
        c.pump(display, state).is_none(),
        "tv_nsec = 999_999_999 with tv_sec_hi = 1 must be accepted",
    )
}

fn probe_timer_timestamp_exists(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    reattach: bool,
) -> Result<(), (String, String)> {
    let mut c = connect_probe_client(display, state, ClientState::default())?;
    let qh = c.qh();
    let mgr = c.data.commit_timing_mgr.clone().expect("ct_mgr");
    let surf = c
        .data
        .compositor
        .clone()
        .expect("comp")
        .create_surface(&qh, ());
    let timer = mgr.get_timer(&surf, &qh, ());
    timer.set_timestamp(0, 1, 0);
    let target_timer = if reattach {
        timer.destroy();
        let _ = c.pump(display, state);
        mgr.get_timer(&surf, &qh, ())
    } else {
        timer
    };
    target_timer.set_timestamp(0, 2, 0);
    let err = c
        .pump(display, state)
        .ok_or_else(|| ("timer-ts-exists".to_owned(), "expected error".to_owned()))?;
    check_eq(
        "timer-ts-exists-code",
        err.code,
        wp_commit_timer_v1::Error::TimestampExists as u32,
    )
}

fn probe_timer_mgr_destroy_preserves_child(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) -> Result<(), (String, String)> {
    let mut c = connect_probe_client(display, state, ClientState::default())?;
    let (surf, _xdg, _top, _srv, _wid) =
        map_window(display, state, &mut c).map_err(|e| ("map".to_owned(), e))?;
    let qh = c.qh();
    let mgr = c.data.commit_timing_mgr.clone().expect("ct_mgr");
    let timer = mgr.get_timer(&surf, &qh, ());
    mgr.destroy();
    let future = current_clock_duration(state.presentation_clock_id()) + Duration::from_secs(30);
    let (hi, lo, ns) = split_clock_wire(future);
    timer.set_timestamp(hi, lo, ns);
    let (_pool, buf, _f) = c.make_buffer().map_err(|e| ("buf".to_owned(), e))?;
    commit_buffer(&surf, &buf);
    check_true(
        "ct-mgr-destroy-no-err",
        c.pump(display, state).is_none(),
        "existing wp_commit_timer_v1 must remain valid after manager destroy",
    )?;
    check_eq(
        "ct-mgr-destroy-pending",
        state.frame_pacing.pending_timer_count(),
        1,
    )
}

fn probe_fifo_reattach_and_double_buffer(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) -> Result<(), (String, String)> {
    let mut c = connect_probe_client(display, state, ClientState::default())?;
    let (surf, _xdg, _top, _srv, wid) =
        map_window(display, state, &mut c).map_err(|e| ("map".to_owned(), e))?;
    let qh = c.qh();
    let mgr = c.data.fifo_mgr.clone().expect("fifo_mgr");
    let f1 = mgr.get_fifo(&surf, &qh, ());
    let (_p1, b1, _f1) = c.make_buffer().map_err(|e| ("b1".to_owned(), e))?;
    let (_p2, b2, _f2) = c.make_buffer().map_err(|e| ("b2".to_owned(), e))?;
    let base = state.window_surface_commit_seq(wid).unwrap_or(0);

    f1.set_barrier();
    f1.destroy();
    let _ = c.pump(display, state);
    check_eq(
        "fifo-double-buffer-before-commit",
        state.frame_pacing.active_fifo_count(),
        0,
    )?;

    commit_buffer(&surf, &b1);
    let _ = c.pump(display, state);
    check_eq(
        "fifo-pending-survives-destroy",
        state.frame_pacing.active_fifo_count(),
        1,
    )?;

    let f2 = mgr.get_fifo(&surf, &qh, ());
    f2.wait_barrier();
    f2.set_barrier();
    commit_buffer(&surf, &b2);
    let _ = c.pump(display, state);
    check_eq(
        "fifo-wait-and-set-holds-c2",
        state.window_surface_commit_seq(wid).unwrap_or(0),
        base + 1,
    )?;

    let dh = display.handle();
    let mut snap = PendingPresentationFeedbacks::collect_visible(state, false, false);
    state.on_frame_presented_fifo(
        false,
        Duration::from_millis(16),
        snap.take_fifo_barriers(),
        &dh,
    );
    let _ = c.pump(display, state);
    check_eq(
        "fifo-c2-applies-after-c1-present",
        state.window_surface_commit_seq(wid).unwrap_or(0),
        base + 2,
    )?;
    check_eq(
        "fifo-c2-barrier-active",
        state.frame_pacing.active_fifo_count(),
        1,
    )
}

fn probe_fifo_merge_into_or_semantics(
    display: &Display<KylverState>,
) -> Result<(), (String, String)> {
    let dh = display.handle();
    for a_set in [false, true] {
        for a_wait in [false, true] {
            for b_set in [false, true] {
                for b_wait in [false, true] {
                    let src = FifoCachedState {
                        set_barrier: a_set,
                        wait_barrier: a_wait,
                    };
                    let mut dst = FifoCachedState {
                        set_barrier: b_set,
                        wait_barrier: b_wait,
                    };
                    src.merge_into(&mut dst, &dh);
                    check_eq("merge-set-or", dst.set_barrier, a_set || b_set)?;
                    check_eq("merge-wait-or", dst.wait_barrier, a_wait || b_wait)?;
                    let mut pending = dst;
                    let committed = pending.commit(&dh);
                    check_eq("commit-returns-state", committed, dst)?;
                    check_eq("commit-resets-pending", pending, FifoCachedState::default())?;
                }
            }
        }
    }
    Ok(())
}

fn probe_sync_subsurface_ignores_wait(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) -> Result<(), (String, String)> {
    let mut c = connect_probe_client(display, state, ClientState::default())?;
    let (parent, _xdg, _top, _srv, _wid) =
        map_window(display, state, &mut c).map_err(|e| ("map".to_owned(), e))?;
    let qh = c.qh();
    let child = c
        .data
        .compositor
        .clone()
        .expect("comp")
        .create_surface(&qh, ());
    let sub = c
        .data
        .subcompositor
        .clone()
        .expect("subcomp")
        .get_subsurface(&child, &parent, &qh, ());
    sub.set_sync();
    let fifo = c
        .data
        .fifo_mgr
        .clone()
        .expect("fifo_mgr")
        .get_fifo(&child, &qh, ());
    let (_p1, b1, _f1) = c.make_buffer().map_err(|e| ("b1".to_owned(), e))?;
    let (_p2, b2, _f2) = c.make_buffer().map_err(|e| ("b2".to_owned(), e))?;
    fifo.set_barrier();
    commit_buffer(&child, &b1);
    fifo.wait_barrier();
    commit_buffer(&child, &b2);
    parent.commit();
    check_true(
        "sync-sub-no-error",
        c.pump(display, state).is_none(),
        "sync subsurface fifo commits must not error",
    )?;
    check_eq(
        "sync-sub-set-applied-without-wait-deadlock",
        state.frame_pacing.active_fifo_count(),
        1,
    )
}

fn probe_sync_subsurface_multiple_set_barriers(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) -> Result<(), (String, String)> {
    let mut c = connect_probe_client(display, state, ClientState::default())?;
    let (parent, _xdg, _top, _srv, _wid) =
        map_window(display, state, &mut c).map_err(|e| ("map".to_owned(), e))?;
    let qh = c.qh();
    let child = c
        .data
        .compositor
        .clone()
        .expect("comp")
        .create_surface(&qh, ());
    let sub = c
        .data
        .subcompositor
        .clone()
        .expect("subcomp")
        .get_subsurface(&child, &parent, &qh, ());
    sub.set_sync();
    let fifo = c
        .data
        .fifo_mgr
        .clone()
        .expect("fifo_mgr")
        .get_fifo(&child, &qh, ());
    let (_p1, b1, _f1) = c.make_buffer().map_err(|e| ("b1".to_owned(), e))?;
    let (_p2, b2, _f2) = c.make_buffer().map_err(|e| ("b2".to_owned(), e))?;
    fifo.set_barrier();
    commit_buffer(&child, &b1);
    fifo.set_barrier();
    commit_buffer(&child, &b2);
    let _ = c.pump(display, state);
    check_eq(
        "sync-sub-not-active-before-parent-commit",
        state.frame_pacing.active_fifo_count(),
        0,
    )?;
    parent.commit();
    let _ = c.pump(display, state);
    check_eq(
        "sync-sub-merged-single-active",
        state.frame_pacing.active_fifo_count(),
        1,
    )
}

fn probe_commit_timing_syncobj_ordering(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) -> Result<(), (String, String)> {
    let mut c = connect_probe_client(display, state, ClientState::default())?;
    let (surf, _xdg, _top, srv, wid) =
        map_window(display, state, &mut c).map_err(|e| ("map".to_owned(), e))?;
    let qh = c.qh();
    let timer = c
        .data
        .commit_timing_mgr
        .clone()
        .expect("ct_mgr")
        .get_timer(&surf, &qh, ());
    let fifo = c
        .data
        .fifo_mgr
        .clone()
        .expect("fifo_mgr")
        .get_fifo(&surf, &qh, ());
    let (_p1, b1, _f1) = c.make_buffer().map_err(|e| ("b1".to_owned(), e))?;
    let (_p2, b2, _f2) = c.make_buffer().map_err(|e| ("b2".to_owned(), e))?;
    let base = state.window_surface_commit_seq(wid).unwrap_or(0);

    let acq = Barrier::new(false);
    add_blocker(&srv, acq.clone());
    let now_clock = current_clock_duration(state.presentation_clock_id());
    let future1 = now_clock + Duration::from_secs(20);
    let (hi, lo, ns) = split_clock_wire(future1);
    timer.set_timestamp(hi, lo, ns);
    fifo.set_barrier();
    commit_buffer(&surf, &b1);

    let future2 = now_clock + Duration::from_secs(10);
    let (hi2, lo2, ns2) = split_clock_wire(future2);
    timer.set_timestamp(hi2, lo2, ns2);
    commit_buffer(&surf, &b2);
    let _ = c.pump(display, state);

    let dh = display.handle();
    state.poll_frame_pacing_with_cutoff(
        Instant::now(),
        future2 + Duration::from_secs(1),
        true,
        |_| future2 + Duration::from_secs(1),
        &dh,
    );
    let _ = c.pump(display, state);
    check_eq(
        "syncobj-earlier-c2-blocked-by-c1",
        state.window_surface_commit_seq(wid).unwrap_or(0),
        base,
    )?;

    state.poll_frame_pacing_with_cutoff(
        Instant::now(),
        future1 + Duration::from_secs(1),
        true,
        |_| future1 + Duration::from_secs(1),
        &dh,
    );
    let _ = c.pump(display, state);
    check_eq(
        "syncobj-unsignaled-holds-c1",
        state.window_surface_commit_seq(wid).unwrap_or(0),
        base,
    )?;
    check_eq(
        "syncobj-fifo-not-active-early",
        state.frame_pacing.active_fifo_count(),
        0,
    )?;

    acq.signal();
    if let Some(cli) = srv.client()
        && let Some(cs) = cli.get_data::<ClientState>()
    {
        cs.compositor_state.blocker_cleared(state, &dh);
    }
    let _ = c.pump(display, state);
    check_eq(
        "syncobj-both-apply-in-order",
        state.window_surface_commit_seq(wid).unwrap_or(0),
        base + 2,
    )?;
    check_eq(
        "syncobj-fifo-active-after-apply",
        state.frame_pacing.active_fifo_count(),
        1,
    )
}

fn probe_commit_timing_per_surface_cutoff() -> Result<(), (String, String)> {
    let mut model: FramePacingModel<u32, u32, u64> = FramePacingModel::new();
    let now_clock = Duration::from_millis(1_000);
    check_true(
        "timer-imm-deferred",
        model
            .register_commit_timer(
                1,
                1,
                TargetTimestamp::from_duration(now_clock + Duration::from_millis(5)),
                10,
                now_clock,
            )
            .is_none(),
        "immediate-output future timer must defer",
    )?;
    check_true(
        "timer-fixed-deferred",
        model
            .register_commit_timer(
                2,
                2,
                TargetTimestamp::from_duration(now_clock + Duration::from_millis(12)),
                20,
                now_clock,
            )
            .is_none(),
        "fixed-vblank future timer must defer",
    )?;
    let imm_cutoff =
        commit_timing_latch_cutoff(now_clock, Some(now_clock + Duration::from_millis(16)), true);
    let fixed_cutoff = commit_timing_latch_cutoff(
        now_clock,
        Some(now_clock + Duration::from_millis(16)),
        false,
    );
    let released = model.poll_commit_timers(imm_cutoff.max(fixed_cutoff), |&k| {
        if k == 2 { fixed_cutoff } else { imm_cutoff }
    });
    check_eq("per-surface-cutoff-release", released, vec![(2, 20)])?;
    check_eq(
        "per-surface-cutoff-remaining",
        model.pending_timer_count(),
        1,
    )
}

fn probe_commit_timing_fixed_vs_immediate_cutoff() -> Result<(), (String, String)> {
    let now = Duration::from_millis(500);
    let vb = Duration::from_millis(516);
    check_eq(
        "cutoff-immediate",
        commit_timing_latch_cutoff(now, Some(vb), true),
        now,
    )?;
    check_eq(
        "cutoff-fixed-future-vb",
        commit_timing_latch_cutoff(now, Some(vb), false),
        vb,
    )?;
    check_eq(
        "cutoff-fixed-past-vb",
        commit_timing_latch_cutoff(now, Some(Duration::from_millis(490)), false),
        now,
    )?;
    check_eq(
        "cutoff-fixed-no-vb",
        commit_timing_latch_cutoff(now, None, false),
        now,
    )
}

fn probe_commit_timing_short_real_wakeup(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) -> Result<(), (String, String)> {
    let mut c = connect_probe_client(display, state, ClientState::default())?;
    let (surf, _xdg, _top, _srv, wid) =
        map_window(display, state, &mut c).map_err(|e| ("map".to_owned(), e))?;
    let qh = c.qh();
    let timer = c
        .data
        .commit_timing_mgr
        .clone()
        .expect("ct_mgr")
        .get_timer(&surf, &qh, ());
    let (_p1, b1, _f1) = c.make_buffer().map_err(|e| ("b1".to_owned(), e))?;
    let base = state.window_surface_commit_seq(wid).unwrap_or(0);
    let now_clock = current_clock_duration(state.presentation_clock_id());
    let target = now_clock + Duration::from_secs(5);
    let (hi, lo, ns) = split_clock_wire(target);
    timer.set_timestamp(hi, lo, ns);
    commit_buffer(&surf, &b1);
    let _ = c.pump(display, state);

    let wake = state
        .next_frame_pacing_deadline(Instant::now(), now_clock)
        .ok_or_else(|| {
            (
                "wakeup-missing".to_owned(),
                "expected Some(deadline)".to_owned(),
            )
        })?;
    check_true(
        "wakeup-bounded",
        wake <= Duration::from_secs(5) && wake >= Duration::from_secs(4),
        &format!("unexpected wakeup {wake:?}"),
    )?;
    check_eq(
        "wakeup-held-before-target",
        state.window_surface_commit_seq(wid).unwrap_or(0),
        base,
    )
}

fn probe_stale_snapshot_after_superseded_barrier(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) -> Result<(), (String, String)> {
    let mut c = connect_probe_client(display, state, ClientState::default())?;
    let (surf, _xdg, _top, srv, wid) =
        map_window(display, state, &mut c).map_err(|e| ("map".to_owned(), e))?;
    let qh = c.qh();
    let fifo = c
        .data
        .fifo_mgr
        .clone()
        .expect("fifo_mgr")
        .get_fifo(&surf, &qh, ());
    let (_p1, b1, _f1) = c.make_buffer().map_err(|e| ("b1".to_owned(), e))?;
    let (_p2, b2, _f2) = c.make_buffer().map_err(|e| ("b2".to_owned(), e))?;
    let (_p3, b3, _f3) = c.make_buffer().map_err(|e| ("b3".to_owned(), e))?;
    let base = state.window_surface_commit_seq(wid).unwrap_or(0);

    fifo.set_barrier();
    commit_buffer(&surf, &b1);
    let _ = c.pump(display, state);
    let id1 = with_states(&srv, active_fifo_barrier_id_from_states)
        .ok_or_else(|| ("b1-id".to_owned(), "expected barrier id1".to_owned()))?;

    let mut snap1 = PendingPresentationFeedbacks::collect_visible(state, false, false);
    let barriers1 = snap1.take_fifo_barriers();

    fifo.set_barrier();
    commit_buffer(&surf, &b2);
    let _ = c.pump(display, state);
    let id2 = with_states(&srv, active_fifo_barrier_id_from_states)
        .ok_or_else(|| ("b2-id".to_owned(), "expected barrier id2".to_owned()))?;
    check_true(
        "ids-distinct",
        id1 != id2,
        "b1 and b2 must have distinct ids",
    )?;

    let dh = display.handle();
    state.on_frame_presented_fifo(false, Duration::from_millis(16), barriers1, &dh);
    let _ = c.pump(display, state);
    check_eq(
        "stale-snap-keeps-b2-active-count",
        state.frame_pacing.active_fifo_count(),
        1,
    )?;
    check_eq(
        "stale-snap-preserves-b2-marker",
        with_states(&srv, active_fifo_barrier_id_from_states),
        Some(id2),
    )?;

    fifo.wait_barrier();
    commit_buffer(&surf, &b3);
    let _ = c.pump(display, state);
    check_eq(
        "c3-held-behind-b2",
        state.window_surface_commit_seq(wid).unwrap_or(0),
        base + 2,
    )?;
    let mut snap2 = PendingPresentationFeedbacks::collect_visible(state, false, false);
    let barriers2 = snap2.take_fifo_barriers();
    check_eq("snap2-collects-b2", barriers2.len(), 1)?;
    state.on_frame_presented_fifo(false, Duration::from_millis(16), barriers2, &dh);
    let _ = c.pump(display, state);
    check_eq(
        "c3-released-by-b2-present",
        state.window_surface_commit_seq(wid).unwrap_or(0),
        base + 3,
    )
}

fn probe_pure_model_differential() -> Result<(), (String, String)> {
    let mut model: FramePacingModel<u32, u32, u64> = FramePacingModel::new();
    let mut oracle: BTreeMap<u32, (u64, Instant, Option<Instant>, Option<Instant>)> =
        BTreeMap::new();
    let t0 = Instant::now();
    let interval = Duration::from_millis(16);

    for k in 1u32..=4 {
        let bid = model.allocate_barrier_id();
        let prev = model.activate_fifo_barrier(k, k * 10, bid, bid, t0);
        check_eq("model-fresh-activate", prev, None)?;
        oracle.insert(k, (bid, t0, None, None));
    }
    check_eq("model-count-4", model.active_fifo_count(), oracle.len())?;

    let bid1 = oracle[&1].0;
    let c_async0 = model.clear_fifo_presented(&[(1, bid1)], true, Duration::ZERO, t0);
    check_true(
        "async-zero-holds-present",
        c_async0.is_empty(),
        "async must hold",
    )?;
    let due_zero = model.poll_fifo_fallbacks(t0, true, |_| true);
    check_eq(
        "async-zero-clears-next-poll",
        due_zero,
        vec![(1, FifoClearReason::TearingDeadlineElapsed, 10, bid1)],
    )?;
    oracle.remove(&1);

    let bid2 = oracle[&2].0;
    let _ = model.clear_fifo_presented(&[(2, bid2)], true, interval, t0 + Duration::from_millis(2));
    check_true(
        "async-16-holds-at-8ms",
        model
            .poll_fifo_fallbacks(t0 + Duration::from_millis(8), true, |_| true)
            .is_empty(),
        "async 16ms must hold at +8ms",
    )?;
    let due_16 = model.poll_fifo_fallbacks(t0 + interval, true, |_| true);
    check_eq(
        "async-16-clears-at-16ms",
        due_16,
        vec![(2, FifoClearReason::TearingDeadlineElapsed, 20, bid2)],
    )?;
    oracle.remove(&2);

    let bid3 = oracle[&3].0;
    check_true(
        "hidden-starts-clock",
        model.poll_fifo_fallbacks(t0, true, |&k| k != 3).is_empty(),
        "first hidden poll must not clear",
    )?;
    check_true(
        "visible-resets-hidden",
        model
            .poll_fifo_fallbacks(t0 + Duration::from_millis(500), true, |_| true)
            .is_empty(),
        "visible before 1s must not clear",
    )?;
    let stall = model.poll_fifo_fallbacks(t0 + FIFO_STALL_FALLBACK_INTERVAL, true, |_| true);
    check_eq("stall-clears-3-and-4", stall.len(), 2)?;
    check_true(
        "stall-contains-bid3",
        stall
            .iter()
            .any(|&(k, r, _, b)| k == 3 && r == FifoClearReason::StallFallback && b == bid3),
        "stall fallback must clear surface 3 with bid3",
    )?;
    for (_, reason, _, _) in stall {
        check_eq("stall-reason", reason, FifoClearReason::StallFallback)?;
    }
    check_true(
        "model-idle-after-stall",
        model.is_idle(),
        "model must be idle",
    )?;

    let bid5 = model.allocate_barrier_id();
    let _ = model.activate_fifo_barrier(5, 50, bid5, bid5, t0);
    let _ = model.poll_fifo_fallbacks(t0, true, |_| false);
    let hidden = model.poll_fifo_fallbacks(t0 + FIFO_HIDDEN_FALLBACK_INTERVAL, true, |_| false);
    check_eq(
        "hidden-clears-5",
        hidden,
        vec![(5, FifoClearReason::HiddenFallback, 50, bid5)],
    )?;

    // Hidden without intermediate poll must still clear at applied_at + FIFO_STALL_FALLBACK_INTERVAL.
    let bid_unpolled = model.allocate_barrier_id();
    let _ = model.activate_fifo_barrier(8, 80, bid_unpolled, bid_unpolled, t0);
    let unpolled = model.poll_fifo_fallbacks(t0 + FIFO_STALL_FALLBACK_INTERVAL, true, |_| false);
    check_eq(
        "hidden-unpolled-capped-at-stall",
        unpolled,
        vec![(8, FifoClearReason::StallFallback, 80, bid_unpolled)],
    )?;
    check_true("model-idle-end", model.is_idle(), "model must end idle")?;

    let bid6 = model.allocate_barrier_id();
    let bid7 = model.allocate_barrier_id();
    let _ = model.activate_fifo_barrier(6, 60, bid6, bid6, t0);
    let _ = model.activate_fifo_barrier(7, 70, bid7, bid7, t0);
    let now_clock = Duration::from_secs(1);
    let _ = model.register_commit_timer(
        6,
        60,
        TargetTimestamp::from_duration(now_clock + Duration::from_secs(2)),
        600,
        now_clock,
    );
    let _ = model.register_commit_timer(
        7,
        70,
        TargetTimestamp::from_duration(now_clock + Duration::from_secs(3)),
        700,
        now_clock,
    );
    let removed = model.remove_surface(&6);
    check_eq("remove-6-len", removed.len(), 2)?;
    check_eq("remove-6-leaves-7-fifo", model.active_fifo_count(), 1)?;
    check_eq("remove-6-leaves-7-timer", model.pending_timer_count(), 1)?;
    check_eq(
        "remove-6-7-id",
        model.active_fifo_barrier_id(&7),
        Some(bid7),
    )?;
    let _ = model.clear_all_fifo();
    let _ = model.poll_commit_timers(now_clock + Duration::from_secs(10), |_| {
        now_clock + Duration::from_secs(10)
    });
    check_true(
        "final-idle",
        model.is_idle(),
        "model must be idle after cleanup",
    )
}
