// SPDX-License-Identifier: MIT

use kylver_core::{DecorationStyle, Rect, WindowPose};
use kylver_tokens::SemanticTokens;

use crate::policy::{
    DEFAULT_TAB_CLOSE_PAD_PX, DEFAULT_TAB_INDICATOR_PX, SsdMetrics, SsdWindowSpec, SsdWindowState,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResizeEdge {
    Top,
    Bottom,
    Left,
    Right,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl ResizeEdge {
    #[must_use]
    pub const fn is_top(self) -> bool {
        matches!(self, Self::Top | Self::TopLeft | Self::TopRight)
    }

    #[must_use]
    pub const fn is_bottom(self) -> bool {
        matches!(self, Self::Bottom | Self::BottomLeft | Self::BottomRight)
    }

    #[must_use]
    pub const fn is_left(self) -> bool {
        matches!(self, Self::Left | Self::TopLeft | Self::BottomLeft)
    }

    #[must_use]
    pub const fn is_right(self) -> bool {
        matches!(self, Self::Right | Self::TopRight | Self::BottomRight)
    }

    #[must_use]
    pub const fn from_sides(top: bool, bottom: bool, left: bool, right: bool) -> Option<Self> {
        match (top, bottom, left, right) {
            (true, false, true, false) => Some(Self::TopLeft),
            (true, false, false, true) => Some(Self::TopRight),
            (false, true, true, false) => Some(Self::BottomLeft),
            (false, true, false, true) => Some(Self::BottomRight),
            (true, false, false, false) => Some(Self::Top),
            (false, true, false, false) => Some(Self::Bottom),
            (false, false, true, false) => Some(Self::Left),
            (false, false, false, true) => Some(Self::Right),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SsdHitZone {
    BorderResize(ResizeEdge),
    TitlebarDrag,
    ButtonClose,
    ButtonFloat,
    ButtonMaximize,
    TabSelect(usize),
    TabClose(usize),
    ClientArea,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TitlebarLayout {
    pub bar_rect: Rect,
    pub title_rect: Rect,
    pub float_button: Option<Rect>,
    pub maximize_button: Option<Rect>,
    pub close_button: Option<Rect>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TabSlotLayout {
    pub index: usize,
    pub rect: Rect,
    pub close_button: Option<Rect>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SsdHitGeometry {
    pub style: DecorationStyle,
    pub state: SsdWindowState,
    pub is_floating: bool,
    pub is_maximized: bool,
    pub width: f32,
    pub height: f32,
}

impl SsdHitGeometry {
    #[must_use]
    pub const fn from_spec(spec: &SsdWindowSpec) -> Self {
        Self {
            style: spec.style,
            state: spec.state,
            is_floating: spec.is_floating,
            is_maximized: spec.is_maximized,
            width: spec.pose.rect.width,
            height: spec.pose.rect.height,
        }
    }
}

#[must_use]
pub fn compute_titlebar_layout(
    width: f32,
    state: SsdWindowState,
    metrics: &SsdMetrics,
) -> TitlebarLayout {
    let bw = metrics.border_width(state);
    let safe_w = if width.is_finite() {
        width.max(0.0)
    } else {
        0.0
    };
    let inner_w = (safe_w - bw * 2.0).max(0.0);
    let bar_h = metrics.titlebar_height;
    let bar_inner_h = (bar_h - 1.0).max(1.0);
    let bar_x = bw.min(safe_w);
    let bar_rect = Rect::new(bar_x, bw, inner_w, bar_h);

    let pad_x = metrics.header_padding_x;
    let target_btn = metrics.button_size.min(bar_inner_h).max(1.0);
    let btn = if inner_w > 0.0 {
        target_btn.min(inner_w).max(1.0)
    } else {
        target_btn
    };
    let eff_pad_x = pad_x.min(((inner_w - btn) * 0.5).max(0.0));
    let left_bound = (bw + eff_pad_x).min(safe_w);
    let right_bound = (safe_w - bw - eff_pad_x).clamp(left_bound, safe_w);
    let btn_y = bw + (bar_inner_h - btn) * 0.5;
    let gap = metrics.button_gap;

    let close_x = right_bound - btn;
    let close_button = if inner_w >= 1.0 && close_x >= left_bound - 1e-4 {
        Some(Rect::new(close_x.max(left_bound), btn_y, btn, btn))
    } else {
        None
    };

    let max_x = close_x - gap - btn;
    let maximize_button = if close_button.is_some() && max_x >= left_bound {
        Some(Rect::new(max_x, btn_y, btn, btn))
    } else {
        None
    };

    let float_x = max_x - gap - btn;
    let float_button = if maximize_button.is_some() && float_x >= left_bound {
        Some(Rect::new(float_x, btn_y, btn, btn))
    } else {
        None
    };

    let title_right = float_button
        .or(maximize_button)
        .or(close_button)
        .map_or(right_bound, |btn_rect| (btn_rect.x - gap).max(left_bound));
    let title_rect = Rect::new(left_bound, bw, (title_right - left_bound).max(0.0), bar_h);

    TitlebarLayout {
        bar_rect,
        title_rect,
        float_button,
        maximize_button,
        close_button,
    }
}

#[must_use]
pub fn compute_tab_strip_layout(
    width: f32,
    state: SsdWindowState,
    tab_count: usize,
    metrics: &SsdMetrics,
) -> Vec<TabSlotLayout> {
    if tab_count == 0 {
        return Vec::new();
    }

    let bw = metrics.border_width(state);
    let safe_w = if width.is_finite() {
        width.max(0.0)
    } else {
        0.0
    };
    let pad_x = metrics.header_padding_x;
    let pad_y = tab_strip_pad_y(metrics);
    let strip_inner_h = (metrics.tab_strip_height - 1.0).max(1.0);
    let origin_x = (bw + pad_x).min(safe_w);
    let max_right = (safe_w - bw - pad_x).clamp(origin_x, safe_w);
    let avail_w = (max_right - origin_x).max(0.0);

    let gap_count = tab_count.saturating_sub(1) as f32;
    // Cap gaps at a quarter of the available space, even for crowded strips.
    let effective_gap = if !(gap_count > 0.0 && avail_w > 0.0) {
        0.0
    } else if metrics.tab_gap * gap_count > avail_w * 0.25 {
        (avail_w * 0.25 / gap_count).min(metrics.tab_gap)
    } else {
        metrics.tab_gap
    };
    let total_gaps = effective_gap * gap_count;
    let tab_w = ((avail_w - total_gaps) / (tab_count as f32)).max(0.0);
    let tab_h = (strip_inner_h - pad_y * 2.0).max(1.0);
    let tab_y = bw + pad_y;
    let content_h = (tab_h - DEFAULT_TAB_INDICATOR_PX).max(1.0);
    let close_sz = metrics.tab_close_size.min(content_h).max(1.0);
    let close_pad = DEFAULT_TAB_CLOSE_PAD_PX;

    let mut slots = Vec::with_capacity(tab_count);
    for index in 0..tab_count {
        let x = (origin_x + (index as f32) * (tab_w + effective_gap)).min(max_right);
        let slot_w = tab_w.min((max_right - x).max(0.0));
        let rect = Rect::new(x, tab_y, slot_w, tab_h);
        let close_button = (slot_w >= close_sz + close_pad * 2.0 + 16.0).then(|| {
            Rect::new(
                x + slot_w - close_pad - close_sz,
                tab_y + (content_h - close_sz) * 0.5,
                close_sz,
                close_sz,
            )
        });
        slots.push(TabSlotLayout {
            index,
            rect,
            close_button,
        });
    }
    slots
}

#[must_use]
pub fn inverse_transform_point(
    pose: &WindowPose,
    point_x: f32,
    point_y: f32,
) -> Option<(f32, f32)> {
    inverse_transform_point_with_y_offset(pose, 0.0, point_x, point_y)
}

fn pose_is_opaque(pose: &WindowPose) -> bool {
    pose.opacity.is_finite() && pose.opacity > 0.0
}

#[must_use]
pub fn inverse_transform_point_with_y_offset(
    pose: &WindowPose,
    offset_y: f32,
    point_x: f32,
    point_y: f32,
) -> Option<(f32, f32)> {
    if !pose_is_opaque(pose) || pose.projected_corners().is_none() {
        return None;
    }
    let (local_x, local_y) =
        pose.unproject_point_with_offset((0.0, offset_y), (point_x, point_y))?;
    let point = LocalPoint {
        x: local_x,
        y: local_y,
    };
    point
        .inside_local_bounds(pose.rect)
        .then_some((local_x, local_y))
}

#[derive(Clone, Copy)]
struct LocalPoint {
    x: f32,
    y: f32,
}

impl LocalPoint {
    fn inside_local_bounds(self, rect: Rect) -> bool {
        (0.0..rect.width).contains(&self.x) && (0.0..rect.height).contains(&self.y)
    }

    fn valid_for(self, geom: &SsdHitGeometry) -> bool {
        [self.x, self.y, geom.width, geom.height]
            .into_iter()
            .all(f32::is_finite)
            && self.inside_local_bounds(Rect::new(0.0, 0.0, geom.width, geom.height))
    }

    fn hits(self, button: Option<Rect>) -> bool {
        button.is_some_and(|rect| rect.contains(self.x, self.y))
    }

    fn titlebar_zone(self, layout: TitlebarLayout) -> SsdHitZone {
        if self.hits(layout.close_button) {
            SsdHitZone::ButtonClose
        } else if self.hits(layout.maximize_button) {
            SsdHitZone::ButtonMaximize
        } else if self.hits(layout.float_button) {
            SsdHitZone::ButtonFloat
        } else {
            SsdHitZone::TitlebarDrag
        }
    }

    fn tab_zone(self, slots: &[TabSlotLayout]) -> SsdHitZone {
        for slot in slots {
            if self.hits(slot.close_button) {
                return SsdHitZone::TabClose(slot.index);
            }
            if slot.rect.contains(self.x, self.y) {
                return SsdHitZone::TabSelect(slot.index);
            }
        }
        SsdHitZone::TitlebarDrag
    }
}

#[must_use]
pub fn hit_test_window(
    spec: &SsdWindowSpec,
    tokens: &SemanticTokens,
    point_x: f32,
    point_y: f32,
) -> Option<SsdHitZone> {
    let (local_x, local_y) = inverse_transform_point(&spec.pose, point_x, point_y)?;
    let metrics = SsdMetrics::from_tokens(tokens);
    hit_test_window_local(spec, &metrics, local_x, local_y)
}

#[must_use]
pub fn is_local_point_in_client_area(
    geom: &SsdHitGeometry,
    metrics: &SsdMetrics,
    local_x: f32,
    local_y: f32,
) -> bool {
    let point = LocalPoint {
        x: local_x,
        y: local_y,
    };
    if !point.valid_for(geom) {
        return false;
    }

    if geom.style == DecorationStyle::None {
        return true;
    }

    if detect_resize_edge(geom, metrics, point).is_some() {
        return false;
    }

    match geom.style {
        DecorationStyle::None | DecorationStyle::TilingBorder => true,
        DecorationStyle::FloatingTitlebar | DecorationStyle::TabStrip => {
            let insets = metrics.insets(geom.style, geom.state);
            local_y >= insets.top
        }
    }
}

#[must_use]
pub fn hit_test_window_local(
    spec: &SsdWindowSpec,
    metrics: &SsdMetrics,
    local_x: f32,
    local_y: f32,
) -> Option<SsdHitZone> {
    let geom = SsdHitGeometry::from_spec(spec);
    hit_test_window_geometry_local(&geom, spec.tabs.len(), metrics, local_x, local_y)
}

#[must_use]
pub fn hit_test_window_geometry_local(
    geom: &SsdHitGeometry,
    tab_count: usize,
    metrics: &SsdMetrics,
    local_x: f32,
    local_y: f32,
) -> Option<SsdHitZone> {
    let point = LocalPoint {
        x: local_x,
        y: local_y,
    };
    if !point.valid_for(geom) {
        return None;
    }

    if geom.style == DecorationStyle::None {
        return Some(SsdHitZone::ClientArea);
    }

    if let Some(edge) = detect_resize_edge(geom, metrics, point) {
        return Some(SsdHitZone::BorderResize(edge));
    }

    let insets = metrics.insets(geom.style, geom.state);
    let zone = match geom.style {
        DecorationStyle::FloatingTitlebar if local_y < insets.top => {
            point.titlebar_zone(compute_titlebar_layout(geom.width, geom.state, metrics))
        }
        DecorationStyle::TabStrip if local_y < insets.top => {
            let slots = compute_tab_strip_layout(geom.width, geom.state, tab_count, metrics);
            point.tab_zone(&slots)
        }
        _ => SsdHitZone::ClientArea,
    };
    Some(zone)
}

fn detect_resize_edge(
    geom: &SsdHitGeometry,
    metrics: &SsdMetrics,
    point: LocalPoint,
) -> Option<ResizeEdge> {
    if geom.is_maximized || geom.style == DecorationStyle::None {
        return None;
    }

    let width = geom.width;
    let height = geom.height;
    let bands = ResizeBands::for_window(geom, metrics);
    let side_band = bands.side.min(width * 0.5);
    let top_band = bands.top.min(height * 0.5);
    let bottom_band = bands.side.min(height * 0.5);

    let horizontal = ResizeAxis {
        position: point.x,
        extent: width,
        corner_span: bands.corner_span,
        start: point.x < side_band,
        end: point.x >= width - side_band,
    };
    let vertical = ResizeAxis {
        position: point.y,
        extent: height,
        corner_span: bands.corner_span,
        start: point.y < top_band,
        end: point.y >= height - bottom_band,
    };
    if !horizontal.in_band() && !vertical.in_band() {
        return None;
    }

    let (left, right) = horizontal.with_corners();
    let (top, bottom) = vertical.with_corners();
    ResizeEdge::from_sides(top, bottom, left, right)
}

struct ResizeBands {
    side: f32,
    top: f32,
    corner_span: f32,
}

fn tab_strip_pad_y(metrics: &SsdMetrics) -> f32 {
    2.0_f32.min((metrics.tab_strip_height * 0.2).max(0.0))
}

impl ResizeBands {
    fn for_window(geom: &SsdHitGeometry, metrics: &SsdMetrics) -> Self {
        let bw = metrics.border_width(geom.state);
        if geom.is_floating {
            let side = metrics.resize_handle_thickness.max(bw);
            let top = if geom.style == DecorationStyle::TabStrip {
                bw + tab_strip_pad_y(metrics)
            } else {
                bw.max(4.0)
            };
            Self {
                side,
                // Keep the top grab band strictly above titlebar buttons & tab pills. When
                // borderless (`bw == 0.0`), tab pills start at `y = tab_strip_pad_y` (2.0 px)
                // and 32x32 tab close buttons start at `y = 3.0 px`, so raising this band would
                // clip interactive targets.
                top,
                corner_span: (side * 2.0).max(12.0),
            }
        } else {
            Self {
                side: bw,
                top: bw,
                corner_span: (bw * 4.0).max(8.0),
            }
        }
    }
}

struct ResizeAxis {
    position: f32,
    extent: f32,
    corner_span: f32,
    start: bool,
    end: bool,
}

impl ResizeAxis {
    fn in_band(&self) -> bool {
        self.start || self.end
    }

    fn with_corners(&self) -> (bool, bool) {
        let start = self.start || self.position < self.corner_span;
        let end = self.end || self.position >= self.extent - self.corner_span;
        if start && end {
            // Overlapping corners split at the midpoint, with ties going right/bottom.
            let first_half = self.position < self.extent * 0.5;
            return (first_half, !first_half);
        }
        (start, end)
    }
}

#[cfg(test)]
mod tests {
    use std::f32::consts::FRAC_PI_2;

    use kylver_core::{Anchor, WindowId};

    use super::*;
    use crate::policy::SsdTabItem;

    fn forward_transform(pose: &WindowPose, local_x: f32, local_y: f32) -> (f32, f32) {
        let anchor_x = pose.rect.width * pose.anchor.x;
        let anchor_y = pose.rect.height * pose.anchor.y;
        let origin_x = pose.rect.x + anchor_x;
        let origin_y = pose.rect.y + anchor_y;

        let sx = (local_x - anchor_x) * pose.scale;
        let sy = (local_y - anchor_y) * pose.scale;

        let (sin_r, cos_r) = pose.rotation.sin_cos();
        let rx = sx * cos_r - sy * sin_r;
        let ry = sx * sin_r + sy * cos_r;

        (origin_x + rx, origin_y + ry)
    }

    fn rect_center(rect: Rect) -> (f32, f32) {
        (rect.x + rect.width * 0.5, rect.y + rect.height * 0.5)
    }

    fn sample_spec(style: DecorationStyle, pose: WindowPose) -> SsdWindowSpec {
        SsdWindowSpec {
            window_id: WindowId(7),
            title: "Kylver Terminal".to_owned(),
            app_id: "ghostty".to_owned(),
            style,
            state: SsdWindowState::Focused,
            is_floating: matches!(style, DecorationStyle::FloatingTitlebar),
            is_maximized: false,
            pose,
            tabs: Vec::new(),
            hovered_zone: None,
        }
    }

    #[test]
    fn inverse_transform_point_round_trips_scale_anchor_and_rotations() {
        let scales = [0.85_f32, 1.0, 1.25];
        let anchors = [
            Anchor { x: 0.5, y: 0.5 },
            Anchor { x: 0.0, y: 0.5 },
            Anchor { x: 1.0, y: 0.0 },
        ];
        let rotations = [0.0_f32, 0.25, -0.25, FRAC_PI_2, -FRAC_PI_2];
        let samples = [
            (1.0_f32, 1.0),
            (240.0, 15.0),
            (478.0, 318.0),
            (120.5, 200.25),
        ];

        for scale in scales {
            for anchor in anchors {
                for rotation in rotations {
                    let pose = WindowPose {
                        rect: Rect::new(150.0, 90.0, 480.0, 320.0),
                        scale,
                        anchor,
                        rotation,
                        z_index: 10,
                        opacity: 1.0,
                        decorations: DecorationStyle::FloatingTitlebar,
                        ..WindowPose::default()
                    };

                    for (lx, ly) in samples {
                        let (wx, wy) = forward_transform(&pose, lx, ly);
                        let recovered = inverse_transform_point(&pose, wx, wy)
                            .expect("forward-transformed interior point must inverse-map");
                        assert!(
                            (recovered.0 - lx).abs() < 1e-3 && (recovered.1 - ly).abs() < 1e-3,
                            "mismatch for scale={scale}, anchor={anchor:?}, rot={rotation}: expected ({lx},{ly}), got {recovered:?}"
                        );
                    }

                    // Outside point must return None.
                    let (out_x, out_y) = forward_transform(&pose, -5.0, 50.0);
                    assert_eq!(inverse_transform_point(&pose, out_x, out_y), None);
                }
            }
        }

        // Degenerate poses and non-finite inputs safely return None.
        let hidden = WindowPose {
            rect: Rect::new(0.0, 0.0, 400.0, 300.0),
            opacity: 0.0,
            ..WindowPose::default()
        };
        assert_eq!(inverse_transform_point(&hidden, 100.0, 100.0), None);

        let zero_scale = WindowPose {
            rect: Rect::new(0.0, 0.0, 400.0, 300.0),
            scale: 0.0,
            ..WindowPose::default()
        };
        assert_eq!(inverse_transform_point(&zero_scale, 100.0, 100.0), None);

        let valid = WindowPose {
            rect: Rect::new(0.0, 0.0, 400.0, 300.0),
            ..WindowPose::default()
        };
        assert_eq!(inverse_transform_point(&valid, f32::NAN, 100.0), None);
    }

    #[test]
    fn hit_test_floating_titlebar_all_zones_under_scale_anchor_and_rotation() {
        let tokens = SemanticTokens::dark_default();
        let metrics = SsdMetrics::from_tokens(&tokens);
        let transforms = [
            (0.85_f32, Anchor { x: 0.0, y: 0.5 }, 0.25_f32),
            (1.25_f32, Anchor { x: 0.0, y: 0.5 }, -0.25_f32),
            (1.0_f32, Anchor { x: 0.5, y: 0.5 }, FRAC_PI_2),
            (0.85_f32, Anchor { x: 0.0, y: 0.5 }, FRAC_PI_2),
        ];

        for (scale, anchor, rotation) in transforms {
            let pose = WindowPose {
                rect: Rect::new(200.0, 120.0, 480.0, 320.0),
                scale,
                anchor,
                rotation,
                z_index: 100,
                opacity: 1.0,
                decorations: DecorationStyle::FloatingTitlebar,
                ..WindowPose::default()
            };
            let spec = sample_spec(DecorationStyle::FloatingTitlebar, pose.clone());
            let layout = compute_titlebar_layout(pose.rect.width, spec.state, &metrics);

            let close = layout.close_button.expect("close button must fit");
            let maximize = layout.maximize_button.expect("maximize button must fit");
            let float = layout.float_button.expect("float button must fit");

            // Buttons.
            for (rect, expected) in [
                (close, SsdHitZone::ButtonClose),
                (maximize, SsdHitZone::ButtonMaximize),
                (float, SsdHitZone::ButtonFloat),
            ] {
                let (lx, ly) = rect_center(rect);
                let (wx, wy) = forward_transform(&pose, lx, ly);
                assert_eq!(
                    hit_test_window(&spec, &tokens, wx, wy),
                    Some(expected),
                    "button {expected:?} failed for scale={scale} rot={rotation}"
                );
            }

            // Titlebar drag region.
            let (tx, ty) = rect_center(layout.title_rect);
            let (wx, wy) = forward_transform(&pose, tx, ty);
            assert_eq!(
                hit_test_window(&spec, &tokens, wx, wy),
                Some(SsdHitZone::TitlebarDrag)
            );

            // All 8 resize edges and corners.
            let w = pose.rect.width;
            let h = pose.rect.height;
            assert_resize_zones(&spec, &tokens);

            // Client area.
            let content = metrics
                .insets(spec.style, spec.state)
                .content_rect(Rect::new(0.0, 0.0, w, h));
            let (cx, cy) = rect_center(content);
            let (wx, wy) = forward_transform(&pose, cx, cy);
            assert_eq!(
                hit_test_window(&spec, &tokens, wx, wy),
                Some(SsdHitZone::ClientArea)
            );

            // Outside the window.
            let (ox, oy) = forward_transform(&pose, w + 10.0, h * 0.5);
            assert_eq!(hit_test_window(&spec, &tokens, ox, oy), None);
        }
    }

    fn assert_resize_zones(spec: &SsdWindowSpec, tokens: &SemanticTokens) {
        let pose = &spec.pose;
        let (scale, rotation) = (pose.scale, pose.rotation);
        let (w, h) = (pose.rect.width, pose.rect.height);
        let edge_probes = [
            ((w * 0.5, 1.5), ResizeEdge::Top),
            ((w * 0.5, h - 2.0), ResizeEdge::Bottom),
            ((2.0, h * 0.5), ResizeEdge::Left),
            ((w - 2.0, h * 0.5), ResizeEdge::Right),
            ((2.0, 2.0), ResizeEdge::TopLeft),
            ((w - 2.0, 2.0), ResizeEdge::TopRight),
            ((2.0, h - 2.0), ResizeEdge::BottomLeft),
            ((w - 2.0, h - 2.0), ResizeEdge::BottomRight),
        ];
        for ((lx, ly), expected_edge) in edge_probes {
            let (wx, wy) = forward_transform(pose, lx, ly);
            assert_eq!(
                hit_test_window(spec, tokens, wx, wy),
                Some(SsdHitZone::BorderResize(expected_edge)),
                "edge {expected_edge:?} failed for scale={scale} rot={rotation}"
            );
        }
    }

    #[test]
    fn hit_test_tab_strip_tabs_close_drag_and_client_under_rotation() {
        let tokens = SemanticTokens::dark_default();
        let metrics = SsdMetrics::from_tokens(&tokens);
        let pose = WindowPose {
            rect: Rect::new(80.0, 60.0, 500.0, 320.0),
            scale: 1.25,
            anchor: Anchor { x: 0.0, y: 0.5 },
            rotation: FRAC_PI_2,
            z_index: 5,
            opacity: 1.0,
            decorations: DecorationStyle::TabStrip,
            ..WindowPose::default()
        };
        let mut spec = sample_spec(DecorationStyle::TabStrip, pose.clone());
        spec.is_floating = false;
        spec.tabs = sample_tabs();

        let slots =
            compute_tab_strip_layout(pose.rect.width, spec.state, spec.tabs.len(), &metrics);
        assert_eq!(slots.len(), 3);

        for slot in &slots {
            // Left portion of tab selects the tab.
            let (wx, wy) = forward_transform(
                &pose,
                slot.rect.x + 12.0,
                slot.rect.y + slot.rect.height * 0.5,
            );
            assert_eq!(
                hit_test_window(&spec, &tokens, wx, wy),
                Some(SsdHitZone::TabSelect(slot.index))
            );

            // Close button inside tab closes that specific tab.
            let close = slot.close_button.expect("tab close button must fit");
            let (cx, cy) = rect_center(close);
            let (wx, wy) = forward_transform(&pose, cx, cy);
            assert_eq!(
                hit_test_window(&spec, &tokens, wx, wy),
                Some(SsdHitZone::TabClose(slot.index))
            );
        }

        // Gap between tab 0 and tab 1 falls back to TitlebarDrag.
        let gap_x = slots[0].rect.x + slots[0].rect.width + metrics.tab_gap * 0.5;
        let gap_y = slots[0].rect.y + slots[0].rect.height * 0.5;
        let (wx, wy) = forward_transform(&pose, gap_x, gap_y);
        assert_eq!(
            hit_test_window(&spec, &tokens, wx, wy),
            Some(SsdHitZone::TitlebarDrag)
        );

        // Border and ClientArea.
        let (bx, by) = forward_transform(&pose, 1.0, 160.0);
        assert_eq!(
            hit_test_window(&spec, &tokens, bx, by),
            Some(SsdHitZone::BorderResize(ResizeEdge::Left))
        );
        let (cx, cy) = forward_transform(&pose, 250.0, 160.0);
        assert_eq!(
            hit_test_window(&spec, &tokens, cx, cy),
            Some(SsdHitZone::ClientArea)
        );

        // Empty tab list falls back cleanly to TitlebarDrag instead of out-of-bounds TabSelect(0).
        spec.tabs.clear();
        let (dx, dy) = forward_transform(&pose, 250.0, 14.0);
        assert_eq!(
            hit_test_window(&spec, &tokens, dx, dy),
            Some(SsdHitZone::TitlebarDrag)
        );
    }

    fn sample_tabs() -> Vec<SsdTabItem> {
        vec![
            SsdTabItem {
                window_id: WindowId(1),
                title: "Editor".to_owned(),
                app_id: "nvim".to_owned(),
                active: true,
                focused: true,
            },
            SsdTabItem {
                window_id: WindowId(2),
                title: "Shell".to_owned(),
                app_id: "foot".to_owned(),
                active: false,
                focused: false,
            },
            SsdTabItem {
                window_id: WindowId(3),
                title: "Docs".to_owned(),
                app_id: "firefox".to_owned(),
                active: false,
                focused: false,
            },
        ]
    }

    #[test]
    fn hit_test_tiling_border_none_maximized_and_narrow_windows() {
        let tokens = SemanticTokens::dark_default();
        let pose = WindowPose {
            rect: Rect::new(0.0, 0.0, 400.0, 300.0),
            ..WindowPose::default()
        };

        // TilingBorder unfocused (1px border).
        let mut tiled = sample_spec(DecorationStyle::TilingBorder, pose.clone());
        tiled.state = SsdWindowState::Normal;
        tiled.is_floating = false;
        assert_eq!(
            hit_test_window(&tiled, &tokens, 0.5, 150.0),
            Some(SsdHitZone::BorderResize(ResizeEdge::Left))
        );
        assert_eq!(
            hit_test_window(&tiled, &tokens, 1.5, 150.0),
            Some(SsdHitZone::ClientArea)
        );

        // TilingBorder focused (2px border).
        tiled.state = SsdWindowState::Focused;
        assert_eq!(
            hit_test_window(&tiled, &tokens, 1.5, 150.0),
            Some(SsdHitZone::BorderResize(ResizeEdge::Left))
        );
        assert_eq!(
            hit_test_window(&tiled, &tokens, 2.5, 150.0),
            Some(SsdHitZone::ClientArea)
        );

        // DecorationStyle::None always returns ClientArea inside the pose rect.
        let none_spec = sample_spec(DecorationStyle::None, pose.clone());
        assert_eq!(
            hit_test_window(&none_spec, &tokens, 0.5, 0.5),
            Some(SsdHitZone::ClientArea)
        );
        assert_eq!(hit_test_window(&none_spec, &tokens, -1.0, 0.5), None);

        // Maximized floating window suppresses border resize handles.
        let mut max_spec = sample_spec(DecorationStyle::FloatingTitlebar, pose);
        max_spec.is_maximized = true;
        assert_eq!(
            hit_test_window(&max_spec, &tokens, 1.0, 150.0),
            Some(SsdHitZone::ClientArea)
        );
        assert_eq!(
            hit_test_window(&max_spec, &tokens, 100.0, 1.0),
            Some(SsdHitZone::TitlebarDrag)
        );

        // Narrow window gracefully drops buttons that do not fit.
        let metrics = SsdMetrics::from_tokens(&tokens);
        let narrow = compute_titlebar_layout(48.0, SsdWindowState::Focused, &metrics);
        assert!(narrow.close_button.is_some());
        assert!(narrow.maximize_button.is_none());
        assert!(narrow.float_button.is_none());
    }

    #[test]
    fn narrow_zero_nan_and_many_tab_layouts_stay_finite_non_overlapping_and_in_bounds() {
        let tokens = SemanticTokens::dark_default();
        let metrics = SsdMetrics::from_tokens(&tokens);

        // Extreme narrow, zero, negative, and non-finite widths for titlebar layout.
        for raw_w in [
            0.0_f32,
            1.0,
            5.0,
            10.0,
            30.0,
            42.0,
            48.0,
            -25.0,
            f32::NAN,
            f32::INFINITY,
        ] {
            assert_titlebar_bounds(raw_w, &metrics);
        }

        // Extreme narrow, zero, negative, non-finite, and crowded many-tab layouts.
        for raw_w in [
            0.0_f32,
            1.0,
            10.0,
            40.0,
            100.0,
            300.0,
            -10.0,
            f32::NAN,
            f32::NEG_INFINITY,
        ] {
            let safe_w = if raw_w.is_finite() {
                raw_w.max(0.0)
            } else {
                0.0
            };
            for tab_count in [1usize, 3, 20, 50, 100] {
                assert_tab_bounds(raw_w, safe_w, tab_count, &metrics);
            }
        }
    }

    fn assert_titlebar_bounds(raw_w: f32, metrics: &SsdMetrics) {
        let safe_w = if raw_w.is_finite() {
            raw_w.max(0.0)
        } else {
            0.0
        };
        let layout = compute_titlebar_layout(raw_w, SsdWindowState::Focused, metrics);
        for rect in [
            Some(layout.bar_rect),
            Some(layout.title_rect),
            layout.float_button,
            layout.maximize_button,
            layout.close_button,
        ]
        .into_iter()
        .flatten()
        {
            assert!(rect.x.is_finite() && rect.y.is_finite());
            assert!(rect.width.is_finite() && rect.height.is_finite());
            assert!(rect.x >= 0.0 && rect.width >= 0.0);
            assert!(
                rect.x + rect.width <= safe_w + 1e-4,
                "rect {rect:?} overflowed width {safe_w} (raw={raw_w})"
            );
        }
        if let Some(close) = layout.close_button {
            assert!(layout.title_rect.x + layout.title_rect.width <= close.x + 1e-4);
        }
    }

    fn assert_tab_bounds(raw_w: f32, safe_w: f32, tab_count: usize, metrics: &SsdMetrics) {
        let slots = compute_tab_strip_layout(raw_w, SsdWindowState::Focused, tab_count, metrics);
        assert_eq!(slots.len(), tab_count);
        for (i, slot) in slots.iter().enumerate() {
            assert_eq!(slot.index, i);
            assert!(slot.rect.x.is_finite() && slot.rect.y.is_finite());
            assert!(slot.rect.width.is_finite() && slot.rect.height.is_finite());
            assert!(slot.rect.x >= 0.0 && slot.rect.width >= 0.0);
            assert!(
                slot.rect.x + slot.rect.width <= safe_w + 1e-4,
                "tab {i}/{tab_count} rect {:?} overflowed width {safe_w} (raw={raw_w})",
                slot.rect
            );
            if let Some(next) = slots.get(i + 1) {
                assert!(
                    slot.rect.x + slot.rect.width <= next.rect.x + 1e-4,
                    "tab {i} ({:?}) overlapped tab {} ({:?}) at width {safe_w}",
                    slot.rect,
                    i + 1,
                    next.rect
                );
            }
            if let Some(close) = slot.close_button {
                assert!(close.x >= slot.rect.x - 1e-4);
                assert!(close.x + close.width <= slot.rect.x + slot.rect.width + 1e-4);
            }
        }
    }

    #[test]
    fn inverse_transform_point_rejects_negative_scale_negative_rect_and_non_finite_pose() {
        let neg_scale = WindowPose {
            rect: Rect::new(0.0, 0.0, 400.0, 300.0),
            scale: -1.0,
            ..WindowPose::default()
        };
        assert_eq!(inverse_transform_point(&neg_scale, 200.0, 150.0), None);

        let neg_width = WindowPose {
            rect: Rect::new(0.0, 0.0, -400.0, 300.0),
            ..WindowPose::default()
        };
        assert_eq!(inverse_transform_point(&neg_width, -100.0, 150.0), None);

        let neg_height = WindowPose {
            rect: Rect::new(0.0, 0.0, 400.0, -300.0),
            ..WindowPose::default()
        };
        assert_eq!(inverse_transform_point(&neg_height, 100.0, -150.0), None);

        let nan_rotation = WindowPose {
            rect: Rect::new(0.0, 0.0, 400.0, 300.0),
            rotation: f32::NAN,
            ..WindowPose::default()
        };
        assert_eq!(inverse_transform_point(&nan_rotation, 100.0, 100.0), None);

        let inf_anchor = WindowPose {
            rect: Rect::new(0.0, 0.0, 400.0, 300.0),
            anchor: Anchor {
                x: f32::INFINITY,
                y: 0.5,
            },
            ..WindowPose::default()
        };
        assert_eq!(inverse_transform_point(&inf_anchor, 100.0, 100.0), None);
    }

    #[test]
    fn is_local_point_in_client_area_matches_hit_test_window_local_across_all_styles() {
        let tokens = SemanticTokens::dark_default();
        let metrics = SsdMetrics::from_tokens(&tokens);
        let styles = [
            DecorationStyle::None,
            DecorationStyle::TilingBorder,
            DecorationStyle::FloatingTitlebar,
            DecorationStyle::TabStrip,
        ];
        let states = [
            SsdWindowState::Normal,
            SsdWindowState::Focused,
            SsdWindowState::Grabbed,
            SsdWindowState::DropTarget,
        ];

        for style in styles {
            for state in states {
                assert_client_area_modes(style, state, &metrics);
            }
        }
    }

    fn assert_client_area_modes(
        style: DecorationStyle,
        state: SsdWindowState,
        metrics: &SsdMetrics,
    ) {
        for is_floating in [false, true] {
            for is_maximized in [false, true] {
                let pose = WindowPose {
                    rect: Rect::new(50.0, 40.0, 320.0, 220.0),
                    ..WindowPose::default()
                };
                let spec = SsdWindowSpec {
                    window_id: WindowId(1),
                    title: String::from("Test"),
                    app_id: String::from("test.app"),
                    style,
                    state,
                    is_floating,
                    is_maximized,
                    pose,
                    tabs: Vec::new(),
                    hovered_zone: None,
                };
                assert_client_area_samples(&spec, metrics);
            }
        }
    }

    fn assert_client_area_samples(spec: &SsdWindowSpec, metrics: &SsdMetrics) {
        let SsdWindowSpec {
            style,
            state,
            is_floating,
            is_maximized,
            ..
        } = spec;
        let geom = SsdHitGeometry::from_spec(spec);

        // Sample borders, resize margins, titlebar/tab strip, corners, interior,
        // and out-of-bounds coordinates.
        let xs = [
            -1.0_f32, 0.0, 0.5, 1.5, 2.5, 3.5, 5.5, 6.0, 6.5, 20.0, 160.0, 313.5, 314.0, 316.5,
            319.5, 320.0,
        ];
        let ys = [
            -1.0_f32, 0.0, 0.5, 1.5, 3.5, 4.5, 16.0, 33.0, 34.0, 36.0, 110.0, 213.5, 214.0, 217.5,
            219.5, 220.0,
        ];
        for &lx in &xs {
            for &ly in &ys {
                let expected =
                    hit_test_window_local(spec, metrics, lx, ly) == Some(SsdHitZone::ClientArea);
                let actual = is_local_point_in_client_area(&geom, metrics, lx, ly);
                assert_eq!(
                    actual, expected,
                    "mismatch for style={style:?} state={state:?} floating={is_floating} maximized={is_maximized} at ({lx}, {ly})"
                );
            }
        }
    }

    #[test]
    fn inverse_transform_point_with_y_offset_matches_shifted_pose() {
        let base_pose = WindowPose {
            rect: Rect::new(120.0, 80.0, 400.0, 300.0),
            scale: 1.15,
            anchor: Anchor { x: 0.5, y: 0.5 },
            rotation: 0.2,
            opacity: 1.0,
            ..WindowPose::default()
        };
        let offset_y = -180.5_f32;
        let mut shifted = base_pose.clone();
        shifted.rect.y += offset_y;

        for (px, py) in [
            (200.0_f32, 40.0_f32),
            (320.0, 50.0),
            (10.0, 10.0),
            (500.0, 200.0),
            (f32::NAN, 50.0),
        ] {
            assert_eq!(
                inverse_transform_point_with_y_offset(&base_pose, offset_y, px, py),
                inverse_transform_point(&shifted, px, py),
                "offset transform mismatch at ({px}, {py})"
            );
        }
    }

    #[test]
    fn hit_test_tilted_3d_perspective_titlebar_and_edge_on_rejection() {
        let tokens = SemanticTokens::dark_default();
        let metrics = SsdMetrics::from_tokens(&tokens);
        let pose = WindowPose {
            rect: Rect::new(200.0, 120.0, 480.0, 320.0),
            scale: 1.0,
            scale_x: 1.15,
            scale_y: 0.9,
            anchor: Anchor { x: 0.5, y: 0.5 },
            rotation: 0.1,
            rotate_x: -0.2,
            rotate_y: 0.4,
            perspective: 900.0,
            z_index: 10,
            opacity: 1.0,
            decorations: DecorationStyle::FloatingTitlebar,
            ..WindowPose::default()
        };
        let spec = sample_spec(DecorationStyle::FloatingTitlebar, pose.clone());
        let layout = compute_titlebar_layout(pose.rect.width, spec.state, &metrics);
        let close = layout.close_button.expect("close button fits");
        let (lx, ly) = rect_center(close);
        let (sx, sy) = pose.project_point(lx, ly).expect("projected close center");
        assert_eq!(
            hit_test_window(&spec, &tokens, sx, sy),
            Some(SsdHitZone::ButtonClose)
        );

        let content = metrics
            .insets(spec.style, spec.state)
            .content_rect(Rect::new(0.0, 0.0, pose.rect.width, pose.rect.height));
        let (cx, cy) = rect_center(content);
        let (scx, scy) = pose.project_point(cx, cy).expect("projected content");
        assert_eq!(
            hit_test_window(&spec, &tokens, scx, scy),
            Some(SsdHitZone::ClientArea)
        );

        let edge_on = WindowPose {
            rotate_y: FRAC_PI_2,
            ..pose.clone()
        };
        let edge_spec = sample_spec(DecorationStyle::FloatingTitlebar, edge_on);
        assert_eq!(hit_test_window(&edge_spec, &tokens, 440.0, 280.0), None);

        let near_plane = WindowPose {
            rect: Rect::new(100.0, 100.0, 600.0, 300.0),
            rotate_y: 1.1,
            perspective: 200.0,
            ..pose
        };
        assert_eq!(near_plane.projected_corners(), None);
        let near_spec = sample_spec(DecorationStyle::FloatingTitlebar, near_plane);
        assert_eq!(hit_test_window(&near_spec, &tokens, 400.0, 250.0), None);
    }

    fn assert_all_corners_hit(
        spec: &SsdWindowSpec,
        metrics: &SsdMetrics,
        rect: Rect,
        expected: SsdHitZone,
    ) {
        let eps = 0.01_f32;
        assert!(
            rect.width >= 32.0 - 1e-4 && rect.height >= 32.0 - 1e-4,
            "{expected:?} target {rect:?} must be at least 32x32 logical px"
        );
        for (px, py) in [
            (rect.x + eps, rect.y + eps),
            (rect.x + rect.width - eps, rect.y + eps),
            (rect.x + eps, rect.y + rect.height - eps),
            (rect.x + rect.width - eps, rect.y + rect.height - eps),
            rect_center(rect),
        ] {
            assert_eq!(
                hit_test_window_local(spec, metrics, px, py),
                Some(expected),
                "corner/center ({px}, {py}) of {rect:?} must hit {expected:?} (state={:?} floating={})",
                spec.state,
                spec.is_floating
            );
        }
    }

    fn token_variants() -> Vec<SemanticTokens> {
        let mut small_bar = SemanticTokens::dark_default();
        small_bar.space.bar_height = 24.0;
        small_bar.space.xs = 2.0;

        let mut tall_bar = SemanticTokens::dark_default();
        tall_bar.space.bar_height = 44.0;
        tall_bar.space.xs = 8.0;

        let mut square = SemanticTokens::dark_default();
        square.roundness = SemanticTokens::roundness_from_percent(0);

        let light = kylver_tokens::presets::preset_by_name("kylver-light").expect("kylver-light");
        vec![
            SemanticTokens::dark_default(),
            light,
            small_bar,
            tall_bar,
            square,
        ]
    }

    #[test]
    fn control_targets_measure_32x32_and_all_four_corners_hit_intended_button() {
        for tokens in token_variants() {
            let metrics = SsdMetrics::from_tokens(&tokens);
            for state in [SsdWindowState::Normal, SsdWindowState::Focused] {
                let float_pose = WindowPose {
                    rect: Rect::new(0.0, 0.0, 520.0, 320.0),
                    ..WindowPose::default()
                };
                let mut float_spec = sample_spec(DecorationStyle::FloatingTitlebar, float_pose);
                float_spec.state = state;
                let tb = compute_titlebar_layout(520.0, state, &metrics);
                assert_all_corners_hit(
                    &float_spec,
                    &metrics,
                    tb.close_button.expect("close"),
                    SsdHitZone::ButtonClose,
                );
                assert_all_corners_hit(
                    &float_spec,
                    &metrics,
                    tb.maximize_button.expect("maximize"),
                    SsdHitZone::ButtonMaximize,
                );
                assert_all_corners_hit(
                    &float_spec,
                    &metrics,
                    tb.float_button.expect("float"),
                    SsdHitZone::ButtonFloat,
                );

                let tab_pose = WindowPose {
                    rect: Rect::new(0.0, 0.0, 520.0, 320.0),
                    ..WindowPose::default()
                };
                let mut tab_spec = sample_spec(DecorationStyle::TabStrip, tab_pose);
                tab_spec.state = state;
                tab_spec.is_floating = true;
                tab_spec.tabs = sample_tabs();
                let slots = compute_tab_strip_layout(520.0, state, tab_spec.tabs.len(), &metrics);
                for slot in slots {
                    let close = slot.close_button.expect("tab close");
                    assert_all_corners_hit(
                        &tab_spec,
                        &metrics,
                        close,
                        SsdHitZone::TabClose(slot.index),
                    );
                }
            }
        }
    }

    fn assert_hit_probes(
        spec: &SsdWindowSpec,
        metrics: &SsdMetrics,
        probes: &[((f32, f32), SsdHitZone)],
    ) {
        for &((px, py), expected) in probes {
            assert_eq!(
                hit_test_window_local(spec, metrics, px, py),
                Some(expected),
                "probe ({px}, {py}) expected {expected:?}"
            );
        }
    }

    fn assert_floating_shared_edges(metrics: &SsdMetrics, bounds: Rect) {
        const EPS: f32 = 0.01;
        let (w, _) = (bounds.width, bounds.height);
        let spec = sample_spec(
            DecorationStyle::FloatingTitlebar,
            WindowPose {
                rect: bounds,
                ..WindowPose::default()
            },
        );
        let tb = compute_titlebar_layout(w, spec.state, metrics);
        let (close, max, pin) = (
            tb.close_button.expect("close"),
            tb.maximize_button.expect("maximize"),
            tb.float_button.expect("float"),
        );
        let top = metrics
            .insets(DecorationStyle::FloatingTitlebar, spec.state)
            .top;
        let probes = [
            (
                (close.x + 16.0, 4.0 - EPS),
                SsdHitZone::BorderResize(ResizeEdge::Top),
            ),
            ((close.x + 16.0, close.y), SsdHitZone::ButtonClose),
            (
                (w - 6.0, close.y + 16.0),
                SsdHitZone::BorderResize(ResizeEdge::Right),
            ),
            (
                (close.x + close.width - EPS, close.y + 16.0),
                SsdHitZone::ButtonClose,
            ),
            (
                (close.x + close.width, close.y + 16.0),
                SsdHitZone::TitlebarDrag,
            ),
            ((close.x - EPS, close.y + 16.0), SsdHitZone::TitlebarDrag),
            (
                (max.x + max.width - EPS, max.y + 16.0),
                SsdHitZone::ButtonMaximize,
            ),
            (
                (pin.x + pin.width - EPS, pin.y + 16.0),
                SsdHitZone::ButtonFloat,
            ),
            ((pin.x - EPS, pin.y + 16.0), SsdHitZone::TitlebarDrag),
            ((100.0, top - EPS), SsdHitZone::TitlebarDrag),
            ((100.0, top), SsdHitZone::ClientArea),
            (
                (w - 2.0, 2.0),
                SsdHitZone::BorderResize(ResizeEdge::TopRight),
            ),
        ];
        assert_hit_probes(&spec, metrics, &probes);
    }

    fn assert_tab_strip_shared_edges(metrics: &SsdMetrics, bounds: Rect) {
        const EPS: f32 = 0.01;
        let w = bounds.width;
        let mut spec = sample_spec(
            DecorationStyle::TabStrip,
            WindowPose {
                rect: bounds,
                ..WindowPose::default()
            },
        );
        spec.is_floating = true;
        spec.tabs = sample_tabs();
        let slots = compute_tab_strip_layout(w, spec.state, spec.tabs.len(), metrics);
        let (t0, t1) = (slots[0], slots[1]);
        let t0_close = t0.close_button.expect("tab 0 close");
        let last_close = slots[2].close_button.expect("last tab close");
        let top = metrics.insets(DecorationStyle::TabStrip, spec.state).top;
        let probes = [
            (
                (t0_close.x - EPS, t0_close.y + 16.0),
                SsdHitZone::TabSelect(0),
            ),
            ((t0_close.x, t0_close.y + 16.0), SsdHitZone::TabClose(0)),
            (
                (t0_close.x + 16.0, t0_close.y + t0_close.height),
                SsdHitZone::TabSelect(0),
            ),
            (
                (t0.rect.x + t0.rect.width + EPS, t0.rect.y + 16.0),
                SsdHitZone::TitlebarDrag,
            ),
            ((t1.rect.x, t1.rect.y + 16.0), SsdHitZone::TabSelect(1)),
            (
                (last_close.x + 16.0, 4.0 - EPS),
                SsdHitZone::BorderResize(ResizeEdge::Top),
            ),
            (
                (w - 6.0, last_close.y + 16.0),
                SsdHitZone::BorderResize(ResizeEdge::Right),
            ),
            (
                (t0.rect.x + 10.0, t0.rect.y + t0.rect.height - EPS),
                SsdHitZone::TabSelect(0),
            ),
            ((t0.rect.x + 10.0, top - EPS), SsdHitZone::TitlebarDrag),
            ((t0.rect.x + 10.0, top), SsdHitZone::ClientArea),
        ];
        assert_hit_probes(&spec, metrics, &probes);
    }

    #[test]
    fn shared_edges_resolve_without_overlap_or_dead_zones() {
        let tokens = SemanticTokens::dark_default();
        let metrics = SsdMetrics::from_tokens(&tokens);
        let bounds = Rect::new(0.0, 0.0, 520.0, 320.0);
        assert_floating_shared_edges(&metrics, bounds);
        assert_tab_strip_shared_edges(&metrics, bounds);

        let mut unfocused_tabs = sample_spec(
            DecorationStyle::TabStrip,
            WindowPose {
                rect: bounds,
                ..WindowPose::default()
            },
        );
        unfocused_tabs.state = SsdWindowState::Normal;
        unfocused_tabs.is_floating = true;
        unfocused_tabs.tabs = sample_tabs();
        let slots = compute_tab_strip_layout(
            bounds.width,
            unfocused_tabs.state,
            unfocused_tabs.tabs.len(),
            &metrics,
        );
        let t0 = slots[0].rect;
        assert_hit_probes(
            &unfocused_tabs,
            &metrics,
            &[
                (
                    (t0.x + 10.0, t0.y - 0.01),
                    SsdHitZone::BorderResize(ResizeEdge::Top),
                ),
                ((t0.x + 10.0, t0.y), SsdHitZone::TabSelect(0)),
            ],
        );
    }

    #[test]
    fn narrow_titlebar_and_tabs_degrade_without_overlap_or_lost_close() {
        let tokens = SemanticTokens::dark_default();
        let metrics = SsdMetrics::from_tokens(&tokens);

        for width in [44.0_f32, 48.0] {
            let spec = sample_spec(
                DecorationStyle::FloatingTitlebar,
                WindowPose {
                    rect: Rect::new(0.0, 0.0, width, 200.0),
                    ..WindowPose::default()
                },
            );
            let tb = compute_titlebar_layout(width, spec.state, &metrics);
            let close = tb.close_button.expect("close remains reachable");
            assert_all_corners_hit(&spec, &metrics, close, SsdHitZone::ButtonClose);
            assert!(tb.maximize_button.is_none());
            assert!(tb.float_button.is_none());
        }

        let two_btn = compute_titlebar_layout(88.0, SsdWindowState::Focused, &metrics);
        let c = two_btn.close_button.expect("close fits at 88");
        let m = two_btn.maximize_button.expect("max fits at 88");
        assert!(m.x + m.width <= c.x);
        assert!(two_btn.float_button.is_none());

        let three_btn = compute_titlebar_layout(124.0, SsdWindowState::Focused, &metrics);
        let c3 = three_btn.close_button.expect("close fits at 124");
        let m3 = three_btn.maximize_button.expect("max fits at 124");
        let p3 = three_btn.float_button.expect("pin fits at 124");
        assert!(p3.x + p3.width <= m3.x && m3.x + m3.width <= c3.x);

        let tight_close = compute_titlebar_layout(30.0, SsdWindowState::Focused, &metrics);
        let tc = tight_close.close_button.expect("clamped close fits at 30");
        assert!(tc.x >= 0.0 && tc.x + tc.width <= 30.0);

        let narrow_tabs = compute_tab_strip_layout(140.0, SsdWindowState::Focused, 3, &metrics);
        assert!(narrow_tabs.iter().all(|s| s.close_button.is_none()));
        let mid_tabs = compute_tab_strip_layout(184.0, SsdWindowState::Focused, 3, &metrics);
        assert!(mid_tabs.iter().all(|s| s.close_button.is_some()));
    }

    #[test]
    fn fractional_scaling_keeps_hit_rects_consistent_with_layout() {
        let tokens = SemanticTokens::dark_default();
        let metrics = SsdMetrics::from_tokens(&tokens);
        let eps = 0.05_f32;

        for scale in [1.0_f32, 1.25, 1.5, 2.0] {
            let pose = WindowPose {
                rect: Rect::new(40.0, 30.0, 520.0, 320.0),
                scale,
                ..WindowPose::default()
            };
            let float_spec = sample_spec(DecorationStyle::FloatingTitlebar, pose.clone());
            let tb = compute_titlebar_layout(pose.rect.width, float_spec.state, &metrics);
            for (rect, expected) in [
                (tb.close_button.expect("close"), SsdHitZone::ButtonClose),
                (
                    tb.maximize_button.expect("maximize"),
                    SsdHitZone::ButtonMaximize,
                ),
                (tb.float_button.expect("float"), SsdHitZone::ButtonFloat),
            ] {
                for (lx, ly) in [
                    (rect.x + eps, rect.y + eps),
                    (rect.x + rect.width - eps, rect.y + rect.height - eps),
                    rect_center(rect),
                ] {
                    let (wx, wy) = forward_transform(&pose, lx, ly);
                    assert_eq!(
                        hit_test_window(&float_spec, &tokens, wx, wy),
                        Some(expected),
                        "scale={scale} mismatch at ({lx}, {ly})"
                    );
                }
            }

            let mut tab_spec = sample_spec(DecorationStyle::TabStrip, pose.clone());
            tab_spec.tabs = sample_tabs();
            let slots = compute_tab_strip_layout(
                pose.rect.width,
                tab_spec.state,
                tab_spec.tabs.len(),
                &metrics,
            );
            for slot in slots {
                let close = slot.close_button.expect("tab close");
                let (cx, cy) = rect_center(close);
                let (wx, wy) = forward_transform(&pose, cx, cy);
                assert_eq!(
                    hit_test_window(&tab_spec, &tokens, wx, wy),
                    Some(SsdHitZone::TabClose(slot.index))
                );
                let (sx, sy) = forward_transform(&pose, slot.rect.x + 8.0, slot.rect.y + 18.0);
                assert_eq!(
                    hit_test_window(&tab_spec, &tokens, sx, sy),
                    Some(SsdHitZone::TabSelect(slot.index))
                );
            }
        }
    }

    #[test]
    fn borderless_floating_tab_strip_keeps_top_resize_band_clear_of_pills_and_close() {
        let tokens = SemanticTokens::dark_default();
        let metrics = SsdMetrics::from_tokens(&tokens).without_border();
        let mut spec = sample_spec(
            DecorationStyle::TabStrip,
            WindowPose {
                rect: Rect::new(0.0, 0.0, 600.0, 360.0),
                ..WindowPose::default()
            },
        );
        spec.is_floating = true;
        spec.tabs = sample_tabs();
        let slots = compute_tab_strip_layout(spec.pose.rect.width, spec.state, 3, &metrics);
        let pill = slots[0].rect;
        let close = slots[0].close_button.expect("tab close");
        assert_eq!((pill.y, close.y), (2.0, 3.0));
        assert_hit_probes(
            &spec,
            &metrics,
            &[
                (
                    (pill.x + 12.0, 1.5),
                    SsdHitZone::BorderResize(ResizeEdge::Top),
                ),
                ((pill.x + 12.0, pill.y + 0.1), SsdHitZone::TabSelect(0)),
                ((close.x + 12.0, close.y + 0.1), SsdHitZone::TabClose(0)),
            ],
        );
    }
}
