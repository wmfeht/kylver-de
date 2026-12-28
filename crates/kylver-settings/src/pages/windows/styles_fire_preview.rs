// SPDX-License-Identifier: MIT

use std::cell::RefCell;

use kylver_tokens::{ResolvedBorderStyle, Rgba};
use rune::{Color, El, Pixels, Shadow, SurfaceFit, el};

const FIRE_TOP_PAD: f32 = 26.0;
const FIRE_SIDE_PAD: f32 = 10.0;
const FIRE_BASE_TUCK: f32 = 6.0;
const PIXELS_CACHE_CAP: usize = 8;

pub(super) struct FirePreviewSpec<'a> {
    pub(super) win_size: (f32, f32),
    pub(super) radius: f32,
    pub(super) border: &'a ResolvedBorderStyle,
    pub(super) is_light: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FireCacheKey {
    win_w_q: u16,
    radius_q: u16,
    thickness_q: u16,
    opacity_q: u16,
    rgb8: [u8; 3],
    is_light: bool,
}

impl FireCacheKey {
    fn from_spec(spec: &FirePreviewSpec<'_>) -> Self {
        let c = spec.border.color;
        let eff_thickness = spec.border.thickness.clamp(2.0, 16.0);
        Self {
            win_w_q: (spec.win_size.0.max(1.0) * 4.0).round() as u16,
            radius_q: (spec.radius.clamp(0.0, 64.0) * 4.0).round() as u16,
            thickness_q: (eff_thickness * 10.0).round() as u16,
            opacity_q: (spec.border.opacity.clamp(0.0, 1.0) * 255.0).round() as u16,
            rgb8: [to_u8(c.r), to_u8(c.g), to_u8(c.b)],
            is_light: spec.is_light,
        }
    }
}

thread_local! {
    static FIRE_PIXELS_CACHE: RefCell<Vec<(FireCacheKey, Pixels)>> = const { RefCell::new(Vec::new()) };
}

#[derive(Clone, Copy)]
struct FireColors {
    low: [f32; 3],
    mid: [f32; 3],
    hot: [f32; 3],
    core: [f32; 3],
}

impl FireColors {
    fn from_rgba(rgba: Rgba, is_light: bool) -> Self {
        let c = [
            rgba.r.clamp(0.0, 1.0),
            rgba.g.clamp(0.0, 1.0),
            rgba.b.clamp(0.0, 1.0),
        ];
        let low = [
            (c[0] * 0.45).clamp(0.0, 1.0),
            (c[1] * 0.30).clamp(0.0, 1.0),
            (c[2] * 0.32).clamp(0.0, 1.0),
        ];
        let hot_t = if is_light { 0.56 } else { 0.72 };
        let hot = [
            c[0] + (1.0 - c[0]) * hot_t,
            c[1] + (0.96 - c[1]) * hot_t,
            c[2] + (0.84 - c[2]) * hot_t,
        ];
        Self {
            low,
            mid: c,
            hot,
            core: [1.0, 0.94, 0.78],
        }
    }

