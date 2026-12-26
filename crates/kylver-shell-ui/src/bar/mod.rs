// SPDX-License-Identifier: MIT

//! Real 5-zone Rune status bar chrome and Kylver-native [`StatusBar`] component.
//!
//! - [`chrome`]: Token-scaled [`BarMetrics`], [`BarBackgroundMode`], [`BarChromePalette`],
//!   5-zone layout geometry and display-cutout/notch avoidance (`compute_five_zone_geometry`,
//!   `compose_five_zone_bar`), and optical bar icon buttons (`bar_icon_button`).
//! - [`status_bar`]: [`StatusBar`] (`ShellComponent`), [`StatusBarState`], and
//!   [`status_bar_driver`] / [`status_bar_factory`] for `kylver_shell_core::ShellHost`.

pub mod chrome;
pub mod overflow;
pub mod status_bar;

pub use chrome::{
    BarBackgroundMode, BarChromePalette, BarGlyph, BarIconButtonSpec, BarMetrics, BarSlotKind,
    DEFAULT_GLASS_BLUR_PX, DEFAULT_GLASS_OPACITY_U8, FiveZoneBarOptions, FiveZoneGeometry,
    FiveZoneSizes, FiveZoneSlots, NERD_FONT_FAMILY, ZoneSpan, active_indicator_sides,
    bar_border_sides, bar_glass_spec, bar_icon_button, bar_icon_button_el, compose_five_zone_bar,
    compute_five_zone_geometry, compute_five_zone_geometry_with_notch, cycle_bar_background_mode,
    nerd_font_family, optical_glyph, parse_bar_background_mode,
};
pub use status_bar::{
    BAR_HEIGHT, DEFAULT_MIN_WORKSPACES, RightIndicatorsHook, STATUS_BAR_ID, STATUS_BAR_SLICES,
    StatusBar, StatusBarActionSink, StatusBarState, WorkspacePillItem, ZoneIndicatorsBatch,
    ZoneIndicatorsHook, bar_panel_id, build_workspace_slots, embedded_shell_fonts,
    focused_window_title, format_layout_label, status_bar_driver,
    status_bar_driver_with_indicators, status_bar_driver_with_zone_indicators,
    status_bar_driver_with_zone_indicators_and_anchors, status_bar_factory,
    status_bar_factory_with_indicators, status_bar_factory_with_zone_indicators,
    status_bar_factory_with_zone_indicators_and_anchors, status_bar_view,
};
