// SPDX-License-Identifier: MIT

use std::{os::fd::AsFd, sync::Arc, time::Instant};

use anyhow::Context;
use kylver_core::{Action, OutputId};
use smithay::{
    backend::{
        drm::{DrmDeviceNotifier, DrmEvent, DrmEventMetadata, DrmNode},
        libinput::LibinputInputBackend,
        session::{Event as SessionEvent, libseat::LibSeatSessionNotifier},
        udev::UdevBackend,
    },
    reexports::{
        calloop::{
            Interest, LoopHandle, Mode as TriggerMode, PostAction, RegistrationToken,
            generic::Generic, ping,
        },
        drm::control::crtc,
        wayland_server::{Display, ListeningSocket},
    },
    utils::SERIAL_COUNTER,
};
use tracing::{debug, info, warn};

use super::{
    cursor_sync::sync_all_hw_cursors,
    dpms_lid::{
        poll_drm_logind, promote_locked_frame_on_vblank, should_lock_on_vt_return,
        sync_drm_locked_frame_submitted,
    },
    frame_callbacks::{flush_overlay_frame_dones, send_visible_frame_callbacks_for_output},
    gamma::sync_drm_gamma_and_night_light,
    gpu_hotplug::{
        handle_udev_event, notify_secondary_gpu_outputs_reconciled, wake_dormant_gpus_on_activate,
    },
    gpu_state::DrmGpuSlot,
    input::{
        drain_pending_libinput_events, handle_drm_input, reapply_drm_keyboard_leds_on_resume,
        sync_drm_device_registry,
    },
    outputs_reconcile::reconcile_drm_outputs,
    runtime::{DrmOutputSlot, DrmRuntime, slot_frame_interval},
};
use crate::{
    dbus::DbusBridge,
    dpms::OutputPowerState,
    frame_scheduling::vblank_instant_from_clock,
    ipc::IpcServer,
    logind::{LogindBridge, LogindConfig, SleepInhibitState},
    presentation::{
        LastVBlankSample, PendingPresentationFeedbacks, compute_presentation_refresh,
        current_clock_duration, drm_event_metadata_to_timestamp,
    },
    signals::ShutdownSignalWatcher,
    state::KylverState,
    xwayland::XWaylandHost,
};

pub(super) struct DrmCalloopSources<'a> {
    pub(super) seat_name: &'a str,
    pub(super) session_notifier: LibSeatSessionNotifier,
    pub(super) drm_notifiers: Vec<(DrmNode, DrmDeviceNotifier)>,
    pub(super) libinput_backend: LibinputInputBackend,
    pub(super) listener: &'a ListeningSocket,
    pub(super) display: &'a mut Display<KylverState>,
    pub(super) xwayland: Option<&'a XWaylandHost>,
    pub(super) ipc_server: Option<&'a IpcServer>,
    pub(super) signal_watcher: Arc<ShutdownSignalWatcher>,
    pub(super) state: &'a KylverState,
}

pub(super) struct RegisteredCalloopBridges {
    pub(super) dbus_bridge: DbusBridge,
    pub(super) logind: LogindBridge,
    pub(super) drm_notifier_tokens: Vec<(DrmNode, RegistrationToken)>,
}

pub(super) fn register_all_calloop_sources(
    handle: &LoopHandle<'static, DrmRuntime>,
    sources: DrmCalloopSources<'_>,
) -> anyhow::Result<RegisteredCalloopBridges> {
    register_udev_source(handle, sources.seat_name);
    register_session_source(handle, sources.session_notifier)?;
    let mut drm_notifier_tokens = Vec::with_capacity(sources.drm_notifiers.len());
    for (gpu_node, notifier) in sources.drm_notifiers {
        let token = register_drm_notifier_source(handle, gpu_node, notifier)?;
        drm_notifier_tokens.push((gpu_node, token));
    }
    register_poll_sources(
        handle,
        DrmPollSources {
            libinput_backend: sources.libinput_backend,
            listener: sources.listener,
            display: sources.display,
            xwayland: sources.xwayland,
            ipc_server: sources.ipc_server,
            signal_watcher: sources.signal_watcher,
        },
    )?;
    let (dbus_bridge, logind) = register_bridge_pings(handle, sources.state)?;
    Ok(RegisteredCalloopBridges {
        dbus_bridge,
        logind,
        drm_notifier_tokens,
    })
}

