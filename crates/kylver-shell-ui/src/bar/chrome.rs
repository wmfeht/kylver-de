// SPDX-License-Identifier: MIT

//! 5-zone status bar layout composer, token-scaled [`BarMetrics`], optical icon/glyph helpers,
//! display cutout / notch avoidance, and background material styling for `kylver-shell-ui`.

use kylver_kit::fonts::{DEFAULT_NERD_FONT_FAMILY, active_nerd_font_family};
use kylver_kit::icons::{IconName, icon_el, render_icon};
use kylver_kit::look::{KylverLook, SurfaceEffects};
use kylver_protocol::shm_ring::PanelGlassSpec;
pub use kylver_services::BarBackgroundMode;
use kylver_shell_core::surface::base_bar_thickness;
use kylver_shell_core::{BarEdge, NotchSpec};
use kylver_tokens::SemanticTokens;
use rune::{Color, Cursor, El, Family, Icon, TextStyle, el, text};

mod compose;
pub mod pressure;
pub use compose::compose_five_zone_bar;
pub use pressure::{
    COMPACT_CAPTURE_WIDTH, MIN_MEDIA_WIDTH, PressureBudget, PressureItem, PressurePlan,
    compute_pressure_plan, estimate_widget_width,
};

/// Default fallback Nerd Font family name for Private-Use-Area bar icon glyphs.
pub const NERD_FONT_FAMILY: &str = DEFAULT_NERD_FONT_FAMILY;

/// Default backdrop blur radius (in logical pixels) emitted when [`BarBackgroundMode::Glassy`] is
/// active and the active theme does not specify a larger blur sigma.
pub const DEFAULT_GLASS_BLUR_PX: u32 = 14;

/// Default glass opacity byte (`0..=255`, ~72% alpha) emitted when [`BarBackgroundMode::Glassy`]
/// is active.
pub const DEFAULT_GLASS_OPACITY_U8: u8 = 184;

/// Returns the active registered system Nerd Font family name discovered via
/// [`kylver_kit::fonts::active_nerd_font_family`].
#[must_use]
pub fn nerd_font_family() -> &'static str {
    active_nerd_font_family()
}

/// Parses a bar background mode string (`"opaque"`, `"glassy"`, `"none"`, or `"transparent"`).
#[must_use]
pub fn parse_bar_background_mode(raw: &str) -> Option<BarBackgroundMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "opaque" => Some(BarBackgroundMode::Opaque),
        "glassy" => Some(BarBackgroundMode::Glassy),
        "none" | "transparent" => Some(BarBackgroundMode::Transparent),
        _ => None,
    }
}

/// Cycles bar background mode: `Opaque -> Glassy -> Transparent -> Opaque`.
#[must_use]
pub const fn cycle_bar_background_mode(mode: BarBackgroundMode) -> BarBackgroundMode {
    match mode {
        BarBackgroundMode::Opaque => BarBackgroundMode::Glassy,
        BarBackgroundMode::Glassy => BarBackgroundMode::Transparent,
        BarBackgroundMode::Transparent => BarBackgroundMode::Opaque,
    }
}

/// Resolves compositor [`PanelGlassSpec`] metadata for a status bar in `mode` using `look`.
#[must_use]
pub fn bar_glass_spec(mode: BarBackgroundMode, look: &KylverLook) -> PanelGlassSpec {
    match mode {
        BarBackgroundMode::Opaque | BarBackgroundMode::Transparent => PanelGlassSpec {
            blur_px: 0,
            opacity_u8: u8::MAX,
        },
        BarBackgroundMode::Glassy => PanelGlassSpec {
            blur_px: glass_blur_px(look),
            opacity_u8: glass_opacity_u8(look),
        },
    }
}

fn glass_blur_px(look: &KylverLook) -> u32 {
    if positive_finite(look.transparency.backdrop_blur) {
        look.transparency.backdrop_blur.round().clamp(1.0, 255.0) as u32
    } else {
        DEFAULT_GLASS_BLUR_PX
    }
}

fn glass_opacity_u8(look: &KylverLook) -> u8 {
    let alpha = if look.transparency.enabled && positive_finite(look.transparency.surface_opacity) {
        look.transparency.surface_opacity.clamp(0.45, 0.90)
    } else {
        0.72
    };
    (alpha * 255.0).round().clamp(0.0, 255.0) as u8
}