    fn ramp(&self, temp: f32) -> [f32; 3] {
        let mut col = mix3(self.low, self.mid, smoothstep([0.14, 0.48, temp]));
        col = mix3(col, self.hot, smoothstep([0.46, 0.78, temp]));
        mix3(col, self.core, smoothstep([0.78, 1.05, temp]))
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

struct FireField {
    win_w: f32,
    radius: f32,
    opacity: f32,
    flame_h: f32,
    is_light: bool,
    pal: FireColors,
}

#[derive(Clone, Copy)]
struct FireSample {
    x: f32,
    y_above: f32,
    half_w: f32,
}

impl FireField {
    fn from_spec(spec: &FirePreviewSpec<'_>) -> Self {
        let eff_thickness = spec.border.thickness.clamp(2.0, 16.0);
        let t = ((eff_thickness - 2.0) / 14.0).clamp(0.0, 1.0);
        Self {
            win_w: spec.win_size.0.max(1.0),
            radius: spec.radius.clamp(2.0, spec.win_size.0 * 0.25),
            opacity: spec.border.opacity.clamp(0.0, 1.0),
            flame_h: 18.0 + t * 8.0,
            is_light: spec.is_light,
            pal: FireColors::from_rgba(spec.border.color, spec.is_light),
        }
    }

    fn rasterize_bytes(&self) -> (u32, u32, Vec<u8>) {
        let w = (self.win_w + FIRE_SIDE_PAD * 2.0).round() as usize;
        let h = (FIRE_TOP_PAD + FIRE_BASE_TUCK).round() as usize;
        let mut rgba = vec![0_u8; w * h * 4];
        let half_w = self.win_w * 0.5;
        let cx = FIRE_SIDE_PAD + half_w;

        for py in 0..h {
            let y_above = FIRE_TOP_PAD - (py as f32 + 0.5);
            for px in 0..w {
                let sample = self.shade_pixel(FireSample {
                    x: px as f32 + 0.5 - cx,
                    y_above,
                    half_w,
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

    fn shade_pixel(&self, pt: FireSample) -> [f32; 4] {
        let span = smoothstep([
            pt.half_w + 1.0,
            pt.half_w - self.radius * 0.9 - 2.0,
            pt.x.abs(),
        ]);
        let ember = self.ember_energy(pt);
        if span <= 1e-3 && ember <= 1e-3 {
            return [0.0; 4];
        }

        let hl = (self.flame_h * span).max(0.5);
        let y = pt.y_above + 1.5;
        let yn = y / hl;
        let mut body = 0.0_f32;
        let mut temp = 0.0_f32;
        let mut base_glow = 0.0_f32;
        if (-0.3..=1.55).contains(&yn) && span > 1e-3 {
            let u = pt.x / 16.0;
            let tongue = 0.85
                + 0.24 * (u * 2.1 + 0.4).sin()
                + 0.16 * (u * 4.7 - 1.1).sin()
                + 0.10 * (u * 8.9 + 2.3).cos();
            let yh = yn / tongue.max(0.45);
            let curl = (u * 2.7 + yn * 3.8).sin() * 0.28
                + (u * 5.9 - yn * 6.4).cos() * 0.18
                + (u * 11.3 + yn * 9.1).sin() * 0.10;
            let dens = (1.0 - yh) * 1.15 + curl * (0.35 + 0.75 * yh.max(0.0)) - 0.06;
            body = smoothstep([0.0, 0.08, dens]) * smoothstep([-0.3, 0.05, yn]);
            temp = (dens * (0.98 - 0.52 * yh.max(0.0))).clamp(0.0, 1.1);
            base_glow =
                (-pt.y_above.max(0.0) / 3.5).exp() * smoothstep([-2.0, 0.5, pt.y_above]) * span;
        }

        let flame_rgb = self.pal.ramp(temp);
        let vis = body * smoothstep([0.04, 0.28, temp]);
        let e = vis * (0.62 + 0.58 * temp);
        let ember_col = [1.0, 0.78, 0.34];
        let backing = if self.is_light { vis * 0.28 } else { 0.0 };
        let rgb: [f32; 3] = std::array::from_fn(|ch| {
            (flame_rgb[ch] * (e + backing * 0.25)
                + self.pal.mid[ch] * base_glow * 0.45
                + ember_col[ch] * ember * 1.15)
                .clamp(0.0, 1.0)
        });
        let alpha = (vis * 0.92 + base_glow * 0.35 + ember * 0.95 + backing).clamp(0.0, 1.0);
        [rgb[0], rgb[1], rgb[2], alpha]
    }

    fn ember_energy(&self, pt: FireSample) -> f32 {
        if pt.y_above < 4.0 || pt.y_above > FIRE_TOP_PAD - 1.0 {
            return 0.0;
        }
        const EMBERS: [(f32, f32, f32); 9] = [
            (-0.78, 12.0, 0.85),
            (-0.56, 18.5, 1.05),
            (-0.34, 14.0, 0.90),
            (-0.14, 21.0, 0.95),
            (0.06, 16.0, 1.10),
            (0.26, 22.5, 0.80),
            (0.45, 15.0, 1.00),
            (0.64, 19.5, 0.90),
            (0.81, 13.0, 0.85),
        ];
        let scale = (self.flame_h / 17.0).clamp(0.85, 1.35);
        let mut sum = 0.0_f32;
        for &(nx, base_y, rad) in &EMBERS {
            let ex = nx * (pt.half_w - 6.0);
            let ey = (base_y * scale).min(FIRE_TOP_PAD - 2.5);
            let d2 = (pt.x - ex).powi(2) + (pt.y_above - ey).powi(2);
            let w = rad.max(0.5);
            sum += (-d2 / (w * w * 1.4)).exp();
        }
        sum.min(1.0)
    }
}

fn cached_fire_pixels(field: &FireField, spec: &FirePreviewSpec<'_>) -> Pixels {
    let key = FireCacheKey::from_spec(spec);
    FIRE_PIXELS_CACHE.with(|cell| {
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

pub(super) fn apply_fire_preview_border(frame: El, spec: FirePreviewSpec<'_>) -> El {
    let field = FireField::from_spec(&spec);
    let px = cached_fire_pixels(&field, &spec);
    let (win_w, win_h) = spec.win_size;
    let lit_frame = frame.box_shadow(Shadow {
        x: 0.0,
        y: -4.0,
        blur: 12.0,
        spread: 0.0,
        color: FireColors::color(field.pal.mid, 0.55 * field.opacity),
        inset: false,
    });
    el().size(win_w, win_h)
        .child(
            el().pin(
                Some(-FIRE_SIDE_PAD),
                Some(-FIRE_TOP_PAD),
                Some(-FIRE_SIDE_PAD),
                None,
            )
            .h(FIRE_TOP_PAD + FIRE_BASE_TUCK)
            .pixels_fit(&px, SurfaceFit::Fill)
            .a11y_hidden(),
        )
        .child(lit_frame)
}

fn smoothstep([edge0, edge1, x]: [f32; 3]) -> f32 {
    let denom = edge1 - edge0;
    if denom.abs() <= 1e-6 {
        return if x >= edge1 { 1.0 } else { 0.0 };
    }
    let t = ((x - edge0) / denom).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn mix3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    let t = t.clamp(0.0, 1.0);
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

fn to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

#[cfg(test)]
mod tests {
    use kylver_tokens::{BorderEdges, BorderEffect, BorderPlacement, StyleColorRef};

    use super::*;

    fn test_fire_border(thickness: f32, opacity: f32) -> ResolvedBorderStyle {
        ResolvedBorderStyle {
            enabled: true,
            color_ref: StyleColorRef::token("text.warning"),
            color: Rgba {
                r: 0.96,
                g: 0.45,
                b: 0.14,
                a: 1.0,
            },
            thickness,
            opacity,
            placement: BorderPlacement::Outside,
            edges: BorderEdges::All,
            effect: BorderEffect::Fire,
        }
    }

    #[test]
    fn fire_preview_renders_flames_and_reuses_cache_across_two_px_floor() {
        let zero = test_fire_border(0.0, 1.0);
        let two = test_fire_border(2.0, 1.0);
        let s0 = FirePreviewSpec {
            win_size: (184.0, 96.0),
            radius: 8.0,
            border: &zero,
            is_light: false,
        };
        let s2 = FirePreviewSpec {
            win_size: (184.0, 96.0),
            radius: 8.0,
            border: &two,
            is_light: false,
        };
        assert_eq!(FireCacheKey::from_spec(&s0), FireCacheKey::from_spec(&s2));
        let field = FireField::from_spec(&s0);
        let (_, _, rgba) = field.rasterize_bytes();
        let lit = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[3] > 100)
            .count();
        assert!(lit > 500, "expected bright fire pixels, got {lit}");

        let p1 = cached_fire_pixels(&field, &s0);
        let p2 = cached_fire_pixels(&FireField::from_spec(&s2), &s2);
        assert_eq!(p1.signature(), p2.signature());
    }
}
