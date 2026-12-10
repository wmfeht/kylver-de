//! Horizontal zoomed-out window overview state and pure zero-reflow geometry computation.
//!
//! Entering overview zooms windows out exclusively via [`WindowPose::scale`] and translation while
//! preserving every window's logical `rect.width` and `rect.height` unchanged, guaranteeing zero
//! Wayland `xdg_toplevel::configure` size reflows.

use std::collections::BTreeMap;

use crate::{Anchor, DecorationStyle, Rect, Size, WindowId, WindowPose};

/// Default base zoom factor for cards in overview mode.
pub const DEFAULT_OVERVIEW_ZOOM: f32 = 0.52;
/// Default horizontal gap between adjacent overview cards in logical pixels.
pub const DEFAULT_OVERVIEW_CARD_GAP: f32 = 28.0;
/// Default height of the per-window label pill underneath each overview card in logical pixels.
pub const DEFAULT_OVERVIEW_LABEL_HEIGHT: f32 = 56.0;
/// Default vertical gap between a card's bottom edge and its label pill in logical pixels.
pub const DEFAULT_OVERVIEW_LABEL_GAP: f32 = 12.0;

const OVERVIEW_TOP_MARGIN: f32 = 40.0;
const OVERVIEW_BOTTOM_HUD_MARGIN: f32 = 44.0;
const OVERVIEW_EDGE_PADDING: f32 = 48.0;
const OVERVIEW_MAX_LABEL_WIDTH: f32 = 420.0;
const OVERVIEW_MIN_SCALE: f32 = 0.30;
const OVERVIEW_MAX_SCALE: f32 = 0.65;
const OVERVIEW_SELECTED_SCALE_BOOST: f32 = 1.04;
const OVERVIEW_UNSELECTED_OPACITY: f32 = 0.92;
const OVERVIEW_SELECTED_Z: i32 = 50;
const OVERVIEW_BASE_Z: i32 = 10;

/// Visual bounding boxes computed for a single window card and its label in overview mode.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OverviewCardGeometry {
    /// Managed window represented by this card.
    pub id: WindowId,
    /// Scaled visual bounding rectangle of the live window preview in output logical space.
    pub visual_rect: Rect,
    /// Bounding rectangle of the per-window label pill directly underneath the card.
    pub label_rect: Rect,
    /// Whether this card is the currently selected item.
    pub selected: bool,
    /// Whether the pointer is currently hovering over this card or its label.
    pub hovered: bool,
}

/// Complete pure output of [`compute_overview_poses`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct OverviewLayout {
    /// Target [`WindowPose`] per window in overview mode (preserving logical width & height).
    pub poses: BTreeMap<WindowId, WindowPose>,
    /// Visual card and label geometry in horizontal strip order (for rendering & hit-testing).
    pub cards: Vec<OverviewCardGeometry>,
    /// Clamped horizontal camera offset used to place the strip.
    pub camera_x: f32,
}

impl OverviewLayout {
    /// Hit-tests all overview cards and their underneath labels against logical point `(px, py)`,
    /// checking the selected card first and then back-to-front in reverse strip order.
    #[must_use]
    pub fn hit_test_card_or_label(&self, px: f32, py: f32) -> Option<WindowId> {
        hit_test_card_or_label(&self.cards, px, py)
    }
}

/// State machine for the global `Mod+O` horizontal zoomed-out window overview.
#[derive(Debug, Clone, PartialEq)]
pub struct OverviewState {
    /// Whether overview mode is currently active.
    pub active: bool,
    /// 1-based workspace currently being previewed in overview.
    pub workspace: u32,
    /// 1-based workspace that was active before overview opened (restored on cancel).
    pub origin_workspace: u32,
    /// Window that had keyboard focus before overview opened (restored on cancel).
    pub origin_window: Option<WindowId>,
    /// Currently selected window card in overview.
    pub selected: Option<WindowId>,
    /// Window card currently hovered by the pointer, if any.
    pub hovered: Option<WindowId>,
    /// Ordered list of windows presented horizontally in overview (including background tabs).
    pub items: Vec<WindowId>,
    /// Horizontal camera scroll offset along the overview strip in logical pixels.
    pub camera_x: f32,
    /// When `true`, preserves manual horizontal panning rather than auto-centering `selected`.
    pub manual_pan: bool,
    /// Preferred base zoom factor (clamped to `[0.30, 0.65]` and vertical stage fit).
    pub zoom: f32,
    /// Horizontal spacing between adjacent cards in logical pixels.
    pub card_gap: f32,
    /// Height of the per-window label pill underneath each card in logical pixels.
    pub label_height: f32,
    /// Vertical gap between the shared card bottom baseline and label pills in logical pixels.
    pub label_gap: f32,
    /// Latest computed card and label geometries (for compositor rendering and hit-testing).
    pub cards: Vec<OverviewCardGeometry>,
}

