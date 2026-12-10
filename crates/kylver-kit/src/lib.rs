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
//! - [`top_bar`] and [`start_menu`]: Temporary prototype chrome kept compiling until cutover.

pub mod fonts;
pub mod icons;
pub mod look;
pub mod panel_ui;
pub mod scrollbar;
pub mod start_menu;
pub mod top_bar;

pub use fonts::{
    DEFAULT_MONO_FONT_FAMILY, DEFAULT_NERD_FONT_FAMILY, DEFAULT_UI_FONT_FAMILY, FontCandidate,
    ShellFonts, active_nerd_font_family, build_shell_family_lists, rank_nerd_font_candidates,
    register_shell_fonts_on_runtime, select_best_nerd_font, shell_fonts,
};
pub use icons::{
    AppIconSpec, IconName, IconStrokeContext, icon, icon_el, lucide, render_icon, resolve_app_icon,
    resolve_layout_icon, stroke_scale,
};
pub use look::{
    BASE_RADIUS, Families, Fills, KylverLook, Ramp, Space, SurfaceEffects, Transparency,
};
pub use panel_ui::{
    ActionTone, MenuRowSpec, PanelGlyph, PanelSliderSpec, PanelStyle, SegmentOption, menu_row,
    menu_row_styled, normalize_slider_position, panel_action_button, panel_action_button_styled,
    panel_card_frame, panel_card_frame_with_effects, panel_hero, panel_hero_styled,
    panel_section_header, panel_section_header_styled, panel_separator, panel_slider,
    panel_slider_styled, segmented_control, segmented_control_styled, toggle_switch,
    toggle_switch_styled,
};
pub use scrollbar::{
    HOLD as SCROLLBAR_HOLD, ScrollBar, ScrollBarLook, ScrollBarMode, bounded_scroll_with_bar,
    offset_at as scrollbar_offset_at, thumb as scrollbar_thumb,
};

use kylver_tokens::Rgba;
use rune::Color;

/// Converts an sRGB [`Rgba`] token into Rune's linear-light [`Color`].
#[must_use]
pub fn to_rune_color(c: Rgba) -> Color {
    Color {
        r: srgb_to_linear(c.r),
        g: srgb_to_linear(c.g),
        b: srgb_to_linear(c.b),
        a: c.a.clamp(0.0, 1.0),
    }
}

fn srgb_to_linear(channel: f32) -> f32 {
    let c = channel.clamp(0.0, 1.0);
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}