/// Token-scaled bar geometry metrics derived from `tokens.typography.base_size`
/// (`font_scale = base_size / 12.0`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BarMetrics {
    /// Base UI font size in points (`12.0` canonical baseline).
    pub base_size: f32,
    /// Scale factor relative to the `12.0pt` baseline (`base_size / 12.0`).
    pub font_scale: f32,
    /// Bar height when docked horizontally (`Top` / `Bottom`): `30.0 * font_scale`.
    pub size_horizontal: f32,
    /// Bar width when docked vertically (`Left` / `Right`): `32.0 * font_scale`.
    pub size_vertical: f32,
    /// Standard interactive icon button slot length: `30.0 * font_scale`.
    pub icon_slot: f32,
    /// Compact status indicator slot length: `24.0 * font_scale`.
    pub status_slot: f32,
    /// Square optical ink box inside each icon slot: `18.0 * font_scale`.
    pub icon_canvas: f32,
    /// Vector SVG icon point size: `14.0 * font_scale`.
    pub icon_size: f32,
    /// Font-based glyph point size: `14.5 * font_scale`.
    pub icon_font: f32,
    /// Outer margin at start/end edges of the bar: `8.0 * font_scale`.
    pub edge_margin: f32,
    /// Bar inner-edge structural border width (default `1.0`).
    pub border_width: f32,
    /// Corner radius applied to bar controls and docked chrome (default `0.0`).
    pub corner_radius: f32,
    /// Inner-edge accent indicator thickness for active workspace/popup slots (default `2.0`).
    pub active_indicator_thickness: f32,
}

impl Default for BarMetrics {
    fn default() -> Self {
        Self::from_base_size(12.0)
    }
}

impl BarMetrics {
    /// Computes bar metrics scaled from `base_size` (`font_scale = base_size / 12.0`).
    #[must_use]
    pub fn from_base_size(base_size: f32) -> Self {
        let base = if base_size.is_finite() && base_size > 0.0 {
            base_size
        } else {
            12.0
        };
        let scale = base / 12.0;
        Self {
            base_size: base,
            font_scale: scale,
            size_horizontal: base_bar_thickness(BarEdge::Top) * scale,
            size_vertical: base_bar_thickness(BarEdge::Left) * scale,
            icon_slot: 30.0 * scale,
            status_slot: 24.0 * scale,
            icon_canvas: 18.0 * scale,
            icon_size: 14.0 * scale,
            icon_font: 14.5 * scale,
            edge_margin: 8.0 * scale,
            border_width: 1.0,
            corner_radius: 0.0,
            active_indicator_thickness: 2.0,
        }
    }

    /// Derives [`BarMetrics`] directly from [`SemanticTokens::typography`].
    #[must_use]
    pub fn from_tokens(tokens: &SemanticTokens) -> Self {
        Self::from_base_size(tokens.typography.base_size)
    }

    /// Derives [`BarMetrics`] from a resolved [`KylverLook`].
    #[must_use]
    pub fn from_look(look: &KylverLook) -> Self {
        Self::from_base_size(look.base_font_size)
    }

    /// Applies an explicit `bar_height_scale` multiplier (clamped to `0.5..=2.0`) to horizontal
    /// and vertical bar thickness.
    #[must_use]
    pub fn with_height_scale(mut self, height_scale: f32) -> Self {
        let mult = if height_scale.is_finite() {
            height_scale.clamp(0.5, 2.0)
        } else {
            1.0
        };
        self.size_horizontal *= mult;
        self.size_vertical *= mult;
        self
    }

    /// Overrides the bar structural border width.
    #[must_use]
    pub const fn with_border_width(mut self, width: f32) -> Self {
        self.border_width = if width.is_finite() && width >= 0.0 {
            width
        } else {
            0.0
        };
        self
    }

    /// Overrides the bar chrome corner radius.
    #[must_use]
    pub const fn with_corner_radius(mut self, radius: f32) -> Self {
        self.corner_radius = if radius.is_finite() && radius >= 0.0 {
            radius
        } else {
            0.0
        };
        self
    }

