// SPDX-License-Identifier: MIT

use std::cell::RefCell;

use kylver_tokens::{BorderPlacement, ResolvedBorderStyle, Rgba};
use rune::{El, Pixels, SurfaceFit, el};

const PIXELS_CACHE_CAP: usize = 8;
const AA_PAD: f32 = 2.0;
const PREVIEW_SCALE: f32 = 2.0;

pub(super) struct BrushedMetalPreviewSpec<'a> {
    pub(super) win_size: (f32, f32),
    pub(super) radius: f32,
    pub(super) border: &'a ResolvedBorderStyle,
    pub(super) is_light: bool,
}

pub(super) struct BrushedMetalPlateSpec<'a> {
    pub(super) size: (f32, f32),
    pub(super) base_color: Rgba,
    pub(super) border: &'a ResolvedBorderStyle,
    pub(super) is_light: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BrushedRingCacheKey {
    win_w_q: u16,
    win_h_q: u16,
    radius_q: u16,
    thickness_q: u16,
    opacity_q: u16,
    placement: u8,
    rgb8: [u8; 3],
    is_light: bool,
}

impl BrushedRingCacheKey {
    fn from_spec(spec: &BrushedMetalPreviewSpec<'_>) -> Self {
        let c = spec.border.color;
        let eff_thickness = spec.border.thickness.clamp(2.0, 16.0);
        let placement = match spec.border.placement {
            BorderPlacement::Outside => 0,
            BorderPlacement::Center => 1,
            BorderPlacement::Inside => 2,
        };
        let radius_q = if spec.radius > 0.0 {
            ((spec.radius.clamp(0.0, 64.0) * 4.0).round() as u16).max(1)
        } else {
            0
        };
        Self {
            win_w_q: (spec.win_size.0.max(1.0) * 4.0).round() as u16,
            win_h_q: (spec.win_size.1.max(1.0) * 4.0).round() as u16,
            radius_q,
            thickness_q: (eff_thickness * 10.0).round() as u16,
            opacity_q: (spec.border.opacity.clamp(0.0, 1.0) * 255.0).round() as u16,
            placement,
            rgb8: [to_u8(c.r), to_u8(c.g), to_u8(c.b)],
            is_light: spec.is_light,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BrushedPlateCacheKey {
    w_q: u16,
    h_q: u16,
    base_rgb8: [u8; 3],
    tint_rgb8: [u8; 3],
    is_light: bool,
}

impl BrushedPlateCacheKey {
    fn from_spec(spec: &BrushedMetalPlateSpec<'_>) -> Self {
        let b = spec.base_color;
        let t = spec.border.color;
        Self {
            w_q: (spec.size.0.max(1.0) * 4.0).round() as u16,
            h_q: (spec.size.1.max(1.0) * 4.0).round() as u16,
            base_rgb8: [to_u8(b.r), to_u8(b.g), to_u8(b.b)],
            tint_rgb8: [to_u8(t.r), to_u8(t.g), to_u8(t.b)],
            is_light: spec.is_light,
        }
    }
}

thread_local! {
    static BRUSHED_RING_CACHE: RefCell<Vec<(BrushedRingCacheKey, Pixels)>> =
        const { RefCell::new(Vec::new()) };
    static BRUSHED_PLATE_CACHE: RefCell<Vec<(BrushedPlateCacheKey, Pixels)>> =
        const { RefCell::new(Vec::new()) };
}

struct BrushedRingField {
    half: [f32; 2],
    center: [f32; 2],
    outer_radius: f32,
    ring_w: f32,
    opacity: f32,
    is_light: bool,
    alloy: [f32; 3],
}

impl BrushedRingField {
    fn from_spec(spec: &BrushedMetalPreviewSpec<'_>) -> (Self, f32) {
        let ring_w = spec.border.thickness.clamp(2.0, 16.0);
        let expand = match spec.border.placement {
            BorderPlacement::Outside => ring_w,
            BorderPlacement::Center => ring_w * 0.5,
            BorderPlacement::Inside => 0.0,
        };
        let outer_w = spec.win_size.0 + expand * 2.0;
        let outer_h = spec.win_size.1 + expand * 2.0;
        let half = [outer_w * 0.5, outer_h * 0.5];
        let outer_radius = if spec.radius > 0.0 {
            (spec.radius + expand).min(half[0].min(half[1]))
        } else {
            0.0
        };
        let pad = expand + AA_PAD;
        let field = Self {
            half,
            center: [AA_PAD + half[0], AA_PAD + half[1]],
            outer_radius,
            ring_w,
            opacity: spec.border.opacity.clamp(0.0, 1.0),
            is_light: spec.is_light,
            alloy: alloy_linear(spec.border.color, spec.is_light),
        };
        (field, pad)
    }

    fn rasterize_bytes(&self) -> (u32, u32, Vec<u8>) {
        let w = ((self.half[0] * 2.0 + AA_PAD * 2.0) * PREVIEW_SCALE).round() as usize;
        let h = ((self.half[1] * 2.0 + AA_PAD * 2.0) * PREVIEW_SCALE).round() as usize;
        let mut rgba = vec![0_u8; w * h * 4];
        let inv_scale = 1.0 / PREVIEW_SCALE;

        for py in 0..h {
            let fy = (py as f32 + 0.5) * inv_scale - self.center[1];
            for px in 0..w {
                let fx = (px as f32 + 0.5) * inv_scale - self.center[0];
                let d = self.sd_rounded_rect([fx, fy]);
                let cov = ring_coverage(d, self.ring_w);
                let out_a = (cov * self.opacity).clamp(0.0, 1.0);
                if out_a <= 1e-3 {
                    continue;
                }
                let rgb = self.shade_ring([fx, fy], d);
                let idx = (py * w + px) * 4;
                rgba[idx] = to_u8(linear_to_srgb(rgb[0]));
                rgba[idx + 1] = to_u8(linear_to_srgb(rgb[1]));
                rgba[idx + 2] = to_u8(linear_to_srgb(rgb[2]));
                rgba[idx + 3] = to_u8(out_a);
            }
        }
        (w as u32, h as u32, rgba)
    }

    fn shade_ring(&self, pos: [f32; 2], d: f32) -> [f32; 3] {
        let gv = self.sd_grad(pos);
        let t = ((-d) / self.ring_w.max(1.0)).clamp(0.0, 1.0);
        let outer_chamfer = 1.0 - smoothstep([0.0, 0.28, t]);
        let inner_chamfer = smoothstep([0.72, 1.0, t]);
        let slope = (outer_chamfer - inner_chamfer) * 0.78;
        let grain = brushed_grain(pos[0], pos[1]);

        let nx = gv[0] * slope + grain * 0.06;
        let ny = gv[1] * slope + grain * 0.22;
        let inv_n = 1.0 / (nx * nx + ny * ny + 1.0).sqrt();
        let n = [nx * inv_n, ny * inv_n, inv_n];

        let uv = [
            (pos[0] / (self.half[0] * 2.0).max(1.0) + 0.5).clamp(0.0, 1.0),
            (pos[1] / (self.half[1] * 2.0).max(1.0) + 0.5).clamp(0.0, 1.0),
        ];
        let env = preview_wallpaper_env(uv, n, self.is_light);
        let fresnel = (1.0 - n[2]).clamp(0.0, 1.0).powi(4);
        let aniso = 0.88 + 0.24 * grain;
        let rim =
            (outer_chamfer * 0.35 + inner_chamfer * 0.2) * (if self.is_light { 0.85 } else { 1.0 });

        std::array::from_fn(|ch| {
            let f0 = self.alloy[ch];
            let spec_f = f0 + (1.0 - f0) * fresnel;
            let base = f0 * (0.28 + 0.14 * grain);
            let lit = base + spec_f * env[ch] * aniso + rim * env[ch];
            shoulder(lit)
        })
    }

    fn sd_rounded_rect(&self, pos: [f32; 2]) -> f32 {
        let qx = pos[0].abs() - self.half[0] + self.outer_radius;
        let qy = pos[1].abs() - self.half[1] + self.outer_radius;
        qx.max(qy).min(0.0) + qx.max(0.0).hypot(qy.max(0.0)) - self.outer_radius
    }

    fn sd_grad(&self, pos: [f32; 2]) -> [f32; 2] {
        let e = 0.5;
        let gx =
            self.sd_rounded_rect([pos[0] + e, pos[1]]) - self.sd_rounded_rect([pos[0] - e, pos[1]]);
        let gy =
            self.sd_rounded_rect([pos[0], pos[1] + e]) - self.sd_rounded_rect([pos[0], pos[1] - e]);
        let len = gx.hypot(gy).max(1e-4);
        [gx / len, gy / len]
    }
}

fn rasterize_plate_bytes(spec: &BrushedMetalPlateSpec<'_>) -> (u32, u32, Vec<u8>) {
    let w = (spec.size.0.max(1.0) * PREVIEW_SCALE).round() as usize;
    let h = (spec.size.1.max(1.0) * PREVIEW_SCALE).round() as usize;
    let mut rgba = vec![0_u8; w * h * 4];
    let inv_scale = 1.0 / PREVIEW_SCALE;

    let base_lin = [
        srgb_to_linear(spec.base_color.r),
        srgb_to_linear(spec.base_color.g),
        srgb_to_linear(spec.base_color.b),
    ];
    let tint_lin = alloy_linear(spec.border.color, spec.is_light);
    let mix_tint = if spec.is_light { 0.16 } else { 0.22 };
    let plate_base: [f32; 3] =
        std::array::from_fn(|ch| base_lin[ch] * (1.0 - mix_tint) + tint_lin[ch] * mix_tint);
    let spec_weight = if spec.is_light { 0.16 } else { 0.22 };

    for py in 0..h {
        let fy = (py as f32 + 0.5) * inv_scale;
        let v = (fy / spec.size.1.max(1.0)).clamp(0.0, 1.0);
        let top_sheen = (1.0 - smoothstep([0.0, 0.18, v])) * 0.10;
        let bot_shade = smoothstep([0.82, 1.0, v]) * 0.08;
        for px in 0..w {
            let fx = (px as f32 + 0.5) * inv_scale;
            let u = (fx / spec.size.0.max(1.0)).clamp(0.0, 1.0);
            let grain = brushed_grain(fx, fy);
            let n = [grain * 0.05, grain * 0.18 + (v - 0.5) * 0.12, 0.98];
            let env = preview_wallpaper_env([u, v], n, spec.is_light);

            let mut rgb: [f32; 3] = std::array::from_fn(|ch| {
                let raw = plate_base[ch] * (0.94 + 0.10 * grain + top_sheen - bot_shade)
                    + env[ch] * spec_weight * (0.75 + 0.25 * grain) * (0.5 + 0.5 * plate_base[ch]);
                raw.clamp(0.0, 1.0)
            });

            // Keep titlebar plate luminance bounded near the theme's raised surface so text stays legible.
            let target_luma = 0.2126 * base_lin[0] + 0.7152 * base_lin[1] + 0.0722 * base_lin[2];
            let cur_luma = (0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2]).max(1e-4);
            let (lo, hi) = if spec.is_light {
                (
                    (target_luma * 0.86).max(0.55),
                    (target_luma * 1.06).min(0.96),
                )
            } else {
                (
                    (target_luma * 0.85).max(0.015),
                    (target_luma * 1.45).min(0.18),
                )
            };
            let clamped = cur_luma.clamp(lo, hi);
            let gain = clamped / cur_luma;
            for ch in &mut rgb {
                *ch = (*ch * gain).clamp(0.0, 1.0);
            }

            let idx = (py * w + px) * 4;
            rgba[idx] = to_u8(linear_to_srgb(rgb[0]));
            rgba[idx + 1] = to_u8(linear_to_srgb(rgb[1]));
            rgba[idx + 2] = to_u8(linear_to_srgb(rgb[2]));
            rgba[idx + 3] = 255;
        }
    }

    (w as u32, h as u32, rgba)
}

fn cached_brushed_ring_pixels(
    field: &BrushedRingField,
    spec: &BrushedMetalPreviewSpec<'_>,
) -> Pixels {
    let key = BrushedRingCacheKey::from_spec(spec);
    BRUSHED_RING_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        if let Some(pos) = cache.iter().position(|(k, _)| *k == key) {
            let entry = cache.remove(pos);
            let out = entry.1.clone();
            cache.push(entry);
            return out;
        }
        let (w, h, rgba) = field.rasterize_bytes();
        let pixels = Pixels::from_rgba(w, h, rgba);
        if cache.len() >= PIXELS_CACHE_CAP {
            cache.remove(0);
        }
        cache.push((key, pixels.clone()));
        pixels
    })
}

