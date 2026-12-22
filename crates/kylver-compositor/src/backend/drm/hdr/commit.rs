// SPDX-License-Identifier: MIT

//! Unified first-frame `PAGE_FLIP_EVENT | ALLOW_MODESET` HDR/SDR commit helper, steady-state
//! direct `rt.drm.atomic_commit` HDR flip/VRR path, order-safe `HDR -> SDR` convergence with
//! `Option<DrmSurface>` escape hatch, and fail-closed `HDR -> SDR` revert helper.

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

/// Errors produced by steady-state direct `atomic_commit` HDR submissions without referencing
/// Smithay's private `AccessError` type.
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

/// Parameters for the unified first-frame `PAGE_FLIP_EVENT | ALLOW_MODESET` modeset commit.
///
/// Callers must wait for GPU completion in userspace before calling
/// [`submit_unified_modeset_commit`]; the blocking `ALLOW_MODESET` commit always submits
/// `IN_FENCE_FD = -1` so the kernel never stalls on a sync_file inside the modeset path.
#[derive(Debug, Clone, Copy)]
pub(in crate::backend::drm) struct UnifiedModesetCommitParams {
    pub(in crate::backend::drm) fb: framebuffer::Handle,
    pub(in crate::backend::drm) output_size: (u32, u32),
    pub(in crate::backend::drm) primary_transform: Transform,
}

/// Outcome returned by [`submit_unified_modeset_commit`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::backend::drm) struct UnifiedModesetOutcome {
    /// True when the `Option<DrmSurface>` escape hatch re-created the surface and cleared CRTC;
    /// caller MUST set `slot.needs_redraw = true` and `slot.first_frame = true` post-submit.
    pub(in crate::backend::drm) rearmed_recovery: bool,
    /// True when the hardware cursor plane was detached during the modeset while still active so
    /// Frame 2 re-attaches it via `queue_composited_planes`.
    pub(in crate::backend::drm) cursor_failed: bool,
}

/// Errors produced by [`submit_unified_modeset_commit`].
pub(in crate::backend::drm) enum UnifiedModesetError {
    /// Pre-commit escape hatch failed to recreate `DrmSurface`, leaving `slot.drm_surface = None`
    /// so the caller should skip fail-closed SDR revert and let `render_drm_output_frame` tear the
    /// detached slot down cleanly.
    Detached,
    Busy,
    Inactive,
    Failed(String),
}

