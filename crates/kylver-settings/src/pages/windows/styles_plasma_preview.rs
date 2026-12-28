// SPDX-License-Identifier: MIT

use std::cell::RefCell;
use std::f32::consts::TAU;

use kylver_tokens::{ResolvedBorderStyle, Rgba};
use rune::{Color, El, Pixels, Shadow, SurfaceFit, el};

const PREVIEW_PAD: f32 = 16.0;
const PIXELS_CACHE_CAP: usize = 8;

pub(super) struct PlasmaPreviewSpec<'a> {
    pub(super) win_size: (f32, f32),
    pub(super) radius: f32,
    pub(super) border: &'a ResolvedBorderStyle,
    pub(super) is_light: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PlasmaCacheKey {
    win_w_q: u16,
    win_h_q: u16,
    radius_q: u16,
    thickness_q: u16,
    opacity_q: u16,
    rgb8: [u8; 3],
    is_light: bool,
}

impl PlasmaCacheKey {
    fn from_spec(spec: &PlasmaPreviewSpec<'_>) -> Self {
        let c = spec.border.color;
        let eff_thickness = spec.border.thickness.clamp(2.0, 16.0);
        Self {
            win_w_q: (spec.win_size.0.max(1.0) * 4.0).round() as u16,
            win_h_q: (spec.win_size.1.max(1.0) * 4.0).round() as u16,
            radius_q: (spec.radius.clamp(0.0, 64.0) * 4.0).round() as u16,
            thickness_q: (eff_thickness * 10.0).round() as u16,
            opacity_q: (spec.border.opacity.clamp(0.0, 1.0) * 255.0).round() as u16,
            rgb8: [to_u8(c.r), to_u8(c.g), to_u8(c.b)],
            is_light: spec.is_light,
        }
    }
}

thread_local! {
    static PLASMA_PIXELS_CACHE: RefCell<Vec<(PlasmaCacheKey, Pixels)>> = const { RefCell::new(Vec::new()) };
}

#[derive(Clone, Copy)]
struct PlasmaColors {
    low: [f32; 3],
    mid: [f32; 3],
    hot: [f32; 3],
    cool: [f32; 3],
}

impl PlasmaColors {
    fn from_rgba(rgba: Rgba, is_light: bool) -> Self {
        let c = [
            rgba.r.clamp(0.0, 1.0),
            rgba.g.clamp(0.0, 1.0),
            rgba.b.clamp(0.0, 1.0),
        ];
        let low = [
            (c[0] * 0.42).clamp(0.0, 1.0),
            (c[1] * 0.34).clamp(0.0, 1.0),
            (c[2] * 0.54 + 0.06).clamp(0.0, 1.0),
        ];
        let hot_t = if is_light { 0.68 } else { 0.82 };
        let hot = [
            c[0] + (1.0 - c[0]) * hot_t,
            c[1] + (1.0 - c[1]) * hot_t,
            c[2] + (1.0 - c[2]) * hot_t,
        ];
        let cool = [
            (c[0] * 0.66).clamp(0.0, 1.0),
            (c[1] * 0.58).clamp(0.0, 1.0),
            (c[2] * 0.82 + 0.08).clamp(0.0, 1.0),
        ];
        Self {
            low,
            mid: c,
            hot,
            cool,
        }
    }

    fn color(rgb: [f32; 3], a: f32) -> Color {
        Color {
            r: rgb[0],
            g: rgb[1],
            b: rgb[2],
            a: a.clamp(0.0, 1.0),
        }
    }
}

struct PlasmaField {
    half: [f32; 2],
    center: [f32; 2],
    radius: f32,
    opacity: f32,
    scale: f32,
    is_light: bool,
    pal: PlasmaColors,
}

#[derive(Clone, Copy)]
struct SamplePoint {
    d: f32,
    u: f32,
}

impl PlasmaField {
    fn from_spec(spec: &PlasmaPreviewSpec<'_>) -> Self {
        let (win_w, win_h) = spec.win_size;
        let half = [win_w * 0.5, win_h * 0.5];
        let eff_thickness = spec.border.thickness.clamp(2.0, 16.0);
        let t = ((eff_thickness - 2.0) / 14.0).clamp(0.0, 1.0);
        Self {
            half,
            center: [PREVIEW_PAD + half[0], PREVIEW_PAD + half[1]],
            radius: spec.radius.clamp(2.0, half[0].min(half[1])),
            opacity: spec.border.opacity.clamp(0.0, 1.0),
            scale: 0.92 + t * 0.88,
            is_light: spec.is_light,
            pal: PlasmaColors::from_rgba(spec.border.color, spec.is_light),
        }
    }