    /// Overrides the active inner-edge indicator thickness.
    #[must_use]
    pub const fn with_active_indicator_thickness(mut self, thickness: f32) -> Self {
        self.active_indicator_thickness = if thickness.is_finite() && thickness >= 0.0 {
            thickness
        } else {
            0.0
        };
        self
    }

    /// Returns the bar thickness (height for horizontal edges, width for vertical edges).
    #[must_use]
    pub const fn bar_thickness(&self, edge: BarEdge) -> f32 {
        if edge.is_horizontal() {
            self.size_horizontal
        } else {
            self.size_vertical
        }
    }
}

/// Resolved bar chrome colors derived from a [`KylverLook`] and [`BarBackgroundMode`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BarChromePalette {
    /// Bar backdrop fill color.
    pub bg: Color,
    /// Bar structural border color.
    pub border: Color,
    /// Primary high-contrast foreground ink.
    pub fg: Color,
    /// Muted secondary foreground ink.
    pub fg_muted: Color,
    /// Brand / active accent color.
    pub accent: Color,
    /// Subtle active-state surface wash (`4%` foreground alpha).
    pub hover_subtle: Color,
    /// Pointer hover wash (`8%` foreground alpha).
    pub hover_fill: Color,
    /// Pointer press wash (`18%` foreground alpha).
    pub press_fill: Color,
    /// Strong pointer press wash (`22%` foreground alpha).
    pub press_strong: Color,
}

impl BarChromePalette {
    /// Computes bar surface and interactive state colors from `look` and `mode`.
    #[must_use]
    pub fn from_look(look: &KylverLook, mode: BarBackgroundMode) -> Self {
        let kit = &look.kit;
        let (bg, border) = Self::surface_colors(look, mode);
        Self {
            bg,
            border,
            fg: look.text_strong,
            fg_muted: look.text_muted,
            accent: look.accent,
            hover_subtle: kit.alpha(look.text_strong, 0.04),
            hover_fill: kit.alpha(look.text_strong, 0.08),
            press_fill: kit.alpha(look.text_strong, 0.18),
            press_strong: kit.alpha(look.text_strong, 0.22),
        }
    }

    fn surface_colors(look: &KylverLook, mode: BarBackgroundMode) -> (Color, Color) {
        let kit = &look.kit;
        match mode {
            BarBackgroundMode::Opaque => (
                Color {
                    a: 1.0,
                    ..look.bg_bar
                },
                look.border_subtle,
            ),
            BarBackgroundMode::Glassy => Self::frosted_colors(look),
            BarBackgroundMode::Transparent => (
                kit.alpha(look.bg_bar, 0.0),
                kit.alpha(look.border_subtle, 0.0),
            ),
        }
    }

    fn frosted_colors(look: &KylverLook) -> (Color, Color) {
        let kit = &look.kit;
        // The painted fill accepts any finite opacity; the compositor requires a positive one.
        let glass_alpha =
            if look.transparency.enabled && look.transparency.surface_opacity.is_finite() {
                look.transparency.surface_opacity.clamp(0.45, 0.90)
            } else {
                0.72
            };
        (
            kit.alpha(look.bg_bar, glass_alpha),
            look.transparency
                .frosted_border(kit.alpha(look.border_base, 0.65)),
        )
    }
}

// ============================================================================
// Pure 5-Zone Layout Geometry Math & Rune El Composer
// ============================================================================

/// 1D span `[start, start + length)` along the bar's main axis.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ZoneSpan {
    /// Starting coordinate along the bar's main axis in logical pixels.
    pub start: f32,
    /// Main-axis length in logical pixels (`>= 0.0`).
    pub length: f32,
}

impl ZoneSpan {
    /// Returns the exclusive end coordinate (`start + length`).
    #[must_use]
    pub fn end(self) -> f32 {
        self.start + self.length
    }

    /// Returns `true` if `self` and `other` have non-empty overlapping open intervals.
    #[must_use]
    pub fn overlaps(self, other: Self) -> bool {
        self.length > 0.0
            && other.length > 0.0
            && self.start < other.end()
            && other.start < self.end()
    }
}

