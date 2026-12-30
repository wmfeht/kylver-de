// SPDX-License-Identifier: MIT

use std::time::Instant;

use kylver_core::Size;
use kylver_tokens::hdr::OutputBpc;
use smithay::{
    backend::{
        allocator::{
            Swapchain,
            gbm::{GbmAllocator, GbmBufferFlags},
        },
        drm::PlaneState,
    },
    reexports::drm::control::{
        AtomicCommitFlags, Device as ControlDevice, atomic::AtomicModeReq, crtc, framebuffer,
        property,
    },
    utils::Transform,
};
use tracing::{debug, warn};

use super::{
    CrtcAtomicProps, HDR_OUTPUT_METADATA_LEN, PlaneAtomicProps, ScopedPropertyBlob,
    clear_slot_crtc_atomic, is_io_error_busy, is_io_error_inactive,
    overlay_planes_attached_to_crtc, validator::compute_slot_hdr_metadata_config,
};
use crate::backend::drm::{
    formats::{log_selected_scanout_config, negotiate_scanout_format_for_hdr},
    runtime::{DrmOutputSlot, DrmRuntime, KmsErrorEscalationState},
    vrr::{DrmVrrController, PreparedVrrCommit},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::backend::drm) enum HdrPlaneCommitError {
    Busy,
    Inactive,
    Failed(String),
}

impl std::fmt::Display for HdrPlaneCommitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Busy => f.write_str("DRM atomic commit returned EBUSY"),
            Self::Inactive => f.write_str("DRM device inactive or permission denied"),
            Self::Failed(msg) => f.write_str(msg),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(in crate::backend::drm) struct UnifiedModesetCommitParams {
    pub(in crate::backend::drm) fb: framebuffer::Handle,
    pub(in crate::backend::drm) output_size: (u32, u32),
    pub(in crate::backend::drm) primary_transform: Transform,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::backend::drm) struct UnifiedModesetOutcome {
    pub(in crate::backend::drm) rearmed_recovery: bool,
    pub(in crate::backend::drm) cursor_failed: bool,
}

pub(in crate::backend::drm) enum UnifiedModesetError {
    Detached,
    Busy,
    Inactive,
    Failed(String),
}

fn recreate_wedged_surface(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
) -> Result<(), smithay::backend::drm::DrmError> {
    let Some(gpu) = rt.gpu_active_mut(slot.gpu_node) else {
        return Err(smithay::backend::drm::DrmError::DeviceInactive);
    };
    clear_slot_crtc_atomic(&gpu.drm, slot, false);
    slot.drm_surface = None;
    let surface = gpu
        .drm
        .create_surface(slot.crtc, slot.current_mode, &[slot.connector])?;
    slot.drm_surface = Some(surface);
    Ok(())
}

fn slot_needs_hdr_sdr_sync(slot: &DrmOutputSlot) -> bool {
    slot.deferred_hdr_mode_sync.is_some()
        || (slot.hdr_enabled
            && slot
                .drm_surface
                .as_ref()
                .is_some_and(|s| s.vrr_enabled() || s.pending_mode() != slot.current_mode))
}

fn slot_surface_is_wedged(slot: &DrmOutputSlot) -> bool {
    slot.drm_surface
        .as_ref()
        .is_some_and(|s| s.pending_mode() != slot.current_mode || s.vrr_enabled())
}

fn sync_surface_to_target_mode(
    slot: &DrmOutputSlot,
    sync_mode: smithay::reexports::drm::control::Mode,
) {
    let Some(surface) = slot.drm_surface.as_ref() else {
        return;
    };
    let _ = surface.use_vrr(false);
    if surface.pending_mode() != sync_mode {
        let _ = surface.use_mode(sync_mode);
    }
    if surface.vrr_enabled() {
        let _ = surface.use_vrr(false);
    }
}

pub(super) fn pre_commit_hdr_sdr_sync_and_escape(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
) -> bool {
    if !slot_needs_hdr_sdr_sync(slot) {
        return slot.drm_surface.is_some();
    }
    let Some(gpu) = rt.gpu_active(slot.gpu_node) else {
        return false;
    };
    slot.hdr.reset(&gpu.drm, slot.connector);
    let sync_mode = slot
        .deferred_hdr_mode_sync
        .take()
        .unwrap_or(slot.current_mode);
    sync_surface_to_target_mode(slot, sync_mode);
    if !slot_surface_is_wedged(slot) {
        return true;
    }
    match recreate_wedged_surface(rt, slot) {
        Ok(()) => true,
        Err(err) => {
            warn!(
                output_id = ?slot.output_id,
                connector = %slot.name,
                error = %err,
                "failed to recreate DrmSurface in pre-commit HDR escape hatch"
            );
            slot.discard_pending_feedbacks();
            false
        }
    }
}