    fn rasterize_bytes(&self, (win_w, win_h): (f32, f32)) -> (u32, u32, Vec<u8>) {
        let w = (win_w + PREVIEW_PAD * 2.0).round() as usize;
        let h = (win_h + PREVIEW_PAD * 2.0).round() as usize;
        let mut rgba = vec![0_u8; w * h * 4];

        for py in 0..h {
            let fy = py as f32 + 0.5 - self.center[1];
            for px in 0..w {
                let fx = px as f32 + 0.5 - self.center[0];
                let d = self.sd_rounded_rect([fx, fy]);
                if d < -2.0 || d > PREVIEW_PAD {
                    continue;
                }
                let sample = self.shade(SamplePoint {
                    d,
                    u: self.perimeter_phase([fx, fy]),
                });
                let base_a = sample[3].clamp(0.0, 1.0);
                let out_a = (base_a * self.opacity).clamp(0.0, 1.0);
                if out_a <= 1e-3 {
                    continue;
                }
                let inv_a = 1.0 / base_a.max(1e-3);
                let idx = (py * w + px) * 4;
                rgba[idx] = to_u8(sample[0] * inv_a);
                rgba[idx + 1] = to_u8(sample[1] * inv_a);
                rgba[idx + 2] = to_u8(sample[2] * inv_a);
                rgba[idx + 3] = to_u8(out_a);
            }
        }
        (w as u32, h as u32, rgba)
    }

    fn shade(&self, pt: SamplePoint) -> [f32; 4] {
        let thick = (4.0 * self.scale).min(7.5);
        let pd = pt.d - thick * 0.35;
        let env = (-pd * pd / (thick * thick)).exp();
        let r1 = 1.0 - (pt.u * 7.0 * TAU + (pd * 0.65).sin() * 1.4).sin().abs();
        let r2 = 1.0 - (pt.u * 13.0 * TAU - pd * 0.55).sin().abs();
        let fil = r1.powf(5.0) + 0.5 * r2.powf(6.0);
        let plasma_e = env * (0.22 + 0.95 * fil);

        let bolt_a = jagged_wave([pt.u, 11.0, 0.3]) * 2.4 * self.scale + 2.0;
        let bolt_b = jagged_wave([pt.u, 17.0, 2.1]) * 2.8 * self.scale + 3.2;
        let da = (pt.d - bolt_a).abs();
        let db = (pt.d - bolt_b).abs();
        let core_w = (0.72 * self.scale).min(1.4);
        let core = gauss(da, core_w) + 0.55 * gauss(db, core_w * 0.75);
        let halo = gauss(da, 3.0 * self.scale) + 0.45 * gauss(db, 3.4 * self.scale);
        let fork = self.fork_energy(pt);

        let backing = if self.is_light { env * 0.38 } else { 0.0 };
        let rgb: [f32; 3] = std::array::from_fn(|ch| {
            let light_rim = self.pal.low[ch] * (env * 0.35 + backing * 0.45)
                + self.pal.mid[ch] * (plasma_e * 0.55 + halo * 0.75)
                + self.pal.hot[ch] * (fil * env * 0.65 + core * 1.25)
                + self.pal.cool[ch] * fork * 0.95
                + self.pal.hot[ch] * fork * 0.65;
            light_rim.clamp(0.0, 1.0)
        });
        let alpha =
            (plasma_e * 0.55 + core * 0.85 + halo * 0.42 + fork * 0.7 + backing).clamp(0.0, 1.0);
        [rgb[0], rgb[1], rgb[2], alpha]
    }

    fn fork_energy(&self, pt: SamplePoint) -> f32 {
        if pt.d < 1.0 {
            return 0.0;
        }
        const FORKS: [(f32, f32, f32); 6] = [
            (0.08, 10.0, 0.012),
            (0.24, 11.5, -0.014),
            (0.42, 9.5, 0.011),
            (0.58, 11.0, -0.013),
            (0.76, 10.5, 0.015),
            (0.91, 10.8, -0.010),
        ];
        let mut sum = 0.0_f32;
        for &(origin_u, len, slope) in &FORKS {
            let eff_len = (len * self.scale).min(PREVIEW_PAD - 2.0);
            if pt.d > eff_len {
                continue;
            }
            let progress = ((pt.d - 1.5) / eff_len).clamp(0.0, 1.0);
            let target_u = origin_u + slope * progress + (progress * 11.0).sin() * 0.004;
            let du = wrap_delta(pt.u - target_u);
            let taper = 1.0 - 0.75 * progress;
            sum += gauss(du * 120.0, 0.85 * taper) * taper;
        }
        sum.min(1.0)
    }

    fn sd_rounded_rect(&self, pos: [f32; 2]) -> f32 {
        let qx = pos[0].abs() - self.half[0] + self.radius;
        let qy = pos[1].abs() - self.half[1] + self.radius;
        qx.max(qy).min(0.0) + qx.max(0.0).hypot(qy.max(0.0)) - self.radius
    }

    fn perimeter_phase(&self, pos: [f32; 2]) -> f32 {
        let nx = pos[0] / self.half[0].max(1.0);
        let ny = pos[1] / self.half[1].max(1.0);
        (ny.atan2(nx) / TAU).rem_euclid(1.0)
    }
}