struct DrmPollSources<'a> {
    libinput_backend: LibinputInputBackend,
    listener: &'a ListeningSocket,
    display: &'a mut Display<KylverState>,
    xwayland: Option<&'a XWaylandHost>,
    ipc_server: Option<&'a IpcServer>,
    signal_watcher: Arc<ShutdownSignalWatcher>,
}

fn register_udev_source(handle: &LoopHandle<'static, DrmRuntime>, seat_name: &str) {
    let udev_backend = match UdevBackend::new(seat_name) {
        Ok(backend) => backend,
        Err(err) => {
            warn!(error = %err, "failed to initialize UdevBackend; runtime hotplug disabled");
            return;
        }
    };
    if let Err(err) = handle.insert_source(udev_backend, |event, (), rt| {
        handle_udev_event(rt, event);
    }) {
        warn!(error = %err, "failed to insert UdevBackend into calloop; runtime hotplug disabled");
    }
}

fn register_session_source(
    handle: &LoopHandle<'static, DrmRuntime>,
    session_notifier: LibSeatSessionNotifier,
) -> anyhow::Result<()> {
    handle
        .insert_source(session_notifier, |event, (), rt| {
            handle_session_event(rt, event);
        })
        .map_err(|err| anyhow::anyhow!("failed to register libseat notifier: {err}"))?;
    Ok(())
}

fn handle_session_event(rt: &mut DrmRuntime, event: SessionEvent) {
    match event {
        SessionEvent::PauseSession => handle_session_pause(rt),
        SessionEvent::ActivateSession => handle_session_activate(rt),
    }
}

fn pause_output_slot(
    drm: &smithay::backend::drm::DrmDevice,
    slot: &mut DrmOutputSlot,
    loop_handle: &smithay::reexports::calloop::LoopHandle<'static, DrmRuntime>,
    pending_release_syncs: &mut crate::syncobj::PendingReleaseSyncQueue,
    pending_overlay_dones: &mut Vec<(kylver_gpu::PanelId, u32, u32)>,
) {
    slot.hw_cursor.release();
    slot.ctm.reset(drm, slot.crtc);
    slot.gamma.reset(drm, slot.crtc);
    slot.content_type.reset(drm, slot.connector);
    slot.hdr.destroy_active_blob(drm);
    slot.vrr.reset_committed_state();
    slot.shader_ctm = None;
    slot.has_ctm_color_override = false;
    slot.last_night_light_sync = None;
    slot.vblank_pending = false;
    slot.scheduler.reset_vblank_phase();
    slot.busy_retry_at = None;
    slot.locked_frame_pending = false;
    slot.locked_frame_presented = false;
    slot.session_lock_frame_pending = false;
    slot.last_frame_direct_scanout = false;
    slot.clear_async_flip_state();
    slot.last_direct_scanout_format = None;
    slot.rejected_async_flip_formats.clear();
    slot.rejected_capture_tap_formats.clear();
    slot.primary_plane_has_damage_clips = false;
    slot.damage_tracker.invalidate_full();
    slot.active_overlay_planes.clear();
    super::runtime::retire_slot_presented_frames(slot, loop_handle, pending_release_syncs);
    pending_overlay_dones.append(&mut slot.pending_overlay_frame_dones);
}

fn pause_active_gpus(rt: &mut DrmRuntime) {
    for gpu_slot in rt.gpus.values_mut() {
        if let Some(active) = gpu_slot.active_mut() {
            active.clear_fb_caches();
            active.drm.pause();
        }
    }
}

fn pause_all_output_slots(
    rt: &mut DrmRuntime,
    pending_overlay_dones: &mut Vec<(kylver_gpu::PanelId, u32, u32)>,
) -> Vec<(OutputId, bool)> {
    let mut paused_vrr_ids = Vec::new();
    for (&output_id, slot) in &mut rt.outputs {
        if let Some(gpu) = rt.gpus.get(&slot.gpu_node).and_then(DrmGpuSlot::active) {
            pause_output_slot(
                &gpu.drm,
                slot,
                &rt.loop_handle,
                &mut rt.pending_release_syncs,
                pending_overlay_dones,
            );
        }
        paused_vrr_ids.push((output_id, slot.vrr.is_capable()));
    }
    paused_vrr_ids
}

