// SPDX-License-Identifier: MIT

use std::collections::HashSet;

use kylver_core::{
    DmabufFormatPair, FeedbackTrancheKind, OutputId, SurfaceDmabufFeedbackPlan,
    SurfaceFeedbackInput, SurfaceOverlayState, plan_surface_dmabuf_feedback,
};
use kylver_gpu::ScanoutFormatModifier;
use smithay::{
    backend::allocator::{Format, Fourcc, Modifier},
    reexports::wayland_protocols::wp::linux_dmabuf::zv1::server::zwp_linux_dmabuf_feedback_v1::TrancheFlags,
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    wayland::{
        compositor::{SurfaceData, with_states},
        dmabuf::{DmabufFeedback, DmabufFeedbackBuilder, SurfaceDmabufFeedbackState},
    },
};
use tracing::warn;

use crate::state::KylverState;

fn pairs_to_smithay_formats(pairs: &[DmabufFormatPair]) -> Vec<Format> {
    pairs
        .iter()
        .filter_map(|p| {
            let code = Fourcc::try_from(p.fourcc).ok()?;
            Some(Format {
                code,
                modifier: Modifier::from(p.modifier),
            })
        })
        .collect()
}

#[must_use]
pub fn build_feedback_from_plan(plan: &SurfaceDmabufFeedbackPlan) -> Option<DmabufFeedback> {
    let fallback = plan.fallback_tranche()?;
    let fallback_formats = pairs_to_smithay_formats(&fallback.formats);
    if fallback_formats.is_empty() {
        return None;
    }

    let mut builder = DmabufFeedbackBuilder::new(plan.main_device, fallback_formats);
    if let Some(scanout) = plan
        .tranches
        .iter()
        .find(|t| t.kind == FeedbackTrancheKind::Scanout)
    {
        let scanout_formats = pairs_to_smithay_formats(&scanout.formats);
        if !scanout_formats.is_empty() {
            builder = builder.add_preference_tranche(
                scanout.target_device,
                Some(TrancheFlags::Scanout),
                scanout_formats,
            );
        }
    }

    match builder.build() {
        Ok(feedback) => Some(feedback),
        Err(err) => {
            warn!(error = %err, "failed to build per-surface zwp_linux_dmabuf_feedback_v1 table");
            None
        }
    }
}

pub fn apply_surface_dmabuf_feedback(surface: &WlSurface, feedback: &DmabufFeedback) {
    with_states(surface, |states| {
        apply_surface_dmabuf_feedback_to_states(states, feedback);
    });
}

pub fn apply_surface_dmabuf_feedback_to_states(states: &SurfaceData, feedback: &DmabufFeedback) {
    if let Some(fb_state) = SurfaceDmabufFeedbackState::from_states(states) {
        fb_state.set_feedback(feedback);
    }
}

pub fn apply_surface_feedback_plan(surface: &WlSurface, plan: &SurfaceDmabufFeedbackPlan) -> bool {
    let Some(feedback) = build_feedback_from_plan(plan) else {
        return false;
    };
    apply_surface_dmabuf_feedback(surface, &feedback);
    true
}

pub fn revoke_surface_dmabuf_feedback(
    surface: &WlSurface,
    default_feedback: Option<&DmabufFeedback>,
) {
    if let Some(feedback) = default_feedback {
        apply_surface_dmabuf_feedback(surface, feedback);
    }
}

#[must_use]
pub fn dmabuf_format_allowed_for_import(
    fourcc: u32,
    modifier: u64,
    render_sampleable: &[DmabufFormatPair],
    secondary_scanout: &[ScanoutFormatModifier],
) -> bool {
    // Always preserve DRM_FORMAT_MOD_INVALID for legacy and XWayland implicit-modifier clients.
    if Modifier::from(modifier) == Modifier::Invalid {
        return true;
    }
    // Headless / pre-Vulkan tests skip modifier validation until Vulkan formats are populated.
    if render_sampleable.is_empty() && secondary_scanout.is_empty() {
        return true;
    }
    let pair = DmabufFormatPair::new(fourcc, modifier);
    if render_sampleable.contains(&pair) {
        return true;
    }
    secondary_scanout
        .iter()
        .any(|s| s.fourcc == fourcc && s.modifier == modifier)
}

pub struct SecondaryFeedbackContext<'a> {
    pub render_device: u64,
    pub output_device: u64,
    pub is_fullscreen: bool,
    pub overlay_state: SurfaceOverlayState,
    pub render_sampleable_formats: &'a [DmabufFormatPair],
    pub output_primary_plane_formats: &'a [DmabufFormatPair],
    pub default_fourccs: &'a HashSet<u32>,
}

