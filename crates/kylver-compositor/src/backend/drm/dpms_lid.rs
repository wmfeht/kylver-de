// SPDX-License-Identifier: MIT

use std::time::{Duration, Instant};

use kylver_core::{Action, DesiredOutputPower, DpmsMode, OutputId, PowerButtonAction};
use kylver_gpu::PanelId;
use tracing::{debug, info, warn};

use super::{
    cursor_sync::sync_all_hw_cursors,
    explicit_sync::signal_all_surface_explicit_sync_points,
    frame_callbacks::flush_overlay_frame_dones,
    gamma::sync_drm_gamma_and_night_light,
    runtime::{DrmOutputSlot, DrmRuntime},
};
use crate::{
    dpms::{
        DrmLockPowerPolicy, InputWakeKind, LidStateSource, OutputPowerState, should_wake_on_input,
    },
    logind::{DEFAULT_SLEEP_LOCK_TIMEOUT, LogindLidUpdate},
};

pub(super) const EMPTY_OUTPUT_REPROBE_COOLDOWN: Duration = Duration::from_secs(1);

pub(super) const fn should_lock_on_vt_return(lock_on_vt_return: bool, is_locked: bool) -> bool {
    lock_on_vt_return && !is_locked
}

pub(super) fn maybe_run_empty_output_reprobe(
    session_active: bool,
    outputs_empty: bool,
    wake_kind: InputWakeKind,
    last_probe: &mut Option<Instant>,
    now: Instant,
    reprobe: impl FnOnce(),
) -> bool {
    if !should_reprobe_empty_outputs_on_input(
        session_active,
        outputs_empty,
        wake_kind,
        *last_probe,
        now,
    ) {
        return false;
    }
    *last_probe = Some(now);
    reprobe();
    true
}

pub(super) fn apply_lid_opened_empty_output_recovery(
    state: &mut crate::state::KylverState,
    session_active: bool,
    outputs_empty: bool,
    last_probe: &mut Option<Instant>,
    now: Instant,
    reprobe: impl FnOnce(),
) -> bool {
    let reprobed = maybe_run_empty_output_reprobe(
        session_active,
        outputs_empty,
        InputWakeKind::LidOpen,
        last_probe,
        now,
        reprobe,
    );
    if session_active {
        state.notify_user_activity(now);
    }
    reprobed
}

fn reprobe_outputs_and_record_wake(
    rt: &mut DrmRuntime,
    wake_kind: InputWakeKind,
    now: Instant,
) -> bool {
    super::outputs_reconcile::reconcile_drm_outputs(rt, true);
    if rt.outputs.values().any(DrmOutputSlot::is_active) {
        if wake_kind.is_user_input() {
            rt.dpms.record_wake(now, rt.state.core.is_locked());
        }
        return true;
    }
    false
}

pub(super) fn try_reprobe_empty_outputs_on_wake(
    rt: &mut DrmRuntime,
    wake_kind: InputWakeKind,
    now: Instant,
) -> bool {
    let mut ran = false;
    let _ = maybe_run_empty_output_reprobe(
        rt.session_active,
        rt.outputs.is_empty(),
        wake_kind,
        &mut rt.last_empty_output_reprobe,
        now,
        || ran = true,
    );
    if !ran {
        return false;
    }
    if reprobe_outputs_and_record_wake(rt, wake_kind, now) {
        rt.state.dispatch(Action::SetDpms(DpmsMode::On));
        let _ = reconcile_power_state(rt, now);
        return true;
    }
    false
}

pub(super) fn should_reprobe_empty_outputs_on_input(
    session_active: bool,
    outputs_empty: bool,
    wake_kind: InputWakeKind,
    last_probe: Option<Instant>,
    now: Instant,
) -> bool {
    if !session_active || !outputs_empty || !should_wake_on_input(wake_kind) {
        return false;
    }
    last_probe
        .is_none_or(|prev| now.saturating_duration_since(prev) >= EMPTY_OUTPUT_REPROBE_COOLDOWN)
}

#[must_use]
pub(super) fn compute_drm_wait_timeout(base: Duration, deadlines: &[Option<Duration>]) -> Duration {
    let mut timeout = base;
    for wait in deadlines.iter().flatten() {
        timeout = timeout.min(*wait);
    }
    timeout
}

