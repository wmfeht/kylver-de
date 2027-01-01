// SPDX-License-Identifier: MIT

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::Context;
use kylver_core::OutputId;
use smithay::reexports::wayland_server::Client;
use tracing::{debug, warn};

use super::{
    PANEL_RENDERER_IDLE_RECLAIM_FRAMES,
    dpms_lid::{
        compute_drm_wait_timeout, poll_drm_logind, reconcile_power_state,
        sync_drm_locked_frame_submitted,
    },
    explicit_sync::{
        register_pending_security_contexts, register_pending_syncobj_sources,
        signal_all_surface_explicit_sync_points, signal_inactive_workspace_explicit_sync_points,
    },
    frame_callbacks::{
        IdleFrameCallbackPacing, IdleFramePacingSources,
        has_visible_pending_frame_callbacks_for_output, send_visible_frame_callbacks_for_output,
    },
    gamma::sync_drm_gamma_and_night_light,
    input::{flush_pending_drm_keyboard_leds, sync_drm_device_registry},
    output_changes::{apply_drm_output_change, order_pending_output_changes},
    render::{
        flush_drm_wgpu_maintenance_if_needed, prepare_drm_render_tick, render_drm_output_frame,
    },
    runtime::{
        DrmOutputSlot, DrmRuntime, slot_bypass_late_latch, slot_direct_scanout_tearing_active,
        slot_frame_interval, slot_suppressed_for_vt_switch_hdr,
    },
    session_events::sync_locked_frame_and_notify_logind,
    startup::DrmSessionBundle,
};
use crate::{
    LockerPollOutcome,
    frame_scheduling::{
        FrameSchedulingConfig, MultiOutputSchedulePlan, RenderScheduleDecision,
        aggregate_output_schedule,
    },
    poll_shell_supervisor,
    shell_protocol::classify_accepted_client,
    state::INACTIVE_WORKSPACE_FRAME_CALLBACK_INTERVAL,
};

struct OutputScheduleSummary {
    any_active_output: bool,
    any_render_work: bool,
    any_vblank_pending: bool,
    next_busy_retry: Option<Duration>,
    multi_schedule: MultiOutputSchedulePlan,
}

struct RenderPassFlags {
    shell_pending: bool,
    global_scene_work: bool,
}

fn has_global_scene_work(rt: &DrmRuntime, animating: bool) -> bool {
    let animation_active =
        animating || rt.scene.has_active_crossfades() || rt.scene.has_active_wallpaper_animation();
    animation_active || rt.state.rune_surfaces.has_pending_commits()
}

fn slot_has_panel_commit_work(slot: &DrmOutputSlot, shell_has_commits: bool) -> bool {
    shell_has_commits && (!slot.last_frame_direct_scanout || !slot.active_overlay_planes.is_empty())
}

fn slot_has_scheduled_work(
    rt_state: &crate::state::KylverState,
    slot: &DrmOutputSlot,
    flags: &RenderPassFlags,
) -> bool {
    let scene_work = slot.needs_redraw
        || slot.first_frame
        || slot.hdr_needs_modeset_commit
        || flags.global_scene_work;
    scene_work
        || slot_has_panel_commit_work(slot, flags.shell_pending)
        || rt_state
            .session_lock
            .is_output_pending_locked(slot.output_id)
}

struct SlotScheduleScanCtx<'a> {
    state: &'a crate::state::KylverState,
    gpus:
        &'a std::collections::HashMap<smithay::backend::drm::DrmNode, super::gpu_state::DrmGpuSlot>,
    sched_cfg: FrameSchedulingConfig,
    loop_now: Instant,
    flags: RenderPassFlags,
}

enum SlotScheduleOutcome {
    Deferred,
    BusyRetry(Duration),
    Planned(RenderScheduleDecision),
}

fn plan_single_slot_schedule(
    slot: &mut DrmOutputSlot,
    ctx: &SlotScheduleScanCtx<'_>,
) -> SlotScheduleOutcome {
    if slot.vblank_pending {
        return SlotScheduleOutcome::Deferred;
    }
    if let Some(retry_at) = slot.busy_retry_at
        && retry_at > ctx.loop_now
    {
        return SlotScheduleOutcome::BusyRetry(retry_at.saturating_duration_since(ctx.loop_now));
    }
    let frame_interval = slot_frame_interval(slot);
    let async_flip_caps = ctx
        .gpus
        .get(&slot.gpu_node)
        .and_then(super::gpu_state::DrmGpuSlot::active)
        .map_or_else(crate::presentation::DrmAsyncFlipCaps::default, |g| {
            g.async_flip_caps
        });
    let bypass = slot_bypass_late_latch(ctx.state, slot, async_flip_caps);
    SlotScheduleOutcome::Planned(slot.scheduler.plan_render_tracked(
        ctx.loop_now,
        frame_interval,
        ctx.sched_cfg,
        bypass,
    ))
}

fn accumulate_busy_retry(next_busy_retry: &mut Option<Duration>, retry: Duration) {
    *next_busy_retry = Some(next_busy_retry.map_or(retry, |prev| prev.min(retry)));
}

fn slot_needs_deferred_cursor_retry(slot: &DrmOutputSlot) -> bool {
    slot.hw_cursor.move_pending && !slot.vblank_pending && !slot.needs_redraw
}

fn collect_output_schedule_summary(
    rt: &mut DrmRuntime,
    animating: bool,
    loop_now: Instant,
) -> OutputScheduleSummary {
    let ctx = SlotScheduleScanCtx {
        state: &rt.state,
        gpus: &rt.gpus,
        sched_cfg: rt.effective_frame_scheduling_config(),
        loop_now,
        flags: RenderPassFlags {
            global_scene_work: has_global_scene_work(rt, animating),
            shell_pending: rt.state.shell.has_pending_commits(),
        },
    };
    let mut any_active_output = false;
    let mut any_render_work = false;
    let mut any_vblank_pending = false;
    let mut next_busy_retry: Option<Duration> = None;
    let mut decisions: Vec<RenderScheduleDecision> = Vec::with_capacity(rt.outputs.len());

    for slot in rt.outputs.values_mut() {
        if !slot.is_active()
            || slot_suppressed_for_vt_switch_hdr(rt.vt_switch_hdr_recovery_deadline, slot)
        {
            continue;
        }
        any_active_output = true;
        any_vblank_pending |= slot.vblank_pending;
        if slot_needs_deferred_cursor_retry(slot) {
            accumulate_busy_retry(&mut next_busy_retry, Duration::from_millis(1));
        }
        if !slot_has_scheduled_work(ctx.state, slot, &ctx.flags) {
            slot.scheduler.clear_deferred_target();
            continue;
        }
        any_render_work = true;
        match plan_single_slot_schedule(slot, &ctx) {
            SlotScheduleOutcome::Deferred => {}
            SlotScheduleOutcome::BusyRetry(remaining) => {
                accumulate_busy_retry(&mut next_busy_retry, remaining);
            }
            SlotScheduleOutcome::Planned(decision) => decisions.push(decision),
        }
    }

    OutputScheduleSummary {
        any_active_output,
        any_render_work,
        any_vblank_pending,
        next_busy_retry,
        multi_schedule: aggregate_output_schedule(decisions),
    }
}