/// Measured main-axis lengths of the five status bar zones.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FiveZoneSizes {
    /// Main-axis length of the leading (`left` / `top`) zone.
    pub left: f32,
    /// Main-axis length of the cluster immediately preceding `center`.
    pub center_begin: f32,
    /// Main-axis length of the dead-centered `center` zone.
    pub center: f32,
    /// Main-axis length of the cluster immediately following `center`.
    pub center_end: f32,
    /// Main-axis length of the trailing (`right` / `bottom`) zone.
    pub right: f32,
}

/// Resolved main-axis spans for all five status bar zones.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FiveZoneGeometry {
    /// Leading (`left` / `top`) zone span.
    pub left: ZoneSpan,
    /// Zone span immediately before `center`.
    pub center_begin: ZoneSpan,
    /// Primary centered zone span (shifted beside `right` on notched top displays).
    pub center: ZoneSpan,
    /// Zone span immediately after `center`.
    pub center_end: ZoneSpan,
    /// Trailing (`right` / `bottom`) zone span.
    pub right: ZoneSpan,
}

impl FiveZoneGeometry {
    /// Returns the combined bounding span covering `[center_begin, center, center_end]`.
    #[must_use]
    pub fn center_cluster_span(self) -> ZoneSpan {
        let start = self.center_begin.start;
        let end = self.center_end.end().max(start);
        ZoneSpan {
            start,
            length: end - start,
        }
    }
}

/// Computes exact 5-zone main-axis coordinates:
/// - `left` starts at `edge_margin`
/// - `right` ends at `bar_span - edge_margin`
/// - When `center_beside_right == false`:
///   - `center` is mathematically dead-centered at `round((bar_span - center) / 2)`
///   - `center_begin` sits flush before `center`
///   - `center_end` sits flush after `center`
/// - When `center_beside_right == true` (display notch avoidance):
///   - `[center_begin][center][center_end]` shifts immediately before `right`, separated by
///     `cluster_gap`, cleanly clearing a centered hardware camera notch.
#[must_use]
pub fn compute_five_zone_geometry(
    bar_span: f32,
    edge_margin: f32,
    cluster_gap: f32,
    center_beside_right: bool,
    sizes: FiveZoneSizes,
) -> FiveZoneGeometry {
    let span = finite_non_neg(bar_span);
    let margin = finite_non_neg(edge_margin).min(span * 0.5);
    let gap = finite_non_neg(cluster_gap);

    let left = ZoneSpan {
        start: margin.clamp(0.0, span),
        length: finite_non_neg(sizes.left),
    };
    let right_len = finite_non_neg(sizes.right);
    let right = ZoneSpan {
        start: (span - margin - right_len).clamp(margin, span),
        length: right_len,
    };

    let cb_len = finite_non_neg(sizes.center_begin);
    let c_len = finite_non_neg(sizes.center);
    let ce_len = finite_non_neg(sizes.center_end);

    let (cb_start, c_start, ce_start) = if center_beside_right {
        let ce_start = (right.start - gap - ce_len).clamp(0.0, span);
        let c_start = (ce_start - c_len).clamp(0.0, span);
        let cb_start = (c_start - cb_len).clamp(0.0, span);
        (cb_start, c_start, ce_start)
    } else {
        let c_start = ((span - c_len) * 0.5).round().clamp(0.0, span);
        let cb_start = (c_start - cb_len).clamp(0.0, span);
        let ce_start = (c_start + c_len).clamp(0.0, span);
        (cb_start, c_start, ce_start)
    };

    FiveZoneGeometry {
        left,
        center_begin: ZoneSpan {
            start: cb_start,
            length: cb_len,
        },
        center: ZoneSpan {
            start: c_start,
            length: c_len,
        },
        center_end: ZoneSpan {
            start: ce_start,
            length: ce_len,
        },
        right,
    }
}

/// Computes 5-zone main-axis coordinates while consulting an optional hardware [`NotchSpec`].
///
/// When `notch` reports [`NotchSpec::center_beside_right`] for `(edge, bar_thickness)`, the
/// `[center_begin, center, center_end]` cluster automatically shifts beside `right`.
#[must_use]
pub fn compute_five_zone_geometry_with_notch(
    bar_span: f32,
    edge: BarEdge,
    bar_thickness: f32,
    edge_margin: f32,
    cluster_gap: f32,
    notch: Option<&NotchSpec>,
    sizes: FiveZoneSizes,
) -> FiveZoneGeometry {
    let eff_thickness = notch.map_or(bar_thickness, |n| n.effective_bar_size(edge, bar_thickness));
    let beside_right = notch.is_some_and(|n| n.center_beside_right(edge, eff_thickness));
    compute_five_zone_geometry(bar_span, edge_margin, cluster_gap, beside_right, sizes)
}

