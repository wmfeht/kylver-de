// SPDX-License-Identifier: MIT

//! Host DPI, logical geometry and color policy for the nested output.

use crate::{
    backend::scene::OutputRenderTargetSpec, monitors::logical_output_size, state::KylverState,
};
use kylver_core::Rect;
use kylver_gpu::OutputTransform;
use tracing::warn;

/// Converts a `winit` host window `scale_factor` (`f64`) into a sanitized compositor fractional
/// `scale_120` numerator in `60..=480` (`0.5x..=4.0x`), defaulting to `120` (`1.0x`) for
/// non-finite or non-positive values.
#[must_use]
pub fn scale_factor_to_scale_120(scale_factor: f64) -> u32 {
    if !scale_factor.is_finite() || scale_factor <= 0.0 {
        return 120;
    }
    (scale_factor * 120.0).round().clamp(60.0, 480.0) as u32
}

/// Applies a fractional `scale_120` numerator (`60..=480`) to the nested primary output in
/// [`KylverState`], updating Wayland `wl_output`, `wp_fractional_scale_v1`, XWayland DPI, shell
/// panel configure events, and logical output geometry when the scale changed.
pub(super) fn apply_nested_scale_120(state: &mut KylverState, scale_120: u32) -> bool {
    let clamped = scale_120.clamp(60, 480);
    let Some(primary_id) = state.primary_output().map(|o| o.id) else {
        return false;
    };
    let Some(mut next) = state.outputs.get(primary_id).map(|o| o.info.clone()) else {
        return false;
    };
    if next.scale_120 == clamped {
        return false;
    }
    next.scale_120 = clamped;
    if let Err(err) = state.reconfigure_output(primary_id, next) {
        warn!(target: super::LOG_TARGET, error = %err, scale_120 = clamped, "failed to update nested output scale_120");
        return false;
    }
    true
}

/// Builds the live Stage B [`OutputRenderTargetSpec`] for the nested `wgpu::Surface` frame pass,
/// propagating the primary output's real fractional `scale_120`, quarter-turn `transform`,
/// logical bounding rectangle, mirror source, and shader Night Light `color_matrix`.
///
/// If the host `winit` swapchain's `physical_size` momentarily differs from the output's stored
/// mode dimensions (e.g. during an asynchronous WM resize), the logical size is derived from
/// `physical_size`, `scale_120`, and `transform` so rendering never mismatches the surface target.
#[must_use]
pub fn build_nested_output_render_spec(
    state: &KylverState,
    physical_size: (u32, u32),
) -> OutputRenderTargetSpec {
    let clamped_phys = (physical_size.0.max(1), physical_size.1.max(1));
    let Some(primary) = state.primary_output() else {
        let output_id = state.core.focused_output();
        let color_plan = state.resolve_output_color_policy_for_night_light(output_id, false);
        let mut spec = OutputRenderTargetSpec::unscaled(output_id, clamped_phys);
        spec.color_matrix = color_plan.shader_ctm.map(|ctm| ctm.to_f32_array());
        return spec;
    };

    let output_id = primary.id;
    let scale_120 = primary.info.scale_120.clamp(60, 480);
    let scale = f32::from(u16::try_from(scale_120).unwrap_or(120)) / 120.0;
    let transform_turns = primary.info.transform % 4;
    let transform = OutputTransform::from_quarter_turns(transform_turns);
    let logical_rect = if clamped_phys == (primary.info.width, primary.info.height) {
        primary.logical_rect
    } else {
        let derived =
            logical_output_size(clamped_phys.0, clamped_phys.1, scale_120, transform_turns);
        Rect::new(
            primary.logical_rect.x,
            primary.logical_rect.y,
            derived.width.max(1) as f32,
            derived.height.max(1) as f32,
        )
    };
    let color_matrix = if crate::backend::scene::output_id_is_hdr(state, output_id) {
        None
    } else {
        state
            .resolve_output_color_policy_for_night_light(output_id, false)
            .shader_ctm
            .map(|ctm| ctm.to_f32_array())
    };

    OutputRenderTargetSpec {
        output_id,
        logical_rect,
        physical_size: clamped_phys,
        scale,
        transform,
        mirror_source: primary.mirror_of,
        color_matrix,
        target_encoding: kylver_gpu::OutputTargetEncoding::SdrSrgb,
        hdr_swap_rb: false,
    }
}