fn cached_brushed_plate_pixels(spec: &BrushedMetalPlateSpec<'_>) -> Pixels {
    let key = BrushedPlateCacheKey::from_spec(spec);
    BRUSHED_PLATE_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        if let Some(pos) = cache.iter().position(|(k, _)| *k == key) {
            let entry = cache.remove(pos);
            let out = entry.1.clone();
            cache.push(entry);
            return out;
        }
        let (w, h, rgba) = rasterize_plate_bytes(spec);
        let pixels = Pixels::from_rgba(w, h, rgba);
        if cache.len() >= PIXELS_CACHE_CAP {
            cache.remove(0);
        }
        cache.push((key, pixels.clone()));
        pixels
    })
}

pub(super) fn apply_brushed_metal_preview_border(
    frame: El,
    spec: BrushedMetalPreviewSpec<'_>,
) -> El {
    let (field, pad) = BrushedRingField::from_spec(&spec);
    let px = cached_brushed_ring_pixels(&field, &spec);
    let pin = -pad;
    frame.child(
        el().pin(Some(pin), Some(pin), Some(pin), Some(pin))
            .pixels_fit(&px, SurfaceFit::Fill)
            .a11y_hidden(),
    )
}

pub(super) fn brushed_metal_preview_titlebar_plate(spec: BrushedMetalPlateSpec<'_>) -> El {
    let px = cached_brushed_plate_pixels(&spec);
    el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .pixels_fit(&px, SurfaceFit::Fill)
        .a11y_hidden()
}