/// Rune elements populating each of the five status bar zones.
#[derive(Default)]
pub struct FiveZoneSlots {
    /// Leading zone elements (`left` for horizontal bars, `top` for vertical bars).
    pub left: Vec<El>,
    /// Elements anchored immediately before `center`.
    pub center_begin: Vec<El>,
    /// Primary dead-centered elements.
    pub center: Vec<El>,
    /// Elements anchored immediately after `center`.
    pub center_end: Vec<El>,
    /// Trailing zone elements (`right` for horizontal bars, `bottom` for vertical bars).
    pub right: Vec<El>,
}

/// Layout and visual options for [`compose_five_zone_bar`].
#[derive(Clone, Copy, Debug)]
pub struct FiveZoneBarOptions<'a> {
    /// Stable Rune key prefix for the bar root and zone containers.
    pub key: &'a str,
    /// Screen edge where the bar is anchored (`Top`, `Bottom`, `Left`, `Right`).
    pub edge: BarEdge,
    /// Token-scaled bar metrics.
    pub metrics: BarMetrics,
    /// Bar backdrop material (`Opaque`, `Glassy`, `Transparent`).
    pub background: BarBackgroundMode,
    /// Whether the bar floats inset from screen edges with rounded 4-side borders.
    pub floating: bool,
    /// Shifts the `[center_begin, center, center_end]` cluster beside `right` to clear a notch.
    pub center_beside_right: bool,
    /// Optional notch-adjusted minimum bar thickness (`max(bar_thickness, notch_floor)`).
    pub notch_floor: Option<f32>,
    /// Spacing between adjacent items inside each zone.
    pub item_gap: f32,
    /// Optional bar-gated glow and drop-shadow effects.
    pub effects: Option<SurfaceEffects>,
    /// Transparent inward bleed reserved for unclipped shadows/glows (`0.0` when disabled).
    pub shadow_bleed: f32,
    /// Transparent outer-edge bleed for floating bars (`0.0` when docked).
    pub shadow_bleed_outer: f32,
    /// Transparent symmetric main-axis side bleed for floating bars (`0.0` when docked).
    pub shadow_bleed_side: f32,
    /// Whether to render the structural bar border.
    pub show_border: bool,
}

impl Default for FiveZoneBarOptions<'_> {
    fn default() -> Self {
        Self {
            key: "kylver-bar",
            edge: BarEdge::Top,
            metrics: BarMetrics::default(),
            background: BarBackgroundMode::Opaque,
            floating: false,
            center_beside_right: false,
            notch_floor: None,
            item_gap: 4.0,
            effects: None,
            shadow_bleed: 0.0,
            shadow_bleed_outer: 0.0,
            shadow_bleed_side: 0.0,
            show_border: true,
        }
    }
}

impl FiveZoneBarOptions<'_> {
    /// Applies a hardware [`NotchSpec`] (if present), raising `notch_floor` and enabling
    /// `center_beside_right` whenever the cutout occupies this bar's edge.
    #[must_use]
    pub fn with_notch(mut self, notch: Option<&NotchSpec>) -> Self {
        if let Some(spec) = notch {
            let base_thickness = self.metrics.bar_thickness(self.edge);
            let effective = spec.effective_bar_size(self.edge, base_thickness);
            let floor = spec.effective_floor();
            if spec.edge == self.edge && floor > 0.0 {
                self.notch_floor = Some(self.notch_floor.map_or(floor, |cur| cur.max(floor)));
            }
            if spec.center_beside_right(self.edge, effective) {
                self.center_beside_right = true;
            }
        }
        self
    }

    /// Computes the effective rendered bar thickness taking [`Self::notch_floor`] into account.
    #[must_use]
    pub fn effective_thickness(&self) -> f32 {
        let base = self.metrics.bar_thickness(self.edge);
        self.notch_floor.map_or(base, |floor| {
            if floor.is_finite() && floor > base {
                floor
            } else {
                base
            }
        })
    }
}