fn sync_late_latch_deadline(
    rt: &mut DrmRuntime,
    summary: &OutputScheduleSummary,
    loop_now: Instant,
) -> Option<Duration> {
    let can_arm = rt.session_active && summary.any_active_output;
    let late_latch_deadline = if can_arm {
        match summary.multi_schedule {
            MultiOutputSchedulePlan::WaitUntil(deadline) => Some(deadline),
            MultiOutputSchedulePlan::Idle | MultiOutputSchedulePlan::RenderNow => None,
        }
    } else {
        None
    };
    rt.late_latch_timer
        .sync(&rt.loop_handle, late_latch_deadline, |rt| {
            rt.late_latch_timer.clear_fired();
        });
    if rt.late_latch_timer.is_armed() {
        None
    } else {
        late_latch_deadline.map(|deadline| deadline.saturating_duration_since(loop_now))
    }
}

fn has_client_wait(rt: &DrmRuntime) -> bool {
    rt.state.shell.any_wants_next_frame()
        || rt.state.rune_surfaces.any_wants_next_frame()
        || rt
            .ipc_server
            .as_ref()
            .is_some_and(|srv| srv.needs_poll(&rt.state))
}

fn has_async_background_wait(rt: &DrmRuntime, any_vblank_pending: bool) -> bool {
    let has_pending_wgpu_drain = !any_vblank_pending
        && (rt.explicit_sync.in_flight_batch_count() > 0 || rt.wgpu_maintenance.is_dirty());
    let pending_io = has_client_wait(rt) || !rt.pending_release_syncs.is_empty();
    pending_io || has_pending_wgpu_drain || rt.state.clipboard_persistence.has_pending_async_work()
}

fn inactive_wait_timeout(has_async_wait: bool) -> Duration {
    if has_async_wait {
        Duration::from_millis(16)
    } else {
        Duration::from_millis(500)
    }
}

fn active_wait_timeout(summary: &OutputScheduleSummary, has_async_wait: bool) -> Duration {
    if matches!(summary.multi_schedule, MultiOutputSchedulePlan::RenderNow) {
        return Duration::ZERO;
    }
    if has_async_wait {
        return Duration::from_millis(16);
    }
    if summary.any_render_work || summary.any_vblank_pending {
        return Duration::from_millis(32);
    }
    Duration::from_millis(250)
}

const ASYNC_CAPTURE_POLL_INTERVAL: Duration = Duration::from_millis(2);

fn has_in_flight_async_shm(rt: &DrmRuntime) -> bool {
    rt.scene.shm_capture_readback.in_flight_count() > 0
        || rt.state.image_capture.has_async_shm_in_flight()
        || rt.state.image_capture.has_polling_async_dmabuf_in_flight()
}

fn has_in_flight_async_captures(rt: &DrmRuntime) -> bool {
    rt.scene.capture_readback.in_flight_count() > 0 || has_in_flight_async_shm(rt)
}

fn any_slot_available_for_frame(rt: &DrmRuntime) -> bool {
    rt.outputs
        .values()
        .any(|slot| slot_available_for_frame(rt.vt_switch_hdr_recovery_deadline, slot))
}

#[derive(Debug, Clone, Copy)]
struct CaptureWaitFlags {
    any_slot_available: bool,
    in_flight_shm: bool,
    in_flight_capture: bool,
    post_render_due: bool,
}

fn apply_capture_wait_timeout(base_timeout: Duration, flags: CaptureWaitFlags) -> Duration {
    let should_poll_async = if flags.any_slot_available {
        flags.in_flight_capture || flags.in_flight_shm
    } else {
        flags.in_flight_shm
    };
    if should_poll_async {
        base_timeout.min(ASYNC_CAPTURE_POLL_INTERVAL)
    } else if flags.any_slot_available && flags.post_render_due {
        Duration::ZERO
    } else {
        base_timeout
    }
}

fn compute_base_wait_timeout(rt: &DrmRuntime, summary: &OutputScheduleSummary) -> Duration {
    let has_async_wait = has_async_background_wait(rt, summary.any_vblank_pending);
    let session_presenting = rt.session_active && summary.any_active_output;
    if !session_presenting {
        return inactive_wait_timeout(has_async_wait);
    }
    let base_timeout = apply_capture_wait_timeout(
        active_wait_timeout(summary, has_async_wait),
        CaptureWaitFlags {
            any_slot_available: any_slot_available_for_frame(rt),
            in_flight_shm: has_in_flight_async_shm(rt),
            in_flight_capture: rt.scene.capture_readback.in_flight_count() > 0,
            post_render_due: has_post_render_capture_work(rt),
        },
    );
    match rt.state.capture.next_recording_wait() {
        Some(rec_wait) => base_timeout.min(rec_wait),
        None => base_timeout,
    }
}

fn idle_pacing_for_slot(
    rt: &DrmRuntime,
    output_id: OutputId,
    slot: &DrmOutputSlot,
) -> IdleFrameCallbackPacing {
    let refresh_mhz = rt
        .state
        .outputs
        .get(output_id)
        .map_or(60_000, |o| o.info.refresh_mhz);
    let sources = IdleFramePacingSources {
        vrr_active: slot.vrr.is_active(),
        vrr_post_flip_ready: slot.vrr.post_flip_idle_cb_ready(),
        direct_scanout_tearing_active: slot_direct_scanout_tearing_active(
            &rt.state,
            slot,
            rt.slot_async_flip_caps(slot),
        ),
        async_flip_post_flip_ready: slot.async_flip_idle_cb.is_ready(),
    };
    IdleFrameCallbackPacing::from_sources(refresh_mhz, sources)
}

fn slot_available_for_frame(vt_deadline: Option<Instant>, slot: &DrmOutputSlot) -> bool {
    slot.is_active()
        && !slot.vblank_pending
        && !slot_suppressed_for_vt_switch_hdr(vt_deadline, slot)
}

fn tighten_wait_for_frame_callbacks(
    rt: &DrmRuntime,
    summary: &OutputScheduleSummary,
    mut wait_timeout: Duration,
) -> Duration {
    if !rt.session_active || !summary.any_active_output {
        return wait_timeout;
    }
    for (&output_id, slot) in &rt.outputs {
        if !slot_available_for_frame(rt.vt_switch_hdr_recovery_deadline, slot) {
            continue;
        }
        if has_visible_pending_frame_callbacks_for_output(&rt.state, output_id) {
            let pacing = idle_pacing_for_slot(rt, output_id, slot);
            wait_timeout = wait_timeout.min(pacing.wait(slot.last_client_frame_cb.elapsed()));
        }
    }
    if rt.state.has_inactive_pending_frame_callbacks() {
        let remaining = INACTIVE_WORKSPACE_FRAME_CALLBACK_INTERVAL
            .saturating_sub(rt.last_inactive_frame_cb.elapsed());
        wait_timeout = wait_timeout.min(remaining);
    }
    wait_timeout
}

fn span_debounce_wait_timeout(
    deadline: Option<Instant>,
    now: Instant,
    can_prepare_scene: bool,
) -> Option<Duration> {
    can_prepare_scene
        .then_some(deadline)
        .flatten()
        .map(|at| at.saturating_duration_since(now))
}

