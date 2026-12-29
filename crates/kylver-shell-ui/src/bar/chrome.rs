// SPDX-License-Identifier: MIT

use kylver_kit::fonts::{DEFAULT_NERD_FONT_FAMILY, active_nerd_font_family};
use kylver_kit::icons::{IconName, icon_el, render_icon};
use kylver_kit::look::{KylverLook, SurfaceEffects};
use kylver_protocol::shm_ring::PanelGlassSpec;
pub use kylver_services::BarBackgroundMode;
use kylver_shell_core::surface::base_bar_thickness;
use kylver_shell_core::{BarEdge, NotchSpec};
use kylver_tokens::SemanticTokens;
use rune::{Color, Cursor, El, Family, Icon, TextStyle, el, text};

mod background;
mod compose;
pub mod pressure;
pub use background::apply_bar_background_look;
pub(crate) use background::bar_look_from_snapshot;
pub use compose::compose_five_zone_bar;
pub use pressure::{
    COMPACT_CAPTURE_WIDTH, MIN_MEDIA_WIDTH, PressureBudget, PressureItem, PressurePlan,
    compute_pressure_plan, estimate_widget_width,
};

pub const NERD_FONT_FAMILY: &str = DEFAULT_NERD_FONT_FAMILY;

pub const DEFAULT_GLASS_BLUR_PX: u32 = 14;

pub const DEFAULT_GLASS_OPACITY_U8: u8 = 184;

#[must_use]
pub fn nerd_font_family() -> &'static str {
    active_nerd_font_family()
}

#[must_use]
pub fn parse_bar_background_mode(raw: &str) -> Option<BarBackgroundMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "opaque" => Some(BarBackgroundMode::Opaque),
        "glassy" => Some(BarBackgroundMode::Glassy),
        "none" | "transparent" => Some(BarBackgroundMode::Transparent),
        _ => None,
    }
}

#[must_use]
pub const fn cycle_bar_background_mode(mode: BarBackgroundMode) -> BarBackgroundMode {
    match mode {
        BarBackgroundMode::Opaque => BarBackgroundMode::Glassy,
        BarBackgroundMode::Glassy => BarBackgroundMode::Transparent,
        BarBackgroundMode::Transparent => BarBackgroundMode::Opaque,
    }
}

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

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BarMetrics {
    pub base_size: f32,
    pub font_scale: f32,
    pub size_horizontal: f32,
    pub size_vertical: f32,
    pub icon_slot: f32,
    pub status_slot: f32,
    pub icon_canvas: f32,
    pub icon_size: f32,
    pub icon_font: f32,
    pub edge_margin: f32,
    pub border_width: f32,
    pub corner_radius: f32,
    pub active_indicator_thickness: f32,
}

impl Default for BarMetrics {
    fn default() -> Self {
        Self::from_base_size(12.0)
    }
}

impl BarMetrics {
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

    #[must_use]
    pub fn from_tokens(tokens: &SemanticTokens) -> Self {
        Self::from_base_size(tokens.typography.base_size)
    }

    #[must_use]
    pub fn from_look(look: &KylverLook) -> Self {
        Self::from_base_size(look.base_font_size)
    }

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

    #[must_use]
    pub const fn with_border_width(mut self, width: f32) -> Self {
        self.border_width = if width.is_finite() && width >= 0.0 {
            width
        } else {
            0.0
        };
        self
    }

    #[must_use]
    pub const fn with_corner_radius(mut self, radius: f32) -> Self {
        self.corner_radius = if radius.is_finite() && radius >= 0.0 {
            radius
        } else {
            0.0
        };
        self
    }

    #[must_use]
    pub const fn with_active_indicator_thickness(mut self, thickness: f32) -> Self {
        self.active_indicator_thickness = if thickness.is_finite() && thickness >= 0.0 {
            thickness
        } else {
            0.0
        };
        self
    }