fn map_modeset_commit_error(err: std::io::Error) -> UnifiedModesetError {
    if is_io_error_busy(&err) {
        UnifiedModesetError::Busy
    } else if is_io_error_inactive(&err) {
        UnifiedModesetError::Inactive
    } else {
        UnifiedModesetError::Failed(format!("unified atomic modeset commit failed: {err}"))
    }
}

struct ModesetPlanesParams<'a> {
    surface_plane: smithay::reexports::drm::control::plane::Handle,
    commit: UnifiedModesetCommitParams,
    attached_overlays: &'a [smithay::reexports::drm::control::plane::Handle],
}

fn attach_modeset_planes(
    drm: &impl ControlDevice,
    req: &mut AtomicModeReq,
    slot: &DrmOutputSlot,
    planes: ModesetPlanesParams<'_>,
) {
    PlaneAtomicProps::probe(drm, planes.surface_plane).add_fullscreen_fb(
        req,
        planes.surface_plane,
        slot.crtc,
        planes.commit.fb,
        planes.commit.output_size,
        planes.commit.primary_transform,
        Some(property::Value::Blob(0)),
        None,
    );
    // Explicitly detach cursor and CRTC-attached overlays on both HDR ON and HDR OFF modesets.
    if let Some(cursor_plane) = slot.hw_cursor.cursor_plane() {
        PlaneAtomicProps::probe(drm, cursor_plane).add_detach(req, cursor_plane);
    }
    for &overlay in planes.attached_overlays {
        PlaneAtomicProps::probe(drm, overlay).add_detach(req, overlay);
    }
}

pub(in crate::backend::drm) fn submit_unified_modeset_commit(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    params: UnifiedModesetCommitParams,
) -> Result<UnifiedModesetOutcome, UnifiedModesetError> {
    if !pre_commit_hdr_sdr_sync_and_escape(rt, slot) {
        return Err(UnifiedModesetError::Detached);
    }
    let surface_plane = slot
        .drm_surface
        .as_ref()
        .map(|s| s.plane())
        .ok_or(UnifiedModesetError::Detached)?;
    let (output_bpc, metadata_bytes) =
        compute_slot_hdr_metadata_config(rt, slot.output_id, &slot.name, &slot.edid_hdr_caps);
    let gpu = rt
        .gpu_active(slot.gpu_node)
        .ok_or(UnifiedModesetError::Detached)?;

    let attached_overlays =
        overlay_planes_attached_to_crtc(&gpu.drm, &slot.overlay_plane_handles, slot.crtc);
    if let Some(surface) = slot.drm_surface.as_ref() {
        for &overlay in &attached_overlays {
            let _ = surface.clear_plane(overlay);
        }
    }
    let mode_blob = ScopedPropertyBlob::create(&gpu.drm, &slot.current_mode)
        .map_err(|err| UnifiedModesetError::Failed(format!("MODE_ID blob failed: {err}")))?;
    let owned_meta = slot
        .hdr_enabled
        .then(|| create_hdr_metadata_blob(&gpu.drm, &metadata_bytes).map(|id| (id, metadata_bytes)))
        .transpose()?;
    let crtc_props = CrtcAtomicProps::probe(&gpu.drm, slot.crtc);
    let mut req = AtomicModeReq::new();
    add_modeset_crtc_and_connector_props(
        &mut req,
        slot,
        crtc_props,
        (mode_blob.value(), output_bpc, owned_meta.map(|(id, _)| id)),
    );
    attach_modeset_planes(
        &gpu.drm,
        &mut req,
        slot,
        ModesetPlanesParams {
            surface_plane,
            commit: params,
            attached_overlays: &attached_overlays,
        },
    );

    let commit_res = gpu.drm.atomic_commit(
        AtomicCommitFlags::PAGE_FLIP_EVENT | AtomicCommitFlags::ALLOW_MODESET,
        req,
    );
    drop(mode_blob);
    if let Err(err) = commit_res {
        if let Some((blob_id, _)) = owned_meta {
            let _ = gpu.drm.destroy_property_blob(blob_id);
        }
        return Err(map_modeset_commit_error(err));
    }
    Ok(finalize_unified_modeset_commit(
        rt, slot, crtc_props, owned_meta,
    ))
}

