// SPDX-License-Identifier: MIT

use super::{card_surface, control_border, mix_srgb, panel_border, small_medium_font};
use kylver_kit::{IconName, KylverLook};
use rune::{Color, El, el, row, text};

pub(super) const MIN_WCAG_CONTRAST: f32 = 3.0;
pub(crate) const MIN_BODY_CONTRAST: f32 = 4.5;
pub const MIC_METER_SEGMENTS: usize = 24;
const LEVEL_METER_WIDTH: f32 = 200.0;
const LEVEL_METER_HEIGHT: f32 = 24.0;
const LEVEL_METER_PAD: f32 = 4.0;
const LEVEL_METER_BORDER: f32 = 1.0;
const LEVEL_METER_GAP: f32 = 2.0;
const LEVEL_METER_SEG_HEIGHT: f32 =
    LEVEL_METER_HEIGHT - (LEVEL_METER_PAD + LEVEL_METER_BORDER) * 2.0;
const LEVEL_METER_MIN_SEG_WIDTH: f32 = 2.0;

fn clamp_unit(v: f32, fallback: f32) -> f32 {
    if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        fallback
    }
}

pub(crate) fn composite_srgb_over(fg: Color, bg: Color) -> Color {
    let a = clamp_unit(fg.a, 1.0);
    let blend = |f: f32, b: f32| {
        let out_srgb = rune::color::srgb_encode(clamp_unit(f, 0.0)) * a
            + rune::color::srgb_encode(clamp_unit(b, 0.0)) * (1.0 - a);
        rune::color::srgb_decode(out_srgb)
    };
    Color {
        r: blend(fg.r, bg.r),
        g: blend(fg.g, bg.g),
        b: blend(fg.b, bg.b),
        a: 1.0,
    }
}

pub(crate) fn linear_luminance(c: Color) -> f32 {
    0.2126 * clamp_unit(c.r, 0.0) + 0.7152 * clamp_unit(c.g, 0.0) + 0.0722 * clamp_unit(c.b, 0.0)
}

pub(crate) fn linear_contrast_ratio(a: Color, b: Color) -> f32 {
    let l1 = linear_luminance(a);
    let l2 = linear_luminance(b);
    let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    (hi + 0.05) / (lo + 0.05)
}

#[must_use]
pub fn readable_accent_ink(
    look: &KylverLook,
    backdrop: Color,
    fill: Color,
    preferred: Color,
) -> Color {
    readable_ink_with_min(look, backdrop, fill, (preferred, MIN_WCAG_CONTRAST))
}

#[must_use]
pub fn readable_body_ink(
    look: &KylverLook,
    backdrop: Color,
    fill: Color,
    preferred: Color,
) -> Color {
    readable_ink_with_min(look, backdrop, fill, (preferred, MIN_BODY_CONTRAST))
}

pub(crate) fn readable_danger_ink(look: &KylverLook, backdrop: Color, preferred: Color) -> Color {
    readable_status_ink(look, backdrop, preferred)
}

pub(crate) fn readable_status_ink(look: &KylverLook, backdrop: Color, preferred: Color) -> Color {
    readable_danger_ink_for_fills(look, backdrop, &[Color::TRANSPARENT], preferred)
}

pub(crate) fn readable_danger_ink_for_fills(
    look: &KylverLook,
    backdrop: Color,
    fills: &[Color],
    preferred: Color,
) -> Color {
    let base_bg = look.transparency.opaque(look.kit.c.bg_base);
    let opaque_backdrop = composite_srgb_over(backdrop, base_bg);
    let surfaces: Vec<Color> = fills
        .iter()
        .map(|&fill| composite_srgb_over(fill, opaque_backdrop))
        .collect();
    if surfaces.is_empty() {
        return preferred;
    }
    let min_ratio = |fg: Color| {
        surfaces
            .iter()
            .map(|&bg| linear_contrast_ratio(composite_srgb_over(fg, bg), bg))
            .fold(f32::INFINITY, f32::min)
    };
    if min_ratio(preferred) >= MIN_BODY_CONTRAST {
        return preferred;
    }
    let toward = if linear_luminance(opaque_backdrop) < 0.5 {
        Color::WHITE
    } else {
        Color::BLACK
    };
    for step in 1..=20 {
        let candidate = mix_srgb(preferred, toward, (step as f32) * 0.05);
        if min_ratio(candidate) >= MIN_BODY_CONTRAST {
            return candidate;
        }
    }
    readable_body_ink_for_fills(look, backdrop, fills, preferred)
}