fn plan_event_loop_wait(bundle: &mut DrmSessionBundle, animating: bool) -> Duration {
    let loop_now = Instant::now();
    let summary = collect_output_schedule_summary(&mut bundle.rt, animating, loop_now);
    let fallback_late_latch_wait = sync_late_latch_deadline(&mut bundle.rt, &summary, loop_now);
    let base_wait = compute_base_wait_timeout(&bundle.rt, &summary);
    let wait_timeout = tighten_wait_for_frame_callbacks(&bundle.rt, &summary, base_wait);

    let now = Instant::now();
    let can_prepare_scene = bundle.rt.session_active
        && summary.any_active_output
        && any_slot_available_for_frame(&bundle.rt);
    compute_drm_wait_timeout(
        wait_timeout,
        &[
            summary.next_busy_retry,
            fallback_late_latch_wait,
            bundle.shell_supervisor.next_wakeup(now),
            bundle
                .rt
                .suspend_barrier_deadline
                .map(|deadline| deadline.saturating_duration_since(now)),
            bundle.xwayland.as_ref().and_then(|xw| xw.next_wakeup(now)),
            bundle.rt.state.night_light.next_wakeup(now),
            bundle.rt.state.next_idle_deadline(now),
            bundle.rt.state.next_stash_freeze_deadline(now),
            bundle.rt.state.next_key_repeat_deadline(now),
            bundle.rt.state.next_frame_pacing_deadline(
                now,
                crate::presentation::current_clock_duration(
                    bundle.rt.state.presentation_clock_id(),
                ),
            ),
            span_debounce_wait_timeout(
                bundle.rt.scene.span_debounce_deadline(),
                now,
                can_prepare_scene,
            ),
            bundle
                .rt
                .vt_switch_hdr_recovery_deadline
                .map(|deadline| deadline.saturating_duration_since(now)),
            bundle.rt.logind.next_deadline(now),
            bundle.locker_supervisor.next_deadline(now),
        ],
    )
}

fn accept_pending_wayland_clients(
    bundle: &mut DrmSessionBundle,
    clients: &mut Vec<Client>,
) -> anyhow::Result<bool> {
    let mut accepted = false;
    while let Some(stream) = bundle
        .listener
        .accept()
        .context("Wayland socket accept failed")?
    {
        let client_state = classify_accepted_client(
            &stream,
            bundle.shell_supervisor.mode(),
            bundle.external_trust.as_ref(),
        );
        match bundle
            .display
            .handle()
            .insert_client(stream, Arc::new(client_state))
        {
            Ok(client) => {
                clients.push(client);
                accepted = true;
            }
            Err(err) => warn!(error = %err, "failed to insert Wayland client"),
        }
    }
    Ok(accepted)
}

fn poll_ready_xwayland(
    bundle: &mut DrmSessionBundle,
    readiness: super::runtime::DrmLoopReadiness,
    poll_now: Instant,
) {
    let Some(ref mut xw) = bundle.xwayland else {
        return;
    };
    let should_dispatch = readiness.should_dispatch_xwayland(
        bundle.rt.state.xwayland_needs_restart,
        xw.supervisor().is_restart_due(poll_now),
    );
    if should_dispatch {
        xw.dispatch(&mut bundle.rt.state);
    }
}

fn poll_ready_ipc(rt: &mut DrmRuntime, readiness: super::runtime::DrmLoopReadiness) {
    let Some(ref mut srv) = rt.ipc_server else {
        return;
    };
    if !readiness.should_poll_ipc(srv.needs_poll(&rt.state)) {
        return;
    }
    if srv.poll(&mut rt.state) {
        rt.mark_all_enabled_outputs_dirty();
    }
}

pub(super) fn register_pending_async_capture_sources(rt: &mut DrmRuntime) {
    let pending_waits = rt.state.image_capture.take_pending_dst_fence_waits();
    for wait in pending_waits {
        let frame_id = wait.frame_id;
        let source = smithay::reexports::calloop::generic::Generic::new(
            wait.fence_fd,
            smithay::reexports::calloop::Interest::READ,
            smithay::reexports::calloop::Mode::Level,
        );
        match rt
            .loop_handle
            .insert_source(source, move |_, _, rt: &mut DrmRuntime| {
                rt.dst_wait_tokens.remove(&frame_id);
                if rt.state.image_capture.mark_dst_fence_ready(frame_id) {
                    rt.mark_all_enabled_outputs_dirty();
                }
                Ok(smithay::reexports::calloop::PostAction::Remove)
            }) {
            Ok(token) => {
                if let Some(prev) = rt.dst_wait_tokens.insert(frame_id, token) {
                    rt.loop_handle.remove(prev);
                }
            }
            Err(err) => {
                warn!(
                    ?frame_id,
                    error = %err.error,
                    "failed to register destination DMA-BUF write fence in calloop"
                );
                rt.state.image_capture.fail_dst_fence_wait(frame_id);
            }
        }
    }

    let pending_syncs = rt
        .state
        .image_capture
        .take_pending_dmabuf_sync_registrations();
    register_dmabuf_sync_jobs(rt, pending_syncs);
    sync_recorder_calloop_source(rt);
    rt.drain_retired_recording_pins();
}

pub(super) fn sync_recorder_calloop_source(rt: &mut DrmRuntime) {
    let active_session = rt.state.capture.active_recording_session_id();
    if let Some((token_session, _)) = rt.recorder_ipc_token
        && active_session != Some(token_session)
        && let Some((_, token)) = rt.recorder_ipc_token.take()
    {
        rt.loop_handle.remove(token);
    }
    let Some((session_id, ipc_fd)) = rt.state.capture.take_recorder_ipc_registration() else {
        return;
    };
    if let Some((_, prev)) = rt.recorder_ipc_token.take() {
        rt.loop_handle.remove(prev);
    }
    let source = smithay::reexports::calloop::generic::Generic::new(
        ipc_fd,
        smithay::reexports::calloop::Interest::READ,
        smithay::reexports::calloop::Mode::Level,
    );
    match rt
        .loop_handle
        .insert_source(source, move |_, _, rt: &mut DrmRuntime| {
            let host = rt.panel_host.context();
            let (keep, events, needs_snapshot) = {
                let capture_ctx = rt.scene.capture_context_ref();
                rt.state
                    .capture
                    .poll_recorder_ipc(Some(session_id), capture_ctx, Some(host))
            };
            for ev in &events {
                rt.state.shell.send_capture_event(ev);
            }
            if !events.is_empty() || needs_snapshot {
                rt.state.sync_x11_hidden_states();
                rt.state.push_shell_state_snapshot();
                rt.mark_all_enabled_outputs_dirty();
            }
            rt.drain_retired_recording_pins();
            let evicted = rt.state.capture.take_evicted_recording_buffer_ids();
            rt.scene.evict_recording_targets(&evicted);
            if keep {
                Ok(smithay::reexports::calloop::PostAction::Continue)
            } else {
                rt.recorder_ipc_token = None;
                Ok(smithay::reexports::calloop::PostAction::Remove)
            }
        }) {
        Ok(token) => {
            rt.recorder_ipc_token = Some((session_id, token));
        }
        Err(err) => {
            warn!(
                session_id,
                error = %err.error,
                "failed to register kylver-recorder IPC fd in calloop"
            );
        }
    }
}

pub(super) fn register_dmabuf_sync_jobs(
    rt: &mut DrmRuntime,
    pending_syncs: Vec<(crate::image_capture::AsyncDmabufJobId, std::os::fd::OwnedFd)>,
) {
    for (job_id, sync_fd) in pending_syncs {
        let source = smithay::reexports::calloop::generic::Generic::new(
            sync_fd,
            smithay::reexports::calloop::Interest::READ,
            smithay::reexports::calloop::Mode::Level,
        );
        match rt
            .loop_handle
            .insert_source(source, move |_, _, rt: &mut DrmRuntime| {
                complete_async_dmabuf_job(rt, job_id);
                Ok(smithay::reexports::calloop::PostAction::Remove)
            }) {
            Ok(token) => {
                if let Some(prev) = rt.async_dmabuf_tokens.insert(job_id, token) {
                    rt.loop_handle.remove(prev);
                }
            }
            Err(err) => {
                warn!(
                    ?job_id,
                    error = %err.error,
                    "failed to register async DMA-BUF release sync_file in calloop; falling back to polling"
                );
                rt.state
                    .image_capture
                    .mark_dmabuf_job_polling_fallback(job_id);
            }
        }
    }
}

