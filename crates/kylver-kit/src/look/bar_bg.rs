// SPDX-License-Identifier: MIT

use kylver_tokens::{Rgba, ensure_contrast};
use rune::Color;

use super::KylverLook;
use crate::{clamp_unit, to_rune_color};

struct BarInk {
    text_strong: Color,
    text_base: Color,
    text_muted: Color,
    text_accent: Color,
    text_warning: Color,
    text_danger: Color,
    text_success: Color,
    accent: Color,
    border_subtle: Color,
    border_base: Color,
    border_accent: Color,
    border_danger: Color,
}

impl KylverLook {
    #[must_use]
    pub fn with_bar_background(mut self, bg: Rgba) -> Self {
        let opaque_bg = Rgba {
            r: clamp_unit(bg.r, 0.0),
            g: clamp_unit(bg.g, 0.0),
            b: clamp_unit(bg.b, 0.0),
            a: 1.0,
        };
        let prefer_lighter = !opaque_bg.is_light();
        let adapt = |color: Color, min_ratio: f32| {
            let srgb = from_rune_color(color).with_alpha(1.0);
            to_rune_color(ensure_contrast(srgb, opaque_bg, min_ratio, prefer_lighter))
        };
        let ink = BarInk {
            text_strong: adapt(self.text_strong, 7.0),
            text_base: adapt(self.text_base, 4.5),
            text_muted: adapt(self.text_muted, 4.5),
            text_accent: adapt(self.text_accent, 4.5),
            text_warning: adapt(self.text_warning, 4.5),
            text_danger: adapt(self.text_danger, 4.5),
            text_success: adapt(self.text_success, 4.5),
            accent: adapt(self.accent, 3.0),
            border_subtle: adapt(self.border_subtle, 1.25),
            border_base: adapt(self.border_base, 1.6),
            border_accent: adapt(self.border_accent, 3.0),
            border_danger: adapt(self.border_danger, 3.0),
        };

        self.bg_bar = to_rune_color(opaque_bg);
        self.apply_bar_ink(&ink);
        self.sync_bar_kit_palette(&ink);
        self
    }

    fn apply_bar_ink(&mut self, ink: &BarInk) {
        self.text_strong = ink.text_strong;
        self.text_base = ink.text_base;
        self.text_muted = ink.text_muted;
        self.text_accent = ink.text_accent;
        self.text_warning = ink.text_warning;
        self.text_danger = ink.text_danger;
        self.text_success = ink.text_success;
        self.accent = ink.accent;
        self.border_subtle = ink.border_subtle;
        self.border_base = ink.border_base;
        self.border_accent = ink.border_accent;
        self.border_danger = ink.border_danger;
    }

    fn sync_bar_kit_palette(&mut self, ink: &BarInk) {
        let hover = self.kit.alpha(ink.text_strong, 0.12);
        let pressed = self.kit.alpha(ink.text_strong, 0.20);
        let p = &mut self.kit.c;

        p.text_strong = ink.text_strong;
        p.std_icon_strong = ink.text_strong;
        p.text_base = ink.text_base;
        p.std_text = ink.text_base;
        p.icon_base = ink.text_base;
        p.text_muted = ink.text_muted;
        p.text_weak = ink.text_muted;
        p.text_faint = Color {
            a: 0.72,
            ..ink.text_muted
        };
        p.icon_muted = ink.text_muted;
        p.icon_faint = Color {
            a: 0.72,
            ..ink.text_muted
        };
        p.icon_weaker = Color {
            a: 0.58,
            ..ink.text_muted
        };
        p.std_icon = ink.text_muted;

        p.bg_accent = ink.accent;
        p.text_accent = ink.text_accent;
        p.icon_accent = ink.text_accent;
        p.border_muted = ink.border_subtle;
        p.border_base = ink.border_base;
        p.border_strong = ink.border_base;
        p.border_weak = ink.border_base;
        p.std_border = ink.border_base;
        p.border_active = ink.border_accent;
        p.border_focus = ink.border_accent;
        p.hover = hover;
        p.pressed = pressed;
        p.warning.fg = ink.text_warning;
        p.warning.icon = ink.text_warning;
        p.danger.fg = ink.text_danger;
        p.danger.icon = ink.text_danger;
        p.success.fg = ink.text_success;
        p.success.icon = ink.text_success;
        p.info.fg = ink.text_accent;
        p.info.icon = ink.text_accent;
    }
}

fn from_rune_color(c: Color) -> Rgba {
    Rgba {
        r: linear_to_srgb(c.r),
        g: linear_to_srgb(c.g),
        b: linear_to_srgb(c.b),
        a: clamp_unit(c.a, 1.0),
    }
}

fn linear_to_srgb(channel: f32) -> f32 {
    let c = clamp_unit(channel, 0.0);
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kylver_tokens::bundled_presets;

    fn linear_contrast(a: Color, b: Color) -> f32 {
        let lum = |c: Color| {
            0.2126 * clamp_unit(c.r, 0.0)
                + 0.7152 * clamp_unit(c.g, 0.0)
                + 0.0722 * clamp_unit(c.b, 0.0)
        };
        let (hi, lo) = if lum(a) >= lum(b) {
            (lum(a), lum(b))
        } else {
            (lum(b), lum(a))
        };
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn with_bar_background_ensures_wcag_contrast_on_dark_light_and_saturated_colors() {
        let backgrounds = [
            Rgba::from_rgb8(0x0A, 0x0D, 0x14),
            Rgba::from_rgb8(0xFF, 0xFF, 0xFF),
            Rgba::from_rgb8(0xFA, 0xCC, 0x15),
            Rgba::from_rgb8(0x25, 0x63, 0xEB),
        ];
        let max_contrast = |surface: Color| {
            linear_contrast(Color::WHITE, surface).max(linear_contrast(Color::BLACK, surface))
        };
        for preset in bundled_presets() {
            let base = KylverLook::from_tokens(&preset);
            for bg in backgrounds {
                let adapted = base.clone().with_bar_background(bg);
                let surface = adapted.bg_bar;
                let ceiling = max_contrast(surface);
                assert!(
                    linear_contrast(adapted.text_strong, surface) >= 7.0_f32.min(ceiling - 0.05),
                    "{} on {}: text_strong contrast too low ({}, ceiling {ceiling})",
                    preset.name,
                    bg.to_hex_rgb(),
                    linear_contrast(adapted.text_strong, surface)
                );
                for (name, fg) in [
                    ("text_base", adapted.text_base),
                    ("text_muted", adapted.text_muted),
                    ("text_accent", adapted.text_accent),
                    ("text_warning", adapted.text_warning),
                    ("text_danger", adapted.text_danger),
                    ("text_success", adapted.text_success),
                ] {
                    assert!(
                        linear_contrast(fg, surface) >= 4.5_f32.min(ceiling - 0.05),
                        "{} on {}: {name} contrast too low ({})",
                        preset.name,
                        bg.to_hex_rgb(),
                        linear_contrast(fg, surface)
                    );
                }
                assert!(linear_contrast(adapted.accent, surface) >= 3.0);
                assert_eq!(adapted.kit.c.text_strong, adapted.text_strong);
                assert_eq!(adapted.kit.c.text_muted, adapted.text_muted);
                assert_eq!(adapted.kit.c.text_accent, adapted.text_accent);
            }
        }
    }
}
