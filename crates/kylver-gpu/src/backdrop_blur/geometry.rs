// SPDX-License-Identifier: MIT

//! Output mapping, visible effects, panel crops and half-resolution blur scissors.
use super::plan::sanitize_unit_f32;
use super::{BackdropBlurRegion, MAX_BLUR_RADIUS_PX, MAX_SHADOW_RADIUS_PX, OutputTransform, Rect};

fn positive(value: f32) -> bool {
    value.is_finite() && value > 0.0
}

fn valid_rect(rect: Rect) -> bool {
    [rect.x, rect.y, rect.width, rect.height]
        .into_iter()
        .all(f32::is_finite)
        && rect.width > 0.0
        && rect.height > 0.0
}

/// Computes the output-clamped scissor rectangle `[x, y, width, height]` covering `region`
/// expanded by `halo_px` on all four sides.
///
/// Returns `None` if the output dimensions are zero, if `region` has non-finite or non-positive
/// dimensions, or if the expanded rectangle does not intersect `[0..output_w, 0..output_h]`.
#[must_use]
pub fn compute_scissor_rect(
    region: Rect,
    halo_px: u32,
    output_w: u32,
    output_h: u32,
) -> Option<[u32; 4]> {
    if output_w == 0 || output_h == 0 {
        return None;
    }
    if !valid_rect(region) {
        return None;
    }

    let halo = f64::from(halo_px);
    let out_w = f64::from(output_w);
    let out_h = f64::from(output_h);

    let min_x = (f64::from(region.x) - halo).floor().clamp(0.0, out_w);
    let min_y = (f64::from(region.y) - halo).floor().clamp(0.0, out_h);
    let max_x = (f64::from(region.x) + f64::from(region.width) + halo)
        .ceil()
        .clamp(0.0, out_w);
    let max_y = (f64::from(region.y) + f64::from(region.height) + halo)
        .ceil()
        .clamp(0.0, out_h);

    let x0 = min_x as u32;
    let y0 = min_y as u32;
    let x1 = max_x as u32;
    let y1 = max_y as u32;

    if x1 <= x0 || y1 <= y0 {
        return None;
    }

    Some([x0, y0, x1 - x0, y1 - y0])
}

pub(super) fn sanitize_output_scale(output_scale: f32) -> f32 {
    if output_scale.is_finite() && output_scale > 0.0 {
        output_scale.clamp(0.5, 4.0)
    } else {
        1.0
    }
}

pub(super) struct OutputGeometry {
    pub(super) logical_size: [f32; 2],
    pub(super) phys_size: (u32, u32),
    pub(super) output_scale: f32,
    pub(super) transform: OutputTransform,
}
impl OutputGeometry {
    fn logical_dimensions(&self) -> (f32, f32) {
        let Self {
            logical_size,
            phys_size,
            output_scale,
            transform,
        } = *self;
        if logical_size.into_iter().all(positive) {
            return (logical_size[0], logical_size[1]);
        }
        let scale = sanitize_output_scale(output_scale);
        let pw = (phys_size.0.max(1) as f32) / scale;
        let ph = (phys_size.1.max(1) as f32) / scale;
        if transform.swaps_axes() {
            (ph.max(1.0), pw.max(1.0))
        } else {
            (pw.max(1.0), ph.max(1.0))
        }
    }

    pub(super) fn physical_rect(&self, rect: Rect) -> Rect {
        let phys_size = self.phys_size;
        let transform = self.transform;
        if phys_size.0 == 0 || phys_size.1 == 0 {
            return Rect::default();
        }
        if !valid_rect(rect) {
            return Rect::default();
        }
        let (lw, lh) = self.logical_dimensions();
        let pw = phys_size.0 as f32;
        let ph = phys_size.1 as f32;

        let sx0 = rect.x / lw;
        let sx1 = (rect.x + rect.width) / lw;
        let sy0 = rect.y / lh;
        let sy1 = (rect.y + rect.height) / lh;

        let (px0, px1, py0, py1) = match transform {
            OutputTransform::Normal => (sx0 * pw, sx1 * pw, sy0 * ph, sy1 * ph),
            OutputTransform::Rotate90 => (sy0 * pw, sy1 * pw, (1.0 - sx1) * ph, (1.0 - sx0) * ph),
            OutputTransform::Rotate180 => (
                (1.0 - sx1) * pw,
                (1.0 - sx0) * pw,
                (1.0 - sy1) * ph,
                (1.0 - sy0) * ph,
            ),
            OutputTransform::Rotate270 => ((1.0 - sy1) * pw, (1.0 - sy0) * pw, sx0 * ph, sx1 * ph),
            OutputTransform::Flipped => ((1.0 - sx1) * pw, (1.0 - sx0) * pw, sy0 * ph, sy1 * ph),
            OutputTransform::Flipped90 => (sy0 * pw, sy1 * pw, sx0 * ph, sx1 * ph),
            OutputTransform::Flipped180 => (sx0 * pw, sx1 * pw, (1.0 - sy1) * ph, (1.0 - sy0) * ph),
            OutputTransform::Flipped270 => (
                (1.0 - sy1) * pw,
                (1.0 - sy0) * pw,
                (1.0 - sx1) * ph,
                (1.0 - sx0) * ph,
            ),
        };

        Rect::new(px0, py0, (px1 - px0).max(0.0), (py1 - py0).max(0.0))
    }