pub(super) fn complete_async_dmabuf_job(
    rt: &mut DrmRuntime,
    job_id: crate::image_capture::AsyncDmabufJobId,
) {
    rt.async_dmabuf_tokens.remove(&job_id);
    let _ = rt.scene.reclaim_capture_context();
    if let Some(pin) = rt.state.finish_async_dmabuf_job(job_id) {
        rt.pinned_slots
            .release_slot(pin.output_id(), pin.slot_key());
    }
}

pub(super) fn drain_cancelled_async_capture_sources(rt: &mut DrmRuntime) {
    for frame_id in rt.state.image_capture.take_cancelled_dst_wait_frames() {
        if let Some(token) = rt.dst_wait_tokens.remove(&frame_id) {
            rt.loop_handle.remove(token);
        }
    }
    for job_id in rt.state.image_capture.take_cancelled_async_dmabuf_jobs() {
        let Some(mut job) = rt.state.image_capture.take_async_dmabuf_job(job_id) else {
            continue;
        };
        if let Some(sync_fd) = job.submission.take_release_sync_fd() {
            if let Some(token) = rt.async_dmabuf_tokens.remove(&job_id) {
                rt.loop_handle.remove(token);
            }
            rt.defer_gpu_pin(super::runtime::DeferredGpuPin::from_async_dmabuf(
                sync_fd,
                job.source_pin,
                job.submission,
            ));
        } else {
            // Keep jobs without a separate deferred fd alive until their calloop or poll completion.
            rt.state.image_capture.restore_cancelled_dmabuf_job(job);
        }
    }
    sync_recorder_calloop_source(rt);
    rt.drain_retired_recording_pins();
}

fn dispatch_ready_clients_and_bridges(
    bundle: &mut DrmSessionBundle,
    clients: &mut Vec<Client>,
) -> anyhow::Result<()> {
    let readiness = bundle.rt.loop_readiness.take();
    let accepted_new_clients = if readiness.should_accept_wayland() {
        accept_pending_wayland_clients(bundle, clients)?
    } else {
        false
    };

    if readiness.should_dispatch_wayland(accepted_new_clients) {
        bundle
            .display
            .dispatch_clients(&mut bundle.rt.state)
            .context("Wayland client dispatch failed")?;
        bundle.rt.state.color_management.flush_pending_info_done();
        register_pending_syncobj_sources(&mut bundle.rt);
        register_pending_security_contexts(&mut bundle.rt);
        drain_cancelled_async_capture_sources(&mut bundle.rt);
    }

    let poll_now = Instant::now();
    poll_ready_xwayland(bundle, readiness, poll_now);
    let _ = bundle.rt.state.poll_clipboard_persistence();
    poll_ready_ipc(&mut bundle.rt, readiness);
    poll_supervisors_and_timers(bundle, poll_now);
    Ok(())
}

fn poll_shell_and_dbus(bundle: &mut DrmSessionBundle) {
    if poll_shell_supervisor(
        &mut bundle.shell_supervisor,
        &mut bundle.rt.state,
        crate::ShellPollContext {
            display_handle: &bundle.display.handle(),
            socket_name: &bundle.socket_name,
            extra_env: &bundle.session_env_pairs,
            notify_systemd: true,
        },
    ) {
        bundle.rt.loop_readiness.mark_wayland_ready();
        bundle.rt.mark_all_enabled_outputs_dirty();
    }
    if bundle.rt.dbus_bridge.poll(&mut bundle.rt.state) {
        bundle.rt.mark_all_enabled_outputs_dirty();
    }
}

fn poll_supervisors_and_timers(bundle: &mut DrmSessionBundle, poll_now: Instant) {
    poll_shell_and_dbus(bundle);
    let mut dirty = bundle.rt.state.poll_session_lock();
    bundle.rt.state.poll_idle_notifications(poll_now);
    dirty |= bundle.rt.state.poll_key_repeat(poll_now);
    sync_drm_locked_frame_submitted(&mut bundle.rt);
    let locked_frame_submitted = bundle.rt.locked_frame_submitted;
    dirty |= poll_drm_logind(&mut bundle.rt, locked_frame_submitted, poll_now);
    drain_cancelled_async_capture_sources(&mut bundle.rt);
    dirty |= !matches!(
        bundle.locker_supervisor.poll(
            &mut bundle.rt.state,
            &bundle.socket_name,
            &bundle.session_env_pairs,
            poll_now,
        ),
        LockerPollOutcome::Unchanged
    );
    if dirty {
        bundle.rt.mark_all_enabled_outputs_dirty();
    }
}

fn reapply_pending_device_config(rt: &mut DrmRuntime) {
    if !rt.state.take_pending_device_reconfig() {
        return;
    }
    let input_cfg = rt.state.input_config();
    let reconfigured = rt.devices.reapply_all(&input_cfg);
    debug!(
        reconfigured,
        "reapplied live input.toml settings across libinput devices"
    );
    sync_drm_device_registry(rt);
}

fn drain_pending_output_changes(rt: &mut DrmRuntime) {
    let mut pending_output_changes = Vec::new();
    while let Some(change) = rt.state.take_pending_output_change() {
        pending_output_changes.push(change);
    }
    if pending_output_changes.is_empty() {
        return;
    }
    order_pending_output_changes(&mut pending_output_changes);
    for change in &pending_output_changes {
        apply_drm_output_change(rt, change);
    }
}

fn expire_vt_switch_hdr_recovery_if_due(rt: &mut DrmRuntime, now: Instant) {
    let Some(deadline) = rt.vt_switch_hdr_recovery_deadline else {
        return;
    };
    if now < deadline {
        return;
    }
    rt.vt_switch_hdr_recovery_deadline = None;
    for slot in rt.outputs.values_mut() {
        if slot.is_active() && slot.hdr_enabled {
            slot.hdr.invalidate_cache();
            slot.hdr_needs_modeset_commit = true;
            slot.needs_redraw = true;
        }
    }
}

fn poll_runtime_reloads_and_outputs(rt: &mut DrmRuntime) {
    rt.state.poll_plugin_reloads();
    rt.state.poll_hdr_runtime_events();
    expire_vt_switch_hdr_recovery_if_due(rt, Instant::now());
    reapply_pending_device_config(rt);
    let _ = rt.state.poll_capture_completions();
    let _ = rt.state.poll_portal_wallpaper_requests();
    sync_recorder_calloop_source(rt);
    rt.drain_retired_recording_pins();
    let evicted = rt.state.capture.take_evicted_recording_buffer_ids();
    rt.scene.evict_recording_targets(&evicted);
    let stash_changed = rt.state.tick_stash_suspend(Instant::now());
    let night_light_changed = rt.state.tick_night_light();
    if stash_changed || night_light_changed {
        rt.mark_all_enabled_outputs_dirty();
    }
    if rt.session_active {
        flush_pending_drm_keyboard_leds(rt);
        let _ = reconcile_power_state(rt, Instant::now());
        sync_drm_gamma_and_night_light(rt);
        drain_pending_output_changes(rt);
    }
    if !rt.pending_release_syncs.is_empty() {
        let _ = rt.pending_release_syncs.poll_completed();
    }
    if rt.state.take_needs_redraw() {
        rt.mark_all_enabled_outputs_dirty();
    }
}