fn handle_session_pause(rt: &mut DrmRuntime) {
    info!(
        outputs = rt.outputs.len(),
        "libseat session paused; releasing cursors, resetting input/CTM/gamma, and suspending libinput + DRM"
    );
    rt.vt_switch_hdr_recovery_deadline = None;
    if let Some(ipc) = &mut rt.ipc_server {
        ipc.suspend_broker(&rt.state);
        ipc.flush_broker_releases(&mut rt.state);
    }
    let _ = rt.state.hdr_store.force_clear_all_calibration_patches();
    rt.state.reset_input_state_for_session_pause();
    rt.locked_frame_submitted = false;
    let mut pending_overlay_dones = Vec::new();
    let paused_vrr_ids = pause_all_output_slots(rt, &mut pending_overlay_dones);
    for (output_id, capable) in paused_vrr_ids {
        let _ = rt.state.set_output_vrr_state(output_id, capable, false);
        rt.state.clear_output_vblank(output_id);
    }
    rt.late_latch_timer.disarm(&rt.loop_handle);
    flush_overlay_frame_dones(&rt.state, pending_overlay_dones);
    let _ = rt.state.night_light.set_hardware_ctm_active(false);
    rt.libinput_context.suspend();
    pause_active_gpus(rt);
    rt.state.dispatch(Action::SetPowerSessionActive(false));
    rt.state.set_display_session_active(false, Instant::now());
    rt.suspend_barrier_deadline = None;
    rt.session_active = false;
    super::hdr::validator::refresh_drm_validator_snapshot(rt);
    let _ = rt.state.set_session_lock_presentation_paused(true);
    rt.dpms.clear_wake_key_swallow();
    rt.consumed_ssd_buttons.clear();
    rt.state.shell.flush_frame_dones();
    rt.state.rune_surfaces.flush_frame_dones();
}

fn reapply_input_and_lock_on_activate(rt: &mut DrmRuntime) {
    for (&node, gpu_slot) in &mut rt.gpus {
        if let Some(active) = gpu_slot.active_mut()
            && let Err(err) = active.drm.activate(true)
        {
            warn!(?node, error = %err, "failed to reactivate DRM device");
        }
    }
    rt.session_active = true;
    rt.state.dispatch(Action::SetPowerSessionActive(true));
    let _ = rt.state.set_session_lock_presentation_paused(false);
    rt.dpms.clear_wake_key_swallow();
    if should_lock_on_vt_return(rt.lock_policy.lock_on_vt_return, rt.state.core.is_locked()) {
        info!("lock_on_vt_return enabled; locking session on VT activation before presenting");
        let _ = rt.state.request_managed_session_lock();
    }
    let mut xkb_runtime = std::mem::take(&mut rt.state.xkb_runtime);
    let keyboard = rt.state.keyboard.clone();
    let serial = SERIAL_COUNTER.next_serial();
    let time_ms = rt.state.elapsed_ms();
    xkb_runtime.verify_clean_on_resume(&mut rt.state, &keyboard, serial, time_ms);
    rt.state.xkb_runtime = xkb_runtime;
    rt.state.dispatch(Action::PowerSleepResume);
    rt.state.notify_user_activity(Instant::now());

    // Resume and drain libinput only after DRM is active so queued `Switch::Lid` events never
    // run KMS operations against a paused device or get overwritten by `SetDpms(On)`.
    if let Err(err) = rt.libinput_context.resume() {
        warn!(?err, "failed to resume libinput");
    }
    drain_pending_libinput_events(rt);
    let input_cfg = rt.state.input_config();
    let reconfigured = rt.devices.reapply_all(&input_cfg);
    debug!(
        reconfigured,
        "reapplied input.toml settings across libinput devices after VT resume"
    );
    sync_drm_device_registry(rt);
    reapply_drm_keyboard_leds_on_resume(rt);
}

pub(super) fn invalidate_slot_scanout_and_caches(
    scene: &mut crate::backend::scene::StageBSceneHost,
    slot: &mut DrmOutputSlot,
) {
    slot.scanout_swapchain.clear();
    if let Some(swapchain) = slot.gbm_swapchain.as_mut() {
        swapchain.reset_buffers();
        slot.cross_gpu.mark_scanout_swapchain_reset();
    }
    slot.cpu_dumb_ring.clear();
    slot.backdrop_blur.invalidate();
    scene.evict_output_backdrops(slot.output_id.0);
    slot.damage_tracker.invalidate_full();
}

