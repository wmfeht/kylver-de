// SPDX-License-Identifier: MIT

use std::f32::consts::TAU;

use kylver_tokens::{ResolvedBorderStyle, Rgba};
use rune::{Color, El, Pixels, Shadow, SurfaceFit, el};

const PREVIEW_PAD: f32 = 18.0;

pub(super) struct PlasmaPreviewSpec<'a> {
    pub(super) win_size: (f32, f32),
    pub(super) radius: f32,
    pub(super) border: &'a ResolvedBorderStyle,
    pub(super) is_light: bool,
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
            (c[0] * 0.34 + 0.10).clamp(0.0, 1.0),
            (c[1] * 0.24 + 0.05).clamp(0.0, 1.0),
            (c[2] * 0.55 + 0.24).clamp(0.0, 1.0),
        ];
        let hot_t = if is_light { 0.68 } else { 0.84 };
        let hot = [
            c[0] + (1.0 - c[0]) * hot_t,
            c[1] + (1.0 - c[1]) * hot_t,
            c[2] + (1.0 - c[2]) * hot_t,
        ];
        let cool = [
            (c[0] * 0.55 + 0.14).clamp(0.0, 1.0),
            (c[1] * 0.42 + 0.08).clamp(0.0, 1.0),
            (c[2] * 0.80 + 0.20).clamp(0.0, 1.0),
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
        Self {
            half,
            center: [PREVIEW_PAD + half[0], PREVIEW_PAD + half[1]],
            radius: spec.radius.clamp(2.0, half[0].min(half[1])),
            opacity: spec.border.opacity.clamp(0.0, 1.0),
            scale: (0.75 + spec.border.thickness * 0.14).clamp(0.75, 2.0),
            pal: PlasmaColors::from_rgba(spec.border.color, spec.is_light),
        }
    }

    fn rasterize(&self, (win_w, win_h): (f32, f32)) -> Pixels {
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
                let pt = SamplePoint {
                    d,
                    u: self.perimeter_phase([fx, fy]),
                };
                let sample = self.shade(pt);
                let a = (sample[3] * self.opacity).clamp(0.0, 1.0);
                if a <= 1e-3 {
                    continue;
                }
                let idx = (py * w + px) * 4;
                rgba[idx] = to_u8(sample[0] * self.opacity);
                rgba[idx + 1] = to_u8(sample[1] * self.opacity);
                rgba[idx + 2] = to_u8(sample[2] * self.opacity);
                rgba[idx + 3] = to_u8(a);
            }
        }
        Pixels::from_rgba(w as u32, h as u32, rgba)
    }

    fn shade(&self, pt: SamplePoint) -> [f32; 4] {
        let thick = (4.2 * self.scale).min(8.0);
        let pd = pt.d - thick * 0.35;
        let env = (-pd * pd / (thick * thick)).exp();
        let r1 = 1.0 - (pt.u * 7.0 * TAU + (pd * 0.65).sin() * 1.4).sin().abs();
        let r2 = 1.0 - (pt.u * 13.0 * TAU - pd * 0.55).sin().abs();
        let fil = r1.powf(5.0) + 0.5 * r2.powf(6.0);
        let plasma_e = env * (0.22 + 0.95 * fil);

        let bolt_a = jagged_wave([pt.u, 11.0, 0.3]) * 2.6 * self.scale + 2.2;
        let bolt_b = jagged_wave([pt.u, 17.0, 2.1]) * 3.1 * self.scale + 3.4;
        let da = (pt.d - bolt_a).abs();
        let db = (pt.d - bolt_b).abs();
        let core_w = (0.75 * self.scale).min(1.5);
        let core = gauss(da, core_w) + 0.55 * gauss(db, core_w * 0.75);
        let halo = gauss(da, 3.2 * self.scale) + 0.45 * gauss(db, 3.6 * self.scale);
        let fork = self.fork_energy(pt);

        let rgb: [f32; 3] = std::array::from_fn(|ch| {
            (self.pal.low[ch] * env * 0.35
                + self.pal.mid[ch] * (plasma_e * 0.55 + halo * 0.75)
                + self.pal.hot[ch] * (fil * env * 0.65 + core * 1.25)
                + self.pal.cool[ch] * fork * 0.95
                + self.pal.hot[ch] * fork * 0.65)
                .clamp(0.0, 1.0)
        });
        let alpha = (plasma_e * 0.55 + core * 0.85 + halo * 0.42 + fork * 0.7).clamp(0.0, 1.0);
        [rgb[0], rgb[1], rgb[2], alpha]
    }

    fn fork_energy(&self, pt: SamplePoint) -> f32 {
        if pt.d < 1.0 {
            return 0.0;
        }
        const FORKS: [(f32, f32, f32); 6] = [
            (0.08, 11.0, 0.012),
            (0.24, 13.0, -0.014),
            (0.42, 10.5, 0.011),
            (0.58, 12.5, -0.013),
            (0.76, 11.5, 0.015),
            (0.91, 12.0, -0.010),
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

pub(super) fn apply_plasma_preview_border(frame: El, spec: PlasmaPreviewSpec<'_>) -> El {
    let field = PlasmaField::from_spec(&spec);
    let px = field.rasterize(spec.win_size);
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