/// Resolves the `[top, right, bottom, left]` border widths for a status bar given its screen edge,
/// docked/floating mode, configured border width, and `show_border` toggle.
///
/// - When `show_border == false` or `border_width <= 0.0`: returns `None`.
/// - When `floating == true`: returns `Some([bw, bw, bw, bw])` (all 4 sides).
/// - When `floating == false` (docked): returns only the single inner edge facing the workspace.
#[must_use]
pub const fn bar_border_sides(
    edge: BarEdge,
    floating: bool,
    border_width: f32,
    show_border: bool,
) -> Option<[f32; 4]> {
    if !show_border || !positive_finite(border_width) {
        return None;
    }
    if floating {
        Some([border_width, border_width, border_width, border_width])
    } else {
        Some(match edge {
            BarEdge::Top => [0.0, 0.0, border_width, 0.0],
            BarEdge::Bottom => [border_width, 0.0, 0.0, 0.0],
            BarEdge::Left => [0.0, border_width, 0.0, 0.0],
            BarEdge::Right => [0.0, 0.0, 0.0, border_width],
        })
    }
}

/// Resolves the `[top, right, bottom, left]` inner-edge accent indicator widths for an active bar
/// button or workspace pill docked on `edge`.
#[must_use]
pub const fn active_indicator_sides(edge: BarEdge, thickness: f32) -> [f32; 4] {
    let ind = finite_non_neg(thickness);
    match edge {
        BarEdge::Top => [0.0, 0.0, ind, 0.0],
        BarEdge::Bottom => [ind, 0.0, 0.0, 0.0],
        BarEdge::Left => [0.0, ind, 0.0, 0.0],
        BarEdge::Right => [0.0, 0.0, 0.0, ind],
    }
}

// ============================================================================
// Optical Icon / Text Glyph & Bar Icon Button Helpers
// ============================================================================

/// Source for an optically centered bar glyph or vector icon.
#[derive(Clone, Copy, Debug)]
pub enum BarGlyph<'a> {
    /// Named Lucide SVG icon bundled in [`kylver_kit::icons`].
    Lucide(IconName),
    /// Arbitrary crisp SVG icon rendered via [`kylver_kit::icons::render_icon`].
    Svg(&'static Icon),
    /// Text or Unicode symbol rendered with the active UI font stack.
    Text(&'a str),
    /// Private-Use-Area Nerd Font glyph rendered with the registered Nerd Font family.
    NerdFont(&'a str),
}

impl From<IconName> for BarGlyph<'_> {
    fn from(name: IconName) -> Self {
        Self::Lucide(name)
    }
}

impl From<&'static Icon> for BarGlyph<'_> {
    fn from(art: &'static Icon) -> Self {
        Self::Svg(art)
    }
}

/// Slot sizing mode for [`bar_icon_button`] and [`bar_icon_button_el`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BarSlotKind {
    /// Standard `30px * font_scale` interactive icon slot.
    #[default]
    Icon,
    /// Compact `24px * font_scale` status indicator slot.
    Status,
    /// Intrinsic width/height with scaled edge padding.
    Auto,
}

/// Renders a Lucide SVG, custom SVG, text symbol, or Nerd Font glyph inside a uniform
/// `icon_canvas × icon_canvas` (`18px * font_scale`) optical alignment box.
#[must_use]
pub fn optical_glyph(glyph: BarGlyph<'_>, metrics: &BarMetrics, color: Color) -> El {
    let inner = match glyph {
        BarGlyph::Lucide(name) => icon_el(name, metrics.icon_size, color),
        BarGlyph::Svg(svg_icon) => render_icon(svg_icon, metrics.icon_size, color),
        BarGlyph::Text(symbol) => text(symbol)
            .font(TextStyle::new(metrics.icon_font, 500.0).lh(1.0))
            .color(color),
        BarGlyph::NerdFont(symbol) => text(symbol)
            .font(
                TextStyle::new(metrics.icon_font, 400.0)
                    .family(Family::Named(nerd_font_family()))
                    .lh(1.0),
            )
            .color(color),
    };

    el().size(metrics.icon_canvas, metrics.icon_canvas)
        .center()
        .child(inner)
}