impl Default for OverviewState {
    fn default() -> Self {
        Self {
            active: false,
            workspace: 1,
            origin_workspace: 1,
            origin_window: None,
            selected: None,
            hovered: None,
            items: Vec::new(),
            camera_x: 0.0,
            manual_pan: false,
            zoom: DEFAULT_OVERVIEW_ZOOM,
            card_gap: DEFAULT_OVERVIEW_CARD_GAP,
            label_height: DEFAULT_OVERVIEW_LABEL_HEIGHT,
            label_gap: DEFAULT_OVERVIEW_LABEL_GAP,
            cards: Vec::new(),
        }
    }
}

impl OverviewState {
    /// Hit-tests the most recently computed overview cards and underneath labels against `(px, py)`.
    #[must_use]
    pub fn hit_test_card_or_label(&self, px: f32, py: f32) -> Option<WindowId> {
        hit_test_card_or_label(&self.cards, px, py)
    }
}

/// Hit-tests a slice of [`OverviewCardGeometry`] entries (both card visual rect and label pill
/// rect) against logical point `(px, py)`.
#[must_use]
pub fn hit_test_card_or_label(
    cards: &[OverviewCardGeometry],
    px: f32,
    py: f32,
) -> Option<WindowId> {
    // Check selected card first since it renders with elevated z-index (`50`).
    for card in cards {
        if card.selected && (card.visual_rect.contains(px, py) || card.label_rect.contains(px, py))
        {
            return Some(card.id);
        }
    }
    // Check remaining cards front-to-back (higher index has higher z-index).
    for card in cards.iter().rev() {
        if !card.selected && (card.visual_rect.contains(px, py) || card.label_rect.contains(px, py))
        {
            return Some(card.id);
        }
    }
    None
}