    #[must_use]
    pub const fn bar_thickness(&self, edge: BarEdge) -> f32 {
        if edge.is_horizontal() {
            self.size_horizontal
        } else {
            self.size_vertical
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BarChromePalette {
    pub bg: Color,
    pub border: Color,
    pub fg: Color,
    pub fg_muted: Color,
    pub accent: Color,
    pub hover_subtle: Color,
    pub hover_fill: Color,
    pub press_fill: Color,
    pub press_strong: Color,
}

impl BarChromePalette {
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

// Pure 5-Zone Layout Geometry Math & Rune El Composer

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ZoneSpan {
    pub start: f32,
    pub length: f32,
}

impl ZoneSpan {
    #[must_use]
    pub fn end(self) -> f32 {
        self.start + self.length
    }

    #[must_use]
    pub fn overlaps(self, other: Self) -> bool {
        self.length > 0.0
            && other.length > 0.0
            && self.start < other.end()
            && other.start < self.end()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FiveZoneSizes {
    pub left: f32,
    pub center_begin: f32,
    pub center: f32,
    pub center_end: f32,
    pub right: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FiveZoneGeometry {
    pub left: ZoneSpan,
    pub center_begin: ZoneSpan,
    pub center: ZoneSpan,
    pub center_end: ZoneSpan,
    pub right: ZoneSpan,
}

impl FiveZoneGeometry {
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

    let (cb_start, c_start, ce_start) = CenterClusterLayout {
        span,
        left_end: left.end(),
        right_start: right.start,
        gap,
        beside_right: center_beside_right,
        lens: [
            finite_non_neg(sizes.center_begin),
            finite_non_neg(sizes.center),
            finite_non_neg(sizes.center_end),
        ],
    }
    .starts();

    FiveZoneGeometry {
        left,
        center_begin: ZoneSpan {
            start: cb_start,
            length: finite_non_neg(sizes.center_begin),
        },
        center: ZoneSpan {
            start: c_start,
            length: finite_non_neg(sizes.center),
        },
        center_end: ZoneSpan {
            start: ce_start,
            length: finite_non_neg(sizes.center_end),
        },
        right,
    }
}

struct CenterClusterLayout {
    span: f32,
    left_end: f32,
    right_start: f32,
    gap: f32,
    beside_right: bool,
    lens: [f32; 3],
}

impl CenterClusterLayout {
    fn starts(self) -> (f32, f32, f32) {
        let [cb_len, c_len, ce_len] = self.lens;
        if self.beside_right {
            let ce_start = (self.right_start - self.gap - ce_len).clamp(0.0, self.span);
            let c_start = (ce_start - c_len).clamp(0.0, self.span);
            let cb_start = (c_start - cb_len).clamp(0.0, self.span);
            return (cb_start, c_start, ce_start);
        }
        let desired_center = ((self.span - c_len) * 0.5).round().clamp(0.0, self.span);
        let cluster_len = cb_len + c_len + ce_len;
        let min_start = self.left_end.clamp(0.0, self.span);
        let max_end = self.right_start.clamp(min_start, self.span);
        let max_start = (max_end - cluster_len).max(min_start);
        let cb_start = (desired_center - cb_len)
            .clamp(min_start, max_start)
            .clamp(0.0, self.span);
        let c_start = (cb_start + cb_len).clamp(0.0, self.span);
        let ce_start = (c_start + c_len).clamp(0.0, self.span);
        (cb_start, c_start, ce_start)
    }
}

fn is_top_cutout(edge: BarEdge, spec: &NotchSpec) -> bool {
    edge == BarEdge::Top && spec.edge == BarEdge::Top && spec.effective_floor() > 0.0
}

#[must_use]
pub fn notch_exclusion_span(
    bar_span: f32,
    edge: BarEdge,
    notch: Option<&NotchSpec>,
) -> Option<ZoneSpan> {
    let spec = notch.filter(|s| is_top_cutout(edge, s))?;
    let span = finite_non_neg(bar_span);
    let width = finite_non_neg(spec.width).min(span);
    (width > 0.0).then(|| ZoneSpan {
        start: ((span - width) * 0.5).max(0.0),
        length: width,
    })
}

struct CutoutClusterLayout {
    span: f32,
    left_end: f32,
    right_start: f32,
    gap: f32,
    cluster_len: f32,
    cutout: ZoneSpan,
}

impl CutoutClusterLayout {
    fn start(self) -> f32 {
        let beside_right = (self.right_start - self.gap - self.cluster_len).clamp(0.0, self.span);
        if beside_right >= self.cutout.end() {
            return beside_right;
        }
        let beside_left =
            (self.cutout.start - self.gap - self.cluster_len).max(self.left_end + self.gap);
        if beside_left + self.cluster_len <= self.cutout.start + 0.5 {
            return beside_left.clamp(0.0, self.span);
        }
        let left_room = (self.cutout.start - self.left_end).max(0.0);
        let right_room = (self.right_start - self.cutout.end()).max(0.0);
        if left_room >= right_room {
            (self.cutout.start - self.cluster_len)
                .max(0.0)
                .min(self.span)
        } else {
            self.cutout
                .end()
                .min((self.span - self.cluster_len).max(0.0))
        }
    }
}

fn shift_center_for_cutout(geom: &mut FiveZoneGeometry, span: f32, gap: f32, cutout: ZoneSpan) {
    if !geom.center_cluster_span().overlaps(cutout) {
        return;
    }
    let cluster_len = geom.center_begin.length + geom.center.length + geom.center_end.length;
    let cb_start = CutoutClusterLayout {
        span: finite_non_neg(span),
        left_end: geom.left.end(),
        right_start: geom.right.start,
        gap: finite_non_neg(gap),
        cluster_len,
        cutout,
    }
    .start();
    let clamped_span = finite_non_neg(span);
    geom.center_begin.start = cb_start;
    geom.center.start = (cb_start + geom.center_begin.length).clamp(0.0, clamped_span);
    geom.center_end.start = (geom.center.start + geom.center.length).clamp(0.0, clamped_span);
}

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
    let mut geom =
        compute_five_zone_geometry(bar_span, edge_margin, cluster_gap, beside_right, sizes);
    if beside_right && let Some(cutout) = notch_exclusion_span(bar_span, edge, notch) {
        shift_center_for_cutout(&mut geom, bar_span, cluster_gap, cutout);
    }
    geom
}

#[derive(Default)]
pub struct FiveZoneSlots {
    pub left: Vec<El>,
    pub center_begin: Vec<El>,
    pub center: Vec<El>,
    pub center_end: Vec<El>,
    pub right: Vec<El>,
}

#[derive(Clone, Copy, Debug)]
pub struct FiveZoneBarOptions<'a> {
    pub key: &'a str,
    pub edge: BarEdge,
    pub metrics: BarMetrics,
    pub background: BarBackgroundMode,
    pub floating: bool,
    pub center_beside_right: bool,
    pub notch_floor: Option<f32>,
    pub notch_width: f32,
    pub item_gap: f32,
    pub effects: Option<SurfaceEffects>,
    pub shadow_bleed: f32,
    pub shadow_bleed_outer: f32,
    pub shadow_bleed_side: f32,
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
            notch_width: 0.0,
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
                self.notch_width = finite_non_neg(spec.width);
            }
        }
        self
    }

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

// Optical Icon / Text Glyph & Bar Icon Button Helpers

#[derive(Clone, Copy, Debug)]
pub enum BarGlyph<'a> {
    Lucide(IconName),
    Svg(&'static Icon),
    Text(&'a str),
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BarSlotKind {
    #[default]
    Icon,
    Status,
    Auto,
}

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

#[derive(Clone, Copy, Debug)]
pub struct BarIconButtonSpec<'a> {
    pub key: &'a str,
    pub a11y_label: &'a str,
    pub glyph: BarGlyph<'a>,
    pub slot: BarSlotKind,
    pub bar_edge: BarEdge,
    pub active: bool,
    pub icon_color: Option<Color>,
    pub accent_color: Option<Color>,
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
