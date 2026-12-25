// SPDX-License-Identifier: MIT

use super::wayland_harness::{
    ConnectedTestClient, create_ime_popup_client, create_two_output_capture_state, pump_raw_wl,
    raw_wl_msg,
};
use super::{
    has_visible_pending_frame_callbacks_for_output, send_visible_frame_callbacks_for_output,
    surface_tree_has_frame_callbacks,
};

#[test]
fn drm_frame_callbacks_visit_visible_ime_popups_unlocked_and_skip_when_locked() {
    use kylver_core::{Action, Size};
    use smithay::reexports::wayland_server::Display;

    use crate::state::KylverState;

    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-drm-ime-frame-cb-test".to_owned(),
        Size::new(800, 600),
        true,
        None,
        None,
        None,
    )
    .expect("init state");
    state.headless_mode = true;
    let output_id = state.primary_output().expect("primary output").id;
    let (_app, mut cli) = create_ime_popup_client(&mut display, &mut state);

    let before_req = has_visible_pending_frame_callbacks_for_output(&state, output_id);
    let mut req1 = raw_wl_msg(6, 3, &[9]);
    req1.extend_from_slice(&raw_wl_msg(6, 6, &[]));
    let _ = pump_raw_wl(&mut cli, &req1, &mut display, &mut state);
    let after_req = has_visible_pending_frame_callbacks_for_output(&state, output_id);
    send_visible_frame_callbacks_for_output(&state, output_id, None);
    let after_send = has_visible_pending_frame_callbacks_for_output(&state, output_id);
    assert_eq!(
        (
            state.ime.visible_popups().len(),
            before_req,
            after_req,
            after_send
        ),
        (1, false, true, false)
    );
    let _ = pump_raw_wl(&mut cli, &[], &mut display, &mut state);

    // Queue a second frame callback and lock the session -> locked helpers must skip IME popups.
    let mut req2 = raw_wl_msg(6, 3, &[10]);
    req2.extend_from_slice(&raw_wl_msg(6, 6, &[]));
    let _ = pump_raw_wl(&mut cli, &req2, &mut display, &mut state);
    assert!(has_visible_pending_frame_callbacks_for_output(
        &state, output_id
    ));
    let (popup_surface, popup_origin) = {
        let entry = state.ime.visible_popups()[0];
        (entry.surface.clone(), entry.origin)
    };
    state.dispatch(Action::LockSession);
    state
        .ime
        .upsert_popup(popup_surface.clone(), popup_origin, output_id);
    let locked_pending = has_visible_pending_frame_callbacks_for_output(&state, output_id);
    send_visible_frame_callbacks_for_output(&state, output_id, None);
    assert_eq!(
        (
            state.core.is_locked(),
            state.ime.has_visible_popups(),
            locked_pending,
            surface_tree_has_frame_callbacks(popup_surface.wl_surface()),
        ),
        (true, true, false, true)
    );
}

fn request_frame_and_pump(
    target: (&wayland_client::protocol::wl_surface::WlSurface, usize),
    app: &mut ConnectedTestClient,
    display: &mut smithay::reexports::wayland_server::Display<crate::state::KylverState>,
    state: &mut crate::state::KylverState,
) {
    app.request_frame(target.0, target.1);
    app.pump(display, state);
}

fn check_and_send_output_cb(
    state: &mut crate::state::KylverState,
    display: &mut smithay::reexports::wayland_server::Display<crate::state::KylverState>,
    app: &mut ConnectedTestClient,
    output_id: kylver_core::OutputId,
) -> (bool, usize) {
    let pending = has_visible_pending_frame_callbacks_for_output(state, output_id);
    send_visible_frame_callbacks_for_output(state, output_id, None);
    app.pump(display, state);
    (pending, app.state.frame_done_counts[0])
}

