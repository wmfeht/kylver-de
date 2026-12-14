//! Horizontal zoomed-out window overview state and pure zero-reflow geometry computation.
//!
//! Entering overview zooms windows out exclusively via [`WindowPose::scale`] and translation while
//! preserving every window's logical `rect.width` and `rect.height` unchanged, guaranteeing zero
//! Wayland `xdg_toplevel::configure` size reflows.

use std::collections::BTreeMap;

use crate::{Anchor, DecorationStyle, OutputId, Rect, Size, WindowId, WindowPose};

/// Default base zoom factor for cards in overview mode.
pub const DEFAULT_OVERVIEW_ZOOM: f32 = 0.52;
/// Default horizontal gap between adjacent overview cards in logical pixels.
pub const DEFAULT_OVERVIEW_CARD_GAP: f32 = 28.0;
/// Default height of the per-window label pill underneath each overview card in logical pixels.
pub const DEFAULT_OVERVIEW_LABEL_HEIGHT: f32 = 56.0;
/// Default vertical gap between a card's bottom edge and its label pill in logical pixels.
pub const DEFAULT_OVERVIEW_LABEL_GAP: f32 = 12.0;
/// Maximum Unicode scalar count permitted in [`OverviewState::filter_query`].
pub const MAX_OVERVIEW_FILTER_CHARS: usize = 128;
/// Extra top inset reserved for the native overview filter HUD pill when a filter query is active.
pub const OVERVIEW_FILTER_HUD_INSET: f32 = 56.0;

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

/// Read-only snapshot of a single *already-filtered* window passed to
/// [`crate::LayoutEngine::compute_overview`].
#[derive(Debug, Clone, PartialEq)]
pub struct OverviewWindow {
    /// Managed window identifier.
    pub id: WindowId,
    /// Preserved logical width (must not be resized; scale via [`WindowPose::scale`]).
    pub width: f32,
    /// Preserved logical height (must not be resized; scale via [`WindowPose::scale`]).
    pub height: f32,
    /// Whether this window is the currently selected card in overview.
    pub selected: bool,
    /// Whether the pointer is currently hovering over this card.
    pub hovered: bool,
    /// Whether this window is currently floating.
    pub floating: bool,
    /// Wayland `app_id` or X11 `WM_CLASS` (empty when unset).
    pub app_id: String,
    /// Window title (empty when unset).
    pub title: String,
}

/// Pure input provided to a layout plugin's optional [`crate::LayoutEngine::compute_overview`]
/// hook.
#[derive(Debug, Clone, PartialEq)]
pub struct OverviewLayoutInput {
    /// 1-based workspace ID currently being previewed in overview.
    pub workspace: u32,
    /// Active workspace's layout plugin ID.
    pub layout_id: String,
    /// Logical output dimensions.
    pub output_size: Size,
    /// Reserved top strut inset in logical pixels (e.g. top status bar height).
    pub top_inset: i32,
    /// Extra top inset reserved for the native overview filter HUD when visible (`0.0` when
    /// hidden).
    pub top_hud_inset: f32,
    /// Already-filtered windows in canonical overview order.
    pub items: Vec<OverviewWindow>,
    /// Horizontal camera offset along the overview strip in logical pixels.
    pub camera_x: f32,
    /// Whether the user has manually panned the overview strip.
    pub manual_pan: bool,
    /// Preferred base zoom factor.
    pub zoom: f32,
    /// Horizontal spacing between adjacent cards in logical pixels.
    pub card_gap: f32,
    /// Height of the per-window label pill underneath each card in logical pixels.
    pub label_height: f32,
    /// Vertical gap between a card's bottom edge and its label pill in logical pixels.
    pub label_gap: f32,
}

/// Pure output of [`filter_overview_items`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverviewFilterResult {
    /// Matched window IDs in canonical `all_items` order.
    pub items: Vec<WindowId>,
    /// Next selected window (preserved if still matched, else best-scoring match).
    pub selected: Option<WindowId>,
    /// Next hovered window (`None` if no longer matched).
    pub hovered: Option<WindowId>,
}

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
    /// Output that was focused before overview opened (restored on cancel and targeted by pull).
    pub origin_output: OutputId,
    /// 1-based workspace that was active before overview opened (restored on cancel).
    pub origin_workspace: u32,
    /// Window that had keyboard focus before overview opened (restored on cancel).
    pub origin_window: Option<WindowId>,
    /// Currently selected window card in overview.
    pub selected: Option<WindowId>,
    /// Window card currently hovered by the pointer, if any.
    pub hovered: Option<WindowId>,
    /// Full canonical window order for `workspace` (from [`crate::LayoutEngine::overview_order`]
    /// plus compositor fallback).
    pub all_items: Vec<WindowId>,
    /// Filtered subset of [`Self::all_items`] matching [`Self::filter_query`] (preserving
    /// canonical order). When `filter_query.trim().is_empty()`, `items == all_items`.
    pub items: Vec<WindowId>,
    /// Current user-typed snippet filter query.
    pub filter_query: String,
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
            origin_output: OutputId::DEFAULT,
            origin_workspace: 1,
            origin_window: None,
            selected: None,
            hovered: None,
            all_items: Vec::new(),
            items: Vec::new(),
            filter_query: String::new(),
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

