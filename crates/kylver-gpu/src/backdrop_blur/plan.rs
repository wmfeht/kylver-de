// SPDX-License-Identifier: MIT

//! Build the uniform batch and retain transient scene bindings through pass encoding.
use bytemuck::{Pod, Zeroable};
use kylver_core::hdr::{decode_sdr_eotf_rgb, mul_mat3_vec3, rec709_to_bt2020_matrix};

use super::geometry::{BlurGeometry, Crop, Effects, scissor_to_uv_bounds};
use super::{
    BackdropBlurPipeline, BackdropBlurRegion, BlurColorTarget, BlurPassStats, RenderInput,
    ScratchTargets, SharedResources, finite_offset, sanitize_corner_radius, sanitize_shadow_radius,
};

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub(super) struct BlurUniforms {
    rect: [f32; 4],
    output_and_style: [f32; 4],
    blur_params: [f32; 4],
    uv_bounds: [f32; 4],
    tint_rgba: [f32; 4],
    shadow_params: [f32; 4],
    shadow_color: [f32; 4],
    taps: [[f32; 4]; 8],
}

const _: () = {
    assert!(size_of::<BlurUniforms>() == 240);
    assert!(size_of::<BlurUniforms>() <= 256);
};

/// Precomputes normalized linear-filter paired Gaussian tap offsets and weights on CPU so
/// `fs_blur` executes zero `exp()` or division instructions per fragment.
///
/// Supports `radius` in `1..=32` (up to `16` paired taps packed 2 per `vec4<f32>`).
/// Returns `(center_weight, tap_count, packed_taps)`.
pub(super) fn compute_gaussian_taps(radius: u32, sigma: f32) -> (f32, u32, [[f32; 4]; 8]) {
    let clamped_radius = radius.clamp(1, 32);
    let safe_sigma = f64::from(sigma.max(0.5));
    let inv_two_sigma_sq = 0.5 / (safe_sigma * safe_sigma);

    let mut raw_taps = [(0.0_f64, 0.0_f64); 16];
    let mut tap_count = 0_usize;
    let mut weight_sum = 1.0_f64;

    let mut i = 1_u32;
    while i <= clamped_radius && tap_count < 16 {
        let fi = f64::from(i);
        let w1 = (-(fi * fi) * inv_two_sigma_sq).exp();
        if i < clamped_radius {
            let fi2 = f64::from(i + 1);
            let w2 = (-(fi2 * fi2) * inv_two_sigma_sq).exp();
            let w_pair = w1 + w2;
            let offset = (fi * w1 + fi2 * w2) / w_pair.max(1e-12);
            raw_taps[tap_count] = (offset, w_pair);
            weight_sum += 2.0 * w_pair;
        } else {
            raw_taps[tap_count] = (fi, w1);
            weight_sum += 2.0 * w1;
        }
        tap_count += 1;
        i += 2;
    }

    let inv_sum = 1.0 / weight_sum.max(1e-12);
    let center_weight = inv_sum as f32;
    let mut packed = [[0.0_f32; 4]; 8];
    for (idx, &(offset, weight)) in raw_taps[..tap_count].iter().enumerate() {
        let slot = idx / 2;
        let channel = (idx % 2) * 2;
        packed[slot][channel] = offset as f32;
        packed[slot][channel + 1] = (weight * inv_sum) as f32;
    }

    (center_weight, tap_count as u32, packed)
}

impl BlurUniforms {
    pub(super) fn separable_pair(
        (scratch_w, scratch_h): (u32, u32),
        blur_px: u32,
        color_target: BlurColorTarget,
    ) -> [Self; 2] {
        let half_radius = blur_px
            .clamp(1, super::MAX_BLUR_RADIUS_PX)
            .div_ceil(2)
            .clamp(1, 32);
        let sigma = (half_radius as f32) * 0.5;
        let (center_weight, tap_count, taps) = compute_gaussian_taps(half_radius, sigma);
        let max_blur_nits = match color_target {
            BlurColorTarget::HdrLinearBt2020 { white_nits, .. }
                if white_nits.is_finite() && white_nits > 0.0 =>
            {
                1.5 * white_nits
            }
            _ => 0.0,
        };
        let uv_bounds = scissor_to_uv_bounds([0, 0, scratch_w, scratch_h], scratch_w, scratch_h);
        let horizontal = Self {
            rect: [0.0, 0.0, scratch_w as f32, scratch_h as f32],
            output_and_style: [scratch_w as f32, scratch_h as f32, 0.0, 1.0],
            blur_params: [
                1.0 / scratch_w.max(1) as f32,
                0.0,
                tap_count as f32,
                center_weight,
            ],
            uv_bounds,
            tint_rgba: [0.0; 4],
            shadow_params: [max_blur_nits, 0.0, 0.0, 0.0],
            shadow_color: [0.0; 4],
            taps,
        };
        let vertical = Self {
            blur_params: [
                0.0,
                1.0 / scratch_h.max(1) as f32,
                tap_count as f32,
                center_weight,
            ],
            shadow_params: [0.0; 4],
            ..horizontal
        };
        [horizontal, vertical]
    }