#[test]
fn drm_frame_callbacks_pace_captured_inactive_toplevel_on_owning_output() {
    use kylver_core::Action;

    let (mut display, mut state, out1, out2) = create_two_output_capture_state();
    let mut app = ConnectedTestClient::connect(&mut display, &mut state);
    let (_file, _pool, buf) = app.create_shm_buffer(c"kylver-drm-cap-pace");
    let (surf_a, _xa, _ta) = app.create_mapped_toplevel(&buf, "drm-captured");
    let (surf_b, _xb, _tb) = app.create_mapped_toplevel(&buf, "drm-uncaptured");
    app.pump(&mut display, &mut state);

    state.dispatch(Action::SwitchWorkspace(3));
    let _ = state
        .reconciler
        .reconcile_with_animations(&state.core, 1.0, false);
    assert_eq!(
        (
            state.core.output(out1).map(|o| o.active_workspace),
            state.core.is_workspace_visible(1)
        ),
        (Some(3), false)
    );

    let mut cap = ConnectedTestClient::connect(&mut display, &mut state);
    request_frame_and_pump((&surf_a, 0), &mut app, &mut display, &mut state);
    request_frame_and_pump((&surf_b, 1), &mut app, &mut display, &mut state);
    assert_eq!(
        (
            has_visible_pending_frame_callbacks_for_output(&state, out1),
            has_visible_pending_frame_callbacks_for_output(&state, out2),
            state.has_inactive_pending_frame_callbacks(),
        ),
        (false, false, true)
    );

    let (_src_a, sess_a) = cap.start_toplevel_capture("drm-captured");
    cap.pump(&mut display, &mut state);
    let cap_pending = (
        has_visible_pending_frame_callbacks_for_output(&state, out1),
        has_visible_pending_frame_callbacks_for_output(&state, out2),
    );
    send_visible_frame_callbacks_for_output(&state, out1, None);
    app.pump(&mut display, &mut state);
    assert_eq!(
        (
            cap_pending,
            app.state.frame_done_counts,
            has_visible_pending_frame_callbacks_for_output(&state, out1),
            state.has_inactive_pending_frame_callbacks()
        ),
        ((true, false), [1, 0], false, true)
    );

    request_frame_and_pump((&surf_a, 0), &mut app, &mut display, &mut state);
    state.dispatch(Action::LockSession);
    let (locked_cb, locked_done) =
        check_and_send_output_cb(&mut state, &mut display, &mut app, out1);
    state.dispatch(Action::SessionUnlocked);
    let (unlocked_cb, unlocked_done) =
        check_and_send_output_cb(&mut state, &mut display, &mut app, out1);
    sess_a.destroy();
    cap.pump(&mut display, &mut state);
    request_frame_and_pump((&surf_a, 0), &mut app, &mut display, &mut state);
    assert_eq!(
        (
            locked_cb,
            locked_done,
            unlocked_cb,
            unlocked_done,
            has_visible_pending_frame_callbacks_for_output(&state, out1),
            state.has_inactive_pending_frame_callbacks()
        ),
        (false, 1, true, 2, false, true)
    );
}

#[derive(Default)]
struct LockFrameCbClient {
    compositor: Option<wayland_client::protocol::wl_compositor::WlCompositor>,
    outputs: Vec<wayland_client::protocol::wl_output::WlOutput>,
    lock_mgr: Option<
        smithay::reexports::wayland_protocols::ext::session_lock::v1::client::ext_session_lock_manager_v1::ExtSessionLockManagerV1,
    >,
    lock: Option<
        smithay::reexports::wayland_protocols::ext::session_lock::v1::client::ext_session_lock_v1::ExtSessionLockV1,
    >,
    lock_surfaces: Vec<
        smithay::reexports::wayland_protocols::ext::session_lock::v1::client::ext_session_lock_surface_v1::ExtSessionLockSurfaceV1,
    >,
    locked: bool,
    configured_serials: [Option<u32>; 2],
    frame_done_counts: [usize; 2],
}

impl wayland_client::Dispatch<wayland_client::protocol::wl_registry::WlRegistry, ()>
    for LockFrameCbClient
{
    fn event(
        state: &mut Self,
        reg: &wayland_client::protocol::wl_registry::WlRegistry,
        event: wayland_client::protocol::wl_registry::Event,
        (): &(),
        _: &wayland_client::Connection,
        qh: &wayland_client::QueueHandle<Self>,
    ) {
        let wayland_client::protocol::wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        else {
            return;
        };
        match interface.as_str() {
            "wl_compositor" => state.compositor = Some(reg.bind(name, version.min(6), qh, ())),
            "wl_output" => {
                state.outputs.push(reg.bind(name, version.min(4), qh, ()));
            }
            "ext_session_lock_manager_v1" => {
                state.lock_mgr = Some(reg.bind(name, version.min(1), qh, ()));
            }
            _ => {}
        }
    }
}