/// Performs pre-commit SDR sync & the `Option<DrmSurface>` deadlock escape hatch strictly at
/// `!slot.vblank_pending` before issuing a unified HDR modeset commit.
///
/// Returns `true` if the surface is ready to commit, or `false` if `create_surface` failed and
/// left `slot.drm_surface = None`.
pub(super) fn pre_commit_hdr_sdr_sync_and_escape(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
) -> bool {
    let needs_sync = slot.deferred_hdr_mode_sync.is_some()
        || (slot.hdr_enabled
            && slot
                .drm_surface
                .as_ref()
                .is_some_and(|s| s.vrr_enabled() || s.pending_mode() != slot.current_mode));
    if !needs_sync {
        return slot.drm_surface.is_some();
    }

    slot.hdr.reset(&rt.drm, slot.connector);
    let sync_mode = slot
        .deferred_hdr_mode_sync
        .take()
        .unwrap_or(slot.current_mode);
    if let Some(surface) = slot.drm_surface.as_ref() {
        let _ = surface.use_vrr(false);
        if surface.pending_mode() != sync_mode {
            let _ = surface.use_mode(sync_mode);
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
        return true;
    }

    clear_slot_crtc_atomic(&rt.drm, slot, false);
    slot.drm_surface = None;
    match rt
        .drm
        .create_surface(slot.crtc, slot.current_mode, &[slot.connector])
    {
        Ok(surface) => {
            slot.drm_surface = Some(surface);
            true
        }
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

/// Executes the unified first-frame `PAGE_FLIP_EVENT | ALLOW_MODESET` atomic commit shared by
/// both `submit_and_finalize_dmabuf_slot` and `submit_cpu_fallback_to_kms`.
pub(in crate::backend::drm) fn submit_unified_modeset_commit(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    params: UnifiedModesetCommitParams,
) -> Result<UnifiedModesetOutcome, UnifiedModesetError> {
    if !pre_commit_hdr_sdr_sync_and_escape(rt, slot) {
        return Err(UnifiedModesetError::Detached);
    }
    let Some(surface_plane) = slot.drm_surface.as_ref().map(|s| s.plane()) else {
        return Err(UnifiedModesetError::Detached);
    };

    let attached_overlays =
        overlay_planes_attached_to_crtc(&rt.drm, &slot.overlay_plane_handles, slot.crtc);
    if let Some(surface) = slot.drm_surface.as_ref() {
        for &overlay in &attached_overlays {
            let _ = surface.clear_plane(overlay);
        }
    }

    let mode_blob = ScopedPropertyBlob::create(&rt.drm, &slot.current_mode)
        .map_err(|err| UnifiedModesetError::Failed(format!("MODE_ID blob failed: {err}")))?;
    let (output_bpc, metadata_bytes) =
        compute_slot_hdr_metadata_config(rt, slot.output_id, &slot.name, &slot.edid_hdr_caps);
    let owned_meta = if slot.hdr_enabled {
        Some((
            create_hdr_metadata_blob(&rt.drm, &metadata_bytes)?,
            metadata_bytes,
        ))
    } else {
        None
    };

    let crtc_props = CrtcAtomicProps::probe(&rt.drm, slot.crtc);
    let mut req = AtomicModeReq::new();
    add_modeset_crtc_and_connector_props(
        &mut req,
        slot,
        crtc_props,
        (mode_blob.value(), output_bpc, owned_meta.map(|(id, _)| id)),
    );
    PlaneAtomicProps::probe(&rt.drm, surface_plane).add_fullscreen_fb(
        &mut req,
        surface_plane,
        slot.crtc,
        params.fb,
        params.output_size,
        params.primary_transform,
        Some(property::Value::Blob(0)),
        None,
    );
    // Explicitly detach cursor and CRTC-attached overlays on both HDR ON and HDR OFF modesets.
    if let Some(cursor_plane) = slot.hw_cursor.cursor_plane() {
        PlaneAtomicProps::probe(&rt.drm, cursor_plane).add_detach(&mut req, cursor_plane);
    }
    for overlay in attached_overlays {
        PlaneAtomicProps::probe(&rt.drm, overlay).add_detach(&mut req, overlay);
    }

    let flags = AtomicCommitFlags::PAGE_FLIP_EVENT | AtomicCommitFlags::ALLOW_MODESET;
    let commit_res = rt.drm.atomic_commit(flags, req);
    drop(mode_blob);
    if let Err(err) = commit_res {
        if let Some((blob_id, _)) = owned_meta {
            let _ = rt.drm.destroy_property_blob(blob_id);
        }
        return if is_io_error_busy(&err) {
            Err(UnifiedModesetError::Busy)
        } else if is_io_error_inactive(&err) {
            Err(UnifiedModesetError::Inactive)
        } else {
            Err(UnifiedModesetError::Failed(format!(
                "unified atomic modeset commit failed: {err}"
            )))
        };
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

fn finalize_unified_modeset_commit(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    crtc_props: CrtcAtomicProps,
    owned_meta: Option<(u64, [u8; HDR_OUTPUT_METADATA_LEN])>,
) -> UnifiedModesetOutcome {
    match owned_meta {
        Some((blob_id, metadata_bytes)) => {
            slot.hdr
                .replace_active_metadata_blob(&rt.drm, blob_id, metadata_bytes);
        }
        None => slot.hdr.destroy_active_blob(&rt.drm),
    }
    if slot.hdr_enabled {
        if crtc_props.ctm.is_some() {
            slot.ctm.mark_cleared_atomically(&rt.drm);
        }
        if crtc_props.gamma_lut.is_some() {
            slot.gamma.mark_cleared_atomically(&rt.drm, slot.crtc);
        }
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

/// Order-safe `HDR -> SDR` VRR and mode convergence with the `Option<DrmSurface>` escape hatch.
///
/// Always checks `pending_mode != current_mode || vrr_enabled()` (never `commit_pending()`) to
/// avoid Smithay 0.7's `State::current_state` bug. Returns `true` when recovery recreated the
/// surface and powered the CRTC off so the caller re-arms `needs_redraw = true; first_frame = true`.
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

    clear_slot_crtc_atomic(&rt.drm, slot, false);
    slot.drm_surface = None;
    match rt
        .drm
        .create_surface(slot.crtc, slot.current_mode, &[slot.connector])
    {
        Ok(surface) => {
            slot.drm_surface = Some(surface);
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

/// Action decided when a unified `ALLOW_MODESET` commit returns [`UnifiedModesetError::Failed`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::backend::drm) enum UnifiedModesetFailureAction {
    /// Session is inactive; skip escalation and SDR revert.
    Inactive,
    /// A bounded `ALLOW_MODESET` retry was armed (or an SDR slot exhausted its budget).
    RetryLater,
    /// HDR recovery was not pending or its bounded retry budget was exhausted; revert HDR to SDR.
    RevertHdrToSdr,
}

/// Resolves the [`UnifiedModesetError::Failed`] policy for a slot.
///
/// While `hdr_enabled && hdr_recovery_pending`, invokes `escalate` to consume one bounded retry
/// attempt and returns [`UnifiedModesetFailureAction::RetryLater`] while retries remain; when
/// `escalate` returns `false` (budget exhausted), falls through to
/// [`UnifiedModesetFailureAction::RevertHdrToSdr`]. Non-HDR slots invoke `escalate` and return
/// [`UnifiedModesetFailureAction::RetryLater`].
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

/// Applies the shared [`UnifiedModesetError::Failed`] policy to `slot`, executing fail-closed
/// `HDR -> SDR` revert when HDR recovery is not pending or its bounded retry budget is exhausted.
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

/// Mutable modeset and escalation fields reset on fail-closed `HDR -> SDR` revert.
pub(in crate::backend::drm) struct SdrRevertRetryState<'a> {
    pub(in crate::backend::drm) hdr_enabled: &'a mut bool,
    pub(in crate::backend::drm) hdr_needs_modeset_commit: &'a mut bool,
    pub(in crate::backend::drm) needs_redraw: &'a mut bool,
    pub(in crate::backend::drm) busy_retry_at: &'a mut Option<Instant>,
    pub(in crate::backend::drm) escalation: &'a mut KmsErrorEscalationState,
}

/// Clears HDR polarity, arms the fail-closed SDR modeset redraw, and resets KMS error escalation
/// so the SDR revert gets a fresh bounded retry budget (bounded because this only runs on
/// `hdr_enabled: true -> false`).
pub(in crate::backend::drm) fn arm_sdr_revert_retry_state(state: SdrRevertRetryState<'_>) {
    *state.hdr_enabled = false;
    *state.hdr_needs_modeset_commit = true;
    *state.needs_redraw = true;
    *state.busy_retry_at = None;
    state.escalation.reset();
}

/// Executes fail-closed `HDR -> SDR` revert when `FallbackToCpu` or a non-`EBUSY` modeset commit
/// error occurs on an active HDR slot.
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
    rebuild_slot_swapchain_for_polarity(
        slot,
        &rt.gbm,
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

/// Rebuilds a slot's `scanout_config` and `gbm_swapchain` for `desired_hdr`, falling back cleanly
/// to SDR (`false`) when 10-bit PQ format negotiation fails. Returns the effective `hdr_enabled`.
pub(in crate::backend::drm) fn rebuild_slot_swapchain_with_sdr_fallback(
    slot: &mut DrmOutputSlot,
    gbm: &smithay::backend::allocator::gbm::GbmDevice<smithay::backend::drm::DrmDeviceFd>,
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

/// Rebuilds a slot's `scanout_config` and `gbm_swapchain` for `hdr_enabled` polarity at its
/// current mode dimensions. Returns `true` if a matching format was negotiated.
pub(in crate::backend::drm) fn rebuild_slot_swapchain_for_polarity(
    slot: &mut DrmOutputSlot,
    gbm: &smithay::backend::allocator::gbm::GbmDevice<smithay::backend::drm::DrmDeviceFd>,
    vulkan_modifiers: &[kylver_gpu::DrmFormatModifier],
    supports_dmabuf_export: bool,
    hdr_enabled: bool,
) -> bool {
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
    slot.gbm_swapchain = Swapchain::new(
        allocator,
        u32::from(w),
        u32::from(h),
        config.fourcc,
        config.modifiers.clone(),
    );
    slot.scanout_config = config;
    true
}

/// Steady-state HDR Frame 2+ direct `rt.drm.atomic_commit` submission (never calls `use_vrr()`,
/// `page_flip()`, `commit()`, or `reset_state()` on `DrmSurface`).
///
/// Preserves `vrr.rs` fallback invariants:
/// - Honors `require_modeset` immediately on HDMI 2.1 (`VrrSupport::RequiresModeset`).
/// - Otherwise tries `PAGE_FLIP_EVENT | NONBLOCK` first, falling back to `ALLOW_MODESET` (and
///   calling `vrr.mark_requires_modeset()`) on non-`EBUSY` toggle rejections.
/// - When `VRR_ENABLED = 1` fails even with `ALLOW_MODESET` (non-`EBUSY`), retries with
///   `VRR_ENABLED = 0` and calls `vrr.mark_enable_failed()` ONLY if that retry succeeds.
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

/// Attempts a non-`ALLOW_MODESET` `TEST_ONLY` metadata update when a still-HDR output's EDID
/// luminances changed while `!slot.vblank_pending`. Falls back to arming
/// `slot.hdr_needs_modeset_commit = true; slot.needs_redraw = true` when rejected or busy.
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
    let Ok(val) = rt.drm.create_property_blob(&bytes) else {
        slot.hdr_needs_modeset_commit = true;
        slot.needs_redraw = true;
        return;
    };
    let Some(new_blob_id) = val.as_blob() else {
        slot.hdr_needs_modeset_commit = true;
        slot.needs_redraw = true;
        return;
    };
    let mut req = AtomicModeReq::new();
    slot.hdr
        .props()
        .add_enable_props(&mut req, slot.connector, output_bpc, new_blob_id);
    if rt
        .drm
        .atomic_commit(AtomicCommitFlags::TEST_ONLY, req.clone())
        .is_ok()
        && rt
            .drm
            .atomic_commit(AtomicCommitFlags::empty(), req)
            .is_ok()
    {
        slot.hdr
            .replace_active_metadata_blob(&rt.drm, new_blob_id, bytes);
        debug!(
            output_id = ?slot.output_id,
            connector = %slot.name,
            "updated HDR_OUTPUT_METADATA in-place after EDID luminance change"
        );
    } else {
        let _ = rt.drm.destroy_property_blob(new_blob_id);
        slot.hdr_needs_modeset_commit = true;
        slot.needs_redraw = true;
    }
}