fn reset_slot_for_resume(
    drm: &smithay::backend::drm::DrmDevice,
    scene: &mut crate::backend::scene::StageBSceneHost,
    slot: &mut DrmOutputSlot,
    loop_handle: &smithay::reexports::calloop::LoopHandle<'static, DrmRuntime>,
    pending_release_syncs: &mut crate::syncobj::PendingReleaseSyncQueue,
    pending_overlay_dones: &mut Vec<(kylver_gpu::PanelId, u32, u32)>,
) {
    use smithay::reexports::drm::control::Device as ControlDevice;
    if let Some(surface) = slot.drm_surface.as_ref() {
        if !surface.is_legacy() {
            for &overlay in &slot.overlay_plane_handles {
                let owner = drm.get_plane(overlay).ok().and_then(|info| info.crtc());
                if owner.is_none() || owner == Some(slot.crtc) {
                    let _ = surface.clear_plane(overlay);
                }
            }
        }
        if let Err(err) = surface.reset_state() {
            warn!(
                output_id = ?slot.output_id,
                connector = %slot.name,
                error = %err,
                "failed to reset DRM surface state on VT resume"
            );
        }
    }
    // Clear stale HDR connector signaling left by another VT/session on all SDR slots regardless
    // of clamshell `keep_off`.
    if !slot.hdr_enabled
        && !slot.surface_is_legacy()
        && slot.hdr.has_non_default_kernel_state(drm, slot.connector)
    {
        slot.hdr.reset(drm, slot.connector);
    }
    // Invalidate cached hardware CTM and connector content-type state even when waking from
    // S3/suspend without a prior `PauseSession` so the next frame re-programs hardware cleanly.
    slot.ctm.reset(drm, slot.crtc);
    slot.content_type.reset(drm, slot.connector);
    slot.vrr.reset_committed_state();
    slot.shader_ctm = None;
    slot.has_ctm_color_override = false;
    super::runtime::retire_slot_presented_frames(slot, loop_handle, pending_release_syncs);
    slot.last_frame_direct_scanout = false;
    slot.clear_async_flip_state();
    slot.last_direct_scanout_format = None;
    slot.rejected_async_flip_formats.clear();
    slot.rejected_capture_tap_formats.clear();
    slot.primary_plane_has_damage_clips = false;
    slot.active_overlay_planes.clear();
    pending_overlay_dones.append(&mut slot.pending_overlay_frame_dones);
    invalidate_slot_scanout_and_caches(scene, slot);
    slot.last_night_light_sync = None;
    slot.vblank_pending = false;
    slot.scheduler.reset_vblank_phase();
    slot.busy_retry_at = None;
    slot.kms_error_escalation.reset();
}

fn restore_resumed_slot_power(
    rt: &mut DrmRuntime,
    output_id: OutputId,
    now: Instant,
) -> Option<bool> {
    let active_lut = rt.state.gamma_control.active_lut(output_id).cloned();
    let desired = rt.state.core.desired_output_power(output_id)?;
    let slot = rt.outputs.get_mut(&output_id)?;
    if !slot.enabled {
        return None;
    }
    let keep_off = !desired.is_on();
    let gpu = rt.gpus.get(&slot.gpu_node).and_then(DrmGpuSlot::active)?;
    if keep_off {
        super::hdr::clear_slot_crtc_atomic(&gpu.drm, slot, false);
        let _ = slot
            .dpms_prop
            .set_power(&gpu.drm, slot.connector, OutputPowerState::Off);
        slot.dpms_off = true;
        slot.needs_redraw = false;
        rt.dpms
            .mark_output_state(&slot.name, OutputPowerState::Off, now);
        return Some(false);
    }
    let _ = slot
        .dpms_prop
        .set_power(&gpu.drm, slot.connector, OutputPowerState::On);
    slot.dpms_off = false;
    slot.hw_cursor.reinitialize();
    if slot.hdr_enabled {
        if slot.drm_surface.as_ref().is_some_and(|s| s.vrr_enabled()) {
            slot.hdr.reset(&gpu.drm, slot.connector);
            if let Some(surface) = slot.drm_surface.as_ref() {
                let _ = surface.use_vrr(false);
            }
        }
        slot.gamma.reset(&gpu.drm, slot.crtc);
        slot.hdr.invalidate_cache();
        slot.hdr_needs_modeset_commit = true;
    } else {
        slot.gamma
            .reapply_or_reset(&gpu.drm, slot.crtc, active_lut.as_ref());
    }
    slot.needs_redraw = true;
    slot.first_frame = true;
    rt.dpms
        .mark_output_state(&slot.name, OutputPowerState::On, now);
    Some(true)
}