impl
    wayland_client::Dispatch<
        smithay::reexports::wayland_protocols::ext::session_lock::v1::client::ext_session_lock_v1::ExtSessionLockV1,
        (),
    > for LockFrameCbClient
{
    fn event(
        state: &mut Self,
        _: &smithay::reexports::wayland_protocols::ext::session_lock::v1::client::ext_session_lock_v1::ExtSessionLockV1,
        event: smithay::reexports::wayland_protocols::ext::session_lock::v1::client::ext_session_lock_v1::Event,
        (): &(),
        _: &wayland_client::Connection,
        _: &wayland_client::QueueHandle<Self>,
    ) {
        if matches!(
            event,
            smithay::reexports::wayland_protocols::ext::session_lock::v1::client::ext_session_lock_v1::Event::Locked
        ) {
            state.locked = true;
        }
    }
}

impl
    wayland_client::Dispatch<
        smithay::reexports::wayland_protocols::ext::session_lock::v1::client::ext_session_lock_surface_v1::ExtSessionLockSurfaceV1,
        usize,
    > for LockFrameCbClient
{
    fn event(
        state: &mut Self,
        _: &smithay::reexports::wayland_protocols::ext::session_lock::v1::client::ext_session_lock_surface_v1::ExtSessionLockSurfaceV1,
        event: smithay::reexports::wayland_protocols::ext::session_lock::v1::client::ext_session_lock_surface_v1::Event,
        &idx: &usize,
        _: &wayland_client::Connection,
        _: &wayland_client::QueueHandle<Self>,
    ) {
        if let smithay::reexports::wayland_protocols::ext::session_lock::v1::client::ext_session_lock_surface_v1::Event::Configure { serial, .. } = event {
            state.configured_serials[idx] = Some(serial);
        }
    }
}

impl wayland_client::Dispatch<wayland_client::protocol::wl_callback::WlCallback, usize>
    for LockFrameCbClient
{
    fn event(
        state: &mut Self,
        _: &wayland_client::protocol::wl_callback::WlCallback,
        event: wayland_client::protocol::wl_callback::Event,
        &idx: &usize,
        _: &wayland_client::Connection,
        _: &wayland_client::QueueHandle<Self>,
    ) {
        if matches!(
            event,
            wayland_client::protocol::wl_callback::Event::Done { .. }
        ) {
            state.frame_done_counts[idx] += 1;
        }
    }
}

wayland_client::delegate_noop!(LockFrameCbClient: ignore wayland_client::protocol::wl_compositor::WlCompositor);
wayland_client::delegate_noop!(LockFrameCbClient: ignore wayland_client::protocol::wl_output::WlOutput);
wayland_client::delegate_noop!(LockFrameCbClient: ignore wayland_client::protocol::wl_surface::WlSurface);
wayland_client::delegate_noop!(LockFrameCbClient: ignore smithay::reexports::wayland_protocols::ext::session_lock::v1::client::ext_session_lock_manager_v1::ExtSessionLockManagerV1);

fn pump_lock_cb_client(
    display: &mut smithay::reexports::wayland_server::Display<crate::state::KylverState>,
    state: &mut crate::state::KylverState,
    conn: &wayland_client::Connection,
    queue: &mut wayland_client::EventQueue<LockFrameCbClient>,
    client: &mut LockFrameCbClient,
) {
    for _ in 0..6 {
        let _ = conn.flush();
        display.dispatch_clients(state).expect("dispatch server");
        display.flush_clients().expect("flush server");
        let _ = queue.dispatch_pending(client);
        if let Some(guard) = conn.prepare_read() {
            let _ = guard.read();
        }
        let _ = queue.dispatch_pending(client);
    }
}

