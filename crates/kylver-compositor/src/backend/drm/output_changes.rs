// SPDX-License-Identifier: MIT

use kylver_core::{OutputId, Size};
use kylver_gpu::{PanelId, TearingPolicy};
use tracing::{debug, info, warn};

use super::{
    cursor_sync::sync_all_hw_cursors,
    frame_callbacks::flush_overlay_frame_dones,
    gamma::sync_drm_gamma_and_night_light,
    hdr::{
        clear_slot_crtc_atomic, commit::rebuild_slot_swapchain_with_sdr_fallback,
        scanout_polarity_matches, validator::refresh_drm_validator_snapshot,
    },
    modes::{ModeMatchQuery, find_matching_drm_mode, mode_refresh_mhz},
    outputs_reconcile::{reconcile_drm_outputs, slot_is_hdr_capable},
    runtime::{DrmOutputSlot, DrmRuntime},
};
use crate::{dpms::OutputPowerState, monitors::PendingOutputChange};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DrmOutputDispatchSlot {
    pub(super) output_id: OutputId,
    pub(super) name: String,
    pub(super) has_crtc_slot: bool,
    pub(super) enabled: bool,
    pub(super) scale_120: u32,
    pub(super) transform: u8,
    pub(super) mirror_of: Option<OutputId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum DrmOutputChangeDispatchPlan {
    UnknownOutput,
    PromoteOverflow {
        output_id: OutputId,
    },
    KeepOverflowDisabled {
        output_id: OutputId,
    },
    UpdateSlot {
        output_id: OutputId,
        disable_crtc: bool,
        enable_crtc: bool,
        scale_120: u32,
        transform: u8,
        mirror_of: Option<OutputId>,
        tearing_policy: TearingPolicy,
    },
}

pub(super) fn plan_drm_output_change_dispatch(
    slots: &[DrmOutputDispatchSlot],
    change: &PendingOutputChange,
) -> DrmOutputChangeDispatchPlan {
    let Some(target) = slots.iter().find(|slot| slot.name == change.name) else {
        return DrmOutputChangeDispatchPlan::UnknownOutput;
    };
    if !target.has_crtc_slot {
        return if change.enabled {
            DrmOutputChangeDispatchPlan::PromoteOverflow {
                output_id: target.output_id,
            }
        } else {
            DrmOutputChangeDispatchPlan::KeepOverflowDisabled {
                output_id: target.output_id,
            }
        };
    }

    let resolved_mirror = change.mirror_of.as_deref().and_then(|mirror_name| {
        slots
            .iter()
            .find(|slot| slot.name == mirror_name && slot.output_id != target.output_id)
            .map(|slot| slot.output_id)
    });
    DrmOutputChangeDispatchPlan::UpdateSlot {
        output_id: target.output_id,
        disable_crtc: target.enabled && !change.enabled,
        enable_crtc: !target.enabled && change.enabled,
        scale_120: change.scale_120.clamp(60, 480),
        transform: change.transform % 4,
        mirror_of: if change.enabled {
            resolved_mirror
        } else {
            None
        },
        tearing_policy: change.tearing,
    }
}

pub(super) fn order_pending_output_changes(changes: &mut [PendingOutputChange]) {
    changes.sort_by_key(|change| change.enabled);
}

struct ResolvedSlotUpdate {
    target_id: OutputId,
    disable_crtc: bool,
    enable_crtc: bool,
    scale_120: u32,
    transform: u8,
    mirror_of: Option<OutputId>,
    tearing_policy: TearingPolicy,
}

#[derive(Default)]
struct SlotChangeOutcome {
    mode_switched: bool,
    actual_mode_info: Option<(u32, u32, u32)>,
    clear_overlay_cache: bool,
    pending_overlay_dones: Vec<(PanelId, u32, u32)>,
    disabled_vrr_capable: Option<bool>,
    hdr_active: Option<bool>,
    hdr_polarity_changed: bool,
    mode_rejected: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DrmApplyFailure {
    pub(super) output: OutputId,
    pub(super) message: String,
    pub(super) hdr_only: bool,
    pub(super) disable_output: bool,
}

fn slot_change_failure(
    output: OutputId,
    change: &PendingOutputChange,
    outcome: &SlotChangeOutcome,
) -> Option<DrmApplyFailure> {
    let hdr_missed = change.enabled && change.hdr && outcome.hdr_active == Some(false);
    let message = if outcome.mode_rejected {
        format!("Failed to switch display mode on {}", change.name)
    } else if hdr_missed {
        "HDR failed to initialize; reverted to SDR".to_owned()
    } else {
        return None;
    };
    Some(DrmApplyFailure {
        output,
        message,
        hdr_only: !outcome.mode_rejected,
        disable_output: false,
    })
}

pub(super) fn apply_drm_output_change(
    rt: &mut DrmRuntime,
    change: &PendingOutputChange,
) -> Result<(), DrmApplyFailure> {
    let dispatch_slots = collect_dispatch_slots(rt);
    let plan = plan_drm_output_change_dispatch(&dispatch_slots, change);
    let promoted = match plan {
        DrmOutputChangeDispatchPlan::PromoteOverflow { output_id } => Some(output_id),
        _ => None,
    };
    let Some(update) = resolve_slot_update(rt, change, plan) else {
        return promoted.map_or(Ok(()), |output| {
            Err(DrmApplyFailure {
                output,
                message: format!("No free display controller to enable {}", change.name),
                hdr_only: false,
                disable_output: true,
            })
        });
    };

    let outcome = if update.disable_crtc {
        apply_slot_disable(rt, change, &update)
    } else {
        apply_slot_enable_or_update(rt, change, &update)
    };

    let failure = slot_change_failure(update.target_id, change, &outcome);
    finalize_output_change(rt, change, &update, outcome);
    failure.map_or(Ok(()), Err)
}

fn collect_dispatch_slots(rt: &DrmRuntime) -> Vec<DrmOutputDispatchSlot> {
    rt.state
        .outputs
        .iter()
        .map(|managed| {
            let slot = rt.outputs.get(&managed.id);
            DrmOutputDispatchSlot {
                output_id: managed.id,
                name: managed.info.name.clone(),
                has_crtc_slot: slot.is_some(),
                enabled: slot.is_some_and(|s| s.enabled),
                scale_120: slot.map_or(managed.info.scale_120, |s| s.scale_120),
                transform: slot.map_or(managed.info.transform, |s| s.transform),
                mirror_of: slot.and_then(|s| s.mirror_of),
            }
        })
        .collect()
}

fn resolve_slot_update(
    rt: &mut DrmRuntime,
    change: &PendingOutputChange,
    plan: DrmOutputChangeDispatchPlan,
) -> Option<ResolvedSlotUpdate> {
    match plan {
        DrmOutputChangeDispatchPlan::UnknownOutput => {
            warn!(
                connector = %change.name,
                "ignoring PendingOutputChange for unknown DRM connector"
            );
            None
        }
        DrmOutputChangeDispatchPlan::KeepOverflowDisabled { output_id } => {
            debug!(
                ?output_id,
                connector = %change.name,
                "overflow DRM connector remains disabled"
            );
            None
        }
        DrmOutputChangeDispatchPlan::PromoteOverflow { output_id } => {
            promote_overflow_for_change(rt, output_id, change)
        }
        DrmOutputChangeDispatchPlan::UpdateSlot {
            output_id,
            disable_crtc,
            enable_crtc,
            scale_120,
            transform,
            mirror_of,
            tearing_policy,
        } => Some(ResolvedSlotUpdate {
            target_id: output_id,
            disable_crtc,
            enable_crtc,
            scale_120,
            transform,
            mirror_of,
            tearing_policy,
        }),
    }
}

fn promote_overflow_for_change(
    rt: &mut DrmRuntime,
    output_id: OutputId,
    change: &PendingOutputChange,
) -> Option<ResolvedSlotUpdate> {
    info!(
        ?output_id,
        connector = %change.name,
        "attempting CRTC reconciliation to enable CRTC-starved DRM output"
    );
    reconcile_drm_outputs(rt, false);
    if !rt.outputs.contains_key(&output_id) {
        warn!(
            ?output_id,
            connector = %change.name,
            "no free CRTC available to enable overflow DRM connector; keeping disabled"
        );
        return None;
    }
    let mirror_of = rt.state.outputs.get(output_id).and_then(|m| m.mirror_of);
    Some(ResolvedSlotUpdate {
        target_id: output_id,
        disable_crtc: false,
        enable_crtc: true,
        scale_120: change.scale_120.clamp(60, 480),
        transform: change.transform % 4,
        mirror_of,
        tearing_policy: change.tearing,
    })
}

fn reset_slot_hardware_for_disable(
    drm: &smithay::backend::drm::DrmDevice,
    slot: &mut DrmOutputSlot,
    vrr_mode: kylver_protocol::ipc::VrrMode,
) {
    slot.hw_cursor.release();
    slot.ctm.reset(drm, slot.crtc);
    slot.gamma.reset(drm, slot.crtc);
    slot.content_type.reset(drm, slot.connector);
    clear_slot_crtc_atomic(drm, slot, true);
    slot.vrr.set_mode(vrr_mode);
    slot.vrr.reset_committed_state();
}

fn apply_slot_disable(
    rt: &mut DrmRuntime,
    change: &PendingOutputChange,
    update: &ResolvedSlotUpdate,
) -> SlotChangeOutcome {
    let mut outcome = SlotChangeOutcome::default();
    let Some(slot) = rt.outputs.get_mut(&update.target_id) else {
        return outcome;
    };
    let Some(gpu) = rt
        .gpus
        .get(&slot.gpu_node)
        .and_then(super::gpu_state::DrmGpuSlot::active)
    else {
        return outcome;
    };
    reset_slot_hardware_for_disable(&gpu.drm, slot, change.vrr);
    outcome.disabled_vrr_capable = Some(slot.vrr.is_capable());
    outcome.hdr_active = Some(false);
    slot.hdr_enabled = change.hdr;
    rt.scene.clear_hdr_scene_ring(&mut slot.hdr_scene_target);
    rt.scene.evict_output_hdr_lut(slot.output_id.0);
    slot.hdr_needs_modeset_commit = false;
    slot.sync_sdr_pending_mode = None;
    slot.deferred_hdr_mode_sync = None;
    slot.scanout_swapchain.clear();
    super::runtime::retire_slot_presented_frames(
        slot,
        &rt.loop_handle,
        &mut rt.pending_release_syncs,
    );
    slot.vblank_pending = false;
    slot.scheduler.reset_vblank_phase();
    slot.busy_retry_at = None;
    slot.active_overlay_planes.clear();
    outcome
        .pending_overlay_dones
        .append(&mut slot.pending_overlay_frame_dones);
    slot.last_frame_direct_scanout = false;
    slot.clear_async_flip_state();
    slot.last_direct_scanout_format = None;
    slot.rejected_async_flip_formats.clear();
    slot.rejected_capture_tap_formats.clear();
    slot.tearing_policy = update.tearing_policy;
    slot.backdrop_blur.invalidate();
    rt.scene.evict_output_backdrops(slot.output_id.0);
    let _ = slot
        .dpms_prop
        .set_power(&gpu.drm, slot.connector, OutputPowerState::Off);
    slot.enabled = false;
    slot.dpms_off = false;
    slot.session_lock_frame_pending = false;
    slot.mirror_of = None;
    slot.needs_redraw = false;
    slot.primary_plane_has_damage_clips = false;
    slot.damage_tracker.invalidate_full();
    slot.last_night_light_sync = None;
    rt.dpms.unregister_output(&slot.name);
    outcome.clear_overlay_cache = true;
    info!(
        output_id = ?update.target_id,
        connector = %slot.name,
        crtc = ?slot.crtc,
        "disabled DRM output slot"
    );
    rt.state.clear_output_vblank(update.target_id);
    outcome
}

fn resolve_slot_hdr_flags(
    slot: &DrmOutputSlot,
    gpu: &super::gpu_state::ActiveDrmGpu,
    vulkan: (&[kylver_gpu::DrmFormatModifier], bool),
    req: (bool, bool, bool),
) -> (bool, bool, bool) {
    let (vulkan_modifiers, supports_dmabuf_export) = vulkan;
    let (is_primary_gpu, requested_hdr, force_hdr_capable) = req;
    let can_hdr = is_primary_gpu
        && gpu.gbm.is_some()
        && slot_is_hdr_capable(
            slot,
            gpu.drm.is_atomic(),
            supports_dmabuf_export,
            vulkan_modifiers,
            force_hdr_capable,
        );
    let next_hdr = requested_hdr && can_hdr;
    let polarity_mismatch =
        gpu.gbm.is_some() && !scanout_polarity_matches(slot.scanout_config.fourcc, next_hdr);
    (next_hdr, slot.hdr_enabled != next_hdr, polarity_mismatch)
}

fn slot_force_hdr_capable(rt: &DrmRuntime, target_id: OutputId, name: &str) -> bool {
    let serial = rt
        .state
        .outputs
        .get(target_id)
        .and_then(|m| (!m.info.serial.trim().is_empty()).then_some(m.info.serial.as_str()));
    rt.state
        .hdr_store
        .output_config_for(name, serial)
        .is_some_and(|c| c.force_hdr_capable)
}

fn slot_actual_mode_info(slot: &DrmOutputSlot, fallback_refresh_mhz: u32) -> (u32, u32, u32) {
    let (phys_w, phys_h) = slot.current_mode.size();
    let actual_refresh = u32::try_from(mode_refresh_mhz(&slot.current_mode).max(1_000))
        .unwrap_or(fallback_refresh_mhz);
    (u32::from(phys_w), u32::from(phys_h), actual_refresh)
}

fn apply_slot_enable_or_update(
    rt: &mut DrmRuntime,
    change: &PendingOutputChange,
    update: &ResolvedSlotUpdate,
) -> SlotChangeOutcome {
    let mut outcome = SlotChangeOutcome::default();
    let force_hdr_capable = slot_force_hdr_capable(rt, update.target_id, &change.name);
    let vulkan_modifiers = rt.panel_host.context().drm_format_modifiers().to_vec();
    let supports_dmabuf_export = rt.panel_host.context().supports_dmabuf_export();
    let primary_node = rt.primary_node;
    let Some(slot) = rt.outputs.get_mut(&update.target_id) else {
        return outcome;
    };
    let Some(gpu) = rt
        .gpus
        .get(&slot.gpu_node)
        .and_then(super::gpu_state::DrmGpuSlot::active)
    else {
        return outcome;
    };
    if update.enable_crtc {
        enable_slot_for_change(
            &gpu.drm,
            &mut rt.dpms,
            slot,
            &rt.loop_handle,
            &mut rt.pending_release_syncs,
        );
    }
    let prev_hdr = slot.hdr_enabled;
    let (next_hdr, hdr_toggled, polarity_mismatch) = resolve_slot_hdr_flags(
        slot,
        gpu,
        (&vulkan_modifiers, supports_dmabuf_export),
        (slot.gpu_node == primary_node, change.hdr, force_hdr_capable),
    );
    match switch_slot_mode_for_change(slot, update.target_id, change, (prev_hdr, next_hdr)) {
        Ok(switched) => outcome.mode_switched = switched,
        Err(()) => outcome.mode_rejected = true,
    }
    let effective_hdr = update_slot_hdr_polarity(
        slot,
        &mut rt.scene,
        gpu.gbm.as_ref(),
        (&vulkan_modifiers, supports_dmabuf_export),
        (prev_hdr, next_hdr, polarity_mismatch, update.enable_crtc),
    );
    outcome.hdr_active = Some(effective_hdr);
    outcome.hdr_polarity_changed = prev_hdr != effective_hdr;
    let actual_mode = slot_actual_mode_info(slot, change.refresh_mhz);
    outcome.actual_mode_info = Some(actual_mode);
    let new_phys_size = Size::new(actual_mode.0 as i32, actual_mode.1 as i32);
    let needs_modeset_reset = outcome.mode_switched
        || slot.physical_size != new_phys_size
        || update.enable_crtc
        || hdr_toggled
        || polarity_mismatch;
    let scale_or_transform_changed =
        slot.scale_120 != update.scale_120 || slot.transform != update.transform;
    apply_slot_metadata_update(slot, change, update);
    let frame_policy = if !update.enable_crtc {
        ModesetFramePolicy::PreserveInFlightVBlank
    } else {
        ModesetFramePolicy::RetirePresented {
            loop_handle: &rt.loop_handle,
            pending_release_syncs: &mut rt.pending_release_syncs,
        }
    };
    outcome.clear_overlay_cache = refresh_slot_buffers_for_change(
        slot,
        &mut rt.scene,
        &mut outcome.pending_overlay_dones,
        (
            new_phys_size,
            needs_modeset_reset,
            scale_or_transform_changed,
        ),
        frame_policy,
    );
    slot.last_night_light_sync = None;
    if slot.is_active() {
        slot.needs_redraw = true;
    }
    outcome
}

fn update_slot_hdr_polarity(
    slot: &mut DrmOutputSlot,
    scene: &mut crate::backend::scene::StageBSceneHost,
    gbm: Option<&smithay::backend::allocator::gbm::GbmDevice<smithay::backend::drm::DrmDeviceFd>>,
    vulkan: (&[kylver_gpu::DrmFormatModifier], bool),
    flags: (bool, bool, bool, bool),
) -> bool {
    let (vulkan_modifiers, supports_dmabuf_export) = vulkan;
    let (prev_hdr, next_hdr, format_polarity_mismatch, enable_crtc) = flags;
    slot.hdr_enabled = next_hdr;
    if prev_hdr != next_hdr || format_polarity_mismatch {
        let effective_hdr = rebuild_slot_swapchain_with_sdr_fallback(
            slot,
            gbm,
            vulkan_modifiers,
            supports_dmabuf_export,
            next_hdr,
        );
        slot.hdr_enabled = effective_hdr;
        if !effective_hdr {
            scene.clear_hdr_scene_ring(&mut slot.hdr_scene_target);
        }
        slot.hdr_needs_modeset_commit = true;
        return effective_hdr;
    }
    if enable_crtc && slot.hdr_enabled {
        slot.hdr_needs_modeset_commit = true;
    }
    slot.hdr_enabled
}

fn refresh_slot_buffers_for_change(
    slot: &mut DrmOutputSlot,
    scene: &mut crate::backend::scene::StageBSceneHost,
    pending_overlay_dones: &mut Vec<(PanelId, u32, u32)>,
    change_flags: (Size, bool, bool),
    frame_policy: ModesetFramePolicy<'_>,
) -> bool {
    let (new_phys_size, needs_modeset_reset, scale_or_transform_changed) = change_flags;
    if needs_modeset_reset {
        reset_slot_buffers_after_modeset(
            slot,
            new_phys_size,
            scene,
            pending_overlay_dones,
            frame_policy,
        );
        return true;
    }
    if scale_or_transform_changed {
        invalidate_slot_scaled_caches(slot, scene);
    }
    false
}

fn invalidate_slot_scaled_caches(
    slot: &mut DrmOutputSlot,
    scene: &mut crate::backend::scene::StageBSceneHost,
) {
    slot.backdrop_blur.invalidate();
    scene.evict_output_backdrops(slot.output_id.0);
    slot.damage_tracker.invalidate_full();
}

fn enable_slot_for_change(
    drm: &smithay::backend::drm::DrmDevice,
    dpms: &mut crate::dpms::DpmsController,
    slot: &mut DrmOutputSlot,
    loop_handle: &smithay::reexports::calloop::LoopHandle<'static, DrmRuntime>,
    pending_release_syncs: &mut crate::syncobj::PendingReleaseSyncQueue,
) {
    let _ = slot
        .dpms_prop
        .set_power(drm, slot.connector, OutputPowerState::On);
    slot.enabled = true;
    slot.dpms_off = false;
    slot.session_lock_frame_pending = false;
    slot.hw_cursor.reinitialize();
    slot.first_frame = true;
    slot.vblank_pending = false;
    slot.scheduler.reset_vblank_phase();
    slot.vrr.reset_committed_state();
    slot.clear_async_flip_state();
    slot.busy_retry_at = None;
    super::runtime::retire_slot_presented_frames(slot, loop_handle, pending_release_syncs);
    dpms.register_output(&slot.name, OutputPowerState::On);
}

fn switch_slot_mode_for_change(
    slot: &mut DrmOutputSlot,
    target_id: OutputId,
    change: &PendingOutputChange,
    hdr_transition: (bool, bool),
) -> Result<bool, ()> {
    let (prev_hdr, next_hdr) = hdr_transition;
    let query = ModeMatchQuery {
        width: change.width,
        height: change.height,
        refresh_mhz: Some(change.refresh_mhz),
    };
    let target_mode = match find_matching_drm_mode(&slot.available_modes, query) {
        Some(m) => m,
        None => {
            warn!(
                output_id = ?target_id,
                connector = %slot.name,
                width = change.width,
                height = change.height,
                refresh_mhz = change.refresh_mhz,
                "requested DRM mode unavailable; keeping current mode"
            );
            slot.current_mode
        }
    };
    let mode_differs = target_mode != slot.current_mode;
    let pending_differs = slot
        .drm_surface
        .as_ref()
        .is_some_and(|s| s.pending_mode() != target_mode);

    match (prev_hdr, next_hdr) {
        (false, true) => {
            slot.sync_sdr_pending_mode = None;
            slot.hdr_needs_modeset_commit = true;
            if let Some(surface) = slot.drm_surface.as_ref() {
                let _ = surface.use_vrr(false);
                if mode_differs || pending_differs {
                    if surface.use_mode(target_mode).is_err() {
                        // Retry SDR reset + `use_mode` strictly at `!slot.vblank_pending` in
                        // `pre_commit_hdr_sdr_sync_and_escape`.
                        slot.deferred_hdr_mode_sync = Some(target_mode);
                    } else {
                        slot.deferred_hdr_mode_sync = None;
                    }
                } else {
                    slot.deferred_hdr_mode_sync = None;
                }
            }
            slot.current_mode = target_mode;
            Ok(mode_differs)
        }
        (true, false) => {
            if let Some(surface) = slot.drm_surface.as_ref() {
                let _ = surface.use_vrr(false);
            }
            slot.deferred_hdr_mode_sync = None;
            slot.sync_sdr_pending_mode = Some(target_mode);
            slot.hdr_needs_modeset_commit = true;
            slot.current_mode = target_mode;
            Ok(mode_differs)
        }
        (true, true) => {
            if !mode_differs && !pending_differs {
                slot.deferred_hdr_mode_sync = None;
                return Ok(false);
            }
            slot.hdr_needs_modeset_commit = true;
            if let Some(surface) = slot.drm_surface.as_ref() {
                let _ = surface.use_vrr(false);
                if surface.use_mode(target_mode).is_err() {
                    slot.deferred_hdr_mode_sync = Some(target_mode);
                } else {
                    slot.deferred_hdr_mode_sync = None;
                }
            }
            slot.current_mode = target_mode;
            Ok(true)
        }
        (false, false) => {
            if !mode_differs {
                return Ok(false);
            }
            let Some(surface) = slot.drm_surface.as_ref() else {
                return Ok(false);
            };
            match surface.use_mode(target_mode) {
                Ok(()) => {
                    slot.current_mode = target_mode;
                    Ok(true)
                }
                Err(err) => {
                    warn!(
                        output_id = ?target_id,
                        connector = %slot.name,
                        error = %err,
                        "failed to switch DRM display mode; keeping current mode"
                    );
                    Err(())
                }
            }
        }
    }
}

fn apply_slot_metadata_update(
    slot: &mut DrmOutputSlot,
    change: &PendingOutputChange,
    update: &ResolvedSlotUpdate,
) {
    if slot.tearing_policy != update.tearing_policy {
        slot.tearing_policy = update.tearing_policy;
        slot.rejected_async_flip_formats.clear();
    }
    slot.scale_120 = update.scale_120;
    slot.transform = update.transform;
    slot.mirror_of = update.mirror_of;
    slot.vrr.set_mode(change.vrr);
    slot.last_frame_direct_scanout = false;
    slot.clear_async_flip_state();
    slot.last_direct_scanout_format = None;
}

pub(super) enum ModesetFramePolicy<'a> {
    PreserveInFlightVBlank,
    RetirePresented {
        loop_handle: &'a smithay::reexports::calloop::LoopHandle<'static, DrmRuntime>,
        pending_release_syncs: &'a mut crate::syncobj::PendingReleaseSyncQueue,
    },
}

pub(super) fn reset_slot_buffers_after_modeset(
    slot: &mut DrmOutputSlot,
    new_phys_size: Size,
    scene: &mut crate::backend::scene::StageBSceneHost,
    pending_overlay_dones: &mut Vec<(PanelId, u32, u32)>,
    frame_policy: ModesetFramePolicy<'_>,
) {
    let actual_w = u32::try_from(new_phys_size.width.max(1)).unwrap_or(1);
    let actual_h = u32::try_from(new_phys_size.height.max(1)).unwrap_or(1);
    slot.physical_size = new_phys_size;
    if let Some(swapchain) = slot.gbm_swapchain.as_mut() {
        swapchain.resize(actual_w, actual_h);
        swapchain.reset_buffers();
        slot.cross_gpu.mark_scanout_swapchain_reset();
    }
    slot.scanout_swapchain.clear();
    slot.cpu_dumb_ring.clear();
    slot.backdrop_blur.invalidate();
    scene.evict_output_backdrops(slot.output_id.0);
    slot.damage_tracker.invalidate_full();
    slot.primary_plane_has_damage_clips = false;
    match frame_policy {
        ModesetFramePolicy::PreserveInFlightVBlank => {
            // Keep currently attached cursor dumb buffers alive until the upcoming atomic modeset
            // detaches the cursor plane so we never trigger `DRM_IOCTL_MODE_RMFB` on a live plane FB
            // while an in-flight flip or modeset is pending.
            slot.hw_cursor.invalidate_for_live_modeset();
        }
        ModesetFramePolicy::RetirePresented {
            loop_handle,
            pending_release_syncs,
        } => {
            slot.hw_cursor.reinitialize();
            super::runtime::retire_slot_presented_frames(slot, loop_handle, pending_release_syncs);
            pending_overlay_dones.append(&mut slot.pending_overlay_frame_dones);
            slot.vblank_pending = false;
            slot.scheduler.reset_vblank_phase();
        }
    }
    slot.vrr.reset_committed_state();
    slot.last_night_light_sync = None;
    slot.session_lock_frame_pending = false;
    slot.busy_retry_at = None;
    slot.first_frame = true;
    slot.rejected_async_flip_formats.clear();
    slot.rejected_capture_tap_formats.clear();
}

fn clear_output_gpu_overlay_cache(rt: &mut DrmRuntime, target_id: OutputId) {
    let Some(gpu_node) = rt.outputs.get(&target_id).map(|s| s.gpu_node) else {
        return;
    };
    if let Some(gpu) = rt.gpu_active_mut(gpu_node) {
        gpu.overlay_fb_cache.clear();
    }
}

fn finalize_output_change(
    rt: &mut DrmRuntime,
    change: &PendingOutputChange,
    update: &ResolvedSlotUpdate,
    outcome: SlotChangeOutcome,
) {
    if let Some(capable) = outcome.disabled_vrr_capable {
        let _ = rt
            .state
            .set_output_vrr_state(update.target_id, capable, false);
    }
    if let Some(hdr_active) = outcome.hdr_active {
        rt.state.set_output_hdr_active(update.target_id, hdr_active);
    }
    sync_output_calibration_after_change(rt, update, &outcome);
    flush_overlay_frame_dones(&rt.state, outcome.pending_overlay_dones);
    if update.enable_crtc {
        let _ = rt.state.set_output_powered_for_lock(update.target_id, true);
    }
    if outcome.clear_overlay_cache {
        clear_output_gpu_overlay_cache(rt, update.target_id);
    }
    if let Some(actual_mode) = outcome.actual_mode_info {
        reconcile_actual_mode_in_registry(rt, update.target_id, &change.name, actual_mode);
    }
    sync_slot_mirrors_from_registry(rt);
    refresh_drm_validator_snapshot(rt);

    rt.state.pointer_location = rt.state.clamp_pointer(rt.state.pointer_location);
    rt.state.sync_cursor_output_membership();
    sync_all_hw_cursors(rt);
    sync_drm_gamma_and_night_light(rt);
    let scale = f64::from(update.scale_120) / 120.0;
    info!(
        output_id = ?update.target_id,
        connector = %change.name,
        enabled = change.enabled,
        scale,
        transform = update.transform,
        mode_switched = outcome.mode_switched,
        "applied live DRM monitor settings"
    );
}

fn sync_output_calibration_after_change(
    rt: &mut DrmRuntime,
    update: &ResolvedSlotUpdate,
    outcome: &SlotChangeOutcome,
) {
    if !outcome.hdr_polarity_changed {
        return;
    }
    if let Some(mut info) = rt
        .state
        .outputs
        .get(update.target_id)
        .map(|m| m.info.clone())
    {
        if let Some(hdr_active) = outcome.hdr_active {
            info.hdr_enabled = hdr_active;
        }
        let _ = rt
            .state
            .reload_output_calibration_with_primaries(update.target_id, &info);
    }
}

fn reconcile_actual_mode_in_registry(
    rt: &mut DrmRuntime,
    target_id: OutputId,
    connector_name: &str,
    actual_mode: (u32, u32, u32),
) {
    let (actual_w, actual_h, actual_refresh) = actual_mode;
    let Some(current_info) = rt.state.outputs.get(target_id).map(|m| m.info.clone()) else {
        return;
    };
    let differs = current_info.width != actual_w
        || current_info.height != actual_h
        || current_info.refresh_mhz != actual_refresh;
    if !differs {
        return;
    }
    let mut reconciled = current_info;
    reconciled.width = actual_w;
    reconciled.height = actual_h;
    reconciled.refresh_mhz = actual_refresh;
    if let Err(err) = rt.state.normalize_display_mode(target_id, reconciled) {
        warn!(
            output_id = ?target_id,
            connector = %connector_name,
            error = %err,
            "failed to reconcile actual DRM mode with OutputRegistry"
        );
    }
}

fn sync_slot_mirrors_from_registry(rt: &mut DrmRuntime) {
    // Keep every slot's `mirror_of` consistent with `OutputRegistry` (e.g. if disabling the target
    // automatically unmirrored a sibling output).
    let mut unmirrored_hdr_ids: Vec<(OutputId, bool)> = Vec::new();
    for (&slot_id, slot) in &mut rt.outputs {
        let registry_mirror = rt.state.outputs.get(slot_id).and_then(|m| m.mirror_of);
        if slot.mirror_of != registry_mirror {
            let was_mirror = slot.mirror_of.is_some();
            slot.mirror_of = registry_mirror;
            slot.damage_tracker.invalidate_full();
            if was_mirror && registry_mirror.is_none() && slot.hdr_enabled {
                unmirrored_hdr_ids.push((slot_id, slot.hdr_enabled));
            }
            if slot.is_active() {
                slot.needs_redraw = true;
            }
        }
    }
    for (slot_id, hdr_enabled) in unmirrored_hdr_ids {
        rt.state.set_output_hdr_active(slot_id, hdr_enabled);
    }
}
