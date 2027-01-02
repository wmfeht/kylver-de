// SPDX-License-Identifier: MIT

use kylver_core::{
    ButtonSide, ChromeMode, Rect, TabCloseVisibility, TabStyle, TitlebarButton, WindowPose,
};
use kylver_tokens::SemanticTokens;

use crate::policy::{DEFAULT_TAB_CLOSE_PAD_PX, SsdMetrics, SsdWindowSpec, SsdWindowState};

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
    ButtonMinimize,
    ButtonFloat,
    ButtonMaximize,
    TabSelect(usize),
    TabClose(usize),
    ClientArea,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TitlebarButtonSlot {
    pub kind: TitlebarButton,
    pub rect: Rect,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TitlebarLayout {
    pub bar_rect: Rect,
    pub title_rect: Rect,
    pub buttons: Vec<TitlebarButtonSlot>,
}

impl TitlebarLayout {
    #[must_use]
    pub fn button_rect(&self, kind: TitlebarButton) -> Option<Rect> {
        self.buttons.iter().find(|s| s.kind == kind).map(|s| s.rect)
    }

    #[must_use]
    pub fn close_button(&self) -> Option<Rect> {
        self.button_rect(TitlebarButton::Close)
    }

    #[must_use]
    pub fn minimize_button(&self) -> Option<Rect> {
        self.button_rect(TitlebarButton::Minimize)
    }

    #[must_use]
    pub fn maximize_button(&self) -> Option<Rect> {
        self.button_rect(TitlebarButton::Maximize)
    }

    #[must_use]
    pub fn float_button(&self) -> Option<Rect> {
        self.button_rect(TitlebarButton::Pin)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TabSlotLayout {
    pub index: usize,
    pub rect: Rect,
    pub close_button: Option<Rect>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TabStripHitState {
    pub tab_count: usize,
    pub active_index: Option<usize>,
    pub hovered_tab: Option<usize>,
}

impl TabStripHitState {
    #[must_use]
    pub const fn from_count(tab_count: usize) -> Self {
        Self {
            tab_count,
            active_index: None,
            hovered_tab: None,
        }
    }

    #[must_use]
    pub fn from_spec(spec: &SsdWindowSpec) -> Self {
        let active_index = spec.tabs.iter().position(|t| t.active);
        let hovered_tab = match spec.hovered_zone {
            Some(SsdHitZone::TabSelect(idx) | SsdHitZone::TabClose(idx)) => Some(idx),
            _ => None,
        };
        Self {
            tab_count: spec.tabs.len(),
            active_index,
            hovered_tab,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SsdHitGeometry {
    pub chrome_mode: ChromeMode,
    pub state: SsdWindowState,
    pub is_floating: bool,
    pub is_maximized: bool,
    pub is_fullscreen: bool,
    pub width: f32,
    pub height: f32,
}

impl SsdHitGeometry {
    #[must_use]
    pub const fn from_spec(spec: &SsdWindowSpec) -> Self {
        Self {
            chrome_mode: spec.chrome_mode,
            state: spec.state,
            is_floating: spec.is_floating,
            is_maximized: spec.is_maximized,
            is_fullscreen: false,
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
    let bar_inner_h = (bar_h - metrics.titlebar_divider_px).max(1.0);
    let bar_x = bw.min(safe_w);
    let bar_rect = Rect::new(bar_x, bw, inner_w, bar_h);

    let target_btn = metrics.button_size.min(bar_inner_h).max(1.0);
    let btn = if inner_w > 0.0 {
        target_btn.min(inner_w).max(1.0)
    } else {
        target_btn
    };
    let eff_pad_x = metrics
        .header_padding_x
        .min(((inner_w - btn) * 0.5).max(0.0));
    let left_bound = (bw + eff_pad_x).min(safe_w);
    let right_bound = (safe_w - bw - eff_pad_x).clamp(left_bound, safe_w);
    let btn_y = bw + (bar_inner_h - btn) * 0.5;
    let gap = metrics.button_gap;

    let buttons = place_titlebar_buttons(
        metrics.titlebar_buttons(),
        metrics.button_side,
        (inner_w, left_bound, right_bound),
        (btn_y, btn, gap),
    );
    let title_rect = compute_title_rect(
        metrics.button_side,
        (left_bound, right_bound, bw, bar_h, gap),
        &buttons,
    );

    TitlebarLayout {
        bar_rect,
        title_rect,
        buttons,
    }
}

fn place_titlebar_buttons(
    order: &[TitlebarButton],
    side: ButtonSide,
    bounds: (f32, f32, f32),
    dims: (f32, f32, f32),
) -> Vec<TitlebarButtonSlot> {
    let (inner_w, left_bound, right_bound) = bounds;
    let (btn_y, btn, gap) = dims;
    if inner_w < 1.0 || order.is_empty() {
        return Vec::new();
    }

    let mut slots = Vec::with_capacity(order.len());
    match side {
        ButtonSide::Right => {
            let mut cursor_x = right_bound;
            for (idx, &kind) in order.iter().enumerate().rev() {
                let x = cursor_x - btn;
                if idx == order.len() - 1 && x >= left_bound - 1e-4 {
                    slots.push(TitlebarButtonSlot {
                        kind,
                        rect: Rect::new(x.max(left_bound), btn_y, btn, btn),
                    });
                    cursor_x = x - gap;
                } else if !slots.is_empty() && x >= left_bound {
                    slots.push(TitlebarButtonSlot {
                        kind,
                        rect: Rect::new(x, btn_y, btn, btn),
                    });
                    cursor_x = x - gap;
                }
            }
            slots.reverse();
        }
        ButtonSide::Left => {
            let mut cursor_x = left_bound;
            for (idx, &kind) in order.iter().enumerate() {
                let right = cursor_x + btn;
                if idx == 0 && right <= right_bound + 1e-4 {
                    let clamped_x = cursor_x.min((right_bound - btn).max(left_bound));
                    slots.push(TitlebarButtonSlot {
                        kind,
                        rect: Rect::new(clamped_x, btn_y, btn, btn),
                    });
                    cursor_x = clamped_x + btn + gap;
                } else if !slots.is_empty() && right <= right_bound {
                    slots.push(TitlebarButtonSlot {
                        kind,
                        rect: Rect::new(cursor_x, btn_y, btn, btn),
                    });
                    cursor_x = right + gap;
                }
            }
        }
    }
    if slots.len() == 1
        && slots[0].kind != TitlebarButton::Close
        && order.contains(&TitlebarButton::Close)
    {
        slots[0].kind = TitlebarButton::Close;
    }
    slots
}

fn compute_title_rect(
    side: ButtonSide,
    bounds: (f32, f32, f32, f32, f32),
    buttons: &[TitlebarButtonSlot],
) -> Rect {
    let (left_bound, right_bound, bw, bar_h, gap) = bounds;
    let (title_x, title_right) = match side {
        ButtonSide::Right => {
            let right = buttons
                .first()
                .map_or(right_bound, |slot| (slot.rect.x - gap).max(left_bound));
            (left_bound, right)
        }
        ButtonSide::Left => {
            let left = buttons.last().map_or(left_bound, |slot| {
                (slot.rect.x + slot.rect.width + gap).min(right_bound)
            });
            (left, right_bound)
        }
    };
    Rect::new(title_x, bw, (title_right - title_x).max(0.0), bar_h)
}

#[must_use]
pub fn compute_tab_strip_layout(
    width: f32,
    state: SsdWindowState,
    tab_count: usize,
    metrics: &SsdMetrics,
) -> Vec<TabSlotLayout> {
    compute_tab_strip_layout_for_state(
        width,
        state,
        TabStripHitState::from_count(tab_count),
        metrics,
    )
}

#[must_use]
pub fn compute_tab_strip_layout_for_state(
    width: f32,
    state: SsdWindowState,
    tab_state: TabStripHitState,
    metrics: &SsdMetrics,
) -> Vec<TabSlotLayout> {
    let tab_count = tab_state.tab_count;
    if tab_count == 0 {
        return Vec::new();
    }

    let bw = metrics.border_width(state);
    let safe_w = if width.is_finite() {
        width.max(0.0)
    } else {
        0.0
    };
    let pad_x = metrics.tab_padding_x;
    let pad_top = effective_tab_pad_y(metrics);
    let pad_bottom = if metrics.tab_style == TabStyle::Folders {
        0.0
    } else {
        pad_top
    };
    let strip_inner_h = (metrics.tab_strip_height - metrics.tab_divider_px).max(1.0);
    let origin_x = (bw + pad_x).min(safe_w);
    let max_right = (safe_w - bw - pad_x).clamp(origin_x, safe_w);
    let avail_w = (max_right - origin_x).max(0.0);

    let gap_count = tab_count.saturating_sub(1) as f32;
    let effective_gap = if !(gap_count > 0.0 && avail_w > 0.0) {
        0.0
    } else if metrics.tab_gap * gap_count > avail_w * 0.25 {
        (avail_w * 0.25 / gap_count).min(metrics.tab_gap)
    } else {
        metrics.tab_gap
    };
    let total_gaps = effective_gap * gap_count;
    let tab_w = ((avail_w - total_gaps) / (tab_count as f32)).max(0.0);
    let tab_h = (strip_inner_h - pad_top - pad_bottom).max(1.0);
    let tab_y = bw + pad_top;
    let content_h = (tab_h - metrics.tab_indicator_height).max(1.0);
    let close_sz = metrics.tab_close_size.min(content_h).max(1.0);
    let close_pad = DEFAULT_TAB_CLOSE_PAD_PX;

    let mut slots = Vec::with_capacity(tab_count);
    for index in 0..tab_count {
        let x = (origin_x + (index as f32) * (tab_w + effective_gap)).min(max_right);
        let slot_w = tab_w.min((max_right - x).max(0.0));
        let rect = Rect::new(x, tab_y, slot_w, tab_h);
        let allow_close = match metrics.tab_close_visibility {
            TabCloseVisibility::Always => true,
            TabCloseVisibility::Active => tab_state.active_index == Some(index),
            TabCloseVisibility::Hover => tab_state.hovered_tab == Some(index),
            TabCloseVisibility::Never => false,
        };
        let close_button =
            (allow_close && slot_w >= close_sz + close_pad * 2.0 + 16.0).then(|| {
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

    fn titlebar_zone(self, layout: &TitlebarLayout) -> SsdHitZone {
        for slot in &layout.buttons {
            if slot.rect.contains(self.x, self.y) {
                return match slot.kind {
                    TitlebarButton::Close => SsdHitZone::ButtonClose,
                    TitlebarButton::Minimize => SsdHitZone::ButtonMinimize,
                    TitlebarButton::Maximize => SsdHitZone::ButtonMaximize,
                    TitlebarButton::Pin => SsdHitZone::ButtonFloat,
                    TitlebarButton::Icon => SsdHitZone::TitlebarDrag,
                };
            }
        }
        SsdHitZone::TitlebarDrag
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
    let metrics = SsdMetrics::from_tokens_and_chrome(tokens, &spec.chrome);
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

    if geom.is_fullscreen {
        return true;
    }

    if detect_resize_edge(geom, metrics, point).is_some() {
        return false;
    }

    match geom.chrome_mode {
        ChromeMode::None => true,
        ChromeMode::Titlebar | ChromeMode::TabStrip => {
            let insets = metrics.insets(geom.chrome_mode, geom.state);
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
    hit_test_window_geometry_local(
        &geom,
        TabStripHitState::from_spec(spec),
        metrics,
        local_x,
        local_y,
    )
}

#[must_use]
pub fn hit_test_window_geometry_local(
    geom: &SsdHitGeometry,
    tab_state: TabStripHitState,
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

    if geom.is_fullscreen {
        return Some(SsdHitZone::ClientArea);
    }

    if let Some(edge) = detect_resize_edge(geom, metrics, point) {
        return Some(SsdHitZone::BorderResize(edge));
    }

    let insets = metrics.insets(geom.chrome_mode, geom.state);
    let zone = match geom.chrome_mode {
        ChromeMode::Titlebar if metrics.titlebar_height > 0.0 && local_y < insets.top => {
            let layout = compute_titlebar_layout(geom.width, geom.state, metrics);
            point.titlebar_zone(&layout)
        }
        ChromeMode::TabStrip if metrics.tab_strip_height > 0.0 && local_y < insets.top => {
            let slots =
                compute_tab_strip_layout_for_state(geom.width, geom.state, tab_state, metrics);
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
    if geom.is_maximized {
        return None;
    }
    let bw = metrics.border_width(geom.state);
    if !geom.is_floating && bw <= 0.0 {
        return None;
    }
    if geom.chrome_mode == ChromeMode::Titlebar && metrics.titlebar_height > 0.0 {
        let insets = metrics.insets(geom.chrome_mode, geom.state);
        if point.y < insets.top {
            let layout = compute_titlebar_layout(geom.width, geom.state, metrics);
            if layout.buttons.iter().any(|slot| {
                slot.kind != TitlebarButton::Icon && slot.rect.contains(point.x, point.y)
            }) {
                return None;
            }
        }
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

fn effective_tab_pad_y(metrics: &SsdMetrics) -> f32 {
    metrics
        .tab_padding_y
        .min((metrics.tab_strip_height * 0.2).max(0.0))
}

impl ResizeBands {
    fn for_window(geom: &SsdHitGeometry, metrics: &SsdMetrics) -> Self {
        let bw = metrics.border_width(geom.state);
        if geom.is_floating {
            let side = metrics.resize_handle_thickness.max(bw);
            let top = if geom.chrome_mode == ChromeMode::TabStrip {
                bw + effective_tab_pad_y(metrics)
            } else {
                bw.max(4.0)
            };
            Self {
                side,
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
            let first_half = self.position < self.extent * 0.5;
            return (first_half, !first_half);
        }
        (start, end)
    }
}

#[cfg(test)]
mod tests {
    use std::f32::consts::FRAC_PI_2;

    use kylver_core::{Anchor, ChromeSpec, WindowId};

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

    fn sample_spec(chrome_mode: ChromeMode, pose: WindowPose) -> SsdWindowSpec {
        SsdWindowSpec {
            window_id: WindowId(7),
            title: "Kylver Terminal".to_owned(),
            app_id: "ghostty".to_owned(),
            chrome_mode,
            chrome: ChromeSpec::default(),
            state: SsdWindowState::Focused,
            is_floating: matches!(chrome_mode, ChromeMode::Titlebar),
            is_maximized: false,
            pose,
            tabs: Vec::new(),
            hovered_zone: None,
        }
    }

    fn sample_tabs() -> Vec<SsdTabItem> {
        vec![
            SsdTabItem {
                window_id: WindowId(1),
                title: "Editor".to_owned(),
                app_id: "nvim".to_owned(),
                active: true,
                focused: true,
                urgent: false,
            },
            SsdTabItem {
                window_id: WindowId(2),
                title: "Shell".to_owned(),
                app_id: "foot".to_owned(),
                active: false,
                focused: false,
                urgent: false,
            },
            SsdTabItem {
                window_id: WindowId(3),
                title: "Docs".to_owned(),
                app_id: "firefox".to_owned(),
                active: false,
                focused: false,
                urgent: false,
            },
        ]
    }

    #[test]
    fn hit_test_titlebar_under_rotation_and_scale() {
        let tokens = SemanticTokens::dark_default();
        let metrics = SsdMetrics::from_tokens(&tokens);
        let pose = WindowPose {
            rect: Rect::new(200.0, 120.0, 480.0, 320.0),
            scale: 1.25,
            anchor: Anchor { x: 0.0, y: 0.5 },
            rotation: FRAC_PI_2,
            z_index: 100,
            opacity: 1.0,
            ..WindowPose::default()
        };
        let spec = sample_spec(ChromeMode::Titlebar, pose.clone());
        let layout = compute_titlebar_layout(pose.rect.width, spec.state, &metrics);

        for (rect, expected) in [
            (
                layout.close_button().expect("close"),
                SsdHitZone::ButtonClose,
            ),
            (
                layout.maximize_button().expect("maximize"),
                SsdHitZone::ButtonMaximize,
            ),
            (
                layout.minimize_button().expect("minimize"),
                SsdHitZone::ButtonMinimize,
            ),
            (layout.float_button().expect("pin"), SsdHitZone::ButtonFloat),
        ] {
            let (lx, ly) = rect_center(rect);
            let (wx, wy) = forward_transform(&pose, lx, ly);
            assert_eq!(hit_test_window(&spec, &tokens, wx, wy), Some(expected));
        }

        let (tx, ty) = rect_center(layout.title_rect);
        let (wx, wy) = forward_transform(&pose, tx, ty);
        assert_eq!(
            hit_test_window(&spec, &tokens, wx, wy),
            Some(SsdHitZone::TitlebarDrag)
        );
    }

    #[test]
    fn left_aligned_traffic_light_buttons_and_title_rect_match_order() {
        let tokens = SemanticTokens::dark_default();
        let mut chrome = ChromeSpec::default();
        chrome.titlebar.button_side = ButtonSide::Left;
        chrome.titlebar.buttons = vec![
            TitlebarButton::Close,
            TitlebarButton::Minimize,
            TitlebarButton::Maximize,
            TitlebarButton::Icon,
        ];
        chrome.titlebar.button_size = Some(24.0);
        chrome.titlebar.button_gap = Some(6.0);
        chrome.titlebar.height = Some(38.0);
        let metrics = SsdMetrics::from_tokens_and_chrome(&tokens, &chrome);

        let mut spec = sample_spec(
            ChromeMode::Titlebar,
            WindowPose {
                rect: Rect::new(0.0, 0.0, 500.0, 320.0),
                ..WindowPose::default()
            },
        );
        spec.chrome = chrome;
        let layout = compute_titlebar_layout(500.0, spec.state, &metrics);
        let close = layout.close_button().expect("close");
        let min = layout.minimize_button().expect("minimize");
        let max = layout.maximize_button().expect("maximize");
        let icon = layout.button_rect(TitlebarButton::Icon).expect("icon");
        assert!(close.x < min.x && min.x < max.x && max.x < icon.x);
        assert!(layout.title_rect.x > icon.x + icon.width);

        for (rect, expected) in [
            (close, SsdHitZone::ButtonClose),
            (min, SsdHitZone::ButtonMinimize),
            (max, SsdHitZone::ButtonMaximize),
            (icon, SsdHitZone::TitlebarDrag),
        ] {
            let (x, y) = rect_center(rect);
            assert_eq!(hit_test_window_local(&spec, &metrics, x, y), Some(expected));
        }

        // Narrow left-aligned bar retains Close first.
        let narrow = compute_titlebar_layout(44.0, spec.state, &metrics);
        assert!(narrow.close_button().is_some());
        assert!(narrow.minimize_button().is_none());
    }

    #[test]
    fn tab_close_visibility_active_hover_and_never_align_with_hit_testing() {
        let tokens = SemanticTokens::dark_default();
        for vis in [
            TabCloseVisibility::Active,
            TabCloseVisibility::Hover,
            TabCloseVisibility::Never,
        ] {
            let mut chrome = ChromeSpec::default();
            chrome.tab_strip.close_visibility = vis;
            let metrics = SsdMetrics::from_tokens_and_chrome(&tokens, &chrome);
            let mut spec = sample_spec(
                ChromeMode::TabStrip,
                WindowPose {
                    rect: Rect::new(0.0, 0.0, 600.0, 320.0),
                    ..WindowPose::default()
                },
            );
            spec.chrome = chrome;
            spec.tabs = sample_tabs();
            if vis == TabCloseVisibility::Hover {
                spec.hovered_zone = Some(SsdHitZone::TabSelect(2));
            }
            let slots = compute_tab_strip_layout_for_state(
                600.0,
                spec.state,
                TabStripHitState::from_spec(&spec),
                &metrics,
            );
            match vis {
                TabCloseVisibility::Active => {
                    assert!(slots[0].close_button.is_some());
                    assert!(slots[1].close_button.is_none());
                    assert!(slots[2].close_button.is_none());
                }
                TabCloseVisibility::Hover => {
                    assert!(slots[0].close_button.is_none());
                    assert!(slots[1].close_button.is_none());
                    let close2 = slots[2].close_button.expect("hovered tab close");
                    let (cx, cy) = rect_center(close2);
                    assert_eq!(
                        hit_test_window_local(&spec, &metrics, cx, cy),
                        Some(SsdHitZone::TabClose(2))
                    );
                }
                TabCloseVisibility::Never => {
                    assert!(slots.iter().all(|s| s.close_button.is_none()));
                }
                TabCloseVisibility::Always => unreachable!(),
            }
        }
    }

    #[test]
    fn borderless_floating_tab_strip_keeps_top_resize_band_clear_of_pills_and_close() {
        let tokens = SemanticTokens::dark_default();
        let metrics = SsdMetrics::from_tokens(&tokens).without_border();
        let mut spec = sample_spec(
            ChromeMode::TabStrip,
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
        assert_eq!(
            hit_test_window_local(&spec, &metrics, pill.x + 12.0, 1.5),
            Some(SsdHitZone::BorderResize(ResizeEdge::Top))
        );
        assert_eq!(
            hit_test_window_local(&spec, &metrics, pill.x + 12.0, pill.y + 0.1),
            Some(SsdHitZone::TabSelect(0))
        );
        assert_eq!(
            hit_test_window_local(&spec, &metrics, close.x + 12.0, close.y + 0.1),
            Some(SsdHitZone::TabClose(0))
        );
    }

    #[test]
    fn folder_tabs_flush_bottom_and_fractional_scales_hit_test_cleanly() {
        let tokens = SemanticTokens::dark_default();
        let mut chrome = ChromeSpec::default();
        chrome.tab_strip.style = TabStyle::Folders;
        chrome.tab_strip.height = Some(36.0);
        chrome.tab_strip.padding_y = Some(4.0);
        let metrics = SsdMetrics::from_tokens_and_chrome(&tokens, &chrome).without_border();
        let slots = compute_tab_strip_layout(600.0, SsdWindowState::Focused, 2, &metrics);
        assert_eq!(slots[0].rect.y, 4.0);
        assert_eq!(slots[0].rect.y + slots[0].rect.height, 35.0);

        for scale in [1.0_f32, 1.25, 1.5, 2.0] {
            let pose = WindowPose {
                rect: Rect::new(40.0, 30.0, 520.0, 320.0),
                scale,
                ..WindowPose::default()
            };
            let mut spec = sample_spec(ChromeMode::TabStrip, pose.clone());
            spec.chrome = chrome.clone();
            spec.tabs = sample_tabs();
            let scaled_slots =
                compute_tab_strip_layout(pose.rect.width, spec.state, spec.tabs.len(), &metrics);
            let close = scaled_slots[0].close_button.expect("close");
            let (cx, cy) = rect_center(close);
            let (wx, wy) = forward_transform(&pose, cx, cy);
            assert_eq!(
                hit_test_window_local(
                    &spec,
                    &metrics,
                    inverse_transform_point(&pose, wx, wy).expect("inv").0,
                    inverse_transform_point(&pose, wx, wy).expect("inv").1,
                ),
                Some(SsdHitZone::TabClose(0))
            );
        }
    }

    #[test]
    fn compact_titlebar_buttons_beat_top_resize_band_when_borderless() {
        let tokens = SemanticTokens::dark_default();
        let mut chrome = ChromeSpec::default();
        chrome.titlebar.height = Some(30.0);
        chrome.titlebar.padding_x = Some(6.0);
        chrome.titlebar.button_size = Some(24.0);
        chrome.titlebar.button_gap = Some(4.0);
        chrome.titlebar.buttons = vec![
            TitlebarButton::Minimize,
            TitlebarButton::Maximize,
            TitlebarButton::Close,
        ];
        let metrics = SsdMetrics::from_tokens_and_chrome(&tokens, &chrome).without_border();
        let layout = compute_titlebar_layout(480.0, SsdWindowState::Focused, &metrics);
        let close = layout
            .buttons
            .iter()
            .find(|s| s.kind == TitlebarButton::Close)
            .expect("close slot");
        assert!(close.rect.y < 4.0);
        let minimize = layout.minimize_button().expect("minimize");
        let mut spec = sample_spec(
            ChromeMode::Titlebar,
            WindowPose {
                rect: Rect::new(0.0, 0.0, 480.0, 320.0),
                ..WindowPose::default()
            },
        );
        spec.chrome = chrome;
        assert_eq!(
            hit_test_window_local(&spec, &metrics, minimize.x + minimize.width * 0.5, 3.0),
            Some(SsdHitZone::ButtonMinimize)
        );
        assert_eq!(
            hit_test_window_local(&spec, &metrics, close.rect.x + close.rect.width * 0.5, 3.0),
            Some(SsdHitZone::ButtonClose)
        );
    }

    #[test]
    fn narrow_titlebar_retains_close_button_over_outermost_slot() {
        let tokens = SemanticTokens::dark_default();
        let mut right_chrome = ChromeSpec::default();
        right_chrome.titlebar.button_side = ButtonSide::Right;
        right_chrome.titlebar.button_size = Some(24.0);
        right_chrome.titlebar.button_gap = Some(4.0);
        right_chrome.titlebar.padding_x = Some(4.0);
        right_chrome.titlebar.buttons = vec![
            TitlebarButton::Close,
            TitlebarButton::Minimize,
            TitlebarButton::Maximize,
        ];
        let right_metrics =
            SsdMetrics::from_tokens_and_chrome(&tokens, &right_chrome).without_border();
        let right_layout = compute_titlebar_layout(36.0, SsdWindowState::Focused, &right_metrics);
        assert_eq!(right_layout.buttons.len(), 1);
        assert_eq!(right_layout.buttons[0].kind, TitlebarButton::Close);

        let mut left_chrome = right_chrome;
        left_chrome.titlebar.button_side = ButtonSide::Left;
        left_chrome.titlebar.buttons = vec![TitlebarButton::Minimize, TitlebarButton::Close];
        let left_metrics =
            SsdMetrics::from_tokens_and_chrome(&tokens, &left_chrome).without_border();
        let left_layout = compute_titlebar_layout(36.0, SsdWindowState::Focused, &left_metrics);
        assert_eq!(left_layout.buttons.len(), 1);
        assert_eq!(left_layout.buttons[0].kind, TitlebarButton::Close);
    }
}