#[test]
fn drm_frame_callbacks_pace_lock_surface_and_skip_desktop_windows_when_locked() {
    use std::os::unix::net::UnixStream;
    use std::sync::Arc;

    use kylver_core::Action;

    use crate::state::ClientState;

    let (mut display, mut state, out1, out2) = create_two_output_capture_state();
    let mut app = ConnectedTestClient::connect(&mut display, &mut state);
    let (_file, _pool, buf) = app.create_shm_buffer(c"kylver-drm-lock-cb");
    let (app_surf, _x, _t) = app.create_mapped_toplevel(&buf, "desktop-app");
    app.pump(&mut display, &mut state);

    let (srv_sock, cli_sock) = UnixStream::pair().expect("lock socket pair");
    let _lock_sc = display
        .handle()
        .insert_client(srv_sock, Arc::new(ClientState::default()))
        .expect("insert lock client");
    let lock_conn = wayland_client::Connection::from_socket(cli_sock).expect("lock conn");
    let mut lock_q = lock_conn.new_event_queue::<LockFrameCbClient>();
    let lock_qh = lock_q.handle();
    let mut lock_client = LockFrameCbClient::default();
    let _reg = lock_conn.display().get_registry(&lock_qh, ());
    pump_lock_cb_client(
        &mut display,
        &mut state,
        &lock_conn,
        &mut lock_q,
        &mut lock_client,
    );
    assert_eq!(lock_client.outputs.len(), 2);

    let lock = lock_client
        .lock_mgr
        .as_ref()
        .expect("lock manager")
        .lock(&lock_qh, ());
    let lock_wls = [
        lock_client
            .compositor
            .as_ref()
            .expect("compositor")
            .create_surface(&lock_qh, ()),
        lock_client
            .compositor
            .as_ref()
            .expect("compositor")
            .create_surface(&lock_qh, ()),
    ];
    for (idx, wl) in lock_wls.iter().enumerate() {
        let surf = lock.get_lock_surface(wl, &lock_client.outputs[idx], &lock_qh, idx);
        lock_client.lock_surfaces.push(surf);
    }
    lock_client.lock = Some(lock);
    pump_lock_cb_client(
        &mut display,
        &mut state,
        &lock_conn,
        &mut lock_q,
        &mut lock_client,
    );

    for (idx, wl) in lock_wls.iter().enumerate() {
        let serial = lock_client.configured_serials[idx].expect("lock surface configure serial");
        lock_client.lock_surfaces[idx].ack_configure(serial);
        wl.frame(&lock_qh, idx);
        wl.commit();
    }
    pump_lock_cb_client(
        &mut display,
        &mut state,
        &lock_conn,
        &mut lock_q,
        &mut lock_client,
    );

    state.dispatch(Action::LockSession);
    let _ = state.mark_all_outputs_locked_frame_presented();
    pump_lock_cb_client(
        &mut display,
        &mut state,
        &lock_conn,
        &mut lock_q,
        &mut lock_client,
    );
    assert!(lock_client.locked);
    assert!(state.core.is_locked());

    request_frame_and_pump((&app_surf, 0), &mut app, &mut display, &mut state);
    assert!(has_visible_pending_frame_callbacks_for_output(&state, out1));
    assert!(has_visible_pending_frame_callbacks_for_output(&state, out2));
    send_visible_frame_callbacks_for_output(&state, out1, None);
    app.pump(&mut display, &mut state);
    pump_lock_cb_client(
        &mut display,
        &mut state,
        &lock_conn,
        &mut lock_q,
        &mut lock_client,
    );
    assert_eq!(app.state.frame_done_counts[0], 0);
    assert!(!has_visible_pending_frame_callbacks_for_output(
        &state, out1
    ));
    assert!(has_visible_pending_frame_callbacks_for_output(&state, out2));
    let (idx1, idx2) = match lock_client.frame_done_counts {
        [1, 0] => (0, 1),
        [0, 1] => (1, 0),
        other => panic!("expected exactly out1 lock surface signaled, got {other:?}"),
    };

    send_visible_frame_callbacks_for_output(&state, out2, None);
    pump_lock_cb_client(
        &mut display,
        &mut state,
        &lock_conn,
        &mut lock_q,
        &mut lock_client,
    );
    assert_eq!(lock_client.frame_done_counts, [1, 1]);
    assert!(!has_visible_pending_frame_callbacks_for_output(
        &state, out2
    ));

    lock_wls[idx1].frame(&lock_qh, idx1);
    lock_wls[idx1].commit();
    lock_wls[idx2].frame(&lock_qh, idx2);
    lock_wls[idx2].commit();
    pump_lock_cb_client(
        &mut display,
        &mut state,
        &lock_conn,
        &mut lock_q,
        &mut lock_client,
    );
    assert!(has_visible_pending_frame_callbacks_for_output(&state, out1));
    assert!(has_visible_pending_frame_callbacks_for_output(&state, out2));

    send_visible_frame_callbacks_for_output(&state, out2, None);
    pump_lock_cb_client(
        &mut display,
        &mut state,
        &lock_conn,
        &mut lock_q,
        &mut lock_client,
    );
    assert_eq!(lock_client.frame_done_counts[idx2], 2);
    assert_eq!(lock_client.frame_done_counts[idx1], 1);
    assert!(has_visible_pending_frame_callbacks_for_output(&state, out1));
    assert!(!has_visible_pending_frame_callbacks_for_output(
        &state, out2
    ));

    send_visible_frame_callbacks_for_output(&state, out1, None);
    pump_lock_cb_client(
        &mut display,
        &mut state,
        &lock_conn,
        &mut lock_q,
        &mut lock_client,
    );
    assert_eq!(lock_client.frame_done_counts, [2, 2]);
    assert!(!has_visible_pending_frame_callbacks_for_output(
        &state, out1
    ));
}