pub(crate) fn readable_body_ink_for_fills(
    look: &KylverLook,
    backdrop: Color,
    fills: &[Color],
    preferred: Color,
) -> Color {
    let base_surface = look.transparency.opaque(look.kit.c.bg_base);
    let opaque_backdrop = composite_srgb_over(backdrop, base_surface);
    let surfaces: Vec<Color> = fills
        .iter()
        .map(|&fill| composite_srgb_over(fill, opaque_backdrop))
        .collect();
    select_readable_ink(look, &surfaces, preferred, MIN_BODY_CONTRAST)
}

#[must_use]
pub(crate) fn darkest_theme_bg(look: &KylverLook) -> Color {
    let candidates = [
        look.bg_base,
        look.bg_raised,
        look.bg_bar,
        look.bg_elevated,
        look.bg_overlay,
        look.bg_scrim,
    ];
    let darkest = candidates
        .into_iter()
        .map(|c| Color { a: 1.0, ..c })
        .min_by(|a, b| linear_luminance(*a).total_cmp(&linear_luminance(*b)))
        .unwrap_or(Color::BLACK);
    Color { a: 1.0, ..darkest }
}

pub(crate) fn lit_segment_count(normalized: f32, active: bool) -> usize {
    if !active || !normalized.is_finite() {
        return 0;
    }
    let level = normalized.clamp(0.0, 1.0);
    if level <= 0.0 {
        0
    } else {
        (level * (MIC_METER_SEGMENTS as f32))
            .ceil()
            .clamp(1.0, MIC_METER_SEGMENTS as f32) as usize
    }
}

pub(crate) fn meter_segment_color(look: &KylverLook, idx: usize, total: usize) -> Color {
    let c = &look.kit.c;
    let max_idx = total.saturating_sub(1).max(1) as f32;
    let pos = (idx as f32 / max_idx).clamp(0.0, 1.0);
    if pos < 0.58 {
        c.success.fg
    } else if pos < 0.72 {
        let t = (pos - 0.58) / 0.14;
        mix_srgb(c.success.fg, c.warning.fg, t)
    } else if pos < 0.84 {
        c.warning.fg
    } else if pos < 0.91 {
        let t = (pos - 0.84) / 0.07;
        mix_srgb(c.warning.fg, c.danger.fg, t)
    } else {
        c.danger.fg
    }
}

pub(crate) fn unlit_segment_color(look: &KylverLook, trough: Color) -> Color {
    mix_srgb(trough, look.kit.c.text_muted, 0.22)
}

fn readable_ink_with_min(
    look: &KylverLook,
    backdrop: Color,
    fill: Color,
    (preferred, min_contrast): (Color, f32),
) -> Color {
    let base_surface = look.transparency.opaque(look.kit.c.bg_base);
    let opaque_backdrop = composite_srgb_over(backdrop, base_surface);
    let surface = composite_srgb_over(fill, opaque_backdrop);
    select_readable_ink(look, &[surface], preferred, min_contrast)
}

fn best_ink_by(candidates: &[Color], score: impl Fn(Color) -> f32) -> (Color, f32) {
    let mut best = candidates[0];
    let mut best_ratio = score(best);
    for &candidate in &candidates[1..] {
        let ratio = score(candidate);
        if ratio > best_ratio {
            best = candidate;
            best_ratio = ratio;
        }
    }
    (best, best_ratio)
}

fn select_readable_ink(
    look: &KylverLook,
    surfaces: &[Color],
    preferred: Color,
    min_contrast: f32,
) -> Color {
    if surfaces.is_empty() {
        return preferred;
    }
    let c = &look.kit.c;
    let min_ratio = |fg: Color| {
        surfaces
            .iter()
            .map(|&surface| linear_contrast_ratio(composite_srgb_over(fg, surface), surface))
            .fold(f32::INFINITY, f32::min)
    };
    if min_ratio(preferred) >= min_contrast {
        return preferred;
    }

    let (theme_ink, theme_ratio) =
        best_ink_by(&[c.text_strong, c.text_base, c.text_inverse], min_ratio);
    if theme_ratio >= min_contrast {
        return theme_ink;
    }

    let (extreme_ink, extreme_ratio) = best_ink_by(&[Color::BLACK, Color::WHITE], min_ratio);
    if extreme_ratio > theme_ratio {
        extreme_ink
    } else {
        theme_ink
    }
}

