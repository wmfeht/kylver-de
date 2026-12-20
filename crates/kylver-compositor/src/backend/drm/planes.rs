// SPDX-License-Identifier: MIT

//! Atomic KMS plane assembly, `FB_DAMAGE_CLIPS` probing/blob construction, and multi-plane
//! submission helpers.

use std::os::fd::BorrowedFd;

use kylver_gpu::PhysicalRect;
use smithay::{
    backend::drm::{DrmDeviceFd, DrmError, DrmSurface, PlaneConfig, PlaneDamageClips, PlaneState},
    reexports::drm::control::{Device as ControlDevice, framebuffer, plane, property},
    utils::{Physical, Rectangle, Transform},
};
use tracing::{debug, warn};

use super::{
    cursor_hw::DrmHardwareCursor,
    cursor_plan::{is_drm_error_busy, is_drm_error_inactive},
    hdr::commit::{HdrPlaneCommitError, submit_steady_state_hdr_planes},
    vrr::{
        DrmVrrController, PreparedVrrCommit, VrrPlaneSubmitOptions, plan_hdr_vrr_commit,
        prepare_vrr_for_commit, submit_planes_with_vrr_fallback,
    },
};

/// Surface/plane metadata required to build a primary plane `FB_DAMAGE_CLIPS` blob.
#[derive(Debug, Clone, Copy)]
pub(super) struct PrimaryDamageClipTarget {
    pub(super) is_legacy: bool,
    pub(super) supports_fb_damage_clips: bool,
    pub(super) output_size: (u32, u32),
}

/// Complete plane submission parameters for a direct-scanout or multi-plane atomic KMS frame.
pub(super) struct DirectScanoutPlanesSpec<'a> {
    pub(super) vrr_commit: PreparedVrrCommit,
    pub(super) output_size: (u32, u32),
    pub(super) primary_fb: framebuffer::Handle,
    pub(super) primary_transform: Transform,
    pub(super) primary_fence: Option<BorrowedFd<'a>>,
    pub(super) primary_damage_clips: Option<property::Value<'a>>,
    pub(super) overlay_plane_configs: Vec<(plane::Handle, PlaneConfig<'static>)>,
    pub(super) previously_active_overlays: &'a [plane::Handle],
    pub(super) assigned_overlay_handles: &'a [plane::Handle],
    pub(super) cursor_plane_state: Option<PlaneState<'static>>,
    pub(super) first_frame: bool,
}

/// Parameters for queuing a composited primary plane frame with hardware cursor fallback.
pub(super) struct CompositedPlanesSpec<'a> {
    pub(super) connector_name: &'a str,
    pub(super) desired_vrr: bool,
    pub(super) output_size: (u32, u32),
    pub(super) primary_fb: framebuffer::Handle,
    pub(super) primary_transform: Transform,
    pub(super) primary_fence: Option<BorrowedFd<'a>>,
    pub(super) primary_damage_clips: Option<property::Value<'a>>,
    pub(super) previously_active_overlays: &'a [plane::Handle],
    pub(super) first_frame: bool,
}

/// Probes whether `plane` advertises the atomic KMS `"FB_DAMAGE_CLIPS"` property handle.
///
/// Falls back cleanly to `None` when the DRM driver or plane does not expose `"FB_DAMAGE_CLIPS"`.
#[must_use]
pub(super) fn probe_plane_fb_damage_clips_prop(
    drm: &impl ControlDevice,
    plane: plane::Handle,
) -> Option<property::Handle> {
    let props = drm.get_properties(plane).ok()?;
    for (&handle, _) in props.iter() {
        let Ok(info) = drm.get_property(handle) else {
            continue;
        };
        if info.name().to_bytes() == b"FB_DAMAGE_CLIPS" {
            return Some(handle);
        }
    }
    None
}

/// Builds a kernel `FB_DAMAGE_CLIPS` property blob wrapped in RAII [`PlaneDamageClips`] when
/// `target.supports_fb_damage_clips` is `true` and `clips` contains non-empty physical rectangles.
///
/// Returns `None` on legacy KMS, unsupported planes, empty/full-frame updates, or kernel blob
/// allocation errors so the commit cleanly resets `FB_DAMAGE_CLIPS` to `0` without failing.
pub(super) fn build_primary_plane_damage_clips(
    drm_fd: &DrmDeviceFd,
    target: PrimaryDamageClipTarget,
    clips: Option<&[PhysicalRect]>,
) -> Option<PlaneDamageClips> {
    if target.is_legacy || !target.supports_fb_damage_clips {
        return None;
    }
    let rects = clips.filter(|r| !r.is_empty())?;
    let (w_i32, h_i32) = positive_i32_extent(target.output_size)?;
    let src = Rectangle::from_size((f64::from(w_i32), f64::from(h_i32)).into());
    let dst = Rectangle::from_size((w_i32, h_i32).into());
    let smithay_rects = rects.iter().filter_map(physical_rect_to_smithay);
    match PlaneDamageClips::from_damage(drm_fd, src, dst, smithay_rects) {
        Ok(blob) => blob,
        Err(err) => {
            debug!(
                error = %err,
                "DRM create_property_blob for FB_DAMAGE_CLIPS failed; falling back to full-frame KMS commit"
            );
            None
        }
    }
}