fn advance_scene_animations(rt: &mut DrmRuntime, animating: &mut bool) {
    let was_animating = *animating;
    *animating = rt.state.tick_animations();
    let state_needs_redraw = rt.state.take_needs_redraw();
    let animation_finished = was_animating && !*animating;
    if state_needs_redraw || animation_finished {
        rt.mark_all_enabled_outputs_dirty();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SceneAssetSyncPlan {
    mark_all_outputs_dirty: bool,
    mark_composited_outputs_dirty: bool,
    global_scene_work: bool,
}

fn plan_scene_asset_sync(deco_pending: bool, wallpaper_updated: bool) -> SceneAssetSyncPlan {
    if wallpaper_updated {
        SceneAssetSyncPlan {
            mark_all_outputs_dirty: true,
            mark_composited_outputs_dirty: false,
            global_scene_work: true,
        }
    } else {
        SceneAssetSyncPlan {
            mark_all_outputs_dirty: false,
            mark_composited_outputs_dirty: deco_pending,
            global_scene_work: false,
        }
    }
}

fn slot_needs_decoration_redraw(is_active: bool, last_frame_direct_scanout: bool) -> bool {
    is_active && !last_frame_direct_scanout
}

fn mark_composited_outputs_dirty(rt: &mut DrmRuntime) {
    for slot in rt.outputs.values_mut() {
        if slot_needs_decoration_redraw(slot.is_active(), slot.last_frame_direct_scanout) {
            slot.needs_redraw = true;
        }
    }
}

fn sync_scene_assets(rt: &mut DrmRuntime) -> bool {
    let deco_pending = rt
        .scene
        .needs_window_decorations_sync(rt.panel_host.context_generation(), &mut rt.state);
    let wallpaper_updated = rt.scene.sync_wallpaper(&rt.state);
    let plan = plan_scene_asset_sync(deco_pending, wallpaper_updated);
    if plan.mark_all_outputs_dirty {
        rt.mark_all_enabled_outputs_dirty();
    } else if plan.mark_composited_outputs_dirty {
        mark_composited_outputs_dirty(rt);
    }
    plan.global_scene_work
}

fn prepare_scene_for_render(rt: &mut DrmRuntime, animating: &mut bool) -> RenderPassFlags {
    advance_scene_animations(rt, animating);
    let assets_changed = sync_scene_assets(rt);
    let rune_pending = rt.state.rune_surfaces.has_pending_commits();
    let shell_pending = rt.state.shell.has_pending_commits();
    let has_crossfades = rt.scene.has_active_crossfades();
    // One render ingests all panel commits, including those for CRTCs still waiting for a flip.
    if rune_pending || shell_pending {
        for slot in rt.outputs.values_mut().filter(|slot| slot.is_active()) {
            slot.needs_redraw |= rune_pending || slot_has_panel_commit_work(slot, shell_pending);
        }
    }
    let scene_changed = assets_changed || rune_pending || has_crossfades;
    RenderPassFlags {
        shell_pending,
        global_scene_work: *animating || scene_changed,
    }
}

fn slot_is_ready_to_render(
    rt: &DrmRuntime,
    slot: &DrmOutputSlot,
    flags: &RenderPassFlags,
    sched: (Instant, FrameSchedulingConfig),
) -> bool {
    let (render_now, sched_cfg) = sched;
    if !slot_available_for_frame(rt.vt_switch_hdr_recovery_deadline, slot) {
        return false;
    }
    if slot
        .busy_retry_at
        .is_some_and(|retry_at| retry_at > render_now)
    {
        return false;
    }
    if !slot_has_scheduled_work(&rt.state, slot, flags) {
        return false;
    }
    let frame_interval = slot_frame_interval(slot);
    let bypass = slot_bypass_late_latch(&rt.state, slot, rt.slot_async_flip_caps(slot));
    matches!(
        slot.scheduler
            .plan_render(render_now, frame_interval, sched_cfg, bypass),
        RenderScheduleDecision::Immediate
    )
}

fn render_ready_outputs(
    rt: &mut DrmRuntime,
    ready_output_ids: &[OutputId],
) -> std::collections::HashSet<OutputId> {
    let mut outputs_handled_this_turn = std::collections::HashSet::new();
    if ready_output_ids.is_empty() {
        return outputs_handled_this_turn;
    }
    prepare_drm_render_tick(rt);
    for &output_id in ready_output_ids {
        if render_drm_output_frame(rt, output_id) {
            outputs_handled_this_turn.insert(output_id);
        }
    }
    rt.panel_host.advance_frame();
    if rt
        .panel_host
        .reclaim_idle_renderers(PANEL_RENDERER_IDLE_RECLAIM_FRAMES)
        > 0
    {
        rt.wgpu_maintenance.mark_dirty();
    }
    sync_locked_frame_and_notify_logind(rt);
    outputs_handled_this_turn
}

#[derive(Debug, Clone, Copy)]
struct OutputPostRenderDeferState {
    is_active: bool,
    last_frame_direct_scanout: bool,
    uses_cpu_fallback: bool,
    vblank_pending: bool,
    needs_redraw: bool,
}

fn should_defer_post_render_output_capture(state: OutputPostRenderDeferState) -> bool {
    state.is_active
        && !state.last_frame_direct_scanout
        && !state.uses_cpu_fallback
        && (state.vblank_pending || state.needs_redraw)
}

fn slot_defers_post_render_capture(rt: &DrmRuntime, output_id: OutputId) -> bool {
    rt.outputs.get(&output_id).is_some_and(|slot| {
        should_defer_post_render_output_capture(OutputPostRenderDeferState {
            is_active: slot.is_active(),
            last_frame_direct_scanout: slot.last_frame_direct_scanout,
            uses_cpu_fallback: rt.slot_uses_cpu_fallback(slot),
            vblank_pending: slot.vblank_pending,
            needs_redraw: slot.needs_redraw,
        })
    })
}

fn has_post_render_capture_work_for_turn(
    rt: &DrmRuntime,
    skip_outputs: &std::collections::HashSet<OutputId>,
) -> bool {
    let pinned_slots = &rt.pinned_slots;
    rt.state.capture.has_work_due()
        || rt.state.capture.has_pending_recording_attach()
        || rt.state.has_due_image_copy_captures_with_pin_check(
            |output_id| skip_outputs.contains(&output_id),
            |output_id| pinned_slots.can_accept_new_pin(output_id),
        )
}

fn has_post_render_capture_work(rt: &DrmRuntime) -> bool {
    let pinned_slots = &rt.pinned_slots;
    rt.state.capture.has_work_due()
        || rt.state.capture.has_pending_recording_attach()
        || rt.state.has_due_image_copy_captures_with_pin_check(
            |output_id| slot_defers_post_render_capture(rt, output_id),
            |output_id| pinned_slots.can_accept_new_pin(output_id),
        )
}

fn collect_post_render_skip_outputs(
    rt: &DrmRuntime,
    base: &std::collections::HashSet<OutputId>,
) -> std::collections::HashSet<OutputId> {
    let mut skip = base.clone();
    for &oid in rt.outputs.keys() {
        if slot_defers_post_render_capture(rt, oid) {
            skip.insert(oid);
        }
    }
    skip
}

fn run_post_render_captures_and_sync(
    rt: &mut DrmRuntime,
    rendered_any_output: bool,
    outputs_handled_this_turn: &std::collections::HashSet<OutputId>,
) {
    // Drain any remaining capture work bypassed by Direct Scanout, `RetryLater`, isolated window
    // captures, cursor-only moves, or multi-output VBlank skew (O(1) no-op when idle).
    let mut handled_owned = None;
    let mut ran_post_render_captures = false;
    let has_idle_direct_scanout_tap = rt.outputs.iter().any(|(oid, slot)| {
        !outputs_handled_this_turn.contains(oid)
            && slot.is_active()
            && slot.last_frame_direct_scanout
            && super::direct_scanout_tap::output_has_capture_due_for_tap(&rt.state, *oid)
    });
    if has_idle_direct_scanout_tap {
        let mut handled = outputs_handled_this_turn.clone();
        ran_post_render_captures |=
            super::direct_scanout_tap::tap_idle_direct_scanout_outputs(rt, &mut handled);
        handled_owned = Some(handled);
    }
    let effective_handled = collect_post_render_skip_outputs(
        rt,
        handled_owned.as_ref().unwrap_or(outputs_handled_this_turn),
    );
    if has_post_render_capture_work_for_turn(rt, &effective_handled)
        || has_in_flight_async_captures(rt)
    {
        let any_hw_cursor_active = rt
            .outputs
            .values()
            .any(|s| s.is_active() && s.hw_cursor.is_active());
        rt.state.process_wgpu_captures_nonblocking_for_output(
            &mut rt.scene,
            &mut rt.panel_host,
            None,
            None,
            !any_hw_cursor_active,
            true,
            crate::image_capture::AsyncCaptureContext {
                explicit_sync: Some(&mut rt.explicit_sync),
                source_surface: None,
                source_pin: None,
                pinned_slots: Some(&mut rt.pinned_slots),
                skip_outputs: Some(&effective_handled),
            },
        );
        register_pending_async_capture_sources(rt);
        rt.wgpu_maintenance.mark_dirty();
        ran_post_render_captures = true;
    }

    // Signal explicit-sync release points for inactive-workspace commits strictly AFTER composited
    // renders and offscreen toplevel captures have sampled any committed buffers so captured Vulkan
    // clients neither race with capture nor stall on `vkAcquireNextImageKHR`.
    let had_inactive_sync_commit = rt.state.take_inactive_sync_commit();
    let should_signal = rendered_any_output || ran_post_render_captures || had_inactive_sync_commit;
    if should_signal {
        signal_inactive_workspace_explicit_sync_points(&rt.state, true);
    }
}

fn pace_single_output_idle_frame_callbacks(
    rt: &mut DrmRuntime,
    output_id: OutputId,
    mirror_source: Option<OutputId>,
) {
    if !has_visible_pending_frame_callbacks_for_output(&rt.state, output_id) {
        return;
    }
    let should_send = rt.outputs.get(&output_id).is_some_and(|slot| {
        let pacing = idle_pacing_for_slot(rt, output_id, slot);
        pacing.should_send(slot.last_client_frame_cb.elapsed())
    });
    if !should_send {
        return;
    }
    send_visible_frame_callbacks_for_output(&rt.state, output_id, mirror_source);
    if let Some(slot) = rt.outputs.get_mut(&output_id) {
        slot.vrr.consume_post_flip_idle_cb();
        slot.async_flip_idle_cb.consume();
        slot.last_client_frame_cb = Instant::now();
    }
}

fn pace_inactive_workspace_frame_callbacks(rt: &mut DrmRuntime) {
    let inactive_due = rt.state.has_inactive_pending_frame_callbacks()
        && rt.last_inactive_frame_cb.elapsed() >= INACTIVE_WORKSPACE_FRAME_CALLBACK_INTERVAL;
    if !inactive_due {
        return;
    }
    signal_inactive_workspace_explicit_sync_points(&rt.state, false);
    rt.state.send_inactive_frame_callbacks();
    rt.last_inactive_frame_cb = Instant::now();
}

fn pace_idle_client_frame_callbacks(rt: &mut DrmRuntime) {
    // Pace empty-damage visible (and actively captured off-workspace) Wayland client
    // `wl_surface.frame` callbacks per output at each output's native refresh rate so
    // mixed-refresh monitors and off-workspace toplevel screencasts never stall.
    // Submitted ring slots belong to PresentedFrame. Only hidden or unused commits remain here.
    let unsubmitted_work = rt.outputs.values().any(|s| s.is_active() && s.needs_redraw);
    if !unsubmitted_work {
        rt.state.shell.flush_frame_dones();
        rt.state.rune_surfaces.flush_frame_dones();
    }

    let idle_output_ids: Vec<(OutputId, Option<OutputId>)> = rt
        .outputs
        .values()
        .filter(|slot| slot_available_for_frame(rt.vt_switch_hdr_recovery_deadline, slot))
        .map(|s| (s.output_id, s.mirror_of))
        .collect();
    for (output_id, mirror_source) in idle_output_ids {
        pace_single_output_idle_frame_callbacks(rt, output_id, mirror_source);
    }
    pace_inactive_workspace_frame_callbacks(rt);
}

fn predict_slot_next_vblank_clock(
    vblank_pending: bool,
    predict: impl FnOnce() -> Option<Instant>,
    now: Instant,
    clock_now: Duration,
) -> Option<Duration> {
    if vblank_pending {
        return None;
    }
    predict().map(|vb| clock_now.saturating_add(vb.saturating_duration_since(now)))
}

fn poll_drm_frame_pacing(rt: &mut DrmRuntime) {
    let has_fifo = rt.state.frame_pacing.active_fifo_count() > 0;
    let has_timers = rt.state.frame_pacing.pending_timer_count() > 0;
    if !has_fifo && !has_timers {
        if rt.state.frame_pacing.has_pending_cleared_clients() {
            let dh = rt.display_handle.clone();
            rt.state.flush_pending_frame_pacing_blocker_cleared(&dh);
        }
        return;
    }
    let now = Instant::now();
    let clock_now = crate::presentation::current_clock_duration(rt.state.presentation_clock_id());
    let has_any_output = rt.outputs.values().any(DrmOutputSlot::is_active);
    let mut output_cutoffs = std::collections::HashMap::new();
    let mut max_cutoff = clock_now;
    if has_timers {
        let sched_cfg = rt.effective_frame_scheduling_config();
        output_cutoffs.reserve(rt.outputs.len());
        for (&output_id, slot) in &rt.outputs {
            if !slot.is_active() {
                continue;
            }
            let bypass = slot_bypass_late_latch(&rt.state, slot, rt.slot_async_flip_caps(slot));
            let may_present_immediately =
                sched_cfg.frame_scheduling == crate::FrameSchedulingMode::Immediate || bypass;
            let next_vblank_clock = predict_slot_next_vblank_clock(
                slot.vblank_pending,
                || {
                    slot.scheduler
                        .predict_next_vblank(now, slot_frame_interval(slot))
                },
                now,
                clock_now,
            );
            let cutoff = crate::frame_pacing::commit_timing_latch_cutoff(
                clock_now,
                next_vblank_clock,
                may_present_immediately,
            );
            max_cutoff = max_cutoff.max(cutoff);
            output_cutoffs.insert(output_id, cutoff);
        }
    }
    let dh = rt.display_handle.clone();
    rt.state.poll_frame_pacing_with_cutoff(
        now,
        max_cutoff,
        has_any_output,
        |oid| {
            oid.and_then(|id| output_cutoffs.get(&id).copied())
                .unwrap_or(clock_now)
        },
        &dh,
    );
}

fn drive_active_outputs_frame_pass(rt: &mut DrmRuntime, animating: &mut bool) {
    super::cursor_sync::flush_pending_hw_cursor_moves(rt);
    poll_drm_frame_pacing(rt);
    if rt.state.flush_pending_atlas_resync() {
        rt.mark_all_enabled_outputs_dirty();
    }
    if any_slot_available_for_frame(rt) {
        let flags = prepare_scene_for_render(rt, animating);
        let sched = (Instant::now(), rt.effective_frame_scheduling_config());
        let ready_output_ids: Vec<OutputId> = rt
            .outputs
            .values()
            .filter(|slot| slot_is_ready_to_render(rt, slot, &flags, sched))
            .map(|slot| slot.output_id)
            .collect();
        let rendered_any_output = !ready_output_ids.is_empty();
        let outputs_handled_this_turn = render_ready_outputs(rt, &ready_output_ids);
        run_post_render_captures_and_sync(rt, rendered_any_output, &outputs_handled_this_turn);
    } else {
        if has_in_flight_async_shm(rt) {
            rt.state
                .poll_async_image_copy_captures(&mut rt.scene, &rt.panel_host);
            if rt.state.image_capture.has_polling_async_dmabuf_in_flight() {
                let released = rt
                    .state
                    .poll_async_dmabuf_jobs(rt.panel_host.context().device());
                for pin in released {
                    rt.pinned_slots
                        .release_slot(pin.output_id(), pin.slot_key());
                }
            }
        }
        rt.poll_deferred_gpu_pins();
        if rt.state.has_inactive_sync_commit() {
            // While all outputs are awaiting VBlank, offscreen capture has not run yet: signal only
            // uncaptured inactive windows now and preserve `inactive_sync_commit` when a toplevel
            // capture is active so captured off-workspace windows are signaled strictly after
            // `process_wgpu_captures`.
            if !rt.state.has_active_toplevel_captures() {
                let _ = rt.state.take_inactive_sync_commit();
            }
            signal_inactive_workspace_explicit_sync_points(&rt.state, false);
        }
    }

    pace_idle_client_frame_callbacks(rt);
}

fn flush_paused_or_headless_outputs(rt: &mut DrmRuntime) {
    // While switched away to another VT, while all physical outputs are sleeping in DPMS off, or
    // while unplugged (e.g. KVM switch), never leave `kylver-shell` or explicit-sync Wayland
    // clients blocked on pending commits or release timeline points.
    let _ = rt.state.take_inactive_sync_commit();
    signal_all_surface_explicit_sync_points(&rt.state);
    let dh = rt.display_handle.clone();
    let clock_now = crate::presentation::current_clock_duration(rt.state.presentation_clock_id());
    rt.state
        .poll_frame_pacing_with_cutoff(Instant::now(), clock_now, false, |_| clock_now, &dh);
    rt.state.ack_headless_shell_frames();
    rt.state.shell.flush_frame_dones();
    rt.state.rune_surfaces.flush_frame_dones();
}

pub(super) fn arm_gpu_debounce_timer(
    rt: &mut DrmRuntime,
    gpu_node: smithay::backend::drm::DrmNode,
    delay: Duration,
) {
    cancel_gpu_debounce_timer(rt, gpu_node);
    let loop_handle = rt.loop_handle.clone();
    match loop_handle.insert_source(
        smithay::reexports::calloop::timer::Timer::from_duration(delay),
        move |_, _, rt| {
            super::gpu_hotplug::handle_gpu_debounce_timeout(rt, gpu_node);
            smithay::reexports::calloop::timer::TimeoutAction::Drop
        },
    ) {
        Ok(token) => {
            if let Some(active) = rt.gpu_active_mut(gpu_node) {
                active.debounce_timer_token = Some(token);
            }
        }
        Err(err) => {
            warn!(
                ?gpu_node,
                error = %err,
                "failed to arm dormant secondary GPU teardown timer"
            );
        }
    }
}

pub(super) fn cancel_gpu_debounce_timer(
    rt: &mut DrmRuntime,
    gpu_node: smithay::backend::drm::DrmNode,
) {
    let loop_handle = rt.loop_handle.clone();
    if let Some(active) = rt.gpu_active_mut(gpu_node) {
        active.disarm_debounce_timer(&loop_handle);
    }
}

pub(super) fn run_drm_event_loop(bundle: &mut DrmSessionBundle) -> anyhow::Result<()> {
    if !bundle.rt.state.should_quit {
        crate::rtkit::request_drm_thread_high_priority();
    }
    let mut clients: Vec<Client> = Vec::new();
    let mut animating = false;

    while !bundle.rt.state.should_quit {
        bundle.rt.wgpu_maintenance.begin_turn();
        let wait_timeout = plan_event_loop_wait(bundle, animating);

        bundle
            .event_loop
            .dispatch(Some(wait_timeout), &mut bundle.rt)
            .context("DRM calloop dispatch failed")?;
        if bundle.rt.state.should_quit {
            break;
        }

        dispatch_ready_clients_and_bridges(bundle, &mut clients)?;
        poll_runtime_reloads_and_outputs(&mut bundle.rt);

        let has_active_output = bundle.rt.outputs.values().any(DrmOutputSlot::is_active);
        if bundle.rt.session_active && has_active_output {
            drive_active_outputs_frame_pass(&mut bundle.rt, &mut animating);
        } else {
            flush_paused_or_headless_outputs(&mut bundle.rt);
        }

        let _ = flush_drm_wgpu_maintenance_if_needed(&mut bundle.rt);
        bundle
            .rt
            .state
            .flush_display_clients(&mut bundle.display)
            .context("Wayland client flush failed")?;
    }
    let _ = bundle.rt.state.notify_portal_session_ending();
    let _ = bundle.rt.state.flush_display_clients(&mut bundle.display);
    bundle.rt.state.shutdown_hdr_state();
    bundle.rt.state.shutdown_session_state();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_capture_wait_timeout_avoids_busy_spin_when_all_outputs_await_vblank() {
        let base = Duration::from_millis(32);

        assert_eq!(
            apply_capture_wait_timeout(
                base,
                CaptureWaitFlags {
                    any_slot_available: false,
                    in_flight_shm: false,
                    in_flight_capture: false,
                    post_render_due: true,
                },
            ),
            base
        );

        assert_eq!(
            apply_capture_wait_timeout(
                base,
                CaptureWaitFlags {
                    any_slot_available: false,
                    in_flight_shm: false,
                    in_flight_capture: true,
                    post_render_due: false,
                },
            ),
            base
        );

        assert_eq!(
            apply_capture_wait_timeout(
                base,
                CaptureWaitFlags {
                    any_slot_available: false,
                    in_flight_shm: true,
                    in_flight_capture: false,
                    post_render_due: true,
                },
            ),
            ASYNC_CAPTURE_POLL_INTERVAL
        );

        assert_eq!(
            apply_capture_wait_timeout(
                base,
                CaptureWaitFlags {
                    any_slot_available: true,
                    in_flight_shm: false,
                    in_flight_capture: false,
                    post_render_due: true,
                },
            ),
            Duration::ZERO
        );

        assert_eq!(
            apply_capture_wait_timeout(
                base,
                CaptureWaitFlags {
                    any_slot_available: true,
                    in_flight_shm: false,
                    in_flight_capture: true,
                    post_render_due: true,
                },
            ),
            ASYNC_CAPTURE_POLL_INTERVAL
        );
    }

    #[test]
    fn expired_span_debounce_avoids_busy_spin_when_scene_cannot_prepare() {
        let now = Instant::now();
        let expired = now.checked_sub(Duration::from_millis(50)).unwrap_or(now);
        let base = Duration::from_millis(32);

        let gated = span_debounce_wait_timeout(Some(expired), now, false);
        assert_eq!(gated, None);
        assert_eq!(compute_drm_wait_timeout(base, &[gated]), base);

        let ready = span_debounce_wait_timeout(Some(expired), now, true);
        assert_eq!(ready, Some(Duration::ZERO));
        assert_eq!(compute_drm_wait_timeout(base, &[ready]), Duration::ZERO);

        let pending = span_debounce_wait_timeout(Some(now + Duration::from_millis(12)), now, true);
        assert_eq!(
            compute_drm_wait_timeout(base, &[pending]),
            Duration::from_millis(12)
        );
    }

    #[test]
    fn scene_asset_sync_plan_wakes_only_composited_outputs_for_decorations_not_direct_scanout() {
        let deco_only = plan_scene_asset_sync(true, false);
        assert!(!deco_only.mark_all_outputs_dirty);
        assert!(deco_only.mark_composited_outputs_dirty);
        assert!(!deco_only.global_scene_work);

        assert!(slot_needs_decoration_redraw(true, false));
        assert!(!slot_needs_decoration_redraw(true, true));
        assert!(!slot_needs_decoration_redraw(false, false));

        let wallpaper = plan_scene_asset_sync(false, true);
        assert!(wallpaper.mark_all_outputs_dirty);
        assert!(!wallpaper.mark_composited_outputs_dirty);
        assert!(wallpaper.global_scene_work);

        let idle = plan_scene_asset_sync(false, false);
        assert!(!idle.mark_all_outputs_dirty);
        assert!(!idle.mark_composited_outputs_dirty);
        assert!(!idle.global_scene_work);
    }

    #[test]
    fn capture_wait_timeout_skips_poll_clamp_for_sync_fd_and_avoids_spin_when_pinned() {
        let base = Duration::from_millis(32);
        let output_a = OutputId(1);
        let mut pinned_slots = crate::image_capture::OutputSlotPinRegistry::new();
        let mut outputs_handled_this_turn = std::collections::HashSet::new();

        // Output already handled this turn -> not eligible for duplicate offscreen pass.
        outputs_handled_this_turn.insert(output_a);
        let can_capture_handled =
            |oid| !outputs_handled_this_turn.contains(&oid) && pinned_slots.can_accept_new_pin(oid);
        assert!(!can_capture_handled(output_a));
        assert_eq!(
            apply_capture_wait_timeout(
                base,
                CaptureWaitFlags {
                    any_slot_available: true,
                    in_flight_shm: false,
                    in_flight_capture: false,
                    post_render_due: can_capture_handled(output_a),
                },
            ),
            base
        );

        // Next turn with 1 distinct pinned slot -> still gated (no Duration::ZERO spin).
        outputs_handled_this_turn.clear();
        assert!(pinned_slots.pin_slot(output_a, 100));
        let can_capture_pinned =
            |oid| !outputs_handled_this_turn.contains(&oid) && pinned_slots.can_accept_new_pin(oid);
        assert!(!can_capture_pinned(output_a));
        assert_eq!(
            apply_capture_wait_timeout(
                base,
                CaptureWaitFlags {
                    any_slot_available: true,
                    in_flight_shm: false,
                    in_flight_capture: false,
                    post_render_due: can_capture_pinned(output_a),
                },
            ),
            base
        );

        // SyncFd-backed jobs are omitted from the 2 ms poll clamp; ImplicitFallback uses it.
        assert_eq!(
            apply_capture_wait_timeout(
                base,
                CaptureWaitFlags {
                    any_slot_available: false,
                    in_flight_shm: false,
                    in_flight_capture: false,
                    post_render_due: false,
                },
            ),
            base
        );
        assert_eq!(
            apply_capture_wait_timeout(
                base,
                CaptureWaitFlags {
                    any_slot_available: false,
                    in_flight_shm: true,
                    in_flight_capture: false,
                    post_render_due: false,
                },
            ),
            ASYNC_CAPTURE_POLL_INTERVAL
        );
    }

    #[test]
    fn sync_fd_calloop_completion_fires_while_vblank_pending() {
        use std::io::Write;
        use std::os::unix::net::UnixStream;

        struct MockLoopState {
            vblank_pending: bool,
            completed_job: Option<crate::image_capture::AsyncDmabufJobId>,
            pinned_slots: crate::image_capture::OutputSlotPinRegistry,
        }

        let mut event_loop =
            smithay::reexports::calloop::EventLoop::<MockLoopState>::try_new().expect("EventLoop");
        let output_id = OutputId(5);
        let slot_key = 77;
        let job_id = crate::image_capture::AsyncDmabufJobId(11);
        let (read_sock, mut write_sock) = UnixStream::pair().expect("UnixStream::pair");
        let mut st = MockLoopState {
            vblank_pending: true,
            completed_job: None,
            pinned_slots: crate::image_capture::OutputSlotPinRegistry::new(),
        };
        assert!(st.pinned_slots.pin_slot(output_id, slot_key));

        let source = smithay::reexports::calloop::generic::Generic::new(
            std::os::fd::OwnedFd::from(read_sock),
            smithay::reexports::calloop::Interest::READ,
            smithay::reexports::calloop::Mode::Level,
        );
        event_loop
            .handle()
            .insert_source(source, move |_, _, state: &mut MockLoopState| {
                state.completed_job = Some(job_id);
                state.pinned_slots.release_slot(output_id, slot_key);
                Ok(smithay::reexports::calloop::PostAction::Remove)
            })
            .expect("insert sync_fd source");

        write_sock.write_all(&[1]).expect("signal sync_fd");
        event_loop
            .dispatch(Some(Duration::from_millis(50)), &mut st)
            .expect("dispatch");
        assert!(st.vblank_pending);
        assert_eq!(st.completed_job, Some(job_id));
        assert!(st.pinned_slots.can_accept_new_pin(output_id));
    }

    #[test]
    fn post_render_output_capture_defers_only_for_active_composited_pending_outputs() {
        let active_pending_vblank = OutputPostRenderDeferState {
            is_active: true,
            last_frame_direct_scanout: false,
            uses_cpu_fallback: false,
            vblank_pending: true,
            needs_redraw: false,
        };
        assert!(should_defer_post_render_output_capture(
            active_pending_vblank
        ));

        let active_pending_redraw = OutputPostRenderDeferState {
            vblank_pending: false,
            needs_redraw: true,
            ..active_pending_vblank
        };
        assert!(should_defer_post_render_output_capture(
            active_pending_redraw
        ));

        let idle_composited = OutputPostRenderDeferState {
            vblank_pending: false,
            needs_redraw: false,
            ..active_pending_vblank
        };
        assert!(!should_defer_post_render_output_capture(idle_composited));

        let direct_scanout = OutputPostRenderDeferState {
            last_frame_direct_scanout: true,
            ..active_pending_vblank
        };
        assert!(!should_defer_post_render_output_capture(direct_scanout));

        let cpu_fallback = OutputPostRenderDeferState {
            uses_cpu_fallback: true,
            ..active_pending_vblank
        };
        assert!(!should_defer_post_render_output_capture(cpu_fallback));

        let inactive = OutputPostRenderDeferState {
            is_active: false,
            ..active_pending_vblank
        };
        assert!(!should_defer_post_render_output_capture(inactive));
    }

    #[test]
    fn commit_timing_vblank_prediction_suppressed_while_flip_pending() {
        let now = Instant::now();
        let clock_now = Duration::from_millis(1_000);
        let vb = now + Duration::from_millis(8);
        assert_eq!(
            predict_slot_next_vblank_clock(true, || Some(vb), now, clock_now),
            None
        );
        assert_eq!(
            predict_slot_next_vblank_clock(false, || Some(vb), now, clock_now),
            Some(Duration::from_millis(1_008))
        );
    }
}