#[derive(Clone, Copy)]
pub(crate) struct LevelMeterSpec {
    pub normalized: f32,
    pub active: bool,
    pub width: f32,
}

#[must_use]
pub fn level_meter_bar(
    look: &KylverLook,
    key: impl Into<String>,
    normalized: f32,
    active: bool,
) -> El {
    level_meter_bar_sized(
        look,
        key,
        LevelMeterSpec {
            normalized,
            active,
            width: LEVEL_METER_WIDTH,
        },
    )
}

#[must_use]
pub(crate) fn level_meter_bar_sized(
    look: &KylverLook,
    key: impl Into<String>,
    spec: LevelMeterSpec,
) -> El {
    let key_str = key.into();
    let safe_width = if spec.width.is_finite() {
        spec.width.max(120.0)
    } else {
        LEVEL_METER_WIDTH
    };
    let level = if spec.normalized.is_finite() {
        spec.normalized.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let lit = lit_segment_count(level, spec.active);
    let trough = darkest_theme_bg(look);
    let unlit_color = unlit_segment_color(look, trough);
    let trough_radius = look.round(6.0);
    let seg_radius = look.round(1.5);
    let inner_w = (safe_width - (LEVEL_METER_PAD + LEVEL_METER_BORDER) * 2.0).max(0.0);
    let total_gaps = LEVEL_METER_GAP * (MIC_METER_SEGMENTS.saturating_sub(1) as f32);
    let seg_w =
        ((inner_w - total_gaps) / (MIC_METER_SEGMENTS as f32)).max(LEVEL_METER_MIN_SEG_WIDTH);

    let mut track = row()
        .key(key_str.clone())
        .role("meter")
        .label("Input level")
        .range_value(
            if spec.active {
                f64::from(level * 100.0)
            } else {
                0.0
            },
            0.0,
            100.0,
        )
        .size(safe_width, LEVEL_METER_HEIGHT)
        .px(LEVEL_METER_PAD)
        .py(LEVEL_METER_PAD)
        .gap(LEVEL_METER_GAP)
        .items_center()
        .radius(trough_radius)
        .fill(trough)
        .border(LEVEL_METER_BORDER, control_border(look));

    for idx in 0..MIC_METER_SEGMENTS {
        let is_lit = idx < lit;
        let fill = if is_lit {
            meter_segment_color(look, idx, MIC_METER_SEGMENTS)
        } else {
            unlit_color
        };
        let state_tag = if is_lit { "lit" } else { "unlit" };
        track = track.child(
            el().key(format!("{key_str}-seg-{idx}-{state_tag}"))
                .size(seg_w, LEVEL_METER_SEG_HEIGHT)
                .radius(seg_radius)
                .fill(fill)
                .a11y_hidden(),
        );
    }

    track
}

#[must_use]
pub fn signal_badge(look: &KylverLook, strength_pct: u8, secured: bool) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let pct = strength_pct.min(100);
    let (fill, border, preferred_ink) = if pct >= 70 {
        (c.success.bg, c.success.border, c.success.fg)
    } else if pct >= 40 {
        (
            kit.alpha(c.bg_accent, 0.16),
            kit.alpha(c.bg_accent, 0.45),
            c.text_accent,
        )
    } else {
        (c.warning.bg, c.warning.border, c.warning.fg)
    };
    let ink = readable_accent_ink(look, card_surface(look), fill, preferred_ink);

    let mut pill = row()
        .px(8.0)
        .py(2.0)
        .gap(5.0)
        .items_center()
        .radius(look.round(999.0).min(10.0))
        .fill(fill)
        .border(1.0, border)
        .child(look.icon_el(IconName::Wifi, 12.0, ink));
    if secured {
        pill = pill.child(look.icon_el(IconName::Lock, 11.0, ink));
    }
    pill.child(
        text(format!("{pct}%"))
            .font(small_medium_font(look))
            .color(ink),
    )
}