    pub(super) fn physical_offset(&self, offset: [f32; 2]) -> [f32; 2] {
        let phys_size = self.phys_size;
        let transform = self.transform;
        if phys_size.0 == 0 || phys_size.1 == 0 {
            return [0.0, 0.0];
        }
        let dx = if offset[0].is_finite() {
            offset[0]
        } else {
            0.0
        };
        let dy = if offset[1].is_finite() {
            offset[1]
        } else {
            0.0
        };
        let (lw, lh) = self.logical_dimensions();
        let pw = phys_size.0 as f32;
        let ph = phys_size.1 as f32;

        match transform {
            OutputTransform::Normal => [dx * (pw / lw), dy * (ph / lh)],
            OutputTransform::Rotate90 => [dy * (pw / lh), -dx * (ph / lw)],
            OutputTransform::Rotate180 => [-dx * (pw / lw), -dy * (ph / lh)],
            OutputTransform::Rotate270 => [-dy * (pw / lh), dx * (ph / lw)],
            OutputTransform::Flipped => [-dx * (pw / lw), dy * (ph / lh)],
            OutputTransform::Flipped90 => [dy * (pw / lh), dx * (ph / lw)],
            OutputTransform::Flipped180 => [dx * (pw / lw), -dy * (ph / lh)],
            OutputTransform::Flipped270 => [-dy * (pw / lh), -dx * (ph / lw)],
        }
    }
}

fn compute_shadow_scissor(
    region: &BackdropBlurRegion,
    output_w: u32,
    output_h: u32,
) -> Option<[u32; 4]> {
    if !positive(region.shadow_radius_px) || sanitize_unit_f32(region.shadow_color[3]) <= 0.0 {
        return None;
    }
    if !region.shadow_offset.into_iter().all(f32::is_finite) {
        return None;
    }

    let clamped_radius = region.shadow_radius_px.min(MAX_SHADOW_RADIUS_PX);
    let shadow_halo = (3.0 * clamped_radius).ceil() as u32;
    let shadow_rect = Rect::new(
        region.rect.x + region.shadow_offset[0],
        region.rect.y + region.shadow_offset[1],
        region.rect.width,
        region.rect.height,
    );
    compute_scissor_rect(shadow_rect, shadow_halo, output_w, output_h)
}

pub(super) fn scissor_to_uv_bounds(scissor: [u32; 4], out_w: u32, out_h: u32) -> [f32; 4] {
    let w = out_w as f32;
    let h = out_h as f32;
    let min_x = (scissor[0] as f32 + 0.5) / w;
    let min_y = (scissor[1] as f32 + 0.5) / h;
    let max_x = ((scissor[0] + scissor[2]) as f32 - 0.5).max(scissor[0] as f32 + 0.5) / w;
    let max_y = ((scissor[1] + scissor[3]) as f32 - 0.5).max(scissor[1] as f32 + 0.5) / h;
    [min_x, min_y, max_x, max_y]
}

fn union_optional_scissors(a: Option<[u32; 4]>, b: Option<[u32; 4]>) -> Option<[u32; 4]> {
    match (a, b) {
        (Some(sa), Some(sb)) => {
            let x0 = sa[0].min(sb[0]);
            let y0 = sa[1].min(sb[1]);
            let x1 = sa[0].saturating_add(sa[2]).max(sb[0].saturating_add(sb[2]));
            let y1 = sa[1].saturating_add(sa[3]).max(sb[1].saturating_add(sb[3]));
            (x1 > x0 && y1 > y0).then_some([x0, y0, x1 - x0, y1 - y0])
        }
        (Some(s), None) | (None, Some(s)) => Some(s),
        (None, None) => None,
    }
}

