// SPDX-License-Identifier: MIT

use std::time::{Duration, Instant};

use kylver_core::{Action, DpmsMode, OutputId, PowerButtonAction};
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
        DrmLockPowerPolicy, InputWakeKind, LidCloseOutcome, LidStateSource, LidStateTransition,
        OutputPowerState, evaluate_lid_close_policy, has_external_connected_display,
        should_keep_internal_clamshell_off, should_wake_on_input,
    },
    logind::LogindLidUpdate,
    monitors::is_internal_connector,
};

pub(super) const EMPTY_OUTPUT_REPROBE_COOLDOWN: Duration = Duration::from_secs(1);

pub(super) const fn should_lock_on_vt_return(lock_on_vt_return: bool, is_locked: bool) -> bool {
    lock_on_vt_return && !is_locked
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SleepResumeDpmsInput {
    pub(super) core_dpms_was_on: bool,
    pub(super) lid_closed: bool,
    pub(super) lid_close_action: kylver_core::LidCloseAction,
    pub(super) has_external_display: bool,
    pub(super) lid_turned_dpms_off: bool,
}

pub(super) fn apply_sleep_resume_dpms_state(
    state: &mut crate::state::KylverState,
    last_core_dpms_on: &mut bool,
    input: SleepResumeDpmsInput,
    now: Instant,
) -> bool {
    let _ = state.take_pending_dpms_apply();
    let preserve_dpms_off = input.lid_turned_dpms_off
        || (!input.core_dpms_was_on
            && input.lid_closed
            && !matches!(input.lid_close_action, kylver_core::LidCloseAction::Ignore)
            && !input.has_external_display);
    if preserve_dpms_off {
        if state.core.is_dpms_on() {
            state.dispatch(Action::SetDpms(DpmsMode::Off));
            let _ = state.take_pending_dpms_apply();
        }
        *last_core_dpms_on = state.core.is_dpms_on();
    } else {
        if !state.core.is_dpms_on() {
            state.dispatch(Action::SetDpms(DpmsMode::On));
            let _ = state.take_pending_dpms_apply();
        }
        *last_core_dpms_on = state.core.is_dpms_on();
        state.notify_user_activity(now);
    }
    preserve_dpms_off
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SleepResumeLidDecision {
    pub(super) lock_session: bool,
    pub(super) request_suspend: bool,
    pub(super) lid_turned_dpms_off: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SleepResumeLidUpdateInput {
    pub(super) core_dpms_was_on: bool,
    pub(super) lid_update: Option<LogindLidUpdate>,
    pub(super) lid_close_action: kylver_core::LidCloseAction,
    pub(super) has_external_display: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SleepResumeApplyOutcome {
    pub(super) preserve_dpms_off: bool,
    pub(super) request_suspend: bool,
}

pub(super) fn resolve_sleep_resume_lid_decision(
    transition: Option<LidStateTransition>,
    lid_close_action: kylver_core::LidCloseAction,
    has_external_display: bool,
) -> SleepResumeLidDecision {
    if transition != Some(LidStateTransition::Closed) {
        return SleepResumeLidDecision {
            lock_session: false,
            request_suspend: false,
            lid_turned_dpms_off: false,
        };
    }
    match evaluate_lid_close_policy(lid_close_action, has_external_display) {
        LidCloseOutcome::DisableInternalPanel | LidCloseOutcome::Ignore => SleepResumeLidDecision {
            lock_session: false,
            request_suspend: false,
            lid_turned_dpms_off: false,
        },
        LidCloseOutcome::LockOnly => SleepResumeLidDecision {
            lock_session: true,
            request_suspend: false,
            lid_turned_dpms_off: !has_external_display,
        },
        LidCloseOutcome::LockAndSuspend => SleepResumeLidDecision {
            lock_session: true,
            request_suspend: true,
            lid_turned_dpms_off: true,
        },
    }
}

pub(super) fn apply_sleep_resume_with_lid_update(
    state: &mut crate::state::KylverState,
    dpms: &mut crate::dpms::DpmsController,
    last_core_dpms_on: &mut bool,
    input: SleepResumeLidUpdateInput,
    now: Instant,
) -> SleepResumeApplyOutcome {
    let transition = input
        .lid_update
        .and_then(|update| record_logind_lid_update(dpms, update));
    let decision = resolve_sleep_resume_lid_decision(
        transition,
        input.lid_close_action,
        input.has_external_display,
    );
    if decision.lock_session && !state.core.is_locked() {
        state.dispatch(Action::LockSession);
    }
    let preserve_dpms_off = apply_sleep_resume_dpms_state(
        state,
        last_core_dpms_on,
        SleepResumeDpmsInput {
            core_dpms_was_on: input.core_dpms_was_on,
            lid_closed: dpms.is_lid_closed(),
            lid_close_action: input.lid_close_action,
            has_external_display: input.has_external_display,
            lid_turned_dpms_off: decision.lid_turned_dpms_off,
        },
        now,
    );
    SleepResumeApplyOutcome {
        preserve_dpms_off,
        request_suspend: decision.request_suspend,
    }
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

fn reprobe_outputs_and_record_wake(rt: &mut DrmRuntime, now: Instant) -> bool {
    super::outputs_reconcile::reconcile_drm_outputs(rt, true);
    if rt.outputs.values().any(DrmOutputSlot::is_active) {
        rt.dpms.record_wake(now, rt.state.core.is_locked());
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
    if reprobe_outputs_and_record_wake(rt, now) {
        sync_core_dpms_mode(rt, DpmsMode::On);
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
    power_button_action: PowerButtonAction,
}

pub(super) fn load_power_button_action_default() -> PowerButtonAction {
    let Some(path) = DrmLockPowerPolicy::default_config_path() else {
        return PowerButtonAction::default();
    };
    if !path.is_file() {
        return PowerButtonAction::default();
    }
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return PowerButtonAction::default();
    };
    toml::from_str::<PowerButtonConfigEnvelope>(&raw)
        .map(|parsed| parsed.lock.power_button_action)
        .unwrap_or_default()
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

pub(super) fn has_enabled_external_display(rt: &DrmRuntime) -> bool {
    has_external_connected_display(
        rt.outputs
            .values()
            .filter(|s| s.enabled)
            .map(|s| s.name.as_str()),
    )
}

pub(super) fn power_off_drm_slots(
    rt: &mut DrmRuntime,
    internal_only: bool,
    target_output: Option<&str>,
    now: Instant,
) -> bool {
    let mut pending_overlay_dones = Vec::new();
    let mut powered_off_ids = Vec::new();

    for (&output_id, slot) in &mut rt.outputs {
        if !slot_matches_power_off_filter(slot, internal_only, target_output) {
            continue;
        }
        if let Some(gpu) = rt
            .gpus
            .get(&slot.gpu_node)
            .and_then(super::gpu_state::DrmGpuSlot::active)
        {
            power_off_single_slot(&gpu.drm, slot, &mut pending_overlay_dones);
        }
        rt.dpms
            .mark_output_state(&slot.name, OutputPowerState::Off, now);
        powered_off_ids.push(output_id);
        info!(
            ?output_id,
            connector = %slot.name,
            internal_only,
            target_output = ?target_output,
            "powered off DRM output slot via DPMS"
        );
    }

    if powered_off_ids.is_empty() {
        return false;
    }
    for &output_id in &powered_off_ids {
        let _ = rt.state.hdr_store.force_clear_calibration_patch(output_id);
    }
    finalize_powered_off_slots(rt, powered_off_ids, pending_overlay_dones);
    true
}

fn slot_matches_power_off_filter(
    slot: &DrmOutputSlot,
    internal_only: bool,
    target_output: Option<&str>,
) -> bool {
    if !slot.is_active() {
        return false;
    }
    if internal_only && !is_internal_connector(&slot.name) {
        return false;
    }
    target_output.is_none_or(|target| slot.name == target)
}

fn power_off_single_slot(
    drm: &smithay::backend::drm::DrmDevice,
    slot: &mut DrmOutputSlot,
    pending_overlay_dones: &mut Vec<(PanelId, u32, u32)>,
) {
    slot.hw_cursor.release();
    pending_overlay_dones.append(&mut slot.pending_overlay_frame_dones);
    slot.current_frame = None;
    slot.pending_frame = None;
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
        rt.state.ack_headless_shell_frames();
    }
    sync_all_hw_cursors(rt);
}

struct WakeSlotFilter<'a> {
    wake_kind: Option<InputWakeKind>,
    target_output: Option<&'a str>,
    keep_internal_clamshell_off: bool,
}

pub(super) fn wake_drm_slots(
    rt: &mut DrmRuntime,
    wake_kind: Option<InputWakeKind>,
    target_output: Option<&str>,
    now: Instant,
) -> bool {
    let has_external = has_enabled_external_display(rt);
    let filter = WakeSlotFilter {
        wake_kind,
        target_output,
        keep_internal_clamshell_off: target_output.is_none()
            && should_keep_internal_clamshell_off(
                rt.dpms.is_lid_closed(),
                rt.lock_policy.lid_close_action,
                has_external,
            ),
    };
    let mut woken_ids = Vec::new();

    for (&output_id, slot) in &mut rt.outputs {
        if !slot_matches_wake_filter(slot, &rt.dpms, &filter) {
            continue;
        }
        let active_lut = rt.state.gamma_control.active_lut(output_id).cloned();
        if let Some(gpu) = rt
            .gpus
            .get(&slot.gpu_node)
            .and_then(super::gpu_state::DrmGpuSlot::active)
        {
            wake_single_slot(&gpu.drm, &mut rt.scene, slot, active_lut.as_ref());
        }
        rt.dpms
            .mark_output_state(&slot.name, OutputPowerState::On, now);
        woken_ids.push(output_id);
        info!(
            ?output_id,
            connector = %slot.name,
            ?wake_kind,
            target_output = ?target_output,
            "woke DRM output slot from DPMS off"
        );
    }

    if woken_ids.is_empty() {
        return false;
    }
    finalize_woken_slots(rt, woken_ids, wake_kind, now);
    true
}

fn slot_matches_wake_filter(
    slot: &DrmOutputSlot,
    dpms: &crate::dpms::DpmsController,
    filter: &WakeSlotFilter<'_>,
) -> bool {
    if !slot.enabled || !slot.dpms_off {
        return false;
    }
    if let Some(target) = filter.target_output
        && slot.name != target
    {
        return false;
    }
    if filter.keep_internal_clamshell_off && is_internal_connector(&slot.name) {
        return false;
    }
    filter
        .wake_kind
        .is_none_or(|kind| dpms.connector_eligible_for_wake(&slot.name, kind))
}

fn wake_single_slot(
    drm: &smithay::backend::drm::DrmDevice,
    scene: &mut crate::backend::scene::StageBSceneHost,
    slot: &mut DrmOutputSlot,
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
    slot.current_frame = None;
    slot.pending_frame = None;
    slot.active_overlay_planes.clear();
    slot.last_frame_direct_scanout = false;
    slot.clear_async_flip_state();
    slot.last_direct_scanout_format = None;
    slot.rejected_async_flip_formats.clear();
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

fn finalize_woken_slots(
    rt: &mut DrmRuntime,
    woken_ids: Vec<OutputId>,
    wake_kind: Option<InputWakeKind>,
    now: Instant,
) {
    for output_id in woken_ids {
        let _ = rt.state.set_output_powered_for_lock(output_id, true);
    }
    if wake_kind.is_some() {
        rt.dpms.record_wake(now, rt.state.core.is_locked());
    } else {
        rt.dpms.clear_wake_key_swallow();
    }
    if rt.state.flush_pending_atlas_resync() {
        rt.mark_all_enabled_outputs_dirty();
    }
    sync_all_hw_cursors(rt);
    sync_drm_gamma_and_night_light(rt);
}

pub(super) fn sync_drm_dpms_from_core(rt: &mut DrmRuntime) {
    let now = Instant::now();
    if let Some((powered, target_output)) = rt.state.take_pending_dpms_apply() {
        rt.last_core_dpms_on = rt.state.core.is_dpms_on();
        apply_dpms_power_change(rt, powered, target_output.as_deref(), now);
        return;
    }

    let core_dpms_on = rt.state.core.is_dpms_on();
    if core_dpms_on == rt.last_core_dpms_on {
        return;
    }
    rt.last_core_dpms_on = core_dpms_on;
    apply_dpms_power_change(rt, core_dpms_on, None, now);
}

fn apply_dpms_power_change(
    rt: &mut DrmRuntime,
    powered: bool,
    target_output: Option<&str>,
    now: Instant,
) {
    if powered {
        let _ = wake_drm_slots(rt, None, target_output, now);
    } else {
        let _ = power_off_drm_slots(rt, false, target_output, now);
    }
}

pub(super) fn poll_drm_logind(
    rt: &mut DrmRuntime,
    frame_submitted_while_locked: bool,
    now: Instant,
) -> bool {
    // Capture DPMS state before `LogindBridge::poll()` because `PrepareForSleep(false)`
    // unconditionally dispatches `Action::SetDpms(DpmsMode::On)`.
    let core_dpms_was_on = rt.state.core.is_dpms_on();
    let outcome = rt
        .logind
        .poll(&mut rt.state, frame_submitted_while_locked, now);
    if outcome.resumed_from_sleep && rt.session_active {
        info!(
            "logind reported system resume while DRM session is active; reconciling connectors and re-arming outputs"
        );
        rt.dpms.clear_wake_key_swallow();
        rt.vt_switch_hdr_recovery_deadline = None;
        super::outputs_reconcile::reconcile_drm_outputs_for_resume(rt, true);
        let has_external_display = has_enabled_external_display(rt);
        let applied = apply_sleep_resume_with_lid_update(
            &mut rt.state,
            &mut rt.dpms,
            &mut rt.last_core_dpms_on,
            SleepResumeLidUpdateInput {
                core_dpms_was_on,
                lid_update: outcome.lid_update,
                lid_close_action: rt.lock_policy.lid_close_action,
                has_external_display,
            },
            now,
        );
        super::session_events::restore_outputs_on_resume(rt, applied.preserve_dpms_off);
        if applied.request_suspend && !rt.logind.suspend() {
            debug!("lid-close LockAndSuspend requested on resume while LogindBridge is offline");
        }
    } else if let Some(lid_update) = outcome.lid_update {
        handle_logind_lid_update(rt, lid_update, now);
    }
    outcome.handled_any
}

fn record_logind_lid_update(
    dpms: &mut crate::dpms::DpmsController,
    update: LogindLidUpdate,
) -> Option<LidStateTransition> {
    match update {
        LogindLidUpdate::Synced(closed) => {
            Some(dpms.apply_lid_state(LidStateSource::LogindSync, closed))
        }
        LogindLidUpdate::Changed(closed) => {
            Some(dpms.apply_lid_state(LidStateSource::LogindSignal, closed))
        }
        LogindLidUpdate::Unavailable => {
            dpms.clear_logind_lid_authority();
            None
        }
    }
}

fn handle_logind_lid_update(rt: &mut DrmRuntime, update: LogindLidUpdate, now: Instant) {
    let Some(transition) = record_logind_lid_update(&mut rt.dpms, update) else {
        return;
    };
    if !rt.session_active {
        debug!(
            ?update,
            ?transition,
            "recorded logind lid-state update while DRM session is inactive"
        );
        return;
    }
    apply_lid_state_transition(rt, transition, now);
}

pub(super) fn handle_lid_switch_toggle(rt: &mut DrmRuntime, lid_closed: bool, now: Instant) {
    let transition = rt
        .dpms
        .apply_lid_state(LidStateSource::LibinputFallback, lid_closed);
    if transition == LidStateTransition::Unchanged {
        debug!(
            lid_closed,
            logind_authoritative = rt.dpms.is_logind_lid_authoritative(),
            "ignoring libinput Switch::Lid toggle (superseded by logind or unchanged)"
        );
        return;
    }
    apply_lid_state_transition(rt, transition, now);
}

fn apply_lid_state_transition(rt: &mut DrmRuntime, transition: LidStateTransition, now: Instant) {
    match transition {
        LidStateTransition::Unchanged => {}
        LidStateTransition::Opened => handle_lid_opened(rt, now),
        LidStateTransition::SyncedClosed => handle_lid_synced_closed(rt, now),
        LidStateTransition::Closed => handle_lid_closed(rt, now),
    }
}

fn handle_lid_opened(rt: &mut DrmRuntime, now: Instant) {
    info!("laptop lid opened; waking sleeping DRM outputs");
    let woke = wake_drm_slots(rt, Some(InputWakeKind::LidOpen), None, now);
    if !woke {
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
            let _ = reprobe_outputs_and_record_wake(rt, now);
        }
    } else if rt.session_active {
        rt.state.notify_user_activity(now);
    }
    sync_core_dpms_mode(rt, DpmsMode::On);
    restore_clamshell_disabled_panels(rt);
    rt.mark_all_enabled_outputs_dirty();
}

pub(super) fn disable_internal_panels_for_clamshell(rt: &mut DrmRuntime) {
    let internal_outputs: Vec<(OutputId, String)> = rt
        .outputs
        .values()
        .filter(|slot| is_internal_connector(&slot.name))
        .map(|slot| (slot.output_id, slot.name.clone()))
        .collect();
    for (id, name) in internal_outputs {
        let Some(mut info) = rt.state.outputs.get(id).map(|m| m.info.clone()) else {
            continue;
        };
        if !info.enabled {
            continue;
        }
        let has_other_independent = rt
            .state
            .outputs
            .iter()
            .any(|m| m.id != id && m.is_independent());
        if !has_other_independent {
            continue;
        }
        info.enabled = false;
        match rt.state.reconfigure_output(id, info) {
            Ok(_) => {
                rt.clamshell_disabled_outputs.insert(name);
            }
            Err(err) => {
                warn!(output = %name, error = %err, "failed to disable internal panel for clamshell");
            }
        }
    }
}

pub(super) fn restore_clamshell_disabled_panels(rt: &mut DrmRuntime) {
    let to_restore = std::mem::take(&mut rt.clamshell_disabled_outputs);
    if to_restore.is_empty() {
        return;
    }
    for name in to_restore {
        let Some((id, mut info)) = rt
            .state
            .outputs
            .output_by_name(&name)
            .map(|m| (m.id, m.info.clone()))
        else {
            continue;
        };
        if info.enabled {
            continue;
        }
        info.enabled = true;
        if let Err(err) = rt.state.reconfigure_output(id, info) {
            warn!(output = %name, error = %err, "failed to re-enable clamshell-disabled internal panel");
            rt.clamshell_disabled_outputs.insert(name);
        }
    }
}

fn handle_lid_synced_closed(rt: &mut DrmRuntime, now: Instant) {
    let has_external = has_enabled_external_display(rt);
    if should_keep_internal_clamshell_off(true, rt.lock_policy.lid_close_action, has_external) {
        info!(
            configured = rt.lock_policy.lid_close_action.as_str(),
            has_external,
            "authoritative logind LidClosed=true synced; applying clamshell internal panel power-off"
        );
        if power_off_drm_slots(rt, true, None, now) {
            disable_internal_panels_for_clamshell(rt);
            rt.mark_all_enabled_outputs_dirty();
        }
    } else {
        debug!(
            configured = rt.lock_policy.lid_close_action.as_str(),
            has_external,
            "authoritative logind LidClosed=true synced without external clamshell target; preserving current power state"
        );
    }
}

fn handle_lid_closed(rt: &mut DrmRuntime, now: Instant) {
    let has_external = has_enabled_external_display(rt);
    let outcome = evaluate_lid_close_policy(rt.lock_policy.lid_close_action, has_external);
    info!(
        configured = rt.lock_policy.lid_close_action.as_str(),
        has_external,
        ?outcome,
        "laptop lid closed; applying lid-close power policy"
    );

    match outcome {
        LidCloseOutcome::DisableInternalPanel => {
            if power_off_drm_slots(rt, true, None, now) {
                disable_internal_panels_for_clamshell(rt);
            }
        }
        LidCloseOutcome::LockOnly => {
            lock_session_if_unlocked(rt);
            if power_off_drm_slots(rt, true, None, now) && has_external {
                disable_internal_panels_for_clamshell(rt);
            }
            if !rt.outputs.values().any(DrmOutputSlot::is_active) {
                sync_core_dpms_mode(rt, DpmsMode::Off);
            }
            rt.mark_all_enabled_outputs_dirty();
        }
        LidCloseOutcome::LockAndSuspend => {
            lock_session_if_unlocked(rt);
            let _ = power_off_drm_slots(rt, false, None, now);
            sync_core_dpms_mode(rt, DpmsMode::Off);
            if !rt.logind.suspend() {
                debug!("lid-close LockAndSuspend requested while LogindBridge is offline");
            }
        }
        LidCloseOutcome::Ignore => {}
    }
}

fn lock_session_if_unlocked(rt: &mut DrmRuntime) {
    if !rt.state.core.is_locked() {
        rt.state.dispatch(Action::LockSession);
    }
}

pub(super) fn sync_core_dpms_mode(rt: &mut DrmRuntime, mode: DpmsMode) {
    let want_on = matches!(mode, DpmsMode::On);
    if rt.state.core.is_dpms_on() == want_on {
        return;
    }
    rt.state.dispatch(Action::SetDpms(mode));
    let _ = rt.state.take_pending_dpms_apply();
    rt.last_core_dpms_on = rt.state.core.is_dpms_on();
}
