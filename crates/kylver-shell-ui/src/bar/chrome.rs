//! 5-zone status bar layout composer, token-scaled [`BarMetrics`], optical icon/glyph helpers,
//! display cutout / notch avoidance, and background material styling for `kylver-shell-ui`.

use kylver_kit::fonts::{DEFAULT_NERD_FONT_FAMILY, active_nerd_font_family};
use kylver_kit::icons::{IconName, icon_el, render_icon};
use kylver_kit::look::{KylverLook, SurfaceEffects};
use kylver_protocol::shm_ring::PanelGlassSpec;
pub use kylver_services::BarBackgroundMode;
use kylver_shell_core::{BarEdge, NotchSpec};
use kylver_tokens::SemanticTokens;
use rune::{Color, Cursor, El, Family, Icon, TextStyle, col, el, row, spacer, text};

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
        BarBackgroundMode::Opaque => PanelGlassSpec {
            blur_px: 0,
            opacity_u8: u8::MAX,
        },
        BarBackgroundMode::Glassy => {
            let blur_px = if look.transparency.backdrop_blur.is_finite()
                && look.transparency.backdrop_blur > 0.0
            {
                look.transparency.backdrop_blur.round().clamp(1.0, 255.0) as u32
            } else {
                DEFAULT_GLASS_BLUR_PX
            };
            let alpha = if look.transparency.enabled
                && look.transparency.surface_opacity.is_finite()
                && look.transparency.surface_opacity > 0.0
            {
                look.transparency.surface_opacity.clamp(0.45, 0.90)
            } else {
                0.72
            };
            PanelGlassSpec {
                blur_px,
                opacity_u8: (alpha * 255.0).round().clamp(0.0, 255.0) as u8,
            }
        }
        BarBackgroundMode::Transparent => PanelGlassSpec {
            blur_px: 0,
            opacity_u8: u8::MAX,
        },
    }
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
            size_horizontal: 30.0 * scale,
            size_vertical: 32.0 * scale,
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
        let (bg, border) = match mode {
            BarBackgroundMode::Opaque => (
                Color {
                    a: 1.0,
                    ..look.bg_bar
                },
                look.border_subtle,
            ),
            BarBackgroundMode::Glassy => {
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
            BarBackgroundMode::Transparent => (
                kit.alpha(look.bg_bar, 0.0),
                kit.alpha(look.border_subtle, 0.0),
            ),
        };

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

    let (center_begin, center, center_end) = if center_beside_right {
        let ce_start = (right.start - gap - ce_len).clamp(0.0, span);
        let c_start = (ce_start - c_len).clamp(0.0, span);
        let cb_start = (c_start - cb_len).clamp(0.0, span);
        (
            ZoneSpan {
                start: cb_start,
                length: cb_len,
            },
            ZoneSpan {
                start: c_start,
                length: c_len,
            },
            ZoneSpan {
                start: ce_start,
                length: ce_len,
            },
        )
    } else {
        let c_start = ((span - c_len) * 0.5).round().clamp(0.0, span);
        let cb_start = (c_start - cb_len).clamp(0.0, span);
        let ce_start = (c_start + c_len).clamp(0.0, span);
        (
            ZoneSpan {
                start: cb_start,
                length: cb_len,
            },
            ZoneSpan {
                start: c_start,
                length: c_len,
            },
            ZoneSpan {
                start: ce_start,
                length: ce_len,
            },
        )
    };

    FiveZoneGeometry {
        left,
        center_begin,
        center,
        center_end,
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
    if !show_border || !border_width.is_finite() || border_width <= 0.0 {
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
    let ind = if thickness.is_finite() && thickness > 0.0 {
        thickness
    } else {
        0.0
    };
    match edge {
        BarEdge::Top => [0.0, 0.0, ind, 0.0],
        BarEdge::Bottom => [ind, 0.0, 0.0, 0.0],
        BarEdge::Left => [0.0, ind, 0.0, 0.0],
        BarEdge::Right => [0.0, 0.0, 0.0, ind],
    }
}

/// Composes a horizontal (`Top`/`Bottom`) or vertical (`Left`/`Right`) 5-zone bar element tree.
///
/// In standard mode, the `center` zone is dead-centered using two equal `grow(1.0)` flanking
/// half-tracks (`[left, spacer, center_begin]` and `[center_end, spacer, right]`). When
/// `center_beside_right` is active (on a notched display), the entire
/// `[center_begin, center, center_end]` cluster shifts immediately beside `right`.
#[must_use]
pub fn compose_five_zone_bar(
    options: FiveZoneBarOptions<'_>,
    zones: FiveZoneSlots,
    look: &KylverLook,
) -> El {
    let palette = BarChromePalette::from_look(look, options.background);
    let thickness = options.effective_thickness();
    let margin = options.metrics.edge_margin;
    let gap = finite_non_neg(options.item_gap);
    let radius = if options.floating {
        if options.background != BarBackgroundMode::Transparent
            && let Some(dec) = look.active_bar_decoration_border(true)
        {
            dec.corner_radius.unwrap_or_else(|| look.round(10.0))
        } else {
            look.round(10.0)
        }
    } else {
        options.metrics.corner_radius
    };

    let mut bar = if options.edge.is_horizontal() {
        let left_group = row()
            .key(format!("{}-zone-left", options.key))
            .h_full()
            .gap(gap)
            .items_center()
            .children(zones.left);
        let center_begin_group = row()
            .key(format!("{}-zone-center-begin", options.key))
            .h_full()
            .shrink()
            .min_w(0.0)
            .gap(gap)
            .items_center()
            .children(zones.center_begin);
        let center_group = row()
            .key(format!("{}-zone-center", options.key))
            .h_full()
            .gap(gap)
            .items_center()
            .children(zones.center);
        let center_end_group = row()
            .key(format!("{}-zone-center-end", options.key))
            .h_full()
            .shrink()
            .min_w(0.0)
            .gap(gap)
            .items_center()
            .children(zones.center_end);
        let right_group = row()
            .key(format!("{}-zone-right", options.key))
            .h_full()
            .gap(gap)
            .items_center()
            .children(zones.right);

        let container = row()
            .key(options.key)
            .role("toolbar")
            .label("Kylver Status Bar")
            .w_full()
            .h(thickness)
            .px(margin)
            .items_center();

        if options.center_beside_right {
            container
                .child(left_group)
                .child(spacer())
                .child(
                    row()
                        .key(format!("{}-notched-center-cluster", options.key))
                        .h_full()
                        .items_center()
                        .gap(gap)
                        .pr(margin)
                        .child(center_begin_group)
                        .child(center_group)
                        .child(center_end_group),
                )
                .child(right_group)
        } else {
            // Keep `left_half` and `right_half` at `flex: 1 1 0`. Giving `left_half` `.min_w(0.0)`
            // while leaving `right_half` at automatic min-content width keeps `center_group`
            // dead-centered whenever both sides fit in half the bar, while allowing `right_half`
            // to preserve its intrinsic width on narrow displays as `left_half` and
            // `center_begin_group` yield space so right-zone widgets never clip off the right edge.
            let left_half = row()
                .key(format!("{}-half-left", options.key))
                .grow(1.0)
                .min_w(0.0)
                .h_full()
                .items_center()
                .child(left_group)
                .child(spacer())
                .child(center_begin_group);

            let right_half = row()
                .key(format!("{}-half-right", options.key))
                .grow(1.0)
                .h_full()
                .items_center()
                .child(center_end_group)
                .child(spacer())
                .child(right_group);

            container
                .child(left_half)
                .child(center_group)
                .child(right_half)
        }
    } else {
        let left_group = col()
            .key(format!("{}-zone-left", options.key))
            .w_full()
            .gap(gap)
            .items_center()
            .children(zones.left);
        let center_begin_group = col()
            .key(format!("{}-zone-center-begin", options.key))
            .w_full()
            .shrink()
            .min_h(0.0)
            .gap(gap)
            .items_center()
            .children(zones.center_begin);
        let center_group = col()
            .key(format!("{}-zone-center", options.key))
            .w_full()
            .gap(gap)
            .items_center()
            .children(zones.center);
        let center_end_group = col()
            .key(format!("{}-zone-center-end", options.key))
            .w_full()
            .shrink()
            .min_h(0.0)
            .gap(gap)
            .items_center()
            .children(zones.center_end);
        let right_group = col()
            .key(format!("{}-zone-right", options.key))
            .w_full()
            .gap(gap)
            .items_center()
            .children(zones.right);

        let container = col()
            .key(options.key)
            .role("toolbar")
            .label("Kylver Status Bar")
            .w(thickness)
            .h_full()
            .py(margin)
            .items_center();

        if options.center_beside_right {
            container
                .child(left_group)
                .child(spacer())
                .child(
                    col()
                        .key(format!("{}-notched-center-cluster", options.key))
                        .w_full()
                        .items_center()
                        .gap(gap)
                        .pb(margin)
                        .child(center_begin_group)
                        .child(center_group)
                        .child(center_end_group),
                )
                .child(right_group)
        } else {
            let top_half = col()
                .key(format!("{}-half-top", options.key))
                .grow(1.0)
                .min_h(0.0)
                .w_full()
                .items_center()
                .child(left_group)
                .child(spacer())
                .child(center_begin_group);

            let bottom_half = col()
                .key(format!("{}-half-bottom", options.key))
                .grow(1.0)
                .w_full()
                .items_center()
                .child(center_end_group)
                .child(spacer())
                .child(right_group);

            container
                .child(top_half)
                .child(center_group)
                .child(bottom_half)
        }
    };

    // Land bar layout shifts (clock ticks, window title changes, workspace badges, output
    // resizes) in a single frame rather than launching multi-frame layout springs across all 5
    // zones; hover/press color springs still animate cleanly under `instant_changes()`.
    // Note: compositor-side frosted glass blur is conveyed via `PanelGlassSpec` (`bar_glass_spec`);
    // calling Rune `El::backdrop_blur` inside an isolated offscreen panel texture only wastes
    // multi-pass GPU blur passes over transparent pixels.
    bar = bar.radius(radius).fill(palette.bg).instant_changes();

    let bw = options.metrics.border_width;
    if options.background != BarBackgroundMode::Transparent && options.show_border {
        if options.floating
            && let Some(dec) = look.active_bar_decoration_border(true)
        {
            if let Some(border) = dec.border {
                bar = border.apply_to(bar);
            }
        } else if palette.border.a > 0.0
            && let Some(sides) =
                bar_border_sides(options.edge, options.floating, bw, options.show_border)
        {
            bar = if options.floating {
                bar.border(bw, palette.border)
            } else {
                bar.border_sides(sides, palette.border)
            };
        }
    }

    if options.background != BarBackgroundMode::Transparent {
        if let Some(dec) = look.active_bar_decoration_effects(options.floating) {
            bar = dec.apply_effects_to(bar);
        } else if let Some(fx) = options.effects {
            if fx.glow_on || fx.shadow_on {
                bar = fx.apply_to(bar);
            }
        } else if options.floating && look.effects.glow_on {
            bar = look.effects.apply_to(bar);
        }
    }

    let inward = finite_non_neg(options.shadow_bleed);
    let outer = if options.floating {
        finite_non_neg(options.shadow_bleed_outer)
    } else {
        0.0
    };
    let side = if options.floating {
        finite_non_neg(options.shadow_bleed_side)
    } else {
        0.0
    };

    if inward > 0.0 || outer > 0.0 || side > 0.0 {
        bar = bar.hit();
        if options.edge.is_horizontal() {
            let total_h = thickness + outer + inward;
            let (pad_top, pad_bottom) = match options.edge {
                BarEdge::Top => (outer, inward),
                BarEdge::Bottom => (inward, outer),
                BarEdge::Left | BarEdge::Right => unreachable!(),
            };
            col()
                .key(format!("{}-bleed-wrap", options.key))
                .w_full()
                .h(total_h)
                .px(side)
                .pt(pad_top)
                .pb(pad_bottom)
                .child(bar)
        } else {
            let total_w = thickness + outer + inward;
            let (pad_left, pad_right) = match options.edge {
                BarEdge::Left => (outer, inward),
                BarEdge::Right => (inward, outer),
                BarEdge::Top | BarEdge::Bottom => unreachable!(),
            };
            row()
                .key(format!("{}-bleed-wrap", options.key))
                .h_full()
                .w(total_w)
                .py(side)
                .pl(pad_left)
                .pr(pad_right)
                .child(bar)
        }
    } else {
        bar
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

/// Builds a bar icon button element (without an attached click handler so callers can chain
/// `.on_press`, `.on_secondary_press`, `.on_hover_change`, or `.on_layout`).
#[must_use]
pub fn bar_icon_button_el(spec: BarIconButtonSpec<'_>, look: &KylverLook) -> El {
    let palette = BarChromePalette::from_look(look, BarBackgroundMode::Opaque);
    let accent = spec.accent_color.unwrap_or(palette.accent);
    let fg = spec
        .icon_color
        .unwrap_or(if spec.active { accent } else { palette.fg });
    let thickness = spec.metrics.bar_thickness(spec.bar_edge);

    let mut button = el()
        .key(spec.key)
        .role("button")
        .label(spec.a11y_label)
        .center()
        .radius(spec.metrics.corner_radius)
        .fill(if spec.active {
            palette.hover_subtle
        } else {
            look.kit.alpha(look.bg_bar, 0.0)
        })
        .hover_fill(palette.hover_fill)
        .press_fill(palette.press_fill)
        .press_scale(0.9)
        .cursor(Cursor::Pointer)
        .child(optical_glyph(spec.glyph, &spec.metrics, fg));

    button = if spec.bar_edge.is_horizontal() {
        let btn = button.h(thickness);
        match spec.slot {
            BarSlotKind::Icon => btn.w(spec.metrics.icon_slot),
            BarSlotKind::Status => btn.w(spec.metrics.status_slot),
            BarSlotKind::Auto => btn.px(6.0 * spec.metrics.font_scale),
        }
    } else {
        let btn = button.w(thickness);
        match spec.slot {
            BarSlotKind::Icon => btn.h(spec.metrics.icon_slot),
            BarSlotKind::Status => btn.h(spec.metrics.status_slot),
            BarSlotKind::Auto => btn.py(6.0 * spec.metrics.font_scale),
        }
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

#[inline]
const fn finite_non_neg(value: f32) -> f32 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use rune::{Cx, Env, FontSmoothing, Runtime};

    use super::*;

    #[test]
    fn bar_metrics_scales_proportionally_from_token_base_size() {
        let mut tokens = SemanticTokens::dark_default();
        tokens.typography.base_size = 12.0;
        let m12 = BarMetrics::from_tokens(&tokens);
        assert_eq!(m12.font_scale, 1.0);
        assert_eq!(m12.size_horizontal, 30.0);
        assert_eq!(m12.size_vertical, 32.0);
        assert_eq!(m12.icon_slot, 30.0);
        assert_eq!(m12.status_slot, 24.0);
        assert_eq!(m12.edge_margin, 8.0);
        assert_eq!(m12.border_width, 1.0);
        assert_eq!(m12.active_indicator_thickness, 2.0);
        assert_eq!(m12.bar_thickness(BarEdge::Top), 30.0);
        assert_eq!(m12.bar_thickness(BarEdge::Bottom), 30.0);
        assert_eq!(m12.bar_thickness(BarEdge::Left), 32.0);
        assert_eq!(m12.bar_thickness(BarEdge::Right), 32.0);

        tokens.typography.base_size = 15.0;
        let m15 = BarMetrics::from_tokens(&tokens).with_height_scale(1.2);
        assert!((m15.font_scale - 1.25).abs() < 1e-6);
        assert!((m15.size_horizontal - 45.0).abs() < 1e-5);
        assert!((m15.size_vertical - 48.0).abs() < 1e-5);
        assert!((m15.icon_slot - 37.5).abs() < 1e-5);
        assert!((m15.status_slot - 30.0).abs() < 1e-5);

        // Non-finite base size falls back cleanly to 12.0.
        let fallback = BarMetrics::from_base_size(f32::NAN);
        assert_eq!(fallback.size_horizontal, 30.0);
    }

    #[test]
    fn five_zone_geometry_centers_standard_bar_and_avoids_top_notch() {
        let sizes = FiveZoneSizes {
            left: 180.0,
            center_begin: 120.0,
            center: 140.0,
            center_end: 40.0,
            right: 200.0,
        };

        // Standard 1440px bar: center is mathematically dead-centered at (1440 - 140) / 2 = 650.
        let std_geom = compute_five_zone_geometry(1440.0, 8.0, 8.0, false, sizes);
        assert_eq!(
            std_geom.left,
            ZoneSpan {
                start: 8.0,
                length: 180.0
            }
        );
        assert_eq!(
            std_geom.center,
            ZoneSpan {
                start: 650.0,
                length: 140.0
            }
        );
        assert_eq!(std_geom.center_begin.end(), std_geom.center.start);
        assert_eq!(std_geom.center_end.start, std_geom.center.end());
        assert_eq!(
            std_geom.right,
            ZoneSpan {
                start: 1232.0,
                length: 200.0
            }
        );

        // Notched 1440px top display with 200px centered cutout [620, 820]:
        // center cluster shifts beside right and completely clears the hardware notch!
        let notch = NotchSpec {
            connector: "eDP-1".to_owned(),
            height: 37.0,
            width: 200.0,
            edge: BarEdge::Top,
            notch_floor: Some(38.0),
        };
        let notch_span = ZoneSpan {
            start: (1440.0 - notch.width) * 0.5,
            length: notch.width,
        };
        let notched = compute_five_zone_geometry_with_notch(
            1440.0,
            BarEdge::Top,
            30.0,
            8.0,
            8.0,
            Some(&notch),
            sizes,
        );
        assert_eq!(notched.center_end.end(), notched.right.start - 8.0);
        assert_eq!(notched.center.end(), notched.center_end.start);
        assert_eq!(notched.center_begin.end(), notched.center.start);
        assert!(
            !notched.center_cluster_span().overlaps(notch_span),
            "shifted center cluster {:?} must not overlap notch {:?}",
            notched.center_cluster_span(),
            notch_span
        );

        // Same notch does NOT shift a bottom or vertical left bar.
        let bottom_geom = compute_five_zone_geometry_with_notch(
            1440.0,
            BarEdge::Bottom,
            30.0,
            8.0,
            8.0,
            Some(&notch),
            sizes,
        );
        assert_eq!(bottom_geom.center.start, 650.0);

        let vertical_geom = compute_five_zone_geometry_with_notch(
            900.0,
            BarEdge::Left,
            32.0,
            8.0,
            8.0,
            Some(&notch),
            FiveZoneSizes {
                left: 160.0,
                center_begin: 0.0,
                center: 60.0,
                center_end: 0.0,
                right: 120.0,
            },
        );
        assert_eq!(vertical_geom.center.start, 420.0);
        assert_eq!(vertical_geom.right.start, 900.0 - 8.0 - 120.0);
    }

    #[test]
    fn five_zone_geometry_clamps_degenerate_zero_tiny_negative_and_nan_inputs() {
        let assert_in_bounds = |geom: FiveZoneGeometry, span: f32| {
            for zone in [
                geom.left,
                geom.center_begin,
                geom.center,
                geom.center_end,
                geom.right,
            ] {
                assert!(zone.start.is_finite(), "start must be finite: {zone:?}");
                assert!(zone.length.is_finite(), "length must be finite: {zone:?}");
                assert!(
                    zone.start >= 0.0 && zone.start <= span,
                    "start {} out of [0.0, {span}] in {zone:?}",
                    zone.start
                );
                assert!(zone.length >= 0.0, "length must be non-negative: {zone:?}");
            }
        };

        let large_sizes = FiveZoneSizes {
            left: 120.0,
            center_begin: 80.0,
            center: 100.0,
            center_end: 60.0,
            right: 150.0,
        };

        for beside_right in [false, true] {
            // bar_span = 0.0 with positive margin and sizes
            let zero = compute_five_zone_geometry(0.0, 12.0, 8.0, beside_right, large_sizes);
            assert_in_bounds(zero, 0.0);
            assert_eq!(zero.left.start, 0.0);
            assert_eq!(zero.right.start, 0.0);
            assert_eq!(zero.center.start, 0.0);

            // Tiny output where edge_margin alone exceeds bar_span
            let tiny = compute_five_zone_geometry(10.0, 24.0, 8.0, beside_right, large_sizes);
            assert_in_bounds(tiny, 10.0);
            assert_eq!(tiny.left.start, 5.0);
            assert_eq!(tiny.right.start, 5.0);

            // Negative sizes, negative margin, negative gap
            let neg_sizes = FiveZoneSizes {
                left: -10.0,
                center_begin: -20.0,
                center: -30.0,
                center_end: -40.0,
                right: -50.0,
            };
            let neg = compute_five_zone_geometry(-100.0, -8.0, -4.0, beside_right, neg_sizes);
            assert_in_bounds(neg, 0.0);
            assert_eq!(neg.left.length, 0.0);
            assert_eq!(neg.center.length, 0.0);
            assert_eq!(neg.right.length, 0.0);

            // NaN and infinite inputs
            let nan_sizes = FiveZoneSizes {
                left: f32::NAN,
                center_begin: f32::INFINITY,
                center: f32::NEG_INFINITY,
                center_end: f32::NAN,
                right: f32::NAN,
            };
            let nan_zero = compute_five_zone_geometry(
                f32::NAN,
                f32::NAN,
                f32::INFINITY,
                beside_right,
                nan_sizes,
            );
            assert_in_bounds(nan_zero, 0.0);

            let nan_on_span =
                compute_five_zone_geometry(400.0, f32::NAN, f32::NAN, beside_right, nan_sizes);
            assert_in_bounds(nan_on_span, 400.0);
        }
    }

    #[test]
    fn compose_five_zone_bar_lays_out_horizontal_notched_and_vertical_bars_in_rune() {
        use std::collections::HashMap;

        struct LayoutState {
            edge: BarEdge,
            notched: bool,
            rects: HashMap<String, [f32; 4]>,
        }

        fn view(state: &LayoutState, _cx: &mut Cx<LayoutState>) -> El {
            let look = KylverLook::default();
            let notch = state.notched.then(|| NotchSpec {
                connector: "eDP-1".to_owned(),
                height: 37.0,
                width: 200.0,
                edge: BarEdge::Top,
                notch_floor: None,
            });
            let opts = FiveZoneBarOptions {
                key: "test-bar",
                edge: state.edge,
                ..FiveZoneBarOptions::default()
            }
            .with_notch(notch.as_ref());

            let slots = FiveZoneSlots {
                left: vec![el().key("item-left").w(80.0).h(20.0).on_layout(
                    |s: &mut LayoutState, r| {
                        s.rects.insert("item-left".to_owned(), r);
                    },
                )],
                center_begin: vec![el().key("item-cb").w(40.0).h(20.0).on_layout(
                    |s: &mut LayoutState, r| {
                        s.rects.insert("item-cb".to_owned(), r);
                    },
                )],
                center: vec![el().key("item-center").w(60.0).h(20.0).on_layout(
                    |s: &mut LayoutState, r| {
                        s.rects.insert("item-center".to_owned(), r);
                    },
                )],
                center_end: Vec::new(),
                right: vec![el().key("item-right").w(90.0).h(20.0).on_layout(
                    |s: &mut LayoutState, r| {
                        s.rects.insert("item-right".to_owned(), r);
                    },
                )],
            };
            compose_five_zone_bar(opts, slots, &look).on_layout(|s: &mut LayoutState, r| {
                s.rects.insert("test-bar".to_owned(), r);
            })
        }

        // Standard horizontal top bar: center item dead-centered around x = 500 on 1000px bar.
        let mut rt_std = Runtime::new(
            LayoutState {
                edge: BarEdge::Top,
                notched: false,
                rects: HashMap::new(),
            },
            view,
            (1000.0, 30.0),
            Env::new(true, 1.0),
        );
        rt_std.set_font_smoothing(FontSmoothing::Off);
        rt_std.frame(0.0);
        rt_std.frame(1.0 / 60.0);
        let center_rect = *rt_std
            .state
            .rects
            .get("item-center")
            .expect("center item laid out");
        let center_mid = center_rect[0] + center_rect[2] * 0.5;
        assert!(
            (center_mid - 500.0).abs() <= 1.5,
            "expected centered mid ~500, got {center_mid}"
        );

        // Notched horizontal top bar: height rises to 37px and center shifts right of 600px notch end.
        let mut rt_notch = Runtime::new(
            LayoutState {
                edge: BarEdge::Top,
                notched: true,
                rects: HashMap::new(),
            },
            view,
            (1000.0, 37.0),
            Env::new(true, 1.0),
        );
        rt_notch.set_font_smoothing(FontSmoothing::Off);
        rt_notch.frame(0.0);
        rt_notch.frame(1.0 / 60.0);
        let bar_rect = *rt_notch
            .state
            .rects
            .get("test-bar")
            .expect("bar root laid out");
        assert_eq!(bar_rect[3], 37.0);
        let shifted_center = *rt_notch
            .state
            .rects
            .get("item-center")
            .expect("shifted center item laid out");
        let right_rect = *rt_notch
            .state
            .rects
            .get("item-right")
            .expect("right item laid out");
        assert!(
            shifted_center[0] > 650.0 && shifted_center[0] + shifted_center[2] <= right_rect[0],
            "expected shifted center {:?} beside right {:?}",
            shifted_center,
            right_rect
        );

        // Vertical left bar: center item dead-centered vertically around y = 400 on 800px bar.
        let mut rt_vert = Runtime::new(
            LayoutState {
                edge: BarEdge::Left,
                notched: false,
                rects: HashMap::new(),
            },
            view,
            (32.0, 800.0),
            Env::new(true, 1.0),
        );
        rt_vert.set_font_smoothing(FontSmoothing::Off);
        rt_vert.frame(0.0);
        rt_vert.frame(1.0 / 60.0);
        let vert_bar = *rt_vert
            .state
            .rects
            .get("test-bar")
            .expect("vertical bar laid out");
        assert_eq!(vert_bar[2], 32.0);
        let vert_center = *rt_vert
            .state
            .rects
            .get("item-center")
            .expect("vertical center laid out");
        let vert_mid = vert_center[1] + vert_center[3] * 0.5;
        assert!(
            (vert_mid - 400.0).abs() <= 1.5,
            "expected vertical centered mid ~400, got {vert_mid}"
        );
    }

    #[test]
    fn compose_five_zone_bar_preserves_right_zone_inside_narrow_bar() {
        use std::collections::HashMap;

        struct NarrowState {
            rects: HashMap<String, [f32; 4]>,
        }

        fn view(_state: &NarrowState, _cx: &mut Cx<NarrowState>) -> El {
            let look = KylverLook::default();
            let opts = FiveZoneBarOptions {
                key: "narrow-bar",
                edge: BarEdge::Top,
                ..FiveZoneBarOptions::default()
            };
            let slots = FiveZoneSlots {
                left: vec![el().key("left").w(200.0).h(20.0).on_layout(
                    |s: &mut NarrowState, r| {
                        s.rects.insert("left".to_owned(), r);
                    },
                )],
                center_begin: vec![
                    el().key("cb")
                        .w(240.0)
                        .shrink()
                        .min_w(0.0)
                        .h(20.0)
                        .on_layout(|s: &mut NarrowState, r| {
                            s.rects.insert("cb".to_owned(), r);
                        }),
                ],
                center: vec![el().key("center").w(140.0).h(20.0).on_layout(
                    |s: &mut NarrowState, r| {
                        s.rects.insert("center".to_owned(), r);
                    },
                )],
                center_end: Vec::new(),
                right: vec![el().key("right").w(600.0).h(20.0).on_layout(
                    |s: &mut NarrowState, r| {
                        s.rects.insert("right".to_owned(), r);
                    },
                )],
            };
            compose_five_zone_bar(opts, slots, &look)
        }

        let mut rt = Runtime::new(
            NarrowState {
                rects: HashMap::new(),
            },
            view,
            (1024.0, 30.0),
            Env::new(true, 1.0),
        );
        rt.set_font_smoothing(FontSmoothing::Off);
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);

        let left = *rt.state.rects.get("left").expect("left laid out");
        let cb = *rt.state.rects.get("cb").expect("center_begin laid out");
        let center = *rt.state.rects.get("center").expect("center laid out");
        let right = *rt.state.rects.get("right").expect("right laid out");

        assert!(
            right[0] + right[2] <= 1024.0 - 8.0 + 0.5,
            "right zone {:?} must stay within bar right margin (1016px)",
            right
        );
        assert!(
            center[0] + center[2] <= right[0] + 0.5,
            "center {:?} must not overlap right {:?}",
            center,
            right
        );
        assert!(
            cb[0] + cb[2] <= center[0] + 0.5,
            "shrunk center_begin {:?} must not overlap center {:?}",
            cb,
            center
        );
        assert!(
            left[0] + left[2] <= cb[0] + 0.5,
            "left {:?} must not overlap center_begin {:?}",
            left,
            cb
        );
    }

    #[test]
    fn bar_background_mode_helpers_and_glass_spec_match_modes() {
        assert_eq!(
            parse_bar_background_mode("OPAQUE"),
            Some(BarBackgroundMode::Opaque)
        );
        assert_eq!(
            parse_bar_background_mode("glassy"),
            Some(BarBackgroundMode::Glassy)
        );
        assert_eq!(
            parse_bar_background_mode("none"),
            Some(BarBackgroundMode::Transparent)
        );
        assert_eq!(
            parse_bar_background_mode("transparent"),
            Some(BarBackgroundMode::Transparent)
        );
        assert_eq!(parse_bar_background_mode("invalid"), None);

        assert_eq!(
            cycle_bar_background_mode(BarBackgroundMode::Opaque),
            BarBackgroundMode::Glassy
        );
        assert_eq!(
            cycle_bar_background_mode(BarBackgroundMode::Glassy),
            BarBackgroundMode::Transparent
        );
        assert_eq!(
            cycle_bar_background_mode(BarBackgroundMode::Transparent),
            BarBackgroundMode::Opaque
        );

        let look = KylverLook::default();
        let opaque = bar_glass_spec(BarBackgroundMode::Opaque, &look);
        assert_eq!(opaque.blur_px, 0);
        assert_eq!(opaque.opacity_u8, u8::MAX);

        let glassy = bar_glass_spec(BarBackgroundMode::Glassy, &look);
        assert!(glassy.blur_px > 0);
        assert!(glassy.opacity_u8 > 0 && glassy.opacity_u8 < u8::MAX);

        let transparent = bar_glass_spec(BarBackgroundMode::Transparent, &look);
        assert_eq!(transparent.blur_px, 0);
        assert_eq!(transparent.opacity_u8, u8::MAX);
        let transparent_palette =
            BarChromePalette::from_look(&look, BarBackgroundMode::Transparent);
        assert_eq!(transparent_palette.bg.a, 0.0);
        assert_eq!(transparent_palette.border.a, 0.0);
        assert!((transparent_palette.fg.a - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn bar_icon_button_handles_clicks_slots_glyphs_and_active_indicator() {
        struct BtnState {
            clicks: usize,
        }

        fn view(_state: &BtnState, _cx: &mut Cx<BtnState>) -> El {
            let look = KylverLook::default();
            let metrics = BarMetrics::default();
            row()
                .w(200.0)
                .h(30.0)
                .child(bar_icon_button(
                    BarIconButtonSpec {
                        key: "lucide-btn",
                        a11y_label: "Launcher",
                        glyph: BarGlyph::Lucide(IconName::KylverLogo),
                        slot: BarSlotKind::Icon,
                        bar_edge: BarEdge::Top,
                        active: true,
                        icon_color: None,
                        accent_color: None,
                        metrics,
                    },
                    &look,
                    |s: &mut BtnState| s.clicks += 1,
                ))
                .child(bar_icon_button(
                    BarIconButtonSpec {
                        key: "text-btn",
                        a11y_label: "Workspace",
                        glyph: BarGlyph::Text("3"),
                        slot: BarSlotKind::Status,
                        bar_edge: BarEdge::Top,
                        active: false,
                        icon_color: None,
                        accent_color: None,
                        metrics,
                    },
                    &look,
                    |s: &mut BtnState| s.clicks += 10,
                ))
        }

        let mut rt = Runtime::new(
            BtnState { clicks: 0 },
            view,
            (200.0, 30.0),
            Env::new(true, 1.0),
        );
        rt.set_font_smoothing(FontSmoothing::Off);
        rt.frame(0.0);
        // Click lucide-btn at (15, 15).
        rt.pointer_move(15.0, 15.0);
        rt.pointer_down(15.0, 15.0);
        rt.pointer_up(15.0, 15.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.clicks, 1);

        // Click text-btn at (42, 15).
        rt.pointer_move(42.0, 15.0);
        rt.pointer_down(42.0, 15.0);
        rt.pointer_up(42.0, 15.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.clicks, 11);
    }
}