impl BackdropBlurRegion {
    pub(super) fn visible_effects(&self, (out_w, out_h): (u32, u32)) -> Option<Effects> {
        let region = self;
        let panel_visible = compute_scissor_rect(region.rect, 0, out_w, out_h).is_some();
        let wants_blur = region.blur_px > 0 && panel_visible;

        // Clear frosted glass (`blur_px > 0 && opacity_u8 == 0`) is still a visible glass pane
        // (matching `direct_scanout`), whereas `blur_px == 0 && opacity_u8 == 0` is invisible.
        let has_visible_surface = region.blur_px > 0 || region.opacity_u8 > 0;
        let shadow_scissor = if has_visible_surface {
            compute_shadow_scissor(region, out_w, out_h)
        } else {
            None
        };
        if !wants_blur && shadow_scissor.is_none() {
            return None;
        }
        Some(Effects {
            wants_blur,
            shadow_scissor,
        })
    }
}

pub(super) struct Effects {
    pub(super) wants_blur: bool,
    pub(super) shadow_scissor: Option<[u32; 4]>,
}

impl Effects {
    pub(super) fn crop(
        &self,
        region: &BackdropBlurRegion,
        (out_w, out_h): (u32, u32),
    ) -> Option<Crop> {
        let composite = if self.wants_blur {
            compute_scissor_rect(region.rect, 1, out_w, out_h)
        } else {
            None
        };
        let rect = union_optional_scissors(composite, self.shadow_scissor)?;
        Some(Crop { rect, composite })
    }
}

#[derive(Clone, Copy)]
pub(super) struct Crop {
    pub(super) rect: [u32; 4],
    composite: Option<[u32; 4]>,
}

impl Crop {
    pub(super) fn local(self, [x, y, w, h]: [u32; 4]) -> [u32; 4] {
        [
            x.saturating_sub(self.rect[0]),
            y.saturating_sub(self.rect[1]),
            w,
            h,
        ]
    }
}

pub(super) struct BlurGeometry {
    pub(super) size: (u32, u32),
    pub(super) radius: u32,
    pub(super) sigma: f32,
    pub(super) horizontal: [u32; 4],
    pub(super) vertical: [u32; 4],
    pub(super) composite: [u32; 4],
}

impl BlurGeometry {
    pub(super) fn new(
        region: &BackdropBlurRegion,
        (out_w, out_h): (u32, u32),
        crop: Option<Crop>,
    ) -> Option<Self> {
        if crop.is_some_and(|c| c.composite.is_none()) {
            return None;
        }
        let blur_radius = region.blur_px.min(MAX_BLUR_RADIUS_PX);
        let blur_sigma = (blur_radius as f32 * 0.5).max(0.75);
        let scratch_w = out_w.div_ceil(2).max(1);
        let scratch_h = out_h.div_ceil(2).max(1);
        let half_radius = blur_radius.div_ceil(2).clamp(1, 32);
        let half_sigma = (blur_sigma * 0.5).max(0.5);

        // Map full-res rect into half-res scratch coordinates using exact `scratch / out`
        // ratio (exact 0.5 for even dims, edge-aligned for odd dims like 255×191).
        let scale_x = (scratch_w as f32) / (out_w as f32);
        let scale_y = (scratch_h as f32) / (out_h as f32);
        let half_rect = Rect::new(
            region.rect.x * scale_x,
            region.rect.y * scale_y,
            region.rect.width * scale_x,
            region.rect.height * scale_y,
        );
        let horizontal = compute_scissor_rect(
            half_rect,
            half_radius.saturating_add(1),
            scratch_w,
            scratch_h,
        );
        let vertical = compute_scissor_rect(half_rect, 1, scratch_w, scratch_h);
        let composite = match crop {
            Some(c) => c.composite,
            None => compute_scissor_rect(region.rect, 1, out_w, out_h),
        };
        Some(Self {
            size: (scratch_w, scratch_h),
            radius: half_radius,
            sigma: half_sigma,
            horizontal: horizontal?,
            vertical: vertical?,
            composite: composite?,
        })
    }
}