fn reset_all_slots_for_resume(rt: &mut DrmRuntime) -> Vec<(kylver_gpu::PanelId, u32, u32)> {
    let mut pending_overlay_dones = Vec::new();
    for slot in rt.outputs.values_mut() {
        if let Some(gpu) = rt.gpus.get(&slot.gpu_node).and_then(DrmGpuSlot::active) {
            reset_slot_for_resume(
                &gpu.drm,
                &mut rt.scene,
                slot,
                &rt.loop_handle,
                &mut rt.pending_release_syncs,
                &mut pending_overlay_dones,
            );
        }
    }
    pending_overlay_dones
}

fn restore_session_outputs_on_activate(rt: &mut DrmRuntime) {
    let _ = rt.logind.request_lid_state_refresh();
    let now = Instant::now();

    rt.consumed_ssd_buttons.clear();
    rt.clear_all_gpu_fb_caches();

    let pending_overlay_dones = reset_all_slots_for_resume(rt);

    let output_ids: Vec<OutputId> = rt.outputs.keys().copied().collect();
    let mut resumed_output_power: Vec<(OutputId, bool)> = Vec::new();
    for output_id in output_ids {
        if let Some(powered) = restore_resumed_slot_power(rt, output_id, now) {
            resumed_output_power.push((output_id, powered));
        }
    }

    let resumed_vrr_caps: Vec<(OutputId, bool)> = rt
        .outputs
        .iter()
        .map(|(&id, s)| (id, s.vrr.is_capable()))
        .collect();
    for (output_id, capable) in resumed_vrr_caps {
        let _ = rt.state.set_output_vrr_state(output_id, capable, false);
    }
    for (output_id, powered) in resumed_output_power {
        let _ = rt.state.set_output_powered_for_lock(output_id, powered);
    }
    flush_overlay_frame_dones(&rt.state, pending_overlay_dones);
}

pub(super) fn restore_outputs_on_resume(rt: &mut DrmRuntime) {
    restore_session_outputs_on_activate(rt);
    if rt.outputs.values().any(DrmOutputSlot::is_active) {
        let _ = rt.state.flush_pending_atlas_resync();
    }
    super::hdr::validator::refresh_drm_validator_snapshot(rt);
    sync_all_hw_cursors(rt);
    sync_drm_gamma_and_night_light(rt);
}

pub(super) fn reconcile_and_restore_outputs_on_resume(rt: &mut DrmRuntime) {
    reconcile_drm_outputs(rt, true);
    restore_outputs_on_resume(rt);
}

fn handle_session_activate(rt: &mut DrmRuntime) {
    info!(
        "libseat session activated; resuming DRM, reapplying libinput settings, reconciling outputs, and restoring color state"
    );
    rt.vt_switch_hdr_recovery_deadline = None;
    let _ = rt.state.hdr_store.force_clear_all_calibration_patches();
    rt.locked_frame_submitted = false;
    for slot in rt.outputs.values_mut() {
        slot.locked_frame_pending = false;
        slot.locked_frame_presented = false;
        slot.session_lock_frame_pending = false;
    }
    reapply_input_and_lock_on_activate(rt);
    // Re-scan sysfs status on Dormant secondary GPUs in case a display was attached while away.
    wake_dormant_gpus_on_activate(rt);
    reconcile_and_restore_outputs_on_resume(rt);
    let _ = super::dpms_lid::reconcile_power_state(rt, Instant::now());
    rt.state.set_display_session_active(true, Instant::now());
    // Feed already-Active secondary GPUs through lifecycle reducer so unplugs during S3 start
    // the dormant teardown debounce immediately.
    for gpu_node in rt.active_gpu_nodes() {
        if gpu_node != rt.primary_node {
            notify_secondary_gpu_outputs_reconciled(rt, gpu_node);
        }
    }
    let _ = rt
        .state
        .update_drm_syncobj_device(rt.primary_gpu().drm_fd.clone());
}

pub(super) fn register_drm_notifier_source(
    handle: &LoopHandle<'static, DrmRuntime>,
    gpu_node: DrmNode,
    drm_notifier: DrmDeviceNotifier,
) -> anyhow::Result<RegistrationToken> {
    handle
        .insert_source(drm_notifier, move |event, meta, rt| {
            handle_drm_event(rt, gpu_node, event, *meta);
        })
        .map_err(|err| anyhow::anyhow!("failed to register DRM notifier for {gpu_node:?}: {err}"))
}

fn handle_drm_event(
    rt: &mut DrmRuntime,
    gpu_node: DrmNode,
    event: DrmEvent,
    meta: Option<DrmEventMetadata>,
) {
    match event {
        DrmEvent::VBlank(crtc) => handle_drm_vblank(rt, gpu_node, crtc, meta),
        DrmEvent::Error(err) => warn!(?gpu_node, error = %err, "DRM device error event"),
    }
}