#[must_use]
pub(super) fn compute_locked_frame_submitted(
    is_lock_secure: bool,
    active_output_flags: impl IntoIterator<Item = bool>,
) -> bool {
    if !is_lock_secure {
        return false;
    }
    let mut any_active = false;
    let mut all_submitted = true;
    for submitted in active_output_flags {
        any_active = true;
        if !submitted {
            all_submitted = false;
        }
    }
    !any_active || all_submitted
}

pub(super) fn promote_locked_frame_on_vblank(pending: &mut bool, presented: &mut bool) {
    *presented = *pending;
    *pending = false;
}

pub(super) fn sync_drm_locked_frame_submitted(rt: &mut DrmRuntime) {
    if !rt.state.core.is_locked() {
        clear_session_lock_pending_flags(rt);
    }
    if !rt.state.is_session_lock_secure() {
        clear_locked_frame_presentation_flags(rt);
        rt.locked_frame_submitted = false;
        return;
    }
    rt.locked_frame_submitted = compute_locked_frame_submitted(
        true,
        rt.outputs
            .values()
            .filter(|slot| slot.is_active())
            .map(|slot| slot.locked_frame_presented),
    );
}

fn clear_session_lock_pending_flags(rt: &mut DrmRuntime) {
    for slot in rt.outputs.values_mut() {
        slot.session_lock_frame_pending = false;
    }
}

fn clear_locked_frame_presentation_flags(rt: &mut DrmRuntime) {
    for slot in rt.outputs.values_mut() {
        slot.locked_frame_pending = false;
        slot.locked_frame_presented = false;
    }
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(default)]
struct PowerButtonConfigEnvelope {
    lock: PowerButtonLockSection,
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(default)]
struct PowerButtonLockSection {
    power_button_action: Option<PowerButtonAction>,
}

