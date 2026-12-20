// SPDX-License-Identifier: MIT

use kylver_kit::KylverLook;
use kylver_kit::panel_ui::scale_text_style;
use rune::{Family, TextStyle};

/// Scales any [`TextStyle`] cleanly by `look.font_scale()`.
#[must_use]
pub fn scaled_font(look: &KylverLook, style: TextStyle) -> TextStyle {
    scale_text_style(style, look.font_scale())
}

/// Body text style scaled by `look.font_scale()`.
#[must_use]
pub fn body_font(look: &KylverLook) -> TextStyle {
    scaled_font(look, look.kit.ty.ui)
}

/// Compact UI text style for inputs and steppers, scaled by `look.font_scale()`.
#[must_use]
pub fn compact_font(look: &KylverLook) -> TextStyle {
    scaled_font(look, look.kit.ty.ui_compact)
}

/// Small medium-weight text style for badges and segmented toggles.
#[must_use]
pub fn small_medium_font(look: &KylverLook) -> TextStyle {
    scaled_font(look, look.kit.ty.small_medium)
}

fn weighted_font(look: &KylverLook, style: TextStyle, weight: f32) -> TextStyle {
    scaled_font(look, TextStyle { weight, ..style })
}

/// Monospace keycap / path text style scaled by `look.font_scale()`.
#[must_use]
pub fn mono_font(look: &KylverLook) -> TextStyle {
    let style = TextStyle {
        family: Family::Mono,
        ..look.kit.ty.small_medium
    };
    weighted_font(look, style, 500.0)
}

/// Row and navigation title style (`weight: 600.0`, scaled by `look.font_scale()`).
#[must_use]
pub fn row_title_font(look: &KylverLook) -> TextStyle {
    weighted_font(look, look.kit.ty.ui, 600.0)
}

/// Secondary description style scaled by `look.font_scale()`.
#[must_use]
pub fn row_desc_font(look: &KylverLook) -> TextStyle {
    scaled_font(look, look.kit.ty.small)
}

/// Uppercase section heading style (`weight: 700.0`, `tracking: 1.5`, scaled).
#[must_use]
pub fn section_heading_font(look: &KylverLook) -> TextStyle {
    let style = TextStyle {
        tracking: 1.5,
        ..look.ty.heading
    };
    weighted_font(look, style, 700.0)
}

/// Main page header title style (`weight: 700.0`, scaled).
#[must_use]
pub fn page_title_font(look: &KylverLook) -> TextStyle {
    weighted_font(look, look.ty.title, 700.0)
}