#[test]
fn drm_frame_receipts_keep_output_content_and_vblank_together() {
    use crate::presentation::{FrameContents, LastVBlankSample};
    use kylver_core::WindowId;
    use kylver_gpu::PanelId;
    use std::time::Duration;

    let (_display, mut state, slow, fast) = create_two_output_capture_state();
    let sample = |sequence| LastVBlankSample {
        sequence,
        timestamp: Duration::from_millis(sequence),
    };
    let content = |id, seq| FrameContents {
        panels: vec![(PanelId(id), seq)],
        windows: vec![(WindowId(id), u64::from(seq))],
    };
    state.record_output_frame(fast, sample(10), content(1, 2));
    state.record_output_frame(slow, sample(2), content(2, 9));
    let previous = state.record_output_frame(fast, sample(11), content(1, 3));
    assert_eq!(previous, content(1, 2));
    assert_eq!(
        state.last_output_frame(fast),
        Some(&(sample(11), content(1, 3)))
    );
    assert_eq!(
        state.last_output_frame(slow),
        Some(&(sample(2), content(2, 9)))
    );
    state.clear_output_vblank(slow);
    assert!(state.last_output_frame(slow).is_none());
    assert_eq!(state.last_output_vblank(fast), Some(sample(11)));
}

#[test]
fn drm_presentation_evidence_tracks_outputs_independently_across_wraparound() {
    use crate::presentation::{CorrelationError, DrmVBlankSample, EvidenceTarget, FrameContents};
    use kylver_core::WindowId;
    use kylver_gpu::PanelId;
    use kylver_protocol::automation::OutcomeStrength;
    use std::time::Duration;

    let (_display, mut state, slow, fast) = create_two_output_capture_state();
    state.max_outcome_strength = Some(OutcomeStrength::Presented);
    let max_u32 = u64::from(u32::MAX);
    let hw = |seq, ms| DrmVBlankSample::hardware(seq, Duration::from_millis(ms));
    let make = |p, p_seq, w, w_seq| {
        let mut c = FrameContents::default();
        c.record_panel_seq(PanelId(p), p_seq);
        c.record_window_commit(WindowId(w), w_seq);
        c
    };
    let (mut pending, mut current) = (None, None);
    let empty = super::super::session_events::take_pending_vblank_frame(
        &mut pending,
        &mut current,
        fast,
        hw(42, 16),
    );
    assert!(
        empty.feedbacks.is_none() && empty.contents.is_none() && empty.evidence.is_none(),
        "empty pending_frame must produce no evidence"
    );
    assert!(current.is_none());
    let recorded = [
        (fast, max_u32, 16, (1, 10, 100, 4)),
        (slow, 2, 33, (2, 3, 200, 8)),
        (fast, 0, 32, (1, 11, 100, 5)),
    ];
    for (out, seq, ms, (p, ps, w, ws)) in recorded {
        assert!(
            state
                .record_drm_presentation(out, hw(seq, ms), make(p, ps, w, ws))
                .is_some()
        );
    }
    let ceiling = state.max_outcome_strength;
    let ev = state.presentation_evidence();
    let panel = EvidenceTarget::panel(fast, PanelId(1), 11);
    let win = EvidenceTarget::window(slow, WindowId(200), 9);
    let wrapped_ok = ev.correlate_since_vblank(ceiling, max_u32, panel).is_ok();
    let slow_miss = ev
        .correlate_latest(ceiling, OutcomeStrength::Presented, win)
        .err();
    state.clear_output_vblank(slow);
    let miss = Some(CorrelationError::MissingWindow {
        window_id: WindowId(200),
        surface_commit: 9,
    });
    let ev = state.presentation_evidence();
    assert_eq!(
        (
            wrapped_ok,
            slow_miss,
            ev.latest(slow).is_none(),
            ev.latest(fast).is_some()
        ),
        (true, miss, true, true)
    );
}