struct VBlankPromotionResult {
    output_id: OutputId,
    mirror_source: Option<OutputId>,
    session_lock_presented: bool,
    pending_feedbacks: Option<PendingPresentationFeedbacks>,
    contents: Option<crate::presentation::FrameContents>,
    evidence: Option<crate::presentation::OutputPresentationEvidence>,
    overlay_dones: Vec<(kylver_gpu::PanelId, u32, u32)>,
    vblank_ts: std::time::Duration,
    vblank_seq: u64,
    has_hw_metadata: bool,
    frame_interval: std::time::Duration,
    refresh: smithay::wayland::presentation::Refresh,
}

pub(super) struct TakenVBlankFrame {
    pub(super) feedbacks: Option<PendingPresentationFeedbacks>,
    pub(super) contents: Option<crate::presentation::FrameContents>,
    pub(super) evidence: Option<crate::presentation::OutputPresentationEvidence>,
    pub(super) displaced: Option<super::runtime::PresentedFrame>,
}

pub(super) fn take_pending_vblank_frame(
    pending_frame: &mut Option<super::runtime::PresentedFrame>,
    current_frame: &mut Option<super::runtime::PresentedFrame>,
    output_id: OutputId,
    sample: crate::presentation::DrmVBlankSample,
) -> TakenVBlankFrame {
    let Some(mut promoted) = pending_frame.take() else {
        return TakenVBlankFrame {
            feedbacks: None,
            contents: None,
            evidence: None,
            displaced: None,
        };
    };
    promoted.receipts.release();
    let contents = std::mem::take(&mut promoted.contents);
    let feedbacks = std::mem::take(&mut promoted.feedbacks);
    let displaced = current_frame.replace(promoted);
    let evidence = Some(crate::presentation::OutputPresentationEvidence::drm_vblank(
        output_id,
        sample,
        contents.clone(),
    ));
    TakenVBlankFrame {
        feedbacks: Some(feedbacks),
        contents: Some(contents),
        evidence,
        displaced,
    }
}

fn promote_vblank_slot_frame(
    slot: &mut DrmOutputSlot,
    loop_handle: &smithay::reexports::calloop::LoopHandle<'static, DrmRuntime>,
    pending_release_syncs: &mut crate::syncobj::PendingReleaseSyncQueue,
    meta: Option<DrmEventMetadata>,
    clk_id: u32,
    sched_cfg: crate::frame_scheduling::FrameSchedulingConfig,
) -> VBlankPromotionResult {
    // Promote ONLY this output's queued framebuffer to active scanout, releasing its previous
    // on-screen buffer back to its `Swapchain` (or releasing its direct-scanout client
    // `wl_buffer`) strictly after VBlank swap and any in-flight capture tap fence.
    let (vblank_ts, vblank_seq, has_hw_metadata) = drm_event_metadata_to_timestamp(meta, clk_id);
    let sample = crate::presentation::DrmVBlankSample {
        vblank_seq,
        vblank_ts,
        has_hw_metadata,
    };
    let taken = take_pending_vblank_frame(
        &mut slot.pending_frame,
        &mut slot.current_frame,
        slot.output_id,
        sample,
    );
    if let Some(displaced) = taken.displaced {
        super::runtime::retire_presented_frame(displaced, loop_handle, pending_release_syncs);
    }
    slot.vblank_pending = false;
    slot.hw_cursor.on_vblank_completed();
    slot.busy_retry_at = None;
    slot.kms_error_escalation.reset();
    promote_locked_frame_on_vblank(
        &mut slot.locked_frame_pending,
        &mut slot.locked_frame_presented,
    );
    let session_lock_presented = std::mem::take(&mut slot.session_lock_frame_pending);
    let vblank_now = Instant::now();
    slot.last_client_frame_cb = vblank_now;
    slot.vrr.on_vblank();
    slot.async_flip_idle_cb
        .on_vblank(slot.last_frame_direct_scanout, slot.last_frame_async_flip);

    slot.last_vblank = Some(LastVBlankSample {
        timestamp: vblank_ts,
        sequence: vblank_seq,
    });
    let frame_interval = slot_frame_interval(slot);
    let vblank_instant = vblank_instant_from_clock(
        vblank_now,
        vblank_ts,
        current_clock_duration(clk_id),
        has_hw_metadata,
        frame_interval,
    );
    if slot.scheduler.on_vblank(vblank_instant, frame_interval) {
        debug!(
            output_id = ?slot.output_id,
            connector = %slot.name,
            missed_vblanks = slot.scheduler.missed_vblanks(),
            margin_us = slot.scheduler.estimated_margin_us(sched_cfg),
            headroom_us = slot.scheduler.safety_headroom_us(),
            "DRM late-latch detected missed VBlank; bumped render safety headroom"
        );
    }

    VBlankPromotionResult {
        output_id: slot.output_id,
        mirror_source: slot.mirror_of,
        session_lock_presented,
        pending_feedbacks: taken.feedbacks,
        contents: taken.contents,
        evidence: taken.evidence,
        overlay_dones: std::mem::take(&mut slot.pending_overlay_frame_dones),
        vblank_ts,
        vblank_seq,
        has_hw_metadata,
        frame_interval,
        refresh: compute_presentation_refresh(frame_interval, slot.vrr.is_active()),
    }
}

