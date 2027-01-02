// SPDX-License-Identifier: MIT

use kylver_kit::look::KylverLook;
use rune::Color;

use crate::lock_screen::{composite_srgb_over, linear_contrast_ratio};

pub const MIN_TEXT_CONTRAST_RATIO: f32 = 4.5;
pub const MIN_NON_TEXT_CONTRAST_RATIO: f32 = 3.0;
pub const MIN_HIT_TARGET_PX: f32 = 24.0;
pub const EDITOR_ACTION_HEIGHT_PX: f32 = 32.0;
pub const EDITOR_HANDLE_SIZE_PX: f32 = 24.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DesktopChromePalette {
    pub canvas_scrim: Color,
    pub surface_base: Color,
    pub surface_raised: Color,
    pub surface_elevated: Color,
    pub border_base: Color,
    pub border_focus: Color,
    pub text_strong: Color,
    pub text_base: Color,
    pub text_muted: Color,
    pub text_danger: Color,
    pub guide_accent: Color,
    pub action_radius: f32,
    pub panel_radius: f32,
}

impl DesktopChromePalette {
    #[must_use]
    pub fn from_look(look: &KylverLook) -> Self {
        let base = opaque(look.bg_base);
        let raised = opaque(look.bg_raised);
        let elevated = opaque(look.bg_elevated);
        let bgs = [raised, elevated];
        let text_strong = ensure_contrast_on_all(look.text_strong, &bgs, look.text_strong);
        let text_base = ensure_contrast_on_all(look.text_base, &bgs, text_strong);
        let text_muted = ensure_contrast_on_all(look.text_muted, &bgs, text_base);
        let text_danger = ensure_contrast_on_all(look.text_danger, &bgs, text_strong);
        let border_focus = ensure_ratio_on_all(
            look.border_accent,
            &bgs,
            text_strong,
            MIN_NON_TEXT_CONTRAST_RATIO,
        );

        Self {
            canvas_scrim: Color {
                a: 0.45,
                ..look.bg_scrim
            },
            surface_base: base,
            surface_raised: raised,
            surface_elevated: elevated,
            border_base: opaque(look.border_base),
            border_focus,
            text_strong,
            text_base,
            text_muted,
            text_danger,
            guide_accent: border_focus,
            // Scale radii once using the theme's single roundness multiplier.
            action_radius: look.round(6.0),
            panel_radius: look.round(9.0),
        }
    }
}

#[must_use]
pub fn opaque(c: Color) -> Color {
    Color { a: 1.0, ..c }
}

fn passes_all(ink: Color, backgrounds: &[Color], min_ratio: f32) -> bool {
    backgrounds.iter().all(|bg| {
        let eff_bg = composite_srgb_over(*bg, Color::BLACK);
        linear_contrast_ratio(ink, eff_bg) >= min_ratio
    })
}

fn min_ratio_across(ink: Color, backgrounds: &[Color]) -> f32 {
    backgrounds
        .iter()
        .map(|bg| {
            let eff_bg = composite_srgb_over(*bg, Color::BLACK);
            linear_contrast_ratio(ink, eff_bg)
        })
        .fold(f32::INFINITY, f32::min)
}

#[must_use]
pub fn ensure_contrast(preferred: Color, bg: Color, fallback: Color) -> Color {
    ensure_ratio_on_all(preferred, &[bg], fallback, MIN_TEXT_CONTRAST_RATIO)
}

#[must_use]
pub fn ensure_contrast_on_all(preferred: Color, backgrounds: &[Color], fallback: Color) -> Color {
    ensure_ratio_on_all(preferred, backgrounds, fallback, MIN_TEXT_CONTRAST_RATIO)
}

fn ensure_ratio_on_all(
    preferred: Color,
    backgrounds: &[Color],
    fallback: Color,
    min_ratio: f32,
) -> Color {
    let pref = opaque(preferred);
    if passes_all(pref, backgrounds, min_ratio) {
        return pref;
    }
    let fb = opaque(fallback);
    if passes_all(fb, backgrounds, min_ratio) {
        return fb;
    }
    if min_ratio_across(Color::WHITE, backgrounds) >= min_ratio_across(Color::BLACK, backgrounds) {
        Color::WHITE
    } else {
        Color::BLACK
    }
}

#[must_use]
pub fn rgba_to_rune_color(c: kylver_core::desktop_widgets::color::Rgba) -> Color {
    Color {
        r: c.r,
        g: c.g,
        b: c.b,
        a: c.a,
    }
}

#[must_use]
pub fn parse_hex_rgba_or(raw: &str, fallback: Color) -> Color {
    crate::luau_renderer::parse_hex_color(raw).unwrap_or(fallback)
}
