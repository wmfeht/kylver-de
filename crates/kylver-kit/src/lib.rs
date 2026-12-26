// SPDX-License-Identifier: MIT

//! Self-contained Kylver UI kit on Rune and `kylver-tokens`:
//!
//! - [`look`]: [`KylverLook`], [`Families`], [`Transparency`], and [`SurfaceEffects`] mapping
//!   [`kylver_tokens::SemanticTokens`] onto `rune_kit::Kit` and linear-light [`rune::Color`].
//! - [`icons`]: Self-contained Lucide SVG vector catalog ([`IconName`], [`lucide`], [`icon_el`],
//!   [`AppIconSpec`]).
//! - [`scrollbar`]: Thin hover-expanding Rune [`ScrollBar`] primitives.
//! - [`panel_ui`]: Reusable WCAG-contrast-checked panel cards, heroes, rows, toggles, sliders,
//!   segmented controls, and action buttons.
//! - [`fonts`]: Dynamic system Nerd Font discovery and Rune runtime font registration.

pub mod fonts;
pub mod icons;
pub mod look;
pub mod panel_ui;
pub mod scrollbar;

pub use fonts::{
    DEFAULT_MONO_FONT_FAMILY, DEFAULT_NERD_FONT_FAMILY, DEFAULT_UI_FONT_FAMILY, FontCandidate,
    ShellFonts, active_nerd_font_family, apply_shell_fonts_to_runtime, build_shell_family_lists,
    has_color_emoji_font, has_emoji_font, parse_has_color_emoji_font, parse_has_emoji_font,
    rank_nerd_font_candidates, register_shell_fonts_on_runtime, select_best_nerd_font, shell_fonts,
};
pub use icons::{
    AppIconSpec, IconName, IconStrokeContext, icon, icon_el, lucide, readable_app_name,
    render_icon, resolve_app_icon, resolve_layout_icon, stroke_scale,
};
pub use look::{
    BASE_RADIUS, Families, Fills, KylverLook, Ramp, ShellBorderDash, ShellBorderPaint,
    ShellBorderSpec, ShellDecorationChrome, ShellShadowSpec, Space, SurfaceEffects, Transparency,
};
pub use panel_ui::{
    ActionTone, MenuRowSpec, PanelGlyph, PanelSliderSpec, PanelStyle, SegmentOption, menu_row,
    menu_row_styled, normalize_slider_position, panel_action_button, panel_action_button_styled,
    panel_card_frame, panel_card_frame_with_effects, panel_hero, panel_hero_styled,
    panel_section_header, panel_section_header_styled, panel_separator, panel_slider,
    panel_slider_styled, panel_slider_styled_with_phase, segmented_control,
    segmented_control_styled, toggle_switch, toggle_switch_styled,
};
pub use scrollbar::{
    HOLD as SCROLLBAR_HOLD, ScrollBar, ScrollBarLook, ScrollBarMode, bounded_scroll_with_bar,
    offset_at as scrollbar_offset_at, thumb as scrollbar_thumb,
};

use kylver_tokens::Rgba;
use rune::Color;

/// Converts an sRGB [`Rgba`] token into Rune's linear-light [`Color`].
///
/// Non-finite RGB channels clamp to `0.0`; non-finite alpha clamps to `1.0`.
#[must_use]
pub fn to_rune_color(c: Rgba) -> Color {
    Color {
        r: srgb_to_linear(c.r),
        g: srgb_to_linear(c.g),
        b: srgb_to_linear(c.b),
        a: clamp_unit(c.a, 1.0),
    }
}

/// Clamps `value` into `[0.0, 1.0]`, returning `fallback` when `value` is `NaN` or infinite.
#[inline]
#[must_use]
pub(crate) const fn clamp_unit(value: f32, fallback: f32) -> f32 {
    if !value.is_finite() {
        fallback
    } else if value < 0.0 {
        0.0
    } else if value > 1.0 {
        1.0
    } else {
        value
    }
}

/// Converts a single sRGB channel into linear light, clamping out-of-range or non-finite inputs.
#[must_use]
pub(crate) fn srgb_to_linear(channel: f32) -> f32 {
    let c = clamp_unit(channel, 0.0);
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn to_rune_color_sanitizes_non_finite_and_out_of_range_channels() {
        let nan_color = to_rune_color(Rgba {
            r: f32::NAN,
            g: f32::INFINITY,
            b: f32::NEG_INFINITY,
            a: f32::NAN,
        });
        assert_eq!(nan_color.r, 0.0);
        assert_eq!(nan_color.g, 0.0);
        assert_eq!(nan_color.b, 0.0);
        assert_eq!(nan_color.a, 1.0);

        let clamped = to_rune_color(Rgba {
            r: 2.0,
            g: -0.5,
            b: 0.5,
            a: 3.5,
        });
        assert_eq!(clamped.r, 1.0);
        assert_eq!(clamped.g, 0.0);
        assert!(clamped.b > 0.0 && clamped.b < 1.0);
        assert_eq!(clamped.a, 1.0);
    }
}