fn deliver_vblank_presentation_feedback(state: &KylverState, result: VBlankPromotionResult) {
    let Some(feedbacks) = result.pending_feedbacks else {
        return;
    };
    if let Some(wl_output) = state
        .outputs
        .get(result.output_id)
        .map(|m| m.wl_output.clone())
    {
        let _ = feedbacks.deliver(
            &wl_output,
            result.vblank_ts,
            result.refresh,
            result.vblank_seq,
            result.has_hw_metadata,
        );
    } else {
        let _ = feedbacks.discard();
    }
}

pub(super) fn sync_locked_frame_and_notify_logind(rt: &mut DrmRuntime) {
    sync_drm_locked_frame_submitted(rt);
    if !rt.locked_frame_submitted {
        return;
    }
    if matches!(
        rt.logind.sleep_state(),
        SleepInhibitState::WaitingForLock { .. }
    ) {
        let _ = poll_drm_logind(rt, true, Instant::now());
    }
}

fn record_vblank_contents(rt: &mut DrmRuntime, result: &mut VBlankPromotionResult) {
    let Some(contents) = result.contents.take() else {
        return;
    };
    rt.state.record_presented_frame_for_output(result.output_id);
    if result
        .evidence
        .take()
        .is_some_and(|ev| rt.state.record_presentation_evidence(ev))
    {
        let sample = LastVBlankSample {
            timestamp: result.vblank_ts,
            sequence: result.vblank_seq,
        };
        let previous = rt
            .state
            .record_output_frame(result.output_id, sample, contents);
        if let Some(slot) = rt.outputs.get_mut(&result.output_id) {
            slot.rendered = previous;
        }
    }
}

fn handle_drm_vblank(
    rt: &mut DrmRuntime,
    gpu_node: DrmNode,
    crtc: crtc::Handle,
    meta: Option<DrmEventMetadata>,
) {
    let mut session_lock_presented_output: Option<OutputId> = None;
    let clk_id = rt.state.presentation_clock_id();
    let effective_meta = rt
        .gpu_active(gpu_node)
        .filter(|gpu| gpu.presentation_clk_id == clk_id)
        .and(meta);
    let sched_cfg = rt.effective_frame_scheduling_config();
    let promotion = rt
        .crtc_to_output
        .get(&(gpu_node, crtc))
        .copied()
        .and_then(|output_id| rt.outputs.get_mut(&output_id))
        .map(|slot| {
            promote_vblank_slot_frame(
                slot,
                &rt.loop_handle,
                &mut rt.pending_release_syncs,
                effective_meta,
                clk_id,
                sched_cfg,
            )
        });

    if let Some(mut result) = promotion {
        let output_id = result.output_id;
        let mirror_source = result.mirror_source;
        if result.session_lock_presented {
            session_lock_presented_output = Some(output_id);
        }
        record_vblank_contents(rt, &mut result);
        let overlay_dones = result.overlay_dones;
        let fifo_barriers = result
            .pending_feedbacks
            .as_mut()
            .map(PendingPresentationFeedbacks::take_fifo_barriers)
            .unwrap_or_default();
        let was_async_flip = result
            .pending_feedbacks
            .as_ref()
            .is_some_and(PendingPresentationFeedbacks::was_async_flip);
        let frame_interval = result.frame_interval;
        deliver_vblank_presentation_feedback(
            &rt.state,
            VBlankPromotionResult {
                overlay_dones: Vec::new(),
                ..result
            },
        );
        if !fifo_barriers.is_empty() {
            let dh = rt.display_handle.clone();
            rt.state
                .on_frame_presented_fifo(was_async_flip, frame_interval, fifo_barriers, &dh);
        }
        send_visible_frame_callbacks_for_output(&rt.state, output_id, mirror_source);
        flush_overlay_frame_dones(&rt.state, overlay_dones);
        rt.wgpu_maintenance.mark_dirty();
    }

    if let Some(presented_output_id) = session_lock_presented_output
        && rt
            .state
            .mark_output_locked_frame_presented(presented_output_id)
    {
        rt.mark_all_enabled_outputs_dirty();
    }
    sync_locked_frame_and_notify_logind(rt);
}