fn cached_plasma_pixels(field: &PlasmaField, spec: &PlasmaPreviewSpec<'_>) -> Pixels {
    let key = PlasmaCacheKey::from_spec(spec);
    PLASMA_PIXELS_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        if let Some(pos) = cache.iter().position(|(k, _)| *k == key) {
            let entry = cache.remove(pos);
            let out = entry.1.clone();
            cache.push(entry);
            return out;
        }
        let (w, h, rgba) = field.rasterize_bytes(spec.win_size);
        let pixels = Pixels::from_rgba(w, h, rgba);
        if cache.len() >= PIXELS_CACHE_CAP {
            cache.remove(0);
        }
        cache.push((key, pixels.clone()));
        pixels
    })
}

pub(super) fn apply_plasma_preview_border(frame: El, spec: PlasmaPreviewSpec<'_>) -> El {
    let field = PlasmaField::from_spec(&spec);
    let px = cached_plasma_pixels(&field, &spec);
    let pad = -PREVIEW_PAD;
    frame
        .box_shadow(Shadow {
            x: 0.0,
            y: 0.0,
            blur: 14.0,
            spread: 2.0,
            color: PlasmaColors::color(field.pal.low, 0.55 * field.opacity),
            inset: false,
        })
        .box_shadow(Shadow {
            x: 0.0,
            y: 0.0,
            blur: 6.0,
            spread: 0.5,
            color: PlasmaColors::color(field.pal.mid, 0.72 * field.opacity),
            inset: false,
        })
        .child(
            el().pin(Some(pad), Some(pad), Some(pad), Some(pad))
                .pixels_fit(&px, SurfaceFit::Fill)
                .a11y_hidden(),
        )
}

fn jagged_wave([u, freq, phase]: [f32; 3]) -> f32 {
    let a = (u * freq * TAU + phase).sin();
    let b = (u * (freq * 2.3 + 1.0) * TAU - phase * 1.7).sin() * 0.5;
    let c = (u * (freq * 4.7 + 3.0) * TAU + phase * 2.9).sin() * 0.25;
    (a + b + c) / 1.75
}

fn wrap_delta(mut du: f32) -> f32 {
    if du > 0.5 {
        du -= 1.0;
    } else if du < -0.5 {
        du += 1.0;
    }
    du
}

fn gauss(dist: f32, width: f32) -> f32 {
    let w = width.max(0.2);
    (-(dist * dist) / (w * w)).exp()
}

fn to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

#[cfg(test)]
mod tests {
    use kylver_tokens::{BorderEdges, BorderEffect, BorderPlacement, StyleColorRef};

    use super::*;

    fn test_border(thickness: f32, opacity: f32) -> ResolvedBorderStyle {
        ResolvedBorderStyle {
            enabled: true,
            color_ref: StyleColorRef::token("border.accent"),
            color: Rgba {
                r: 0.45,
                g: 0.78,
                b: 0.96,
                a: 1.0,
            },
            thickness,
            opacity,
            placement: BorderPlacement::Outside,
            edges: BorderEdges::All,
            effect: BorderEffect::PlasmaLightning,
        }
    }

    #[test]
    fn straight_alpha_preserves_rgb_brightness_when_opacity_drops() {
        let full = test_border(3.0, 1.0);
        let half = test_border(3.0, 0.5);
        let full_spec = PlasmaPreviewSpec {
            win_size: (184.0, 96.0),
            radius: 8.0,
            border: &full,
            is_light: false,
        };
        let half_spec = PlasmaPreviewSpec {
            win_size: (184.0, 96.0),
            radius: 8.0,
            border: &half,
            is_light: false,
        };
        let (_, _, full_rgba) = PlasmaField::from_spec(&full_spec).rasterize_bytes((184.0, 96.0));
        let (_, _, half_rgba) = PlasmaField::from_spec(&half_spec).rasterize_bytes((184.0, 96.0));
        let peak_idx = (0..full_rgba.len())
            .step_by(4)
            .max_by_key(|&i| full_rgba[i + 3])
            .expect("lit pixel");
        assert!(full_rgba[peak_idx + 3] > 200);
        assert!((i32::from(half_rgba[peak_idx]) - i32::from(full_rgba[peak_idx])).abs() <= 1);
        assert!(half_rgba[peak_idx + 3] < full_rgba[peak_idx + 3]);
    }

    #[test]
    fn cache_reuses_same_pixels_and_matches_two_px_floor() {
        let zero = test_border(0.0, 1.0);
        let two = test_border(2.0, 1.0);
        let spec_zero = PlasmaPreviewSpec {
            win_size: (184.0, 96.0),
            radius: 8.0,
            border: &zero,
            is_light: false,
        };
        let spec_two = PlasmaPreviewSpec {
            win_size: (184.0, 96.0),
            radius: 8.0,
            border: &two,
            is_light: false,
        };
        assert_eq!(
            PlasmaCacheKey::from_spec(&spec_zero),
            PlasmaCacheKey::from_spec(&spec_two)
        );
        let p1 = cached_plasma_pixels(&PlasmaField::from_spec(&spec_zero), &spec_zero);
        let p2 = cached_plasma_pixels(&PlasmaField::from_spec(&spec_two), &spec_two);
        assert_eq!(p1.signature(), p2.signature());
    }
}