fn add_modeset_crtc_and_connector_props(
    req: &mut AtomicModeReq,
    slot: &DrmOutputSlot,
    crtc_props: CrtcAtomicProps,
    blobs: (property::Value<'static>, OutputBpc, Option<u64>),
) {
    let (mode_blob, output_bpc, hdr_meta_blob) = blobs;
    if let Some(prop) = crtc_props.active {
        req.add_property(slot.crtc, prop, property::Value::Boolean(true));
    }
    if let Some(prop) = crtc_props.mode_id {
        req.add_property(slot.crtc, prop, mode_blob);
    }
    if let Some(prop) = crtc_props.vrr_enabled {
        req.add_property(slot.crtc, prop, property::Value::Boolean(false));
    }
    if slot.hdr_enabled {
        crtc_props.add_clear_color_luts(req, slot.crtc);
    }
    if let Some(conn_crtc_prop) = slot.hdr.props().crtc_id_prop {
        req.add_property(
            slot.connector,
            conn_crtc_prop,
            property::Value::CRTC(Some(slot.crtc)),
        );
    }
    if slot.hdr_enabled {
        let meta_id = hdr_meta_blob.unwrap_or(0);
        slot.hdr
            .props()
            .add_enable_props(req, slot.connector, output_bpc, meta_id);
    } else if slot.hdr.has_any_prop() {
        slot.hdr.props().add_reset_props(req, slot.connector);
    }
}

fn apply_modeset_hdr_metadata_and_color(
    drm: &impl ControlDevice,
    slot: &mut DrmOutputSlot,
    crtc_props: CrtcAtomicProps,
    owned_meta: Option<(u64, [u8; HDR_OUTPUT_METADATA_LEN])>,
) {
    match owned_meta {
        Some((blob_id, metadata_bytes)) => {
            slot.hdr
                .replace_active_metadata_blob(drm, blob_id, metadata_bytes);
        }
        None => slot.hdr.destroy_active_blob(drm),
    }
    if slot.hdr_enabled {
        if crtc_props.ctm.is_some() {
            slot.ctm.mark_cleared_atomically(drm);
        }
        if crtc_props.gamma_lut.is_some() {
            slot.gamma.mark_cleared_atomically(drm, slot.crtc);
        }
    }
}

fn finalize_unified_modeset_commit(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    crtc_props: CrtcAtomicProps,
    owned_meta: Option<(u64, [u8; HDR_OUTPUT_METADATA_LEN])>,
) -> UnifiedModesetOutcome {
    if let Some(gpu) = rt.gpu_active(slot.gpu_node) {
        apply_modeset_hdr_metadata_and_color(&gpu.drm, slot, crtc_props, owned_meta);
    }
    if let Some(surface) = slot.drm_surface.as_ref() {
        let _ = surface.reset_state();
    }

    let rearmed_recovery = if !slot.hdr_enabled {
        post_commit_hdr_to_sdr_convergence(rt, slot)
    } else {
        false
    };

    slot.vrr.reset_committed_state();
    slot.vrr.mark_committed(false);
    slot.hw_cursor.mark_atomic_cursor_detached();
    UnifiedModesetOutcome {
        rearmed_recovery,
        cursor_failed: slot.hw_cursor.is_active(),
    }
}

fn create_hdr_metadata_blob(
    drm: &impl ControlDevice,
    bytes: &[u8; HDR_OUTPUT_METADATA_LEN],
) -> Result<u64, UnifiedModesetError> {
    let val = drm
        .create_property_blob(bytes)
        .map_err(|err| UnifiedModesetError::Failed(format!("HDR metadata blob failed: {err}")))?;
    val.as_blob().ok_or_else(|| {
        UnifiedModesetError::Failed(
            "HDR metadata create_property_blob returned non-blob".to_owned(),
        )
    })
}

fn post_commit_hdr_to_sdr_convergence(rt: &mut DrmRuntime, slot: &mut DrmOutputSlot) -> bool {
    if let Some(surface) = slot.drm_surface.as_ref() {
        if surface.vrr_enabled() {
            let _ = surface.use_vrr(false);
        }
        if let Some(mode) = slot.sync_sdr_pending_mode
            && surface.use_mode(mode).is_ok()
        {
            slot.sync_sdr_pending_mode = None;
        }
        if surface.vrr_enabled() {
            let _ = surface.use_vrr(false);
        }
    }

    let still_wedged = slot
        .drm_surface
        .as_ref()
        .is_some_and(|s| s.pending_mode() != slot.current_mode || s.vrr_enabled());
    if !still_wedged {
        return false;
    }

    match recreate_wedged_surface(rt, slot) {
        Ok(()) => {
            slot.sync_sdr_pending_mode = None;
            slot.hdr_needs_modeset_commit = true;
            true
        }
        Err(err) => {
            warn!(
                output_id = ?slot.output_id,
                connector = %slot.name,
                error = %err,
                "post-commit HDR->SDR escape hatch failed to recreate DrmSurface; slot will tear down"
            );
            // Leave `slot.drm_surface = None` so `render_drm_output_frame` runs full teardown after
            // Commit #1's VBlank is recorded.
            false
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::backend::drm) enum UnifiedModesetFailureAction {
    Inactive,
    RetryLater,
    RevertHdrToSdr,
}

pub(in crate::backend::drm) fn decide_unified_modeset_failure(
    session_active: bool,
    hdr_enabled: bool,
    hdr_recovery_pending: bool,
    escalate: impl FnOnce() -> bool,
) -> UnifiedModesetFailureAction {
    if !session_active {
        return UnifiedModesetFailureAction::Inactive;
    }
    if hdr_enabled {
        if hdr_recovery_pending && escalate() {
            return UnifiedModesetFailureAction::RetryLater;
        }
        return UnifiedModesetFailureAction::RevertHdrToSdr;
    }
    let _ = escalate();
    UnifiedModesetFailureAction::RetryLater
}

pub(in crate::backend::drm) fn handle_unified_modeset_failure(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    now: Instant,
) -> UnifiedModesetFailureAction {
    let action = decide_unified_modeset_failure(
        rt.session_active,
        slot.hdr_enabled,
        slot.kms_error_escalation.is_hdr_recovery_pending(),
        || slot.escalate_modeset_after_kms_error(rt.session_active, false, now),
    );
    if action == UnifiedModesetFailureAction::RevertHdrToSdr {
        revert_slot_hdr_to_sdr_fail_closed(rt, slot);
    }
    action
}

pub(in crate::backend::drm) struct SdrRevertRetryState<'a> {
    pub(in crate::backend::drm) hdr_enabled: &'a mut bool,
    pub(in crate::backend::drm) hdr_needs_modeset_commit: &'a mut bool,
    pub(in crate::backend::drm) needs_redraw: &'a mut bool,
    pub(in crate::backend::drm) busy_retry_at: &'a mut Option<Instant>,
    pub(in crate::backend::drm) escalation: &'a mut KmsErrorEscalationState,
}

pub(in crate::backend::drm) fn arm_sdr_revert_retry_state(state: SdrRevertRetryState<'_>) {
    *state.hdr_enabled = false;
    *state.hdr_needs_modeset_commit = true;
    *state.needs_redraw = true;
    *state.busy_retry_at = None;
    state.escalation.reset();
}

pub(in crate::backend::drm) fn revert_slot_hdr_to_sdr_fail_closed(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
) {
    let output_id = slot.output_id;
    let output_name = slot.name.clone();
    warn!(
        ?output_id,
        connector = %output_name,
        "reverting HDR output to SDR fail-closed after runtime scanout/modeset error"
    );

    arm_sdr_revert_retry_state(SdrRevertRetryState {
        hdr_enabled: &mut slot.hdr_enabled,
        hdr_needs_modeset_commit: &mut slot.hdr_needs_modeset_commit,
        needs_redraw: &mut slot.needs_redraw,
        busy_retry_at: &mut slot.busy_retry_at,
        escalation: &mut slot.kms_error_escalation,
    });
    slot.hdr_scene_target = None;
    rt.scene.clear_hdr_source_bind_groups();
    let gbm = rt
        .gpu_active(slot.gpu_node)
        .and_then(|gpu| gpu.gbm.as_ref());
    rebuild_slot_swapchain_for_polarity(
        slot,
        gbm,
        rt.panel_host.context().drm_format_modifiers(),
        rt.panel_host.context().supports_dmabuf_export(),
        false,
    );
    slot.scanout_swapchain.clear();
    slot.backdrop_blur.invalidate();
    let _ = rt
        .scene
        .compositor
        .evict_cached_backdrops_for_output(output_id.0);
    slot.damage_tracker.invalidate_full();
    slot.last_night_light_sync = None;
    slot.sync_sdr_pending_mode = Some(slot.current_mode);

    rt.state.set_output_hdr_active(output_id, false);
    if let Some(mut summary) = rt.state.outputs.get(output_id).map(|m| m.info.clone()) {
        summary.hdr_enabled = false;
        summary.hdr_active = false;
        let _ = rt.state.reconfigure_output(output_id, summary.clone());
        let _ = rt
            .state
            .reload_output_calibration_with_primaries(output_id, &summary);
    }
    if rt
        .state
        .pending_display_confirmations
        .remove(&output_id)
        .is_some()
    {
        rt.state.queue_hdr_revert_event(
            output_name,
            0,
            "HDR failed to initialize; reverted to SDR".to_owned(),
        );
    }
    rt.state.notify_color_management_output_changed(output_id);
}

pub(in crate::backend::drm) fn rebuild_slot_swapchain_with_sdr_fallback(
    slot: &mut DrmOutputSlot,
    gbm: Option<&smithay::backend::allocator::gbm::GbmDevice<smithay::backend::drm::DrmDeviceFd>>,
    vulkan_modifiers: &[kylver_gpu::DrmFormatModifier],
    supports_dmabuf_export: bool,
    desired_hdr: bool,
) -> bool {
    if rebuild_slot_swapchain_for_polarity(
        slot,
        gbm,
        vulkan_modifiers,
        supports_dmabuf_export,
        desired_hdr,
    ) {
        return desired_hdr;
    }
    if desired_hdr {
        let _ = rebuild_slot_swapchain_for_polarity(
            slot,
            gbm,
            vulkan_modifiers,
            supports_dmabuf_export,
            false,
        );
    }
    false
}

pub(in crate::backend::drm) fn rebuild_slot_swapchain_for_polarity(
    slot: &mut DrmOutputSlot,
    gbm: Option<&smithay::backend::allocator::gbm::GbmDevice<smithay::backend::drm::DrmDeviceFd>>,
    vulkan_modifiers: &[kylver_gpu::DrmFormatModifier],
    supports_dmabuf_export: bool,
    hdr_enabled: bool,
) -> bool {
    let Some(gbm) = gbm else {
        slot.gbm_swapchain = None;
        return false;
    };
    let Some(config) = negotiate_scanout_format_for_hdr(
        &slot.primary_plane_formats,
        vulkan_modifiers,
        supports_dmabuf_export,
        hdr_enabled,
    ) else {
        return false;
    };
    log_selected_scanout_config(&slot.name, hdr_enabled, &config);
    let (w, h) = slot.current_mode.size();
    slot.physical_size = Size::new(i32::from(w), i32::from(h));
    let allocator = GbmAllocator::new(
        gbm.clone(),
        GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT,
    );
    slot.gbm_swapchain = Some(Swapchain::new(
        allocator,
        u32::from(w),
        u32::from(h),
        config.fourcc,
        config.modifiers.clone(),
    ));
    slot.cross_gpu.mark_scanout_swapchain_reset();
    slot.scanout_config = config;
    true
}

pub(in crate::backend::drm) fn submit_steady_state_hdr_planes<'a>(
    drm: &impl ControlDevice,
    crtc: crtc::Handle,
    vrr: &mut DrmVrrController,
    vrr_commit: PreparedVrrCommit,
    planes: &[PlaneState<'a>],
) -> Result<(), HdrPlaneCommitError> {
    let crtc_props = CrtcAtomicProps::probe(drm, crtc);
    let build_req = |target_vrr: bool| -> AtomicModeReq {
        let mut req = AtomicModeReq::new();
        if let Some(prop) = crtc_props.vrr_enabled {
            req.add_property(crtc, prop, property::Value::Boolean(target_vrr));
        }
        for plane_state in planes {
            let props = PlaneAtomicProps::probe(drm, plane_state.handle);
            match plane_state.config.as_ref() {
                Some(cfg) => props.add_plane_state(&mut req, plane_state.handle, crtc, cfg),
                None => props.add_detach(&mut req, plane_state.handle),
            }
        }
        req
    };

    let map_io_err = |source: std::io::Error| -> HdrPlaneCommitError {
        if is_io_error_busy(&source) {
            HdrPlaneCommitError::Busy
        } else if is_io_error_inactive(&source) {
            HdrPlaneCommitError::Inactive
        } else {
            HdrPlaneCommitError::Failed(format!("steady-state HDR atomic_commit failed: {source}"))
        }
    };

    let flags_nonblock = AtomicCommitFlags::PAGE_FLIP_EVENT | AtomicCommitFlags::NONBLOCK;
    let flags_modeset = AtomicCommitFlags::PAGE_FLIP_EVENT | AtomicCommitFlags::ALLOW_MODESET;

    if vrr_commit.require_modeset {
        return match drm.atomic_commit(flags_modeset, build_req(vrr_commit.target_enabled)) {
            Ok(()) => {
                vrr.mark_committed(vrr_commit.target_enabled);
                Ok(())
            }
            Err(err)
                if vrr_commit.toggled
                    && vrr_commit.target_enabled
                    && !is_io_error_busy(&err)
                    && !is_io_error_inactive(&err) =>
            {
                retry_hdr_vrr_off(drm, vrr, flags_modeset, build_req(false)).map_err(map_io_err)
            }
            Err(err) => Err(map_io_err(err)),
        };
    }

    match drm.atomic_commit(flags_nonblock, build_req(vrr_commit.target_enabled)) {
        Ok(()) => {
            vrr.mark_committed(vrr_commit.target_enabled);
            Ok(())
        }
        Err(err)
            if vrr_commit.toggled && !is_io_error_busy(&err) && !is_io_error_inactive(&err) =>
        {
            match drm.atomic_commit(flags_modeset, build_req(vrr_commit.target_enabled)) {
                Ok(()) => {
                    vrr.mark_requires_modeset();
                    vrr.mark_committed(vrr_commit.target_enabled);
                    Ok(())
                }
                Err(ms_err)
                    if vrr_commit.target_enabled
                        && !is_io_error_busy(&ms_err)
                        && !is_io_error_inactive(&ms_err) =>
                {
                    retry_hdr_vrr_off(drm, vrr, flags_modeset, build_req(false)).map_err(map_io_err)
                }
                Err(ms_err) => Err(map_io_err(ms_err)),
            }
        }
        Err(err) => Err(map_io_err(err)),
    }
}

fn retry_hdr_vrr_off(
    drm: &impl ControlDevice,
    vrr: &mut DrmVrrController,
    flags: AtomicCommitFlags,
    req: AtomicModeReq,
) -> std::io::Result<()> {
    let res = drm.atomic_commit(flags, req);
    if res.is_ok() {
        vrr.mark_enable_failed();
    }
    res
}

fn try_commit_hdr_metadata_blob(
    drm: &impl ControlDevice,
    slot: &mut DrmOutputSlot,
    output_bpc: OutputBpc,
    bytes: [u8; HDR_OUTPUT_METADATA_LEN],
) -> bool {
    let Some(new_blob_id) = drm
        .create_property_blob(&bytes)
        .ok()
        .and_then(|val| val.as_blob())
    else {
        return false;
    };
    let mut req = AtomicModeReq::new();
    slot.hdr
        .props()
        .add_enable_props(&mut req, slot.connector, output_bpc, new_blob_id);
    if drm
        .atomic_commit(AtomicCommitFlags::TEST_ONLY, req.clone())
        .is_ok()
        && drm.atomic_commit(AtomicCommitFlags::empty(), req).is_ok()
    {
        slot.hdr
            .replace_active_metadata_blob(drm, new_blob_id, bytes);
        return true;
    }
    let _ = drm.destroy_property_blob(new_blob_id);
    false
}

pub(in crate::backend::drm) fn refresh_hdr_metadata_after_edid_change(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
) {
    slot.hdr.invalidate_cache();
    if slot.vblank_pending || !slot.is_active() || !slot.hdr.is_supported() {
        slot.hdr_needs_modeset_commit = true;
        slot.needs_redraw = true;
        return;
    }
    let (output_bpc, bytes) =
        compute_slot_hdr_metadata_config(rt, slot.output_id, &slot.name, &slot.edid_hdr_caps);
    let Some(gpu) = rt.gpu_active(slot.gpu_node) else {
        return;
    };
    if try_commit_hdr_metadata_blob(&gpu.drm, slot, output_bpc, bytes) {
        debug!(
            output_id = ?slot.output_id,
            connector = %slot.name,
            "updated HDR_OUTPUT_METADATA in-place after EDID luminance change"
        );
    } else {
        slot.hdr_needs_modeset_commit = true;
        slot.needs_redraw = true;
    }
}