    fn base(
        input: &RenderInput<'_>,
        region: &BackdropBlurRegion,
        crop: Option<Crop>,
        color_target: BlurColorTarget,
    ) -> Self {
        let (out_w, out_h) = input.output_size;
        let target_format = input.target_format;
        let opacity = f32::from(region.opacity_u8) / 255.0;
        let shadow_opacity = if region.blur_px > 0 { 1.0 } else { opacity };
        let corner_radius = sanitize_corner_radius(region.corner_radius_px);
        let shadow_offset = region.shadow_offset.map(finite_offset);
        let shadow_radius = sanitize_shadow_radius(region.shadow_radius_px);

        let sanitized_tint =
            sanitize_color_for_target(region.tint_rgba, target_format, color_target);
        let sanitized_shadow =
            sanitize_color_for_target(region.shadow_color, target_format, color_target);

        let mut base_uniforms = BlurUniforms {
            rect: [
                region.rect.x,
                region.rect.y,
                region.rect.width,
                region.rect.height,
            ],
            output_and_style: [out_w as f32, out_h as f32, corner_radius, opacity],
            blur_params: [0.0, 0.0, 0.0, 1.0],
            uv_bounds: scissor_to_uv_bounds([0, 0, out_w, out_h], out_w, out_h),
            tint_rgba: sanitized_tint,
            shadow_params: [
                shadow_offset[0],
                shadow_offset[1],
                shadow_radius,
                shadow_opacity,
            ],
            shadow_color: sanitized_shadow,
            taps: [[0.0; 4]; 8],
        };
        if let Some(crop) = crop {
            // Only shadow and composite use panel-local coordinates. Blur samples the full scene.
            let [x, y, _, _] = crop.rect;
            base_uniforms.rect[0] -= x as f32;
            base_uniforms.rect[1] -= y as f32;
            base_uniforms.blur_params = [x as f32, y as f32, 0.0, 1.0];
        }
        base_uniforms
    }
}

pub(super) struct BlurPlan {
    pub(super) scissor_h_half: [u32; 4],
    pub(super) scissor_v_half: [u32; 4],
    pub(super) composite: [u32; 4],
    pub(super) h_slot: u32,
    pub(super) v_slot: u32,
    pub(super) c_slot: u32,
    pub(super) cached_source_idx: Option<usize>,
    pub(super) transient_source_bg: Option<wgpu::BindGroup>,
}

// Plan all passes and assemble 1..=4 uniforms into a single stack batch so the entire
// region uploads with ONE `queue.write_buffer` call and never swaps uniform buffers mid-region.
pub(super) struct PassBatch {
    uniforms: [BlurUniforms; 4],
    len: usize,
    pub(super) blur: Option<BlurPlan>,
    pub(super) shadow: Option<([u32; 4], u32)>,
}

impl PassBatch {
    pub(super) fn uniforms(&self) -> &[BlurUniforms] {
        &self.uniforms[..self.len]
    }

    fn push(&mut self, uniform: BlurUniforms) -> u32 {
        let slot = self.len;
        self.uniforms[slot] = uniform;
        self.len += 1;
        slot as u32
    }

    fn add_blur(
        &mut self,
        geometry: &BlurGeometry,
        region: &BackdropBlurRegion,
        base: BlurUniforms,
        color_target: BlurColorTarget,
    ) -> [u32; 3] {
        let (scratch_w, scratch_h) = geometry.size;
        let (center_weight, tap_count, taps) =
            compute_gaussian_taps(geometry.radius, geometry.sigma);
        let [_, _, corner_radius, opacity] = base.output_and_style;
        let max_blur_nits = match color_target {
            BlurColorTarget::HdrLinearBt2020 { white_nits, .. }
                if white_nits.is_finite() && white_nits > 0.0 =>
            {
                1.5 * white_nits
            }
            _ => 0.0,
        };
        let horizontal = BlurUniforms {
            rect: [
                region.rect.x,
                region.rect.y,
                region.rect.width,
                region.rect.height,
            ],
            output_and_style: [scratch_w as f32, scratch_h as f32, corner_radius, opacity],
            blur_params: [1.0 / scratch_w as f32, 0.0, tap_count as f32, center_weight],
            // Pack the 1.5x chrome-white tap ceiling in the unused horizontal slot (0.0 on SDR/vertical).
            shadow_params: [max_blur_nits, 0.0, 0.0, 0.0],
            taps,
            ..base
        };
        let h = self.push(horizontal);
        let v = self.push(BlurUniforms {
            blur_params: [0.0, 1.0 / scratch_h as f32, tap_count as f32, center_weight],
            uv_bounds: scissor_to_uv_bounds(geometry.horizontal, scratch_w, scratch_h),
            shadow_params: [0.0; 4],
            ..horizontal
        });
        let c = self.push(BlurUniforms {
            uv_bounds: scissor_to_uv_bounds(geometry.vertical, scratch_w, scratch_h),
            ..base
        });
        [h, v, c]
    }
}