/// Configuration for [`bar_icon_button`] and [`bar_icon_button_el`].
#[derive(Clone, Copy, Debug)]
pub struct BarIconButtonSpec<'a> {
    /// Stable Rune element key.
    pub key: &'a str,
    /// Accessibility label announced for this button.
    pub a11y_label: &'a str,
    /// Optically centered vector icon or text glyph.
    pub glyph: BarGlyph<'a>,
    /// Slot sizing class along the bar's main axis.
    pub slot: BarSlotKind,
    /// Screen edge of the parent bar (controls cross-axis size and active indicator edge).
    pub bar_edge: BarEdge,
    /// Draws an inner-edge accent indicator when this button owns an active popup/surface.
    pub active: bool,
    /// Optional explicit foreground icon color (defaults to accent when active, `fg` otherwise).
    pub icon_color: Option<Color>,
    /// Optional explicit active indicator color (defaults to `look.accent`).
    pub accent_color: Option<Color>,
    /// Scaled bar layout metrics.
    pub metrics: BarMetrics,
}

impl BarIconButtonSpec<'_> {
    fn horizontal_slot(&self, button: El) -> El {
        match self.slot {
            BarSlotKind::Icon => button.w(self.metrics.icon_slot),
            BarSlotKind::Status => button.w(self.metrics.status_slot),
            BarSlotKind::Auto => button.px(6.0 * self.metrics.font_scale),
        }
    }

    fn vertical_slot(&self, button: El) -> El {
        match self.slot {
            BarSlotKind::Icon => button.h(self.metrics.icon_slot),
            BarSlotKind::Status => button.h(self.metrics.status_slot),
            BarSlotKind::Auto => button.py(6.0 * self.metrics.font_scale),
        }
    }
}

/// Builds a bar icon button element (without an attached click handler so callers can chain
/// `.on_press`, `.on_secondary_press`, `.on_hover_change`, or `.on_layout`).
#[must_use]
pub fn bar_icon_button_el(spec: BarIconButtonSpec<'_>, look: &KylverLook) -> El {
    let palette = BarChromePalette::from_look(look, BarBackgroundMode::Opaque);
    bar_icon_slot(spec, palette)
        .role("button")
        .hover_fill(palette.hover_fill)
        .press_fill(palette.press_fill)
        .press_scale(0.9)
        .cursor(Cursor::Pointer)
}

/// A named read-only indicator with the same optical alignment and bounds as a button.
pub(crate) fn bar_status_icon_el(spec: BarIconButtonSpec<'_>, look: &KylverLook) -> El {
    let palette = BarChromePalette::from_look(look, BarBackgroundMode::Opaque);
    bar_icon_slot(spec, palette).role("status")
}

fn bar_icon_slot(spec: BarIconButtonSpec<'_>, palette: BarChromePalette) -> El {
    let accent = spec.accent_color.unwrap_or(palette.accent);
    let fg = spec
        .icon_color
        .unwrap_or(if spec.active { accent } else { palette.fg });
    let thickness = spec.metrics.bar_thickness(spec.bar_edge);

    let mut button = el()
        .key(spec.key)
        .label(spec.a11y_label)
        .center()
        .radius(spec.metrics.corner_radius)
        .fill(if spec.active {
            palette.hover_subtle
        } else {
            Color {
                a: 0.0,
                ..palette.bg
            }
        })
        .child(optical_glyph(spec.glyph, &spec.metrics, fg));

    button = if spec.bar_edge.is_horizontal() {
        spec.horizontal_slot(button.h(thickness))
    } else {
        spec.vertical_slot(button.w(thickness))
    };

    if spec.active {
        button = button.border_sides(
            active_indicator_sides(spec.bar_edge, spec.metrics.active_indicator_thickness),
            accent,
        );
    }

    button
}

/// Builds a complete interactive bar icon button wired to `on_press`.
#[must_use]
pub fn bar_icon_button<S: 'static>(
    spec: BarIconButtonSpec<'_>,
    look: &KylverLook,
    on_press: impl Fn(&mut S) + 'static,
) -> El {
    bar_icon_button_el(spec, look).on_press(on_press)
}

const fn positive_finite(value: f32) -> bool {
    value.is_finite() && value > 0.0
}

#[inline]
const fn finite_non_neg(value: f32) -> f32 {
    if positive_finite(value) { value } else { 0.0 }
}

#[cfg(test)]
mod tests;
