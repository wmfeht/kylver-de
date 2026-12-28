// SPDX-License-Identifier: MIT

use std::cell::RefCell;
use std::f32::consts::TAU;

use kylver_tokens::{BorderPlacement, ResolvedBorderStyle, Rgba};
use rune::{El, Pixels, SurfaceFit, el};

const PIXELS_CACHE_CAP: usize = 8;
const AA_PAD: f32 = 2.0;
const PREVIEW_SCALE: f32 = 2.0;

pub(super) struct LiquidMetalPreviewSpec<'a> {
    pub(super) win_size: (f32, f32),
    pub(super) radius: f32,
    pub(super) border: &'a ResolvedBorderStyle,
    pub(super) is_light: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MetalCacheKey {
    win_w_q: u16,
    win_h_q: u16,
    radius_q: u16,
    thickness_q: u16,
    opacity_q: u16,
    placement: u8,
    rgb8: [u8; 3],
    is_light: bool,
}

impl MetalCacheKey {
    fn from_spec(spec: &LiquidMetalPreviewSpec<'_>) -> Self {
        let c = spec.border.color;
        let eff_thickness = spec.border.thickness.clamp(3.0, 16.0);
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

thread_local! {
    static METAL_PIXELS_CACHE: RefCell<Vec<(MetalCacheKey, Pixels)>> = const { RefCell::new(Vec::new()) };
}

struct MetalField {
    half: [f32; 2],
    center: [f32; 2],
    outer_radius: f32,
    tube_w: f32,
    opacity: f32,
    contrast: f32,
    tint: [f32; 3],
    light: [f32; 3],
}

#[derive(Clone, Copy)]
struct TubeHit {
    pos: [f32; 2],
    d: f32,
}

impl MetalField {
    fn from_spec(spec: &LiquidMetalPreviewSpec<'_>) -> (Self, f32) {
        let tube_w = spec.border.thickness.clamp(3.0, 16.0);
        let expand = match spec.border.placement {
            BorderPlacement::Outside => tube_w,
            BorderPlacement::Center => tube_w * 0.5,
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
        let (tint, light) = metal_palette(spec.border.color);
        let field = Self {
            half,
            center: [AA_PAD + half[0], AA_PAD + half[1]],
            outer_radius,
            tube_w,
            opacity: spec.border.opacity.clamp(0.0, 1.0),
            contrast: if spec.is_light { 1.25 } else { 1.15 },
            tint,
            light,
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
                let cov = tube_coverage(d, self.tube_w);
                let out_a = (cov * self.opacity).clamp(0.0, 1.0);
                if out_a <= 1e-3 {
                    continue;
                }
                let rgb = self.shade_tube(TubeHit { pos: [fx, fy], d });
                let idx = (py * w + px) * 4;
                rgba[idx] = to_u8(linear_to_srgb(rgb[0]));
                rgba[idx + 1] = to_u8(linear_to_srgb(rgb[1]));
                rgba[idx + 2] = to_u8(linear_to_srgb(rgb[2]));
                rgba[idx + 3] = to_u8(out_a);
            }
        }
        (w as u32, h as u32, rgba)
    }

    fn shade_tube(&self, hit: TubeHit) -> [f32; 3] {
        let gv = self.sd_grad(hit.pos);
        let depth = -hit.d;
        let x = ((depth - self.tube_w * 0.5) / (self.tube_w * 0.5).max(1e-3)).clamp(-0.96, 0.96);
        let slope = x / (1.0 - x * x).sqrt();
        let rim = x.abs();

        let ux = hit.pos[0] / 36.0;
        let uy = hit.pos[1] / 36.0;
        let wave_x =
            (ux * 2.1 + uy * 1.3 + 0.5).cos() * 0.42 + (ux * 4.3 - uy * 2.7 + 1.4).sin() * 0.24;
        let wave_y =
            (uy * 2.4 - ux * 1.5 - 0.3).cos() * 0.42 + (ux * 3.1 + uy * 4.1 - 1.1).sin() * 0.24;
        let ripple = 0.55 * (1.0 - 0.55 * rim * rim);

        let qx = hit.pos[0] / self.half[0].max(1.0);
        let qy = hit.pos[1] / self.half[1].max(1.0);
        let tx = -gv[0] * slope + qx * 0.14 - wave_x * ripple;
        let ty = -gv[1] * slope + qy * 0.18 - wave_y * ripple;
        let inv_n = 1.0 / (tx * tx + ty * ty + 1.0).sqrt();
        let nx = tx * inv_n;
        let ny = ty * inv_n;
        let nz = inv_n;

        let rx = 2.0 * nz * nx;
        let ry = 2.0 * nz * ny;
        let rz = 2.0 * nz * nz - 1.0;
        let (rx, ry) = rot2([rx, ry], -0.18);
        let env = studio_env([rx, ry, rz], self.contrast);

        let cz = (1.0 - nz).clamp(0.0, 1.0);
        let fresnel = cz.powi(5);
        let ph = 1.6 * cz + 0.25 * (wave_x + wave_y);
        let irid_k = 0.12 * smoothstep([0.05, 0.45, cz]);

        std::array::from_fn(|ch| {
            let f0 = self.tint[ch];
            let film = 0.5 + 0.5 * (TAU * (ph + ch as f32 * 0.33)).cos();
            let f = (f0 + (1.0 - f0) * fresnel) * (1.0 - irid_k + irid_k * (0.55 + 0.9 * film));
            shoulder(f * env[ch] * self.light[ch])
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

fn cached_metal_pixels(field: &MetalField, spec: &LiquidMetalPreviewSpec<'_>) -> Pixels {
    let key = MetalCacheKey::from_spec(spec);
    METAL_PIXELS_CACHE.with(|cell| {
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

pub(super) fn apply_liquid_metal_preview_border(frame: El, spec: LiquidMetalPreviewSpec<'_>) -> El {
    let (field, pad) = MetalField::from_spec(&spec);
    let px = cached_metal_pixels(&field, &spec);
    let pin = -pad;
    frame.child(
        el().pin(Some(pin), Some(pin), Some(pin), Some(pin))
            .pixels_fit(&px, SurfaceFit::Fill)
            .a11y_hidden(),
    )
}

fn metal_palette(rgba: Rgba) -> ([f32; 3], [f32; 3]) {
    let c = [
        rgba.r.clamp(0.0, 1.0),
        rgba.g.clamp(0.0, 1.0),
        rgba.b.clamp(0.0, 1.0),
    ];
    let luma = 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
    let lift = ((0.52 - luma) / 0.52).clamp(0.0, 1.0) * 0.35;
    let tint_srgb = std::array::from_fn(|ch| c[ch] + ([0.92, 0.94, 0.96][ch] - c[ch]) * lift);
    let light_srgb = std::array::from_fn(|ch| c[ch] + (1.0 - c[ch]) * 0.80);
    (
        tint_srgb.map(srgb_to_linear),
        light_srgb.map(srgb_to_linear),
    )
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

fn tube_coverage(d: f32, tube_w: f32) -> f32 {
    let inside = (0.5 - d).clamp(0.0, 1.0);
    inside * (0.5 + d + tube_w).clamp(0.0, 1.0)
}

fn studio_env(r: [f32; 3], contrast: f32) -> [f32; 3] {
    let len = (r[0] * r[0] + r[1] * r[1] + r[2] * r[2]).sqrt().max(1e-4);
    let rx = r[0] / len;
    let ry = r[1] / len;
    let rz = r[2] / len;
    let up = -ry;
    let e = up + 0.1;
    let sky = 0.24 + 0.62 * (-e.max(0.0) * 3.2).exp() + 0.48 * (-e.max(0.0) * 22.0).exp();
    let key_dot = rx * -0.3 + ry * -0.82 + rz * 0.5;
    let key = smoothstep([0.78, 0.94, key_dot]) * 2.2;
    let strip = gauss(rx - 0.58, 0.09)
        * smoothstep([-0.05, 0.20, e])
        * (1.0 - smoothstep([0.55, 0.90, up]))
        * 1.65;
    let fill_l = gauss(rx + 0.70, 0.06)
        * smoothstep([0.0, 0.25, e])
        * (1.0 - smoothstep([0.40, 0.80, up]))
        * 0.55;
    let lights = (key + strip + fill_l) * contrast;
    let fl = smoothstep([0.05, 1.0, -e]);
    let pool = 0.18 * gauss(rx + 0.25, 0.35) * smoothstep([0.25, 0.90, -e]);
    let ground = (0.04 + 0.32 * fl * fl + pool) / (contrast * contrast);
    let h = smoothstep([-0.02, 0.02, e]);
    let sky_base = sky * (1.0 - 0.18 * (contrast - 1.0).clamp(0.0, 1.0)) + lights;
    [
        ground * 1.04 * (1.0 - h) + sky_base * 0.97 * h,
        ground * (1.0 - h) + sky_base * 0.99 * h,
        ground * 0.95 * (1.0 - h) + sky_base * 1.03 * h,
    ]
}

fn rot2(v: [f32; 2], a: f32) -> (f32, f32) {
    let (sn, cs) = a.sin_cos();
    (cs * v[0] - sn * v[1], sn * v[0] + cs * v[1])
}

fn gauss(d: f32, w: f32) -> f32 {
    let w = w.max(0.01);
    (-(d * d) / (w * w)).exp()
}

fn shoulder(c: f32) -> f32 {
    let c = c.max(0.0);
    if c <= 0.78 {
        c
    } else {
        0.78 + 0.22 * (1.0 - (-(c - 0.78) / 0.22).exp())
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

    fn test_metal_border(thickness: f32, placement: BorderPlacement) -> ResolvedBorderStyle {
        ResolvedBorderStyle {
            enabled: true,
            color_ref: StyleColorRef::token("border.accent"),
            color: Rgba {
                r: 0.92,
                g: 0.77,
                b: 0.42,
                a: 1.0,
            },
            thickness,
            opacity: 1.0,
            placement,
            edges: BorderEdges::All,
            effect: BorderEffect::LiquidMetal,
        }
    }

    #[test]
    fn liquid_metal_preview_renders_tube_and_reuses_cache_across_three_px_floor() {
        let zero = test_metal_border(0.0, BorderPlacement::Outside);
        let three = test_metal_border(3.0, BorderPlacement::Outside);
        let s0 = LiquidMetalPreviewSpec {
            win_size: (184.0, 96.0),
            radius: 8.0,
            border: &zero,
            is_light: false,
        };
        let s3 = LiquidMetalPreviewSpec {
            win_size: (184.0, 96.0),
            radius: 8.0,
            border: &three,
            is_light: false,
        };
        assert_eq!(MetalCacheKey::from_spec(&s0), MetalCacheKey::from_spec(&s3));
        let (field, _) = MetalField::from_spec(&s0);
        let (_, _, rgba) = field.rasterize_bytes();
        let lit = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[3] > 200)
            .count();
        assert!(lit > 1000, "expected metallic tube pixels, got {lit}");

        let p1 = cached_metal_pixels(&field, &s0);
        let p2 = cached_metal_pixels(&MetalField::from_spec(&s3).0, &s3);
        assert_eq!(p1.signature(), p2.signature());
    }

    #[test]
    fn liquid_metal_preview_distinguishes_placements_square_corners_and_straight_alpha() {
        let out_b = test_metal_border(6.0, BorderPlacement::Outside);
        let ctr_b = test_metal_border(6.0, BorderPlacement::Center);
        let in_b = test_metal_border(6.0, BorderPlacement::Inside);
        let half_b = ResolvedBorderStyle {
            opacity: 0.5,
            ..out_b.clone()
        };
        let make = |border, radius| LiquidMetalPreviewSpec {
            win_size: (184.0, 96.0),
            radius,
            border,
            is_light: false,
        };
        let k_out = MetalCacheKey::from_spec(&make(&out_b, 0.0));
        let k_tiny_r = MetalCacheKey::from_spec(&make(&out_b, 0.05));
        let k_ctr = MetalCacheKey::from_spec(&make(&ctr_b, 0.0));
        let k_in = MetalCacheKey::from_spec(&make(&in_b, 0.0));
        assert_ne!(k_out, k_tiny_r);
        assert_ne!(k_out, k_ctr);
        assert_ne!(k_ctr, k_in);

        let (f_full, pad_out) = MetalField::from_spec(&make(&out_b, 0.0));
        let (_, pad_ctr) = MetalField::from_spec(&make(&ctr_b, 0.0));
        let (_, pad_in) = MetalField::from_spec(&make(&in_b, 0.0));
        assert_eq!(
            (pad_out > pad_ctr, pad_ctr > pad_in, f_full.outer_radius),
            (true, true, 0.0)
        );

        let (_, _, rgba_full) = f_full.rasterize_bytes();
        let (_, _, rgba_half) = MetalField::from_spec(&make(&half_b, 0.0))
            .0
            .rasterize_bytes();
        let (a, b) = rgba_full
            .as_chunks::<4>()
            .0
            .iter()
            .zip(rgba_half.as_chunks::<4>().0.iter())
            .find(|(p, _)| p[3] == 255)
            .expect("opaque tube pixel");
        assert_eq!(&a[..3], &b[..3]);
        assert!((126..=129).contains(&b[3]));
    }
}