impl SharedResources {
    fn scene_binding(
        &mut self,
        input: &RenderInput<'_>,
    ) -> (Option<usize>, Option<wgpu::BindGroup>) {
        if let Some(key) = input.scene_source_key {
            let idx = self.get_or_create_cached_source_bind_group(
                input.ctx.device(),
                key,
                input.scene_source_view,
            );
            (Some(idx), None)
        } else {
            let bg = self.create_texture_bind_group(
                input.ctx.device(),
                input.scene_source_view,
                "kylver-backdrop-blur-scene-bg",
            );
            self.source_bind_group_allocations =
                self.source_bind_group_allocations.saturating_add(1);
            (None, Some(bg))
        }
    }
}

pub(super) struct RegionPlan<'a> {
    pub(super) region: &'a BackdropBlurRegion,
    pub(super) effects: Effects,
    pub(super) crop: Option<Crop>,
}

impl BackdropBlurPipeline {
    pub(super) fn prepare(
        &mut self,
        input: &RenderInput<'_>,
        plan: RegionPlan<'_>,
        stats: &mut BlurPassStats,
    ) -> PassBatch {
        let RegionPlan {
            region,
            effects,
            crop,
        } = plan;
        let ctx = input.ctx;
        let target_format = input.target_format;
        let color_target = self.color_target;
        let shared = self.shared.get_or_insert_with(|| SharedResources::new(ctx));
        shared.ensure_format_pipelines(ctx.device(), target_format);
        let base = BlurUniforms::base(input, region, crop, color_target);
        let mut batch = PassBatch {
            uniforms: [BlurUniforms::zeroed(); 4],
            len: 0,
            blur: None,
            shadow: None,
        };
        if effects.wants_blur
            && let Some(geometry) = BlurGeometry::new(region, input.output_size, crop)
        {
            let (scratch_w, scratch_h) = geometry.size;
            let need_scratch = self
                .scratch
                .as_ref()
                .is_none_or(|s| !s.matches(scratch_w, scratch_h, target_format));
            if need_scratch {
                self.scratch = Some(ScratchTargets::new(
                    ctx.device(),
                    shared,
                    geometry.size,
                    target_format,
                ));
                self.scratch_allocation_count = self.scratch_allocation_count.saturating_add(1);
            }
            let (cached_source_idx, transient_source_bg) = shared.scene_binding(input);
            let [h_slot, v_slot, c_slot] = batch.add_blur(&geometry, region, base, color_target);
            stats.blur_passes_executed = 2;
            stats.total_blur_pixels =
                u64::from(geometry.horizontal[2]) * u64::from(geometry.horizontal[3]);
            batch.blur = Some(BlurPlan {
                scissor_h_half: geometry.horizontal,
                scissor_v_half: geometry.vertical,
                composite: crop.map_or(geometry.composite, |c| c.local(geometry.composite)),
                h_slot,
                v_slot,
                c_slot,
                cached_source_idx,
                transient_source_bg,
            });
        }
        if let Some(scissor) = effects.shadow_scissor {
            let slot = batch.push(base);
            batch.shadow = Some((scissor, slot));
        }
        batch
    }
}

pub(super) fn sanitize_unit_f32(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn srgb_channel_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn sanitize_color_for_target(
    rgba: [f32; 4],
    target_format: wgpu::TextureFormat,
    color_target: BlurColorTarget,
) -> [f32; 4] {
    let r = sanitize_unit_f32(rgba[0]);
    let g = sanitize_unit_f32(rgba[1]);
    let b = sanitize_unit_f32(rgba[2]);
    let a = sanitize_unit_f32(rgba[3]);
    match color_target {
        BlurColorTarget::HdrLinearBt2020 {
            white_nits,
            sdr_eotf,
        } => {
            let safe_white = if white_nits.is_finite() && white_nits > 0.0 {
                white_nits
            } else {
                203.0
            };
            let lin_709 = decode_sdr_eotf_rgb([r, g, b], sdr_eotf);
            let lin_2020 = mul_mat3_vec3(rec709_to_bt2020_matrix(), lin_709);
            [
                lin_2020[0].max(0.0) * safe_white,
                lin_2020[1].max(0.0) * safe_white,
                lin_2020[2].max(0.0) * safe_white,
                a,
            ]
        }
        BlurColorTarget::AutoFromFormat if target_format.is_srgb() => [
            srgb_channel_to_linear(r),
            srgb_channel_to_linear(g),
            srgb_channel_to_linear(b),
            a,
        ],
        BlurColorTarget::AutoFromFormat => [r, g, b, a],
    }
}