/// Replaces common `app_id` and title delimiters (`.`, `-`, `_`, `/`) with ASCII spaces so
/// snippet queries like `"code oss"` or `"firefox"` match `"code-oss"` and `"org.mozilla.firefox"`.
fn normalize_delimiters(text: &str) -> String {
    text.chars()
        .map(|ch| match ch {
            '.' | '-' | '_' | '/' => ' ',
            other => other,
        })
        .collect()
}

/// Returns `true` if a window with `(title, app_id)` matches the case-insensitive,
/// whitespace-tokenized snippet `query`.
///
/// An empty or whitespace-only `query` matches every window. For non-empty queries, every
/// whitespace-separated token must occur as a case-insensitive substring of `title`, `app_id`, or
/// delimiter-normalized `app_id` (splitting `.`, `-`, `_`, `/` to spaces).
#[must_use]
pub fn match_overview_window(query: &str, title: &str, app_id: &str) -> bool {
    let trimmed = query.trim().to_lowercase();
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    if tokens.is_empty() {
        return true;
    }
    score_overview_window(&tokens, &trimmed, title, app_id).is_some()
}

fn score_overview_window(
    tokens: &[&str],
    normalized_query: &str,
    title: &str,
    app_id: &str,
) -> Option<u8> {
    if tokens.is_empty() {
        return Some(0);
    }

    let title_lower = title.to_lowercase();
    let app_id_lower = app_id.to_lowercase();
    let app_tokens = normalize_delimiters(&app_id_lower);

    let matched = tokens.iter().all(|tok| {
        title_lower.contains(tok) || app_id_lower.contains(tok) || app_tokens.contains(tok)
    });
    if !matched {
        return None;
    }

    let app_leaf = app_id_lower
        .rsplit(['.', '/'])
        .next()
        .unwrap_or(&app_id_lower);
    let collapsed_query = tokens.join(" ");
    let collapsed_app_tokens = app_tokens.split_whitespace().collect::<Vec<_>>().join(" ");

    // Rank 1 (highest): exact match on `app_id` leaf, full `app_id`, or `title`.
    if title_lower == normalized_query
        || title_lower == collapsed_query
        || app_id_lower == normalized_query
        || app_id_lower == collapsed_query
        || app_leaf == normalized_query
        || app_leaf == collapsed_query
        || (!collapsed_app_tokens.is_empty() && collapsed_app_tokens == collapsed_query)
    {
        return Some(5);
    }

    // Rank 2: every token matches a word prefix in `title` or delimiter-normalized `app_id`.
    let title_delim_norm = normalize_delimiters(&title_lower);
    let all_word_prefix = tokens.iter().all(|tok| {
        title_lower.split_whitespace().any(|w| w.starts_with(tok))
            || title_delim_norm
                .split_whitespace()
                .any(|w| w.starts_with(tok))
            || app_tokens.split_whitespace().any(|w| w.starts_with(tok))
    });
    if all_word_prefix {
        return Some(4);
    }

    // Rank 3: substring match in `title` (all tokens in title outranks partial title + app_id).
    if tokens.iter().all(|tok| title_lower.contains(tok)) {
        return Some(3);
    }
    if tokens.iter().any(|tok| title_lower.contains(tok)) {
        return Some(2);
    }

    // Rank 4: substring match in `app_id` / `app_tokens`.
    Some(1)
}