fn alloy_linear(rgba: Rgba, is_light: bool) -> [f32; 3] {
    let c = [
        rgba.r.clamp(0.0, 1.0),
        rgba.g.clamp(0.0, 1.0),
        rgba.b.clamp(0.0, 1.0),
    ];
    let luma = 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
    let target = if is_light { 0.56 } else { 0.62 };
    let lift = ((target - luma) / target).clamp(0.0, 1.0) * 0.42;
    let metal = [0.80, 0.83, 0.87];
    std::array::from_fn(|ch| srgb_to_linear(c[ch] + (metal[ch] - c[ch]) * lift))
}

fn brushed_grain(x: f32, y: f32) -> f32 {
    let row_a = (y * 1.45 + (x * 0.035).sin() * 0.65).sin();
    let row_b = (y * 3.10 + (x * 0.018 + 1.3).cos() * 0.90).sin();
    let streak = (x * 0.075 + y * 0.42).cos();
    (row_a * 0.48 + row_b * 0.34 + streak * 0.18).clamp(-1.0, 1.0)
}

fn preview_wallpaper_env(uv: [f32; 2], n: [f32; 3], is_light: bool) -> [f32; 3] {
    // Stylized diagonal wallpaper light field for the offline settings preview card.
    let rx = (uv[0] + n[0] * 0.35).clamp(0.0, 1.0);
    let ry = (uv[1] + n[1] * 0.35).clamp(0.0, 1.0);
    let diag = (rx * 0.75 + ry * 0.55).clamp(0.0, 1.0);
    let key_band = (-(rx * 0.82 + ry * 0.58 - 0.48).powi(2) / 0.045).exp();
    let fill_band = (-(rx * 0.65 - ry * 0.45 - 0.32).powi(2) / 0.08).exp();
    let gain = if is_light { 0.88 } else { 1.05 };
    let cool = [0.58, 0.74, 0.98];
    let warm = [1.02, 0.84, 0.64];
    std::array::from_fn(|ch| {
        let dome = cool[ch] * (1.0 - diag) + warm[ch] * diag;
        (dome * 0.46 + key_band * 1.15 * warm[ch] + fill_band * 0.52 * cool[ch]) * gain
    })
}

