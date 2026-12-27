// SPDX-License-Identifier: MIT

use super::{card_surface, control_border, mix_srgb, panel_border, small_medium_font};
use kylver_kit::{IconName, KylverLook};
use rune::{Color, El, el, row, text};

pub(super) const MIN_WCAG_CONTRAST: f32 = 3.0;
pub(crate) const MIN_BODY_CONTRAST: f32 = 4.5;
const LEVEL_METER_WIDTH: f32 = 160.0;
const LEVEL_METER_HEIGHT: f32 = 8.0;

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

fn linear_luminance(c: Color) -> f32 {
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
    let base_bg = look.transparency.opaque(look.kit.c.bg_base);
    let bg = composite_srgb_over(backdrop, base_bg);
    if linear_contrast_ratio(composite_srgb_over(preferred, bg), bg) >= MIN_BODY_CONTRAST {
        return preferred;
    }
    let toward = if linear_luminance(bg) < 0.5 {
        Color::WHITE
    } else {
        Color::BLACK
    };
    for step in 1..=20 {
        let candidate = mix_srgb(preferred, toward, (step as f32) * 0.05);
        if linear_contrast_ratio(composite_srgb_over(candidate, bg), bg) >= MIN_BODY_CONTRAST {
            return candidate;
        }
    }
    readable_body_ink(look, backdrop, Color::TRANSPARENT, preferred)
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

#[must_use]
pub fn level_meter_bar(
    look: &KylverLook,
    key: impl Into<String>,
    normalized: f32,
    active: bool,
) -> El {
    let c = &look.kit.c;
    let key_str = key.into();
    let level = if normalized.is_finite() {
        normalized.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let radius = look.round(999.0).min(LEVEL_METER_HEIGHT * 0.5);
    let fill_w = if active && level > 0.0 {
        (level * LEVEL_METER_WIDTH).clamp(0.0, LEVEL_METER_WIDTH)
    } else {
        0.0
    };

    let fill_color = if level <= 0.70 {
        c.icon_accent
    } else if level <= 0.90 {
        let t = ((level - 0.70) / 0.20).clamp(0.0, 1.0);
        mix_srgb(c.icon_accent, c.warning.fg, t)
    } else {
        let t = ((level - 0.90) / 0.10).clamp(0.0, 1.0);
        mix_srgb(c.warning.fg, c.danger.fg, t)
    };

    let mut track = el()
        .key(key_str.clone())
        .role("meter")
        .label("Input level")
        .range_value(
            if active {
                f64::from(level * 100.0)
            } else {
                0.0
            },
            0.0,
            100.0,
        )
        .size(LEVEL_METER_WIDTH, LEVEL_METER_HEIGHT)
        .radius(radius)
        .fill(look.fill.muted)
        .border(1.0, control_border(look));

    if fill_w > 0.0 {
        track = track.child(
            el().key(format!("{key_str}-fill"))
                .absolute(0.0, 0.0)
                .size(fill_w, LEVEL_METER_HEIGHT)
                .radius(radius)
                .fill(fill_color)
                .a11y_hidden(),
        );
    }

    if active {
        track
    } else {
        track.layer_opacity(0.65)
    }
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