#[must_use]
pub fn battery_pill(look: &KylverLook, pct: u8, charging: bool) -> El {
    let c = &look.kit.c;
    let level = pct.min(100);
    let (icon, fill, border, preferred_ink) = if charging {
        (
            IconName::BatteryCharging,
            c.success.bg,
            c.success.border,
            c.success.fg,
        )
    } else if level <= 15 {
        (
            IconName::BatteryLow,
            c.danger.bg,
            c.danger.border,
            c.danger.fg,
        )
    } else if level <= 30 {
        (
            IconName::BatteryLow,
            c.warning.bg,
            c.warning.border,
            c.warning.fg,
        )
    } else {
        (
            IconName::Battery,
            look.fill.muted,
            panel_border(look),
            c.text_base,
        )
    };
    let ink = readable_accent_ink(look, card_surface(look), fill, preferred_ink);

    row()
        .px(8.0)
        .py(2.0)
        .gap(5.0)
        .items_center()
        .radius(look.round(999.0).min(10.0))
        .fill(fill)
        .border(1.0, border)
        .child(look.icon_el(icon, 13.0, ink))
        .child(
            text(format!("{level}%"))
                .font(small_medium_font(look))
                .color(ink),
        )
}

#[cfg(test)]
mod tests {
    use kylver_tokens::{Rgba, bundled_presets};

    use super::*;

    #[test]
    fn darkest_theme_bg_is_opaque_and_darkest_across_presets() {
        for tokens in bundled_presets() {
            let look = KylverLook::from_tokens_with_focus(&tokens, true);
            let trough = darkest_theme_bg(&look);
            assert!((trough.a - 1.0).abs() < 1e-6);
            let min_lum = [
                look.bg_base,
                look.bg_raised,
                look.bg_bar,
                look.bg_elevated,
                look.bg_overlay,
                look.bg_scrim,
            ]
            .into_iter()
            .map(linear_luminance)
            .fold(f32::INFINITY, f32::min);
            assert!(linear_luminance(trough) <= min_lum + 1e-6);
        }

        let mut custom = bundled_presets()[0].clone();
        custom.surface.bar = Rgba::from_rgba8(0x02, 0x03, 0x05, 0x80);
        let look = KylverLook::from_tokens_with_focus(&custom, true);
        let trough = darkest_theme_bg(&look);
        assert_eq!(
            trough,
            Color {
                a: 1.0,
                ..look.bg_bar
            }
        );
    }

    #[test]
    fn mic_meter_lit_count_is_clamped_and_monotonic() {
        let cases = [
            (0.8, false, 0),
            (0.0, true, 0),
            (-0.2, true, 0),
            (f32::NAN, true, 0),
            (0.01, true, 1),
            (0.5, true, MIC_METER_SEGMENTS / 2),
            (1.0, true, MIC_METER_SEGMENTS),
            (1.5, true, MIC_METER_SEGMENTS),
        ];
        for (value, active, expected) in cases {
            assert_eq!(lit_segment_count(value, active), expected);
        }
        let monotonic = (0..=100)
            .map(|step| lit_segment_count(step as f32 / 100.0, true))
            .collect::<Vec<_>>();
        assert!(monotonic.windows(2).all(|w| w[1] >= w[0]));
    }

    #[test]
    fn mic_meter_bands_progress_green_yellow_red_over_neutral_unlit() {
        let look = KylverLook::from_tokens_with_focus(&bundled_presets()[0], true);
        let unlit = unlit_segment_color(&look, darkest_theme_bg(&look));
        let bands = [
            (0, look.kit.c.success.fg),
            (MIC_METER_SEGMENTS * 3 / 4, look.kit.c.warning.fg),
            (MIC_METER_SEGMENTS - 1, look.kit.c.danger.fg),
        ];
        for (idx, expected) in bands {
            let color = meter_segment_color(&look, idx, MIC_METER_SEGMENTS);
            assert_eq!(color, expected);
            assert_ne!(color, unlit);
        }
    }

    #[test]
    fn readable_status_ink_covers_warning_and_danger_contrast() {
        for tokens in bundled_presets() {
            let look = KylverLook::from_tokens_with_focus(&tokens, true);
            let backdrop = card_surface(&look);
            let surface =
                composite_srgb_over(backdrop, look.transparency.opaque(look.kit.c.bg_base));
            for preferred in [look.kit.c.warning.fg, look.kit.c.danger.fg] {
                let ink = readable_status_ink(&look, backdrop, preferred);
                let ratio = linear_contrast_ratio(composite_srgb_over(ink, surface), surface);
                assert!(ratio >= MIN_BODY_CONTRAST);
            }
        }
    }
}