fn ring_coverage(d: f32, ring_w: f32) -> f32 {
    let inside = (0.5 - d).clamp(0.0, 1.0);
    inside * (0.5 + d + ring_w).clamp(0.0, 1.0)
}

fn srgb_to_linear(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.0031308 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

fn shoulder(c: f32) -> f32 {
    let c = c.max(0.0);
    if c <= 0.80 {
        c
    } else {
        0.80 + 0.20 * (1.0 - (-(c - 0.80) / 0.20).exp())
    }
}

fn smoothstep([edge0, edge1, x]: [f32; 3]) -> f32 {
    let denom = edge1 - edge0;
    if denom.abs() <= 1e-6 {
        return if x >= edge1 { 1.0 } else { 0.0 };
    }
    let t = ((x - edge0) / denom).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

#[cfg(test)]
mod tests {
    use kylver_tokens::{BorderEdges, BorderEffect, StyleColorRef};

    use super::*;

    fn test_brushed_border(thickness: f32, placement: BorderPlacement) -> ResolvedBorderStyle {
        ResolvedBorderStyle {
            enabled: true,
            color_ref: StyleColorRef::token("border.accent"),
            color: Rgba {
                r: 0.72,
                g: 0.78,
                b: 0.86,
                a: 1.0,
            },
            thickness,
            opacity: 1.0,
            placement,
            edges: BorderEdges::All,
            effect: BorderEffect::BrushedMetal,
        }
    }

    #[test]
    fn brushed_metal_preview_renders_ring_and_reuses_cache_across_two_px_floor() {
        let zero = test_brushed_border(0.0, BorderPlacement::Outside);
        let two = test_brushed_border(2.0, BorderPlacement::Outside);
        let s0 = BrushedMetalPreviewSpec {
            win_size: (184.0, 96.0),
            radius: 8.0,
            border: &zero,
            is_light: false,
        };
        let s2 = BrushedMetalPreviewSpec {
            win_size: (184.0, 96.0),
            radius: 8.0,
            border: &two,
            is_light: false,
        };
        assert_eq!(
            BrushedRingCacheKey::from_spec(&s0),
            BrushedRingCacheKey::from_spec(&s2)
        );
        let (field, _) = BrushedRingField::from_spec(&s0);
        let (_, _, rgba) = field.rasterize_bytes();
        let lit = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[3] > 200)
            .count();
        assert!(lit > 800, "expected brushed metal ring pixels, got {lit}");

        let p1 = cached_brushed_ring_pixels(&field, &s0);
        let p2 = cached_brushed_ring_pixels(&BrushedRingField::from_spec(&s2).0, &s2);
        assert_eq!(p1.signature(), p2.signature());
    }

    #[test]
    fn brushed_metal_preview_distinguishes_placements_corners_and_straight_alpha() {
        let out_b = test_brushed_border(6.0, BorderPlacement::Outside);
        let ctr_b = test_brushed_border(6.0, BorderPlacement::Center);
        let in_b = test_brushed_border(6.0, BorderPlacement::Inside);
        let half_b = ResolvedBorderStyle {
            opacity: 0.5,
            ..out_b.clone()
        };
        let make = |border, radius| BrushedMetalPreviewSpec {
            win_size: (184.0, 96.0),
            radius,
            border,
            is_light: false,
        };
        assert_ne!(
            BrushedRingCacheKey::from_spec(&make(&out_b, 0.0)),
            BrushedRingCacheKey::from_spec(&make(&out_b, 0.05))
        );
        assert_ne!(
            BrushedRingCacheKey::from_spec(&make(&out_b, 0.0)),
            BrushedRingCacheKey::from_spec(&make(&ctr_b, 0.0))
        );
        assert_ne!(
            BrushedRingCacheKey::from_spec(&make(&ctr_b, 0.0)),
            BrushedRingCacheKey::from_spec(&make(&in_b, 0.0))
        );

        let (f_full, pad_out) = BrushedRingField::from_spec(&make(&out_b, 0.0));
        let (_, pad_ctr) = BrushedRingField::from_spec(&make(&ctr_b, 0.0));
        let (_, pad_in) = BrushedRingField::from_spec(&make(&in_b, 0.0));
        assert_eq!(
            (pad_out > pad_ctr, pad_ctr > pad_in, f_full.outer_radius),
            (true, true, 0.0)
        );

        let (_, _, rgba_full) = f_full.rasterize_bytes();
        let (_, _, rgba_half) = BrushedRingField::from_spec(&make(&half_b, 0.0))
            .0
            .rasterize_bytes();
        let (a, b) = rgba_full
            .as_chunks::<4>()
            .0
            .iter()
            .zip(rgba_half.as_chunks::<4>().0.iter())
            .find(|(p, _)| p[3] == 255)
            .expect("opaque ring pixel");
        assert_eq!(&a[..3], &b[..3]);
        assert!((126..=129).contains(&b[3]));
    }

    #[test]
    fn brushed_metal_plate_preview_renders_opaque_and_caches() {
        let border = test_brushed_border(3.0, BorderPlacement::Outside);
        let spec = BrushedMetalPlateSpec {
            size: (184.0, 28.0),
            base_color: Rgba {
                r: 0.14,
                g: 0.16,
                b: 0.20,
                a: 1.0,
            },
            border: &border,
            is_light: false,
        };
        let p1 = cached_brushed_plate_pixels(&spec);
        let p2 = cached_brushed_plate_pixels(&spec);
        assert_eq!(p1.signature(), p2.signature());
    }
}