fn positive_i32_extent(size: (u32, u32)) -> Option<(i32, i32)> {
    let w = i32::try_from(size.0).ok()?;
    let h = i32::try_from(size.1).ok()?;
    (w > 0 && h > 0).then_some((w, h))
}

fn physical_rect_to_smithay(rect: &PhysicalRect) -> Option<Rectangle<i32, Physical>> {
    let x = i32::try_from(rect.x).ok()?;
    let y = i32::try_from(rect.y).ok()?;
    let w = i32::try_from(rect.width).ok()?;
    let h = i32::try_from(rect.height).ok()?;
    (w > 0 && h > 0).then_some(Rectangle::new((x, y).into(), (w, h).into()))
}

pub(super) fn queue_direct_scanout_planes<'a>(
    drm_surface: &DrmSurface,
    vrr: &mut DrmVrrController,
    spec: DirectScanoutPlanesSpec<'a>,
) -> Result<(), DrmError> {
    let opts = VrrPlaneSubmitOptions {
        vrr_commit: spec.vrr_commit,
        first_frame: spec.first_frame,
    };
    let build_planes = || build_direct_scanout_plane_states(drm_surface, &spec);
    submit_planes_with_vrr_fallback(drm_surface, vrr, opts, build_planes)
}

/// Steady-state HDR direct-scanout submission via `drm.atomic_commit` (never calls `use_vrr()`,
/// `page_flip()`, `commit()`, or `reset_state()` on `DrmSurface`).
pub(super) fn queue_hdr_direct_scanout_planes<'a>(
    drm: &impl ControlDevice,
    crtc: smithay::reexports::drm::control::crtc::Handle,
    drm_surface: &DrmSurface,
    vrr: &mut DrmVrrController,
    spec: DirectScanoutPlanesSpec<'a>,
) -> Result<(), HdrPlaneCommitError> {
    let planes = build_direct_scanout_plane_states(drm_surface, &spec);
    submit_steady_state_hdr_planes(drm, crtc, vrr, spec.vrr_commit, &planes)
}

fn build_direct_scanout_plane_states<'a>(
    drm_surface: &DrmSurface,
    spec: &DirectScanoutPlanesSpec<'a>,
) -> Vec<PlaneState<'a>> {
    let size_i32 = (
        i32::try_from(spec.output_size.0).unwrap_or(1),
        i32::try_from(spec.output_size.1).unwrap_or(1),
    );
    let capacity = 1 + spec.overlay_plane_configs.len() + spec.previously_active_overlays.len() + 1;
    let mut planes = Vec::with_capacity(capacity);
    planes.push(PlaneState {
        handle: drm_surface.plane(),
        config: Some(PlaneConfig {
            src: Rectangle::from_size(size_i32.into()).to_f64(),
            dst: Rectangle::from_size(size_i32.into()),
            transform: spec.primary_transform,
            alpha: 1.0,
            damage_clips: spec.primary_damage_clips,
            fb: spec.primary_fb,
            fence: spec.primary_fence,
        }),
    });

    if !drm_surface.is_legacy() {
        append_atomic_secondary_planes(&mut planes, spec);
    }
    planes
}

fn append_atomic_secondary_planes<'a>(
    planes: &mut Vec<PlaneState<'a>>,
    spec: &DirectScanoutPlanesSpec<'a>,
) {
    for (handle, config) in &spec.overlay_plane_configs {
        planes.push(PlaneState {
            handle: *handle,
            config: Some(config.clone()),
        });
    }
    for &prev_handle in spec.previously_active_overlays {
        if !spec.assigned_overlay_handles.contains(&prev_handle) {
            planes.push(PlaneState {
                handle: prev_handle,
                config: None,
            });
        }
    }
    if let Some(ref cursor_state) = spec.cursor_plane_state {
        planes.push(cursor_state.clone());
    }
}

/// Queues a composited primary plane framebuffer together with optional atomic `FB_DAMAGE_CLIPS`,
/// disables for any previously active overlay planes, and the current hardware cursor plane state.
///
/// Re-prepares VRR from `spec.desired_vrr` prior to any cursor-disabled retry so an unrelated
/// cursor atomic-commit rejection never reuses a stale `PreparedVrrCommit` or loses `VRR_ENABLED`.
///
/// Returns `Ok(true)` if the atomic cursor plane rejected the commit and was disabled (caller
/// should schedule a redraw so the software cursor appears immediately on the next frame).
pub(super) fn queue_composited_planes<'a>(
    drm_surface: &DrmSurface,
    vrr: &mut DrmVrrController,
    hw_cursor: &mut DrmHardwareCursor,
    spec: CompositedPlanesSpec<'a>,
) -> Result<bool, DrmError> {
    let cursor_active = hw_cursor.is_active();
    let vrr_commit =
        prepare_vrr_for_commit(drm_surface, spec.connector_name, vrr, spec.desired_vrr);
    let primary_spec =
        build_composited_direct_spec(&spec, vrr_commit, hw_cursor.atomic_plane_state());
    match queue_direct_scanout_planes(drm_surface, vrr, primary_spec) {
        Ok(()) => {
            hw_cursor.mark_atomic_commit_applied();
            Ok(false)
        }
        Err(err) if can_retry_without_atomic_cursor(cursor_active, drm_surface, &err) => {
            log_atomic_cursor_fallback_error(hw_cursor.handle_atomic_commit_error(), &err);
            retry_composited_without_cursor(drm_surface, vrr, hw_cursor, &spec)?;
            Ok(true)
        }
        Err(err) => Err(err),
    }
}