/// Filters `all_items` against `query` using per-window `(title, app_id)` metadata, preserving
/// canonical `all_items` order and updating selection/hover deterministically.
///
/// Selection rules:
/// - If `current_selected` is still present in the matched items, it is preserved unchanged.
/// - Otherwise, the highest-scoring match (exact `app_id` leaf/title > word prefix > title
///   substring > `app_id` substring; ties broken by earliest index in `items`) is selected.
/// - If no windows match, both `selected` and `hovered` become `None`.
#[must_use]
pub fn filter_overview_items<'a, F>(
    all_items: &[WindowId],
    query: &str,
    current_selected: Option<WindowId>,
    current_hovered: Option<WindowId>,
    mut metadata: F,
) -> OverviewFilterResult
where
    F: FnMut(WindowId) -> Option<(&'a str, &'a str)>,
{
    let trimmed = query.trim().to_lowercase();
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();

    if tokens.is_empty() {
        let items = all_items.to_vec();
        let selected = current_selected
            .filter(|id| items.contains(id))
            .or_else(|| items.first().copied());
        let hovered = current_hovered.filter(|id| items.contains(id));
        return OverviewFilterResult {
            items,
            selected,
            hovered,
        };
    }

    let mut items = Vec::with_capacity(all_items.len());
    let mut best_match: Option<(WindowId, u8)> = None;

    for &id in all_items {
        let (title, app_id) = metadata(id).unwrap_or(("", ""));
        if let Some(score) = score_overview_window(&tokens, &trimmed, title, app_id) {
            items.push(id);
            if best_match.is_none_or(|(_, best_score)| score > best_score) {
                best_match = Some((id, score));
            }
        }
    }

    if items.is_empty() {
        return OverviewFilterResult {
            items,
            selected: None,
            hovered: None,
        };
    }

    let selected = current_selected
        .filter(|id| items.contains(id))
        .or_else(|| best_match.map(|(id, _)| id))
        .or_else(|| items.first().copied());
    let hovered = current_hovered.filter(|id| items.contains(id));

    OverviewFilterResult {
        items,
        selected,
        hovered,
    }
}