pub(super) fn load_power_button_action_layered(paths: &[std::path::PathBuf]) -> PowerButtonAction {
    let mut action = PowerButtonAction::default();
    for path in paths {
        if !path.is_file() {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(path) else {
            continue;
        };
        if let Ok(parsed) = toml::from_str::<PowerButtonConfigEnvelope>(&raw)
            && let Some(next) = parsed.lock.power_button_action
        {
            action = next;
        }
    }
    action
}

pub(super) fn load_power_button_action_default() -> PowerButtonAction {
    load_power_button_action_layered(&DrmLockPowerPolicy::default_config_paths())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DrmPowerKeyAction {
    None,
    Suspend,
    PowerOff,
    Lock,
    ShowPowerMenu,
    Ignore,
}

#[must_use]
pub(super) const fn classify_drm_power_key_action(
    raw_xkb_keycode: u32,
    power_button_action: PowerButtonAction,
) -> DrmPowerKeyAction {
    const XKB_KEY_POWER: u32 = 116 + 8;
    const XKB_KEY_SLEEP: u32 = 142 + 8;
    const XKB_KEY_SUSPEND: u32 = 205 + 8;

    match raw_xkb_keycode {
        XKB_KEY_SLEEP | XKB_KEY_SUSPEND => DrmPowerKeyAction::Suspend,
        XKB_KEY_POWER => match power_button_action {
            PowerButtonAction::ShowPowerMenu => DrmPowerKeyAction::ShowPowerMenu,
            PowerButtonAction::Suspend => DrmPowerKeyAction::Suspend,
            PowerButtonAction::Lock => DrmPowerKeyAction::Lock,
            PowerButtonAction::Shutdown => DrmPowerKeyAction::PowerOff,
            PowerButtonAction::Ignore => DrmPowerKeyAction::Ignore,
        },
        _ => DrmPowerKeyAction::None,
    }
}

pub(super) fn should_bypass_suspend_lock_wait(state: &crate::state::KylverState) -> bool {
    state.locker_command_is_disabled() && !state.session_lock.has_live_lock()
}

pub(super) fn advance_drm_suspend_barrier(rt: &mut DrmRuntime, now: Instant) {
    if !rt.state.core.power().has_pending_suspend() {
        rt.suspend_barrier_deadline = None;
        return;
    }
    let timed_out = if should_bypass_suspend_lock_wait(&rt.state) {
        warn!(
            "bypassing suspend barrier lock wait: builtin_locker = false and no [lock] command configured"
        );
        true
    } else {
        let deadline = *rt
            .suspend_barrier_deadline
            .get_or_insert(now + DEFAULT_SLEEP_LOCK_TIMEOUT);
        now >= deadline
    };
    sync_drm_locked_frame_submitted(rt);
    rt.state.dispatch(Action::AdvanceSuspendBarrier {
        locked_frame_submitted: rt.locked_frame_submitted,
        timed_out,
    });
    if rt.state.take_pending_suspend_request() {
        rt.suspend_barrier_deadline = None;
        if rt.state.idle_tracker.has_portal_suspend_inhibitor() {
            debug!("skipping lid-close suspend while a portal Suspend inhibitor is active");
        } else if !rt.logind.suspend() {
            debug!("lid-close LockAndSuspend requested while LogindBridge is offline");
        }
    } else if !rt.state.core.power().has_pending_suspend() {
        rt.suspend_barrier_deadline = None;
    }
}

fn reconcile_single_output(
    rt: &mut DrmRuntime,
    output_id: OutputId,
    pending_overlay_dones: &mut Vec<(PanelId, u32, u32)>,
    now: Instant,
) -> Option<bool> {
    let desired = rt.state.core.desired_output_power(output_id)?;
    match desired {
        DesiredOutputPower::SessionInactive | DesiredOutputPower::Disabled => None,
        DesiredOutputPower::ClamshellDisabled | DesiredOutputPower::DpmsOff => {
            apply_slot_power_off(rt, (output_id, desired), pending_overlay_dones, now)
                .then_some(false)
        }
        DesiredOutputPower::On => apply_slot_power_on(rt, output_id, now).then_some(true),
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct PowerReconcileOutcome {
    pub(super) powered_off: bool,
    pub(super) woke: bool,
}

pub(super) fn reconcile_power_state(rt: &mut DrmRuntime, now: Instant) -> PowerReconcileOutcome {
    if !rt.session_active {
        return PowerReconcileOutcome::default();
    }
    let output_ids: Vec<OutputId> = rt.outputs.keys().copied().collect();
    let mut powered_off_ids = Vec::new();
    let mut woken_ids = Vec::new();
    let mut pending_overlay_dones = Vec::new();

    for output_id in output_ids {
        match reconcile_single_output(rt, output_id, &mut pending_overlay_dones, now) {
            Some(false) => powered_off_ids.push(output_id),
            Some(true) => woken_ids.push(output_id),
            None => {}
        }
    }

    let outcome = PowerReconcileOutcome {
        powered_off: !powered_off_ids.is_empty(),
        woke: !woken_ids.is_empty(),
    };
    if outcome.powered_off {
        finalize_power_off_batch(rt, powered_off_ids, pending_overlay_dones);
    }
    if outcome.woke {
        finalize_woken_slots(rt, woken_ids, now);
    }
    // Advance after slot power updates so newly blanked internal panels settle lock confirmation.
    advance_drm_suspend_barrier(rt, now);
    outcome
}

fn finalize_power_off_batch(
    rt: &mut DrmRuntime,
    powered_off_ids: Vec<OutputId>,
    pending_overlay_dones: Vec<(PanelId, u32, u32)>,
) {
    for &output_id in &powered_off_ids {
        let _ = rt.state.hdr_store.force_clear_calibration_patch(output_id);
    }
    finalize_powered_off_slots(rt, powered_off_ids, pending_overlay_dones);
}

fn apply_slot_power_off(
    rt: &mut DrmRuntime,
    target: (OutputId, DesiredOutputPower),
    pending_overlay_dones: &mut Vec<(PanelId, u32, u32)>,
    now: Instant,
) -> bool {
    let (output_id, desired) = target;
    let slot = match rt.outputs.get_mut(&output_id) {
        Some(slot) if slot.is_active() => slot,
        _ => return false,
    };
    if let Some(gpu) = rt
        .gpus
        .get(&slot.gpu_node)
        .and_then(super::gpu_state::DrmGpuSlot::active)
    {
        power_off_single_slot(
            &gpu.drm,
            slot,
            &rt.loop_handle,
            &mut rt.pending_release_syncs,
            pending_overlay_dones,
        );
    }
    rt.dpms
        .mark_output_state(&slot.name, OutputPowerState::Off, now);
    info!(
        ?output_id,
        connector = %slot.name,
        ?desired,
        "powered off DRM output slot during power reconciliation"
    );
    true
}

fn apply_slot_power_on(rt: &mut DrmRuntime, output_id: OutputId, now: Instant) -> bool {
    let active_lut = rt.state.gamma_control.active_lut(output_id).cloned();
    let slot = match rt.outputs.get_mut(&output_id) {
        Some(slot) if slot.enabled && slot.dpms_off => slot,
        _ => return false,
    };
    if let Some(gpu) = rt
        .gpus
        .get(&slot.gpu_node)
        .and_then(super::gpu_state::DrmGpuSlot::active)
    {
        wake_single_slot(
            &gpu.drm,
            &mut rt.scene,
            slot,
            &rt.loop_handle,
            &mut rt.pending_release_syncs,
            active_lut.as_ref(),
        );
    }
    rt.dpms
        .mark_output_state(&slot.name, OutputPowerState::On, now);
    info!(
        ?output_id,
        connector = %slot.name,
        "woke DRM output slot during power reconciliation"
    );
    true
}

fn power_off_single_slot(
    drm: &smithay::backend::drm::DrmDevice,
    slot: &mut DrmOutputSlot,
    loop_handle: &smithay::reexports::calloop::LoopHandle<'static, DrmRuntime>,
    pending_release_syncs: &mut crate::syncobj::PendingReleaseSyncQueue,
    pending_overlay_dones: &mut Vec<(PanelId, u32, u32)>,
) {
    slot.hw_cursor.release();
    pending_overlay_dones.append(&mut slot.pending_overlay_frame_dones);
    super::runtime::retire_slot_presented_frames(slot, loop_handle, pending_release_syncs);
    slot.active_overlay_planes.clear();
    slot.last_frame_direct_scanout = false;
    super::hdr::clear_slot_crtc_atomic(drm, slot, false);
    if let Err(err) = slot
        .dpms_prop
        .set_power(drm, slot.connector, OutputPowerState::Off)
    {
        debug!(
            output_id = ?slot.output_id,
            connector = %slot.name,
            error = %err,
            "best-effort DRM connector DPMS=Off property update failed"
        );
    }
    slot.dpms_off = true;
    slot.vblank_pending = false;
    slot.scheduler.reset_vblank_phase();
    slot.vrr.reset_committed_state();
    slot.clear_async_flip_state();
    slot.last_direct_scanout_format = None;
    slot.primary_plane_has_damage_clips = false;
    slot.damage_tracker.invalidate_full();
    slot.busy_retry_at = None;
    slot.kms_error_escalation.reset();
    slot.locked_frame_pending = false;
    slot.locked_frame_presented = false;
    slot.session_lock_frame_pending = false;
    slot.needs_redraw = false;
}

fn finalize_powered_off_slots(
    rt: &mut DrmRuntime,
    powered_off_ids: Vec<OutputId>,
    pending_overlay_dones: Vec<(PanelId, u32, u32)>,
) {
    let mut confirmed_lock = false;
    for output_id in powered_off_ids {
        if let Some(capable) = rt.outputs.get(&output_id).map(|s| s.vrr.is_capable()) {
            let _ = rt.state.set_output_vrr_state(output_id, capable, false);
        }
        rt.state.clear_output_vblank(output_id);
        if rt.state.set_output_powered_for_lock(output_id, false) {
            confirmed_lock = true;
        }
    }
    if confirmed_lock {
        rt.mark_all_enabled_outputs_dirty();
    }
    flush_overlay_frame_dones(&rt.state, pending_overlay_dones);
    rt.clear_all_gpu_overlay_fb_caches();
    if !rt.outputs.values().any(DrmOutputSlot::is_active) {
        rt.state.shell.flush_frame_dones();
        rt.state.rune_surfaces.flush_frame_dones();
        signal_all_surface_explicit_sync_points(&rt.state);
        let dh = rt.display_handle.clone();
        rt.state.clear_all_fifo_barriers(&dh);
        rt.state.ack_headless_shell_frames();
    }
    sync_all_hw_cursors(rt);
}

fn wake_single_slot(
    drm: &smithay::backend::drm::DrmDevice,
    scene: &mut crate::backend::scene::StageBSceneHost,
    slot: &mut DrmOutputSlot,
    loop_handle: &smithay::reexports::calloop::LoopHandle<'static, DrmRuntime>,
    pending_release_syncs: &mut crate::syncobj::PendingReleaseSyncQueue,
    active_lut: Option<&crate::gamma_control::GammaLut>,
) {
    if let Err(err) = slot
        .dpms_prop
        .set_power(drm, slot.connector, OutputPowerState::On)
    {
        debug!(
            output_id = ?slot.output_id,
            connector = %slot.name,
            error = %err,
            "best-effort DRM connector DPMS=On property update failed"
        );
    }
    if let Some(surface) = slot.drm_surface.as_ref()
        && let Err(err) = surface.reset_state()
    {
        warn!(
            output_id = ?slot.output_id,
            connector = %slot.name,
            error = %err,
            "failed to reset DRM surface state during DPMS wake"
        );
    }
    slot.dpms_off = false;
    slot.vblank_pending = false;
    slot.scheduler.reset_vblank_phase();
    slot.vrr.reset_committed_state();
    slot.busy_retry_at = None;
    slot.kms_error_escalation.reset();
    slot.locked_frame_pending = false;
    slot.locked_frame_presented = false;
    slot.session_lock_frame_pending = false;
    super::runtime::retire_slot_presented_frames(slot, loop_handle, pending_release_syncs);
    slot.active_overlay_planes.clear();
    slot.last_frame_direct_scanout = false;
    slot.clear_async_flip_state();
    slot.last_direct_scanout_format = None;
    slot.rejected_async_flip_formats.clear();
    slot.rejected_capture_tap_formats.clear();
    slot.primary_plane_has_damage_clips = false;
    super::session_events::invalidate_slot_scanout_and_caches(scene, slot);
    slot.hw_cursor.reinitialize();
    slot.ctm.reset(drm, slot.crtc);
    slot.content_type.reset(drm, slot.connector);
    if slot.hdr_enabled {
        slot.gamma.reset(drm, slot.crtc);
        slot.hdr.invalidate_cache();
        slot.hdr_needs_modeset_commit = true;
    } else {
        slot.gamma.reapply_or_reset(drm, slot.crtc, active_lut);
    }
    slot.last_night_light_sync = None;
    slot.first_frame = true;
    slot.needs_redraw = true;
}

fn finalize_woken_slots(rt: &mut DrmRuntime, woken_ids: Vec<OutputId>, now: Instant) {
    for output_id in woken_ids {
        let _ = rt.state.set_output_powered_for_lock(output_id, true);
    }
    if rt.state.take_pending_wake_key_swallow() {
        rt.dpms.record_wake(now, rt.state.core.is_locked());
    }
    if rt.state.flush_pending_atlas_resync() {
        rt.mark_all_enabled_outputs_dirty();
    }
    sync_all_hw_cursors(rt);
    sync_drm_gamma_and_night_light(rt);
}

pub(super) fn apply_logind_lid_update(
    state: &mut crate::state::KylverState,
    update: LogindLidUpdate,
) {
    match update {
        LogindLidUpdate::Synced(closed) => {
            state.dispatch(Action::UpdateLidState {
                source: LidStateSource::LogindSync,
                closed,
            });
        }
        LogindLidUpdate::Changed(closed) => {
            state.dispatch(Action::UpdateLidState {
                source: LidStateSource::LogindSignal,
                closed,
            });
        }
        LogindLidUpdate::Unavailable => {
            state.dispatch(Action::ClearLogindLidAuthority);
        }
    }
}

fn apply_resume_after_sleep(
    rt: &mut DrmRuntime,
    lid_update: Option<LogindLidUpdate>,
    now: Instant,
) {
    info!(
        "logind reported system resume while DRM session is active; reconciling connectors and re-arming outputs"
    );
    rt.dpms.clear_wake_key_swallow();
    rt.vt_switch_hdr_recovery_deadline = None;
    if let Some(update) = lid_update {
        apply_logind_lid_update(&mut rt.state, update);
    }
    super::outputs_reconcile::reconcile_drm_outputs(rt, true);
    super::session_events::restore_outputs_on_resume(rt);
    let _ = reconcile_power_state(rt, now);
    if rt.state.core.is_dpms_on() {
        rt.state.notify_user_activity(now);
    }
}

pub(super) fn poll_drm_logind(
    rt: &mut DrmRuntime,
    frame_submitted_while_locked: bool,
    now: Instant,
) -> bool {
    let outcome = rt
        .logind
        .poll(&mut rt.state, frame_submitted_while_locked, now);
    if outcome.resumed_from_sleep && rt.session_active {
        apply_resume_after_sleep(rt, outcome.lid_update, now);
    } else if let Some(lid_update) = outcome.lid_update {
        let was_closed = rt.state.core.power().lid_closed;
        apply_logind_lid_update(&mut rt.state, lid_update);
        if rt.session_active {
            apply_post_lid_update(rt, was_closed, now);
        }
    }
    outcome.handled_any
}

pub(super) fn handle_lid_switch_toggle(rt: &mut DrmRuntime, lid_closed: bool, now: Instant) {
    let was_closed = rt.state.core.power().lid_closed;
    rt.state.dispatch(Action::UpdateLidState {
        source: LidStateSource::LibinputFallback,
        closed: lid_closed,
    });
    if !rt.session_active {
        return;
    }
    apply_post_lid_update(rt, was_closed, now);
}

fn apply_post_lid_update(rt: &mut DrmRuntime, was_closed: bool, now: Instant) {
    let now_closed = rt.state.core.power().lid_closed;
    let outcome = reconcile_power_state(rt, now);
    if was_closed && !now_closed {
        if !outcome.woke {
            let mut should_reprobe = false;
            let _ = apply_lid_opened_empty_output_recovery(
                &mut rt.state,
                rt.session_active,
                rt.outputs.is_empty(),
                &mut rt.last_empty_output_reprobe,
                now,
                || should_reprobe = true,
            );
            if should_reprobe {
                let _ = reprobe_outputs_and_record_wake(rt, InputWakeKind::LidOpen, now);
            }
        } else {
            rt.state.notify_user_activity(now);
        }
        rt.mark_all_enabled_outputs_dirty();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kylver_core::Size;
    use kylver_tokens::LockerCommandConfig;
    use smithay::reexports::wayland_server::Display;

    #[test]
    fn load_power_button_action_layered_prefers_kylver_toml() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let shell_toml = tmp.path().join("shell.toml");
        let kylver_toml = tmp.path().join("kylver.toml");
        let paths = [shell_toml.clone(), kylver_toml.clone()];

        std::fs::write(&shell_toml, "[lock]\npower_button_action = \"lock\"\n")
            .expect("write shell.toml");
        assert_eq!(
            load_power_button_action_layered(&paths),
            PowerButtonAction::Lock
        );

        std::fs::write(&kylver_toml, "[lock]\nlock_on_sleep = false\n").expect("write kylver.toml");
        assert_eq!(
            load_power_button_action_layered(&paths),
            PowerButtonAction::Lock
        );

        std::fs::write(&kylver_toml, "[lock]\npower_button_action = \"suspend\"\n")
            .expect("write kylver.toml");
        assert_eq!(
            load_power_button_action_layered(&paths),
            PowerButtonAction::Suspend
        );
    }

    #[test]
    fn suspend_lock_wait_bypassed_only_when_locker_disabled_and_unlocked() {
        let display: Display<crate::state::KylverState> = Display::new().expect("display");
        let mut state = crate::state::KylverState::new(
            display.handle(),
            "kylver-dpms-bypass-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("state");
        assert!(!should_bypass_suspend_lock_wait(&state));
        state.locker_command_config = LockerCommandConfig::Disabled;
        assert!(should_bypass_suspend_lock_wait(&state));
    }
}