/// Steady-state HDR composited frame submission directly via `drm.atomic_commit` with cursor
/// fallback retry (bypassing `DrmSurface::use_vrr()`, `page_flip()`, and `commit()`).
pub(super) fn queue_hdr_composited_planes<'a>(
    drm: &impl ControlDevice,
    crtc: smithay::reexports::drm::control::crtc::Handle,
    drm_surface: &DrmSurface,
    vrr: &mut DrmVrrController,
    hw_cursor: &mut DrmHardwareCursor,
    spec: CompositedPlanesSpec<'a>,
) -> Result<bool, HdrPlaneCommitError> {
    let cursor_active = hw_cursor.is_active();
    let vrr_commit = plan_hdr_vrr_commit(vrr, spec.desired_vrr);
    let primary_spec =
        build_composited_direct_spec(&spec, vrr_commit, hw_cursor.atomic_plane_state());
    match queue_hdr_direct_scanout_planes(drm, crtc, drm_surface, vrr, primary_spec) {
        Ok(()) => {
            hw_cursor.mark_atomic_commit_applied();
            Ok(false)
        }
        Err(err)
            if cursor_active
                && !drm_surface.is_legacy()
                && !matches!(
                    err,
                    HdrPlaneCommitError::Busy | HdrPlaneCommitError::Inactive
                ) =>
        {
            let downgraded = hw_cursor.handle_atomic_commit_error();
            if downgraded {
                warn!(error = %err, "HDR atomic commit with rotated hardware cursor failed; downgrading to pre-rotated sprite");
            } else {
                warn!(error = %err, "HDR atomic commit with hardware cursor failed; falling back to software cursor");
            }
            let disable_cursor = hw_cursor.atomic_plane_state();
            let retry_vrr_commit = plan_hdr_vrr_commit(vrr, spec.desired_vrr);
            let retry_spec = build_composited_direct_spec(&spec, retry_vrr_commit, disable_cursor);
            queue_hdr_direct_scanout_planes(drm, crtc, drm_surface, vrr, retry_spec)?;
            hw_cursor.mark_atomic_commit_applied();
            Ok(true)
        }
        Err(err) => Err(err),
    }
}

fn can_retry_without_atomic_cursor(
    cursor_active: bool,
    drm_surface: &DrmSurface,
    err: &DrmError,
) -> bool {
    cursor_active
        && !drm_surface.is_legacy()
        && !is_drm_error_busy(err)
        && !is_drm_error_inactive(err)
}

fn log_atomic_cursor_fallback_error(downgraded_rotation: bool, err: &DrmError) {
    if downgraded_rotation {
        warn!(
            error = %err,
            "DRM atomic commit with rotated hardware cursor plane failed; downgrading cursor to pre-rotated sprite"
        );
    } else {
        warn!(
            error = %err,
            "DRM atomic commit with hardware cursor plane failed; falling back to software cursor"
        );
    }
}

fn retry_composited_without_cursor<'a>(
    drm_surface: &DrmSurface,
    vrr: &mut DrmVrrController,
    hw_cursor: &mut DrmHardwareCursor,
    spec: &CompositedPlanesSpec<'a>,
) -> Result<(), DrmError> {
    let disable_cursor = hw_cursor.atomic_plane_state();
    let retry_vrr_commit =
        prepare_vrr_for_commit(drm_surface, spec.connector_name, vrr, spec.desired_vrr);
    let retry_spec = build_composited_direct_spec(spec, retry_vrr_commit, disable_cursor);
    queue_direct_scanout_planes(drm_surface, vrr, retry_spec)?;
    hw_cursor.mark_atomic_commit_applied();
    Ok(())
}

fn build_composited_direct_spec<'a>(
    spec: &CompositedPlanesSpec<'a>,
    vrr_commit: PreparedVrrCommit,
    cursor_plane_state: Option<PlaneState<'static>>,
) -> DirectScanoutPlanesSpec<'a> {
    DirectScanoutPlanesSpec {
        vrr_commit,
        output_size: spec.output_size,
        primary_fb: spec.primary_fb,
        primary_transform: spec.primary_transform,
        primary_fence: spec.primary_fence,
        primary_damage_clips: spec.primary_damage_clips,
        overlay_plane_configs: Vec::new(),
        previously_active_overlays: spec.previously_active_overlays,
        assigned_overlay_handles: &[],
        cursor_plane_state,
        first_frame: spec.first_frame,
    }
}