fn insert_read_fd_source(
    handle: &LoopHandle<'static, DrmRuntime>,
    fd: std::os::fd::OwnedFd,
    label: &str,
    on_ready: impl FnMut(&mut DrmRuntime) + 'static,
) -> anyhow::Result<()> {
    let mut on_ready = on_ready;
    handle
        .insert_source(
            Generic::new(fd, Interest::READ, TriggerMode::Level),
            move |_, _, rt| {
                on_ready(rt);
                Ok(PostAction::Continue)
            },
        )
        .map_err(|err| anyhow::anyhow!("failed to register {label}: {err}"))?;
    Ok(())
}

fn register_poll_sources(
    handle: &LoopHandle<'static, DrmRuntime>,
    sources: DrmPollSources<'_>,
) -> anyhow::Result<()> {
    handle
        .insert_source(sources.libinput_backend, |event, (), rt| {
            handle_drm_input(rt, event);
        })
        .map_err(|err| anyhow::anyhow!("failed to register libinput backend: {err}"))?;

    let listener_poll_fd = sources
        .listener
        .as_fd()
        .try_clone_to_owned()
        .context("failed to clone Wayland listener poll fd")?;
    insert_read_fd_source(handle, listener_poll_fd, "Wayland listener poll fd", |rt| {
        rt.loop_readiness.mark_listener_ready();
    })?;

    let wayland_poll_fd = sources
        .display
        .backend()
        .poll_fd()
        .try_clone_to_owned()
        .context("failed to clone Wayland display poll fd")?;
    insert_read_fd_source(handle, wayland_poll_fd, "Wayland poll fd", |rt| {
        rt.loop_readiness.mark_wayland_ready();
    })?;

    if let Some(xw) = sources.xwayland {
        insert_read_fd_source(handle, xw.poll_fd()?, "XWayland poll fd", |rt| {
            rt.loop_readiness.mark_xwayland_ready();
        })?;
    }

    if let Some(srv) = sources.ipc_server {
        for fd in srv.poll_fds()? {
            insert_read_fd_source(handle, fd, "IPC poll fd", |rt| {
                rt.loop_readiness.mark_ipc_ready();
            })?;
        }
    }

    let signal_poll_fd = sources.signal_watcher.poll_fd()?;
    let cb_signal_watcher = Arc::clone(&sources.signal_watcher);
    insert_read_fd_source(
        handle,
        signal_poll_fd,
        "shutdown signal source",
        move |rt| {
            if let Some(sig) = cb_signal_watcher.drain_signal() {
                info!(
                    signal = %sig,
                    "received shutdown signal; stopping DRM compositor"
                );
                rt.state.should_quit = true;
            }
        },
    )?;
    Ok(())
}

fn register_bridge_pings(
    handle: &LoopHandle<'static, DrmRuntime>,
    state: &KylverState,
) -> anyhow::Result<(DbusBridge, LogindBridge)> {
    let (dbus_ping, dbus_ping_source) =
        ping::make_ping().context("failed to create D-Bus wakeup ping")?;
    handle
        .insert_source(dbus_ping_source, |(), (), _rt| {})
        .map_err(|err| anyhow::anyhow!("failed to register D-Bus wakeup ping: {err}"))?;
    let dbus_bridge = DbusBridge::try_start_with_waker(
        state,
        Some(Arc::new(move || {
            dbus_ping.ping();
        })),
    );

    let (logind_ping, logind_ping_source) =
        ping::make_ping().context("failed to create logind wakeup ping")?;
    handle
        .insert_source(logind_ping_source, |(), (), _rt| {})
        .map_err(|err| anyhow::anyhow!("failed to register logind wakeup ping: {err}"))?;
    let logind = LogindBridge::try_start(
        LogindConfig::load_default(),
        Some(Arc::new(move || {
            logind_ping.ping();
        })),
    );
    Ok((dbus_bridge, logind))
}