#[must_use]
pub fn plan_secondary_scanout_feedback(
    ctx: &SecondaryFeedbackContext<'_>,
) -> SurfaceDmabufFeedbackPlan {
    let allowed: Vec<u32> = ctx.default_fourccs.iter().copied().collect();
    plan_surface_dmabuf_feedback(&SurfaceFeedbackInput {
        render_device: ctx.render_device,
        output_device: ctx.output_device,
        is_fullscreen: ctx.is_fullscreen,
        has_shader_override: false,
        has_active_capture_or_recording: false,
        capture_tap_supported: false,
        in_structural_transition: false,
        overlay_state: ctx.overlay_state,
        render_sampleable_formats: ctx.render_sampleable_formats,
        output_primary_plane_formats: ctx.output_primary_plane_formats,
        default_feedback_fourccs: &allowed,
    })
}

#[must_use]
pub fn is_output_captured_for_feedback(state: &KylverState, output_id: OutputId) -> bool {
    let is_primary = state.primary_output().is_some_and(|p| p.id == output_id);
    let recording_this_output = state.capture.is_recording_output(output_id, is_primary);
    state
        .capture
        .has_output_reusing_work_due(output_id, is_primary)
        || recording_this_output
        || state.has_active_output_image_copy_captures_for_output(output_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kylver_gpu::{
        DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_XRGB8888,
    };

    #[test]
    fn dmabuf_import_validation_preserves_invalid_modifier_and_accepts_union() {
        let nv_tiled = 0x0300_0000_0060_6014_u64;
        let unknown_tiled = 0x0900_0000_0000_0001_u64;
        let render_sampleable = [
            DmabufFormatPair::new(DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR),
            DmabufFormatPair::new(DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR),
        ];
        let secondary_scanout = [ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, nv_tiled)];

        // Legacy/XWayland implicit modifier is always allowed.
        assert!(dmabuf_format_allowed_for_import(
            DRM_FORMAT_XRGB8888,
            DRM_FORMAT_MOD_INVALID,
            &render_sampleable,
            &secondary_scanout,
        ));
        // Primary R sampleable format allowed.
        assert!(dmabuf_format_allowed_for_import(
            DRM_FORMAT_ARGB8888,
            DRM_FORMAT_MOD_LINEAR,
            &render_sampleable,
            &secondary_scanout,
        ));
        // Active secondary D scanout explicit modifier allowed.
        assert!(dmabuf_format_allowed_for_import(
            DRM_FORMAT_XRGB8888,
            nv_tiled,
            &render_sampleable,
            &secondary_scanout,
        ));
        // Explicit modifier outside R sampleable U D scanout rejected.
        assert!(!dmabuf_format_allowed_for_import(
            DRM_FORMAT_XRGB8888,
            unknown_tiled,
            &render_sampleable,
            &secondary_scanout,
        ));
        // Empty sets (headless / pre-Vulkan) remain permissive.
        assert!(dmabuf_format_allowed_for_import(
            DRM_FORMAT_XRGB8888,
            unknown_tiled,
            &[],
            &[],
        ));
    }

    #[test]
    fn secondary_scanout_feedback_builds_valid_tranches_restricted_to_default_fourccs() {
        let nv_tiled = 0x0300_0000_0060_6014_u64;
        let sampleable = [DmabufFormatPair::new(
            DRM_FORMAT_XRGB8888,
            DRM_FORMAT_MOD_LINEAR,
        )];
        let d_plane = [
            DmabufFormatPair::new(DRM_FORMAT_XRGB8888, nv_tiled),
            DmabufFormatPair::new(DRM_FORMAT_ARGB8888, nv_tiled),
        ];
        let default_fourccs: HashSet<u32> = [DRM_FORMAT_XRGB8888].into_iter().collect();

        let plan = plan_secondary_scanout_feedback(&SecondaryFeedbackContext {
            render_device: 0xE280,
            output_device: 0xE281,
            is_fullscreen: true,
            overlay_state: SurfaceOverlayState::None,
            render_sampleable_formats: &sampleable,
            output_primary_plane_formats: &d_plane,
            default_fourccs: &default_fourccs,
        });
        let fb = build_feedback_from_plan(&plan).expect("built feedback");
        let fb_same = build_feedback_from_plan(&plan).expect("built feedback again");
        assert_eq!(fb, fb_same);
        let no_scanout_plan = plan_secondary_scanout_feedback(&SecondaryFeedbackContext {
            render_device: 0xE280,
            output_device: 0xE281,
            is_fullscreen: false,
            overlay_state: SurfaceOverlayState::None,
            render_sampleable_formats: &sampleable,
            output_primary_plane_formats: &d_plane,
            default_fourccs: &default_fourccs,
        });
        let fb_no_scanout = build_feedback_from_plan(&no_scanout_plan).expect("fallback feedback");
        assert_ne!(fb, fb_no_scanout);
    }
}