/// Computes zero-reflow overview [`WindowPose`]s and per-card/label geometries for all windows in
/// `overview.items`.
///
/// Every window retains its exact logical `(width, height)` from `window_sizes` so no Wayland
/// `xdg_toplevel::configure` resize is ever triggered. All cards are bottom-aligned along a single
/// horizontal baseline so their underneath labels align cleanly in one row.
#[must_use]
pub fn compute_overview_poses(
    overview: &OverviewState,
    window_sizes: &BTreeMap<WindowId, (f32, f32)>,
    output_size: Size,
    top_inset: i32,
) -> OverviewLayout {
    if overview.items.is_empty() {
        return OverviewLayout::default();
    }

    let out_w = output_size.width.max(1) as f32;
    let out_h = output_size.height.max(1) as f32;
    let top_inset_f = top_inset.max(0) as f32;
    let usable_h = (out_h - top_inset_f).max(1.0);

    let label_gap = overview.label_gap.max(0.0);
    let label_height = overview.label_height.max(0.0);
    let label_space = label_gap + label_height;
    let card_gap = overview.card_gap.max(0.0);

    let stage_h =
        (usable_h - OVERVIEW_TOP_MARGIN - label_space - OVERVIEW_BOTTOM_HUD_MARGIN).max(1.0);
    let base_scale = overview
        .zoom
        .min(stage_h / usable_h)
        .clamp(OVERVIEW_MIN_SCALE, OVERVIEW_MAX_SCALE);

    struct CardMetrics {
        id: WindowId,
        idx: usize,
        w: f32,
        h: f32,
        scale: f32,
        vis_w: f32,
        vis_h: f32,
        strip_x: f32,
        selected: bool,
        hovered: bool,
    }

    let mut metrics = Vec::with_capacity(overview.items.len());
    let mut cursor_x = 0.0_f32;
    let mut max_vis_h = 0.0_f32;
    let mut selected_center_x: Option<f32> = None;

    for (idx, &id) in overview.items.iter().enumerate() {
        let (raw_w, raw_h) = window_sizes
            .get(&id)
            .copied()
            .unwrap_or((out_w * 0.5, usable_h));
        let w = raw_w.max(1.0);
        let h = raw_h.max(1.0);
        let selected = overview.selected == Some(id);
        let hovered = overview.hovered == Some(id);
        let scale = if selected {
            base_scale * OVERVIEW_SELECTED_SCALE_BOOST
        } else {
            base_scale
        };
        let vis_w = (w * scale).max(1.0);
        let vis_h = (h * scale).max(1.0);
        let strip_x = cursor_x;

        if selected {
            selected_center_x = Some(strip_x + vis_w * 0.5);
        }
        max_vis_h = max_vis_h.max(vis_h);

        metrics.push(CardMetrics {
            id,
            idx,
            w,
            h,
            scale,
            vis_w,
            vis_h,
            strip_x,
            selected,
            hovered,
        });

        cursor_x += vis_w + card_gap;
    }

    let total_w = (cursor_x - card_gap).max(0.0);
    let avail_w = (out_w - OVERVIEW_EDGE_PADDING * 2.0).max(1.0);

    let camera_x = if total_w <= avail_w {
        (total_w - out_w) * 0.5
    } else {
        let min_cam = -OVERVIEW_EDGE_PADDING;
        let max_cam = total_w - out_w + OVERVIEW_EDGE_PADDING;
        if overview.manual_pan {
            overview.camera_x.clamp(min_cam, max_cam)
        } else if let Some(sel_cx) = selected_center_x {
            (sel_cx - out_w * 0.5).clamp(min_cam, max_cam)
        } else {
            min_cam
        }
    };

    let avail_v_top = top_inset_f + OVERVIEW_TOP_MARGIN;
    let avail_v_h = (out_h - OVERVIEW_BOTTOM_HUD_MARGIN - avail_v_top).max(1.0);
    let block_h = max_vis_h + label_space;
    let block_top = avail_v_top + ((avail_v_h - block_h) * 0.5).max(0.0);
    let card_baseline_y = block_top + max_vis_h;
    let label_y = card_baseline_y + label_gap;

    let mut poses = BTreeMap::new();
    let mut cards = Vec::with_capacity(metrics.len());

    for m in metrics {
        let vis_x = m.strip_x - camera_x;
        let vis_y = card_baseline_y - m.vis_h;

        // Solve logical rect.x / rect.y for center anchor `(0.5, 0.5)` so transformed visual
        // bounds match `(vis_x, vis_y, vis_w, vis_h)` while keeping `(w, h)` untouched.
        let rect_x = vis_x - (m.w - m.vis_w) * 0.5;
        let rect_y = vis_y - (m.h - m.vis_h) * 0.5;

        let idx_i32 = i32::try_from(m.idx).unwrap_or(0);
        let z_index = if m.selected {
            OVERVIEW_SELECTED_Z
        } else {
            OVERVIEW_BASE_Z.saturating_add(idx_i32)
        };
        let opacity = if m.selected {
            1.0
        } else {
            OVERVIEW_UNSELECTED_OPACITY
        };

        poses.insert(
            m.id,
            WindowPose {
                rect: Rect::new(rect_x, rect_y, m.w, m.h),
                scale: m.scale,
                anchor: Anchor { x: 0.5, y: 0.5 },
                rotation: 0.0,
                z_index,
                opacity,
                decorations: DecorationStyle::TilingBorder,
                hidden: false,
                hover_focusable: false,
                tab_strip: None,
            },
        );

        let label_w = m.vis_w.min(OVERVIEW_MAX_LABEL_WIDTH);
        let label_x = vis_x + (m.vis_w - label_w) * 0.5;

        cards.push(OverviewCardGeometry {
            id: m.id,
            visual_rect: Rect::new(vis_x, vis_y, m.vis_w, m.vis_h),
            label_rect: Rect::new(label_x, label_y, label_w, label_height),
            selected: m.selected,
            hovered: m.hovered,
        });
    }

    OverviewLayout {
        poses,
        cards,
        camera_x,
    }
}