/// Deterministically derives [`OverviewCardGeometry`] entries (`visual_rect` and underneath
/// `label_rect`) from sanitized overview [`WindowPose`]s for `overview.items`.
#[must_use]
pub fn derive_overview_cards(
    overview: &OverviewState,
    poses: &BTreeMap<WindowId, WindowPose>,
) -> Vec<OverviewCardGeometry> {
    let label_gap = overview.label_gap.max(0.0);
    let label_height = overview.label_height.max(0.0);
    let mut cards = Vec::with_capacity(overview.items.len());

    for &id in &overview.items {
        let Some(pose) = poses.get(&id) else {
            continue;
        };
        let w = pose.rect.width.max(1.0);
        let h = pose.rect.height.max(1.0);
        let vis_w = (w * pose.scale).max(1.0);
        let vis_h = (h * pose.scale).max(1.0);
        let origin_x = pose.rect.x + w * pose.anchor.x;
        let origin_y = pose.rect.y + h * pose.anchor.y;
        let vis_x = origin_x - vis_w * pose.anchor.x;
        let vis_y = origin_y - vis_h * pose.anchor.y;

        let label_w = vis_w.min(OVERVIEW_MAX_LABEL_WIDTH);
        let label_x = vis_x + (vis_w - label_w) * 0.5;
        let label_y = vis_y + vis_h + label_gap;

        cards.push(OverviewCardGeometry {
            id,
            visual_rect: Rect::new(vis_x, vis_y, vis_w, vis_h),
            label_rect: Rect::new(label_x, label_y, label_w, label_height),
            selected: overview.selected == Some(id),
            hovered: overview.hovered == Some(id),
        });
    }

    cards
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
    let top_hud_inset = if overview.filter_query.is_empty() {
        0.0
    } else {
        OVERVIEW_FILTER_HUD_INSET
    };
    let usable_h = (out_h - top_inset_f).max(1.0);

    let label_gap = overview.label_gap.max(0.0);
    let label_height = overview.label_height.max(0.0);
    let label_space = label_gap + label_height;
    let card_gap = overview.card_gap.max(0.0);

    let stage_h =
        (usable_h - top_hud_inset - OVERVIEW_TOP_MARGIN - label_space - OVERVIEW_BOTTOM_HUD_MARGIN)
            .max(1.0);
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

    let avail_v_top = top_inset_f + top_hud_inset + OVERVIEW_TOP_MARGIN;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn match_overview_window_handles_case_tokens_and_delimiters() {
        assert!(match_overview_window("", "Any Title", "any.app"));
        assert!(match_overview_window("   \t ", "Any Title", "any.app"));

        // Case-insensitive substring on title and delimiter-normalized app_id.
        assert!(match_overview_window(
            "firefox",
            "GitHub - Pull Requests",
            "org.mozilla.firefox"
        ));
        assert!(match_overview_window("code oss", "overview.rs", "code-oss"));
        assert!(match_overview_window(
            "my tool",
            "Scratchpad",
            "dev/my_tool"
        ));

        // Multi-token AND across title and app_id.
        assert!(match_overview_window(
            "firefox github",
            "GitHub - Pull Requests",
            "org.mozilla.firefox"
        ));
        assert!(!match_overview_window(
            "firefox gitlab",
            "GitHub - Pull Requests",
            "org.mozilla.firefox"
        ));

        // Unicode case-folding.
        assert!(match_overview_window("übung", "ÜBUNG 1", "foot"));
    }

    #[test]
    fn filter_overview_items_preserves_order_and_ranks_fallback_selection() {
        let w1 = WindowId(1);
        let w2 = WindowId(2);
        let w3 = WindowId(3);
        let w4 = WindowId(4);
        let all = vec![w1, w2, w3, w4];

        let meta = |id: WindowId| -> Option<(&'static str, &'static str)> {
            match id {
                WindowId(1) => Some(("Unrelated", "com.example.myfirefox")), // app_id substring
                WindowId(2) => Some(("Superfirefox Notes", "notes")),        // title substring
                WindowId(3) => Some(("Firefox Nightly", "browser")),         // word prefix
                WindowId(4) => Some(("Docs", "org.mozilla.firefox")),        // exact app_id leaf
                _ => None,
            }
        };

        // When current selection is filtered out (or None), best-scoring match wins (w4 exact leaf)
        // while canonical order [w1, w2, w3, w4] is strictly preserved.
        let res = filter_overview_items(&all, "firefox", None, Some(w2), meta);
        assert_eq!(res.items, vec![w1, w2, w3, w4]);
        assert_eq!(res.selected, Some(w4));
        assert_eq!(res.hovered, Some(w2));

        // When current selection remains matched, selection stays stable without jitter.
        let res_stable = filter_overview_items(&all, "firefox", Some(w2), Some(w2), meta);
        assert_eq!(res_stable.selected, Some(w2));

        // Word prefix (w3) beats title substring (w2) beats app_id substring (w1).
        let res_prefix = filter_overview_items(&[w1, w2, w3], "firefox", None, None, meta);
        assert_eq!(res_prefix.selected, Some(w3));

        let res_title_sub = filter_overview_items(&[w1, w2], "firefox", None, None, meta);
        assert_eq!(res_title_sub.selected, Some(w2));

        // Ties break by earliest index in `items`.
        let res_tie = filter_overview_items(&[w1, w2], "o", None, None, |id| match id {
            WindowId(1) => Some(("foo", "app1")),
            WindowId(2) => Some(("boo", "app2")),
            _ => None,
        });
        assert_eq!(res_tie.items, vec![w1, w2]);
        assert_eq!(res_tie.selected, Some(w1));

        // Non-matching query clears selection and hover.
        let res_empty = filter_overview_items(&all, "zzzz-no-match", Some(w2), Some(w2), meta);
        assert!(res_empty.items.is_empty());
        assert_eq!(res_empty.selected, None);
        assert_eq!(res_empty.hovered, None);
    }

    #[test]
    fn compute_overview_poses_applies_top_hud_inset_when_filter_active() {
        let w1 = WindowId(1);
        let mut sizes = BTreeMap::new();
        sizes.insert(w1, (1600.0, 900.0));
        let output = Size::new(1600, 900);

        let mut ov = OverviewState {
            active: true,
            all_items: vec![w1],
            items: vec![w1],
            selected: Some(w1),
            ..OverviewState::default()
        };

        let unfiltered = compute_overview_poses(&ov, &sizes, output, 32);
        ov.filter_query = "term".to_owned();
        let filtered = compute_overview_poses(&ov, &sizes, output, 32);

        let card_unfiltered = unfiltered.cards[0];
        let card_filtered = filtered.cards[0];
        assert!(
            card_filtered.visual_rect.y > card_unfiltered.visual_rect.y,
            "active filter query must shift overview cards down below the filter HUD"
        );
        assert!(
            card_filtered.visual_rect.y
                >= 32.0 + OVERVIEW_FILTER_HUD_INSET + OVERVIEW_TOP_MARGIN - 0.1,
            "filtered card top {} must clear top_inset + OVERVIEW_FILTER_HUD_INSET + top_margin",
            card_filtered.visual_rect.y
        );
        // Zero-reflow: logical dimensions remain untouched.
        assert_eq!(filtered.poses[&w1].rect.width, 1600.0);
        assert_eq!(filtered.poses[&w1].rect.height, 900.0);
    }
}
