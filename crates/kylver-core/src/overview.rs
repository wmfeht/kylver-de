//! Global multi-workspace uniform-square window overview state, multi-tier fuzzy matcher,
//! ghost app ranking, and pure zero-reflow geometry computation.
//!
//! Entering overview zooms windows out exclusively via [`WindowPose::scale`] and translation while
//! preserving every window's logical `rect.width` and `rect.height` unchanged, guaranteeing zero
//! Wayland `xdg_toplevel::configure` size reflows.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{
    Anchor, DecorationStyle, OutputId, Rect, Size, StashSuspendState, WindowId, WindowPose,
};

/// Default base zoom factor for legacy horizontal strip overview mode.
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

/// Minimum fuzzy score considered a strong open-window match (below this, matching desktop apps
/// appear as ghost launcher cards at the front of the centered filter row).
pub const GOOD_WINDOW_MATCH_THRESHOLD: i32 = 300;
/// Minimum fuzzy score required for a desktop application to appear as a ghost launcher card.
pub const GOOD_APP_MATCH_THRESHOLD: i32 = 350;
/// Default maximum number of ghost launcher cards prepended to the filtered overview row.
pub const DEFAULT_MAX_GHOST_CARDS: usize = 4;
/// Default target side length (logical px) for each uniform square overview card cell.
pub const DEFAULT_OVERVIEW_CELL_SIZE: f32 = 260.0;
/// Minimum clamped side length (logical px) for uniform square overview cells.
pub const MIN_OVERVIEW_CELL_SIZE: f32 = 160.0;
/// Maximum clamped side length (logical px) for uniform square overview cells.
pub const MAX_OVERVIEW_CELL_SIZE: f32 = 400.0;
/// Maximum horizontal container width (logical px) for the multi-workspace overview grid.
pub const OVERVIEW_MAX_CONTAINER_WIDTH: f32 = 1680.0;
/// Side margin (logical px) flanking the overview grid / filtered row.
pub const OVERVIEW_SIDE_MARGIN: f32 = 56.0;
/// Top margin (logical px) below the status bar / filter HUD.
pub const OVERVIEW_TOP_MARGIN: f32 = 40.0;
/// Bottom margin (logical px) reserved at the bottom of the overview viewport.
pub const OVERVIEW_BOTTOM_MARGIN: f32 = 44.0;
/// Logical height of a labeled section divider header row in unfiltered grid mode.
pub const SECTION_HEADER_HEIGHT: f32 = 28.0;
/// Vertical gap (logical px) between a section header and its first row of cards.
pub const SECTION_HEADER_GAP: f32 = 12.0;
/// Vertical gap (logical px) between wrapped rows inside a section.
pub const ROW_GAP: f32 = 20.0;
/// Vertical gap (logical px) between adjacent sections in unfiltered grid mode.
pub const SECTION_GAP: f32 = 28.0;
/// Inner padding (logical px) inside each uniform square cell around the aspect-fit preview.
pub const CELL_INNER_PAD: f32 = 10.0;
/// Logical height reserved for an empty active workspace placeholder strip in unfiltered mode.
pub const EMPTY_SECTION_PLACEHOLDER_HEIGHT: f32 = 56.0;

const OVERVIEW_BOTTOM_HUD_MARGIN: f32 = 44.0;
const OVERVIEW_EDGE_PADDING: f32 = 48.0;
const OVERVIEW_MAX_LABEL_WIDTH: f32 = 420.0;
const OVERVIEW_MIN_SCALE: f32 = 0.30;
const OVERVIEW_MAX_SCALE: f32 = 0.65;
const OVERVIEW_SELECTED_SCALE_BOOST: f32 = 1.04;
const OVERVIEW_UNSELECTED_OPACITY: f32 = 0.92;
const OVERVIEW_SELECTED_Z: i32 = 50;
const OVERVIEW_BASE_Z: i32 = 10;
const GHOST_ICON_LOGICAL_SIZE: f32 = 64.0;
/// Hard upper clamp on the number of ghost launcher cards displayed in filtered overview mode.
pub const MAX_GHOST_CARDS_HARD_CAP: usize = 8;

/// Identifies a selectable card inside the global `Mod+O` overview.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum OverviewItemId {
    /// An open compositor window (either on a regular workspace or in Stash).
    Window(WindowId),
    /// A ghost launcher card offering to launch a desktop application (`desktop_id`).
    GhostApp(String),
}

impl OverviewItemId {
    /// Returns the underlying [`WindowId`] if this item is an open window card.
    #[must_use]
    pub const fn window_id(&self) -> Option<WindowId> {
        match self {
            Self::Window(id) => Some(*id),
            Self::GhostApp(_) => None,
        }
    }

    /// Returns the desktop entry ID if this item is a ghost launcher card.
    #[must_use]
    pub fn ghost_app_id(&self) -> Option<&str> {
        match self {
            Self::Window(_) => None,
            Self::GhostApp(id) => Some(id.as_str()),
        }
    }
}

/// Identifies a labeled divider section in the unfiltered global `Mod+O` overview.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum OverviewSectionKind {
    /// A regular 1-based workspace (optionally annotated with its owning output name).
    Workspace {
        /// 1-based workspace identifier.
        workspace: u32,
        /// Owning monitor connector name when multiple outputs are connected.
        output_name: Option<String>,
        /// `true` when this workspace is the focused output's origin/active workspace.
        is_active: bool,
    },
    /// Hidden Stash section pinned at the bottom when non-empty.
    Stash,
}

/// 2D spatial navigation direction inside overview mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OverviewDirection {
    /// Move left in reading order / filtered row.
    Left,
    /// Move right in reading order / filtered row.
    Right,
    /// Move up one row in unfiltered grid mode (or left in filtered row mode).
    Up,
    /// Move down one row in unfiltered grid mode (or right in filtered row mode).
    Down,
}

/// Compact Start Menu application entry synced to the compositor for 0 ms ghost-card matching.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AppCatalogEntry {
    /// Canonical `.desktop` entry ID (e.g. `"org.gimp.GIMP"` or `"firefox"`).
    pub desktop_id: String,
    /// Localized display name (e.g. `"GNU Image Manipulation Program"` or `"Firefox"`).
    pub name: String,
    /// Optional generic application description (e.g. `"Web Browser"`).
    #[serde(default)]
    pub generic_name: String,
    /// Wayland `app_id` / `StartupWMClass` when known.
    #[serde(default)]
    pub app_id: String,
    /// Searchable `.desktop` keywords.
    #[serde(default)]
    pub keywords: Vec<String>,
    /// Basename of the `.desktop` executable (e.g. `"gimp"`, `"firefox"`).
    #[serde(default)]
    pub exec_basename: String,
    /// Icon theme name from `.desktop` `Icon=`.
    #[serde(default)]
    pub icon_name: String,
    /// Pre-resolved absolute path to PNG/SVG icon file when available.
    #[serde(default)]
    pub icon_path: Option<String>,
    /// Whether this application is pinned in the Start Menu.
    #[serde(default)]
    pub pinned: bool,
    /// Recency score (higher means more recently launched; `0` means unused).
    #[serde(default)]
    pub recent_rank: u32,
}

/// Pure visual layout of a single section divider header in content-space logical coordinates.
#[derive(Debug, Clone, PartialEq)]
pub struct OverviewSectionHeaderGeometry {
    /// Section identity (workspace or Stash).
    pub kind: OverviewSectionKind,
    /// Uppercase divider label (e.g. `"WORKSPACE 1"`, `"WORKSPACE 2 · DP-2"`, `"STASH"`).
    pub label: String,
    /// Optional compact accent badge (e.g. `Some("ACTIVE")` on `origin_workspace`).
    pub badge: Option<String>,
    /// Full-width header bounding rectangle in content-space logical coordinates.
    pub rect: Rect,
    /// `true` when this section currently has no windows (e.g. empty active workspace).
    pub is_empty_placeholder: bool,
}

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

/// Visual bounding boxes computed for a single uniform-square overview card (window or ghost app)
/// and its underneath label in content-space logical coordinates.
#[derive(Debug, Clone, PartialEq)]
pub struct OverviewCardGeometry {
    /// Card identity (open compositor window or ghost launcher app).
    pub item: OverviewItemId,
    /// Uniform `cell_size × cell_size` square card slot in content-space logical coordinates.
    pub cell_rect: Rect,
    /// Aspect-preserving centered preview rect inside `cell_rect` (or icon rect for ghost cards)
    /// in content-space logical coordinates.
    pub visual_rect: Rect,
    /// Aligned underneath label pill rect in content-space logical coordinates.
    pub label_rect: Rect,
    /// Index of the owning section (`0` in filtered single-row mode).
    pub section_idx: usize,
    /// Zero-based row index within the owning section (`0` in filtered single-row mode).
    pub row_in_section: usize,
    /// Zero-based column index within `row_in_section`.
    pub col_in_row: usize,
    /// Whether this card is the currently selected item.
    pub selected: bool,
    /// Whether the pointer is currently hovering over this card or its label.
    pub hovered: bool,
    /// Whether this card represents a stashed window.
    pub stashed: bool,
    /// Effective suspension state for stashed windows (`Active` for normal/ghost cards).
    pub suspend_state: StashSuspendState,
    /// Compact origin tag displayed on window cards in filtered row mode (e.g. `"WS 2"`,
    /// `"WS 2 · DP-2"`, `"STASH"`).
    pub origin_badge: Option<String>,
}

impl OverviewCardGeometry {
    /// Returns the managed [`WindowId`] if this card represents an open window, or `None` for
    /// ghost launcher cards.
    #[must_use]
    pub const fn window_id(&self) -> Option<WindowId> {
        self.item.window_id()
    }
}

/// Complete pure output of legacy [`compute_overview_poses`].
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

/// Snapshot of a single window across any workspace or Stash passed to
/// [`compute_global_overview_layout`].
#[derive(Debug, Clone, PartialEq)]
pub struct GlobalOverviewWindow {
    /// Managed window identifier.
    pub id: WindowId,
    /// 1-based workspace ID (origin workspace for stashed windows).
    pub workspace: u32,
    /// Optional owning monitor connector name (shown when `output_count > 1`).
    pub output_name: Option<String>,
    /// Preserved logical width (never resized during overview).
    pub width: f32,
    /// Preserved logical height (never resized during overview).
    pub height: f32,
    /// Window title (empty when unset).
    pub title: String,
    /// Wayland `app_id` or X11 `WM_CLASS` (empty when unset).
    pub app_id: String,
    /// Whether this window resides in the hidden Window Stash.
    pub stashed: bool,
    /// Effective suspension state mirrored from the host compositor.
    pub suspend_state: StashSuspendState,
}

/// Snapshot of a single workspace or Stash section passed to [`compute_global_overview_layout`].
#[derive(Debug, Clone, PartialEq)]
pub struct GlobalOverviewSectionInput {
    /// Section kind (`Workspace` or `Stash`).
    pub kind: OverviewSectionKind,
    /// Windows belonging to this section in canonical per-workspace / stash order.
    pub windows: Vec<GlobalOverviewWindow>,
}

/// Pure input to [`compute_global_overview_layout`].
#[derive(Debug, Clone, PartialEq)]
pub struct GlobalOverviewLayoutInput<'a> {
    /// Ordered sections: occupied workspaces + `origin_workspace` in ascending `1..N`,
    /// followed by `Stash` if non-empty.
    pub sections: Vec<GlobalOverviewSectionInput>,
    /// Synced Start Menu application catalog for ghost launcher cards.
    pub app_catalog: &'a [AppCatalogEntry],
    /// Current filter query (empty/whitespace = unfiltered grid; non-empty = centered filter row).
    pub filter_query: &'a str,
    /// Currently selected overview item (window or ghost app).
    pub selected: Option<&'a OverviewItemId>,
    /// Currently hovered overview item (window or ghost app).
    pub hovered: Option<&'a OverviewItemId>,
    /// Active output logical dimensions.
    pub output_size: Size,
    /// Reserved top strut inset in logical pixels (e.g. top status bar height).
    pub top_inset: i32,
    /// Number of connected independent outputs (controls multi-monitor tags like `· DP-2`).
    pub output_count: usize,
    /// 1-based origin workspace (used for initial vertical centering & ghost launch context).
    pub origin_workspace: u32,
    /// Current horizontal camera offset (used when `manual_pan == true` in filtered mode).
    pub camera_x: f32,
    /// Current vertical camera offset (used when `manual_scroll == true` in unfiltered mode).
    pub camera_y: f32,
    /// Whether the user manually panned horizontally in filtered mode.
    pub manual_pan: bool,
    /// Whether the user manually scrolled vertically in unfiltered mode.
    pub manual_scroll: bool,
    /// Preferred square cell side length in logical px (clamped to `160..=400`).
    pub cell_size: f32,
    /// Horizontal gap between adjacent square cards in logical px.
    pub card_gap: f32,
    /// Height of the per-card label pill beneath each square cell.
    pub label_height: f32,
    /// Vertical gap between a square cell bottom and its label pill.
    pub label_gap: f32,
    /// Maximum number of ghost launcher cards prepended when no strong window matches (`0..=8`).
    pub max_ghost_cards: usize,
}

/// Complete pure output of [`compute_global_overview_layout`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct GlobalOverviewLayout {
    /// Target [`WindowPose`] per visible window in content-space logical coordinates
    /// (preserving exact logical `(width, height)` for zero Wayland reflow).
    pub poses: BTreeMap<WindowId, WindowPose>,
    /// Uniform-square card and label geometries in visual reading order (content-space).
    pub cards: Vec<OverviewCardGeometry>,
    /// Labeled section divider headers in content-space (empty when a filter query is active).
    pub sections: Vec<OverviewSectionHeaderGeometry>,
    /// Ordered selectable items matching the layout (`Window` and/or `GhostApp`).
    pub filtered_items: Vec<OverviewItemId>,
    /// Target horizontal camera scroll offset (`0.0` in unfiltered mode).
    pub camera_x: f32,
    /// Target vertical camera scroll offset (`0.0` in filtered mode).
    pub camera_y: f32,
    /// Minimum allowed vertical camera scroll offset (centers first section).
    pub min_camera_y: f32,
    /// Maximum allowed vertical camera scroll offset (centers last section).
    pub max_camera_y: f32,
    /// Computed uniform square cell side length used for this layout.
    pub cell_size: f32,
    /// Number of columns per row in unfiltered grid mode.
    pub cols: usize,
}

impl GlobalOverviewLayout {
    /// Hit-tests all overview cards (square cell + label pill) against output-space point
    /// `(px, py)` using live overview scroll offset `(scroll_x, scroll_y)`.
    #[must_use]
    pub fn hit_test_card_or_label_scrolled(
        &self,
        scroll_x: f32,
        scroll_y: f32,
        px: f32,
        py: f32,
    ) -> Option<OverviewItemId> {
        hit_test_card_or_label_scrolled(&self.cards, scroll_x, scroll_y, px, py)
    }
}

/// State machine for the global `Mod+O` multi-workspace window overview.
#[derive(Debug, Clone, PartialEq)]
pub struct OverviewState {
    /// Whether overview mode is currently active.
    pub active: bool,
    /// 1-based workspace currently associated with overview focus/fallback.
    pub workspace: u32,
    /// Output that was focused before overview opened (restored on cancel and targeted by pull).
    pub origin_output: OutputId,
    /// 1-based workspace that was active before overview opened (restored on cancel).
    pub origin_workspace: u32,
    /// Window that had keyboard focus before overview opened (restored on cancel).
    pub origin_window: Option<WindowId>,
    /// Currently selected window card in overview (synced with [`Self::selected_item`]).
    pub selected: Option<WindowId>,
    /// Window card currently hovered by the pointer, if any (synced with [`Self::hovered_item`]).
    pub hovered: Option<WindowId>,
    /// Currently selected overview item (window or ghost app).
    pub selected_item: Option<OverviewItemId>,
    /// Currently pointer-hovered overview item (window or ghost app).
    pub hovered_item: Option<OverviewItemId>,
    /// Full canonical window order across all occupied workspaces + Stash.
    pub all_items: Vec<WindowId>,
    /// Filtered window IDs currently visible (synced with [`Self::filtered_items`]).
    pub items: Vec<WindowId>,
    /// Ordered selectable items currently visible (windows and/or ghost launcher apps).
    pub filtered_items: Vec<OverviewItemId>,
    /// Current user-typed fuzzy filter query.
    pub filter_query: String,
    /// Horizontal camera scroll offset in logical pixels (`0.0` in unfiltered vertical grid).
    pub camera_x: f32,
    /// Vertical camera scroll offset in logical pixels (`0.0` in filtered single centered row).
    pub camera_y: f32,
    /// When `true`, preserves manual horizontal panning rather than auto-centering `selected_item`.
    pub manual_pan: bool,
    /// When `true`, preserves manual vertical scroll rather than auto-centering the active section.
    pub manual_scroll: bool,
    /// Sticky column index preserved across vertical `Up`/`Down` and section-jump navigation.
    pub preferred_col: Option<usize>,
    /// Preferred uniform square cell side length (clamped to `160..=400`).
    pub cell_size: f32,
    /// Maximum number of ghost launcher cards prepended on weak/no window match (`0..=8`).
    pub max_ghost_cards: usize,
    /// Preferred base zoom factor (retained for legacy `compute_overview_poses` compatibility).
    pub zoom: f32,
    /// Horizontal spacing between adjacent cards in logical pixels.
    pub card_gap: f32,
    /// Height of the per-window label pill underneath each card in logical pixels.
    pub label_height: f32,
    /// Vertical gap between a card's bottom edge and its label pill in logical pixels.
    pub label_gap: f32,
    /// Latest computed labeled section divider headers in content-space (empty while filtering).
    pub sections: Vec<OverviewSectionHeaderGeometry>,
    /// Latest computed card and label geometries in content-space (for rendering & hit-testing).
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
            selected_item: None,
            hovered_item: None,
            all_items: Vec::new(),
            items: Vec::new(),
            filtered_items: Vec::new(),
            filter_query: String::new(),
            camera_x: 0.0,
            camera_y: 0.0,
            manual_pan: false,
            manual_scroll: false,
            preferred_col: None,
            cell_size: DEFAULT_OVERVIEW_CELL_SIZE,
            max_ghost_cards: DEFAULT_MAX_GHOST_CARDS,
            zoom: DEFAULT_OVERVIEW_ZOOM,
            card_gap: DEFAULT_OVERVIEW_CARD_GAP,
            label_height: DEFAULT_OVERVIEW_LABEL_HEIGHT,
            label_gap: DEFAULT_OVERVIEW_LABEL_GAP,
            sections: Vec::new(),
            cards: Vec::new(),
        }
    }
}

impl OverviewState {
    /// Returns `true` when a non-empty filter query is active (single centered horizontal row).
    #[must_use]
    pub fn is_filtered(&self) -> bool {
        !self.filter_query.trim().is_empty()
    }

    /// Synchronizes legacy window-only fields (`selected`, `hovered`, `items`) from the unified
    /// [`OverviewItemId`] fields (`selected_item`, `hovered_item`, `filtered_items`).
    pub(crate) fn sync_window_mirrors(&mut self) {
        self.selected = self
            .selected_item
            .as_ref()
            .and_then(OverviewItemId::window_id);
        self.hovered = self
            .hovered_item
            .as_ref()
            .and_then(OverviewItemId::window_id);
        self.items = self
            .filtered_items
            .iter()
            .filter_map(OverviewItemId::window_id)
            .collect();
    }

    /// Hit-tests the most recently computed overview cards (square cell + label) against
    /// output-space `(px, py)` at live overview scroll offset `(scroll_x, scroll_y)`.
    #[must_use]
    pub fn hit_test_item_scrolled(
        &self,
        scroll_x: f32,
        scroll_y: f32,
        px: f32,
        py: f32,
    ) -> Option<OverviewItemId> {
        hit_test_card_or_label_scrolled(&self.cards, scroll_x, scroll_y, px, py)
    }

    /// Hit-tests the most recently computed overview window cards and underneath labels against
    /// `(px, py)` at scroll `(camera_x, camera_y)`.
    #[must_use]
    pub fn hit_test_card_or_label(&self, px: f32, py: f32) -> Option<WindowId> {
        hit_test_card_or_label_scrolled(&self.cards, self.camera_x, self.camera_y, px, py)
            .and_then(|item| item.window_id())
    }
}

/// Hit-tests a slice of [`OverviewCardGeometry`] entries (uniform square `cell_rect`, preview
/// `visual_rect`, and underneath `label_rect`) against output-space point `(px, py)` after
/// applying live overview scroll offset `(scroll_x, scroll_y)`.
#[must_use]
pub fn hit_test_card_or_label_scrolled(
    cards: &[OverviewCardGeometry],
    scroll_x: f32,
    scroll_y: f32,
    px: f32,
    py: f32,
) -> Option<OverviewItemId> {
    if !scroll_x.is_finite() || !scroll_y.is_finite() || !px.is_finite() || !py.is_finite() {
        return None;
    }
    let cx = px + scroll_x;
    let cy = py + scroll_y;

    let contains = |card: &OverviewCardGeometry| {
        card.cell_rect.contains(cx, cy)
            || card.visual_rect.contains(cx, cy)
            || card.label_rect.contains(cx, cy)
    };

    // Check selected card first since it renders with elevated z-index (`50`).
    for card in cards {
        if card.selected && contains(card) {
            return Some(card.item.clone());
        }
    }
    // Check remaining cards front-to-back (higher index has higher z-index).
    for card in cards.iter().rev() {
        if !card.selected && contains(card) {
            return Some(card.item.clone());
        }
    }
    None
}

/// Hit-tests a slice of [`OverviewCardGeometry`] entries against `(px, py)` at zero scroll offset,
/// returning the hit [`WindowId`] (ignoring ghost cards).
#[must_use]
pub fn hit_test_card_or_label(
    cards: &[OverviewCardGeometry],
    px: f32,
    py: f32,
) -> Option<WindowId> {
    hit_test_card_or_label_scrolled(cards, 0.0, 0.0, px, py).and_then(|item| item.window_id())
}

/// Replaces common `app_id` and title delimiters (`.`, `-`, `_`, `/`) with ASCII spaces so
/// queries like `"code oss"` or `"firefox"` match `"code-oss"` and `"org.mozilla.firefox"`.
fn normalize_delimiters(text: &str) -> String {
    text.chars()
        .map(|ch| match ch {
            '.' | '-' | '_' | '/' => ' ',
            other => other,
        })
        .collect()
}

fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn app_id_leaf(app_id: &str) -> &str {
    app_id.rsplit(['.', '/']).next().unwrap_or(app_id)
}

fn score_subsequence_positions(needle: &[char], hay: &[char], positions: &[usize]) -> i32 {
    let n = needle.len();
    let first_pos = positions[0];
    let last_pos = positions[n - 1];

    let mut gaps: usize = 0;
    let mut max_gap: usize = 0;
    let mut consecutive: usize = 0;
    let mut boundary_hits: usize = 0;

    for (idx, &pos) in positions.iter().enumerate() {
        if idx > 0 {
            let gap = pos.saturating_sub(positions[idx - 1] + 1);
            gaps = gaps.saturating_add(gap);
            max_gap = max_gap.max(gap);
            if gap == 0 {
                consecutive += 1;
            }
        }
        let is_boundary = pos == 0 || hay.get(pos - 1).is_some_and(|c| !c.is_alphanumeric());
        if is_boundary {
            boundary_hits += 1;
        }
    }

    let crossed_punctuation = hay[first_pos..=last_pos]
        .iter()
        .any(|c| !c.is_alphanumeric() && !c.is_whitespace());
    let crossed_multi_space = hay[first_pos..=last_pos]
        .windows(2)
        .any(|w| w[0].is_whitespace() && w[1].is_whitespace());

    let mut score: i32 = 310;
    score += (i32::try_from(consecutive).unwrap_or(10) * 35).min(140);
    score += (i32::try_from(boundary_hits).unwrap_or(10) * 35).min(105);
    if first_pos == 0 {
        score += 25;
    }
    // Tight word-initial acronym bonus (e.g. "vsc" -> "Visual Studio Code") when every matched
    // character lands cleanly on a word boundary without spanning across title separators.
    if boundary_hits == n
        && gaps <= 12
        && max_gap <= 6
        && !crossed_punctuation
        && !crossed_multi_space
    {
        score += 45;
    }
    score -= (i32::try_from(first_pos).unwrap_or(32) * 4).min(60);
    score -= (i32::try_from(gaps).unwrap_or(64) * 7).min(180);
    score -= (i32::try_from(max_gap).unwrap_or(64) * 5).min(80);
    score -= i32::try_from(hay.len().saturating_sub(n))
        .unwrap_or(64)
        .min(40);

    score.clamp(100, 450)
}

/// Computes a higher-is-better fuzzy subsequence score in `100..=450` when every non-whitespace
/// character of `query` appears in order inside `candidate` (case-insensitive).
///
/// Requires at least `2` non-whitespace characters in `query` to avoid 1-letter fuzzy noise.
/// Rewards consecutive runs, word-boundary hits, and early starts while penalizing wide gaps.
#[must_use]
pub fn fuzzy_subsequence_score(query: &str, candidate: &str) -> Option<i32> {
    let needle: Vec<char> = query
        .to_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    if needle.len() < 2 {
        return None;
    }
    let hay: Vec<char> = candidate.to_lowercase().chars().collect();
    if hay.len() < needle.len() {
        return None;
    }

    // Strategy 1: greedy left-to-right subsequence match (favors tight consecutive runs).
    let mut greedy_pos = Vec::with_capacity(needle.len());
    let mut ni = 0usize;
    for (hi, &ch) in hay.iter().enumerate() {
        if ni < needle.len() && ch == needle[ni] {
            greedy_pos.push(hi);
            ni += 1;
        }
    }
    if greedy_pos.len() != needle.len() {
        return None;
    }
    let mut best = score_subsequence_positions(&needle, &hay, &greedy_pos);

    // Strategy 2: word-boundary-preferred subsequence match (recognizes acronyms such as
    // "vsc" -> "Visual Studio Code" even when an interior character appears earlier).
    let mut boundary_pos = Vec::with_capacity(needle.len());
    let mut cursor = 0usize;
    let mut boundary_ok = true;
    for &target_ch in &needle {
        let mut found_boundary = None;
        let mut found_any = None;
        for (hi, &ch) in hay.iter().enumerate().skip(cursor) {
            if ch == target_ch {
                if found_any.is_none() {
                    found_any = Some(hi);
                }
                let is_boundary = hi == 0 || hay.get(hi - 1).is_some_and(|c| !c.is_alphanumeric());
                if is_boundary {
                    found_boundary = Some(hi);
                    break;
                }
            }
        }
        if let Some(pos) = found_boundary.or(found_any) {
            boundary_pos.push(pos);
            cursor = pos + 1;
        } else {
            boundary_ok = false;
            break;
        }
    }
    if boundary_ok && boundary_pos.len() == needle.len() {
        best = best.max(score_subsequence_positions(&needle, &hay, &boundary_pos));
    }

    Some(best)
}

struct NormalizedField {
    raw: String,
    delim: String,
    delim_collapsed: String,
    char_len: usize,
    is_primary: bool,
    is_lead_primary: bool,
}

impl NormalizedField {
    fn from_raw(text: &str, is_primary: bool, is_lead_primary: bool) -> Option<Self> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return None;
        }
        let raw = trimmed.to_lowercase();
        let delim = normalize_delimiters(&raw);
        let delim_collapsed = collapse_whitespace(&delim);
        let char_len = raw.chars().count().max(1);
        Some(Self {
            raw,
            delim,
            delim_collapsed,
            char_len,
            is_primary,
            is_lead_primary,
        })
    }
}

/// Multi-tier fuzzy scorer across a candidate's primary and secondary searchable fields.
///
/// Returns a score in `100..=1000` (higher is better), or `None` when the candidate does not match:
/// - **Exact (`1000`):** Exact match on a primary field (or delimiter-normalized primary field).
/// - **Prefix (`850..=950`):** Field starts with query (bonus for compact length ratio & primary).
/// - **Word-Prefix (`700..=840`):** Every query token is a prefix of a word across fields.
/// - **Substring (`500..=690`):** Every query token appears as a contiguous substring across fields.
/// - **Fuzzy Subsequence (`100..=450`):** Ordered non-whitespace char subsequence (`>= 2` chars).
#[must_use]
pub fn score_fuzzy_candidate(
    query: &str,
    primary_fields: &[&str],
    secondary_fields: &[&str],
) -> Option<i32> {
    let q_lower = query.trim().to_lowercase();
    let tokens: Vec<&str> = q_lower.split_whitespace().collect();
    if tokens.is_empty() {
        return None;
    }
    let collapsed_q = tokens.join(" ");
    let q_char_len = collapsed_q.chars().count().max(1);

    let mut fields = Vec::with_capacity(primary_fields.len() + secondary_fields.len());
    for (idx, &f) in primary_fields.iter().enumerate() {
        if let Some(nf) = NormalizedField::from_raw(f, true, idx == 0) {
            fields.push(nf);
        }
    }
    for &f in secondary_fields {
        if let Some(nf) = NormalizedField::from_raw(f, false, false) {
            fields.push(nf);
        }
    }
    if fields.is_empty() {
        return None;
    }

    // Tier 1: Exact match (1000 on primary fields).
    for f in fields.iter().filter(|f| f.is_primary) {
        if f.raw == q_lower
            || f.raw == collapsed_q
            || (!f.delim_collapsed.is_empty() && f.delim_collapsed == collapsed_q)
        {
            return Some(1000);
        }
    }

    // Tier 2: Prefix match (850..=950).
    let mut best_prefix: Option<i32> = None;
    for f in &fields {
        let is_secondary_exact = !f.is_primary
            && (f.raw == q_lower
                || f.raw == collapsed_q
                || (!f.delim_collapsed.is_empty() && f.delim_collapsed == collapsed_q));
        let matches_prefix = is_secondary_exact
            || f.raw.starts_with(&q_lower)
            || f.raw.starts_with(&collapsed_q)
            || f.delim_collapsed.starts_with(&collapsed_q);
        if matches_prefix {
            let ratio = (q_char_len as f32 / f.char_len as f32).clamp(0.0, 1.0);
            let score = if f.is_primary {
                let lead_bonus = if !f.is_lead_primary { 10 } else { 0 };
                (880 + (ratio * 60.0).round() as i32 + lead_bonus).clamp(850, 950)
            } else if is_secondary_exact {
                900
            } else {
                (850 + (ratio * 40.0).round() as i32).clamp(850, 895)
            };
            best_prefix = Some(best_prefix.map_or(score, |prev| prev.max(score)));
        }
    }
    if let Some(score) = best_prefix {
        return Some(score);
    }

    // Tier 3: Word-Prefix across all tokens (700..=840).
    let token_word_prefix = |tok: &str, f: &NormalizedField| {
        f.raw.split_whitespace().any(|w| w.starts_with(tok))
            || f.delim.split_whitespace().any(|w| w.starts_with(tok))
    };
    let all_word_prefix = tokens
        .iter()
        .all(|tok| fields.iter().any(|f| token_word_prefix(tok, f)));
    if all_word_prefix {
        let all_in_primary = tokens.iter().all(|tok| {
            fields
                .iter()
                .any(|f| f.is_primary && token_word_prefix(tok, f))
        });
        let all_in_lead = tokens.iter().all(|tok| {
            fields
                .iter()
                .any(|f| f.is_lead_primary && token_word_prefix(tok, f))
        });
        let shortest_primary = fields
            .iter()
            .filter(|f| f.is_primary && tokens.iter().any(|tok| token_word_prefix(tok, f)))
            .map(|f| f.char_len)
            .min()
            .unwrap_or(q_char_len);
        let ratio = (q_char_len as f32 / shortest_primary.max(1) as f32).clamp(0.0, 1.0);
        let mut score = 700;
        if all_in_primary {
            score += 75;
        } else {
            score += 20;
        }
        if all_in_lead {
            score += 30;
        }
        score += (ratio * 35.0).round() as i32;
        return Some(score.clamp(700, 840));
    }

    // Tier 4: Substring across all tokens (500..=690).
    let token_substr_pos = |tok: &str, f: &NormalizedField| -> Option<usize> {
        let p_raw = f.raw.find(tok);
        let p_delim = f.delim.find(tok);
        match (p_raw, p_delim) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    };
    let all_substr = tokens
        .iter()
        .all(|tok| fields.iter().any(|f| token_substr_pos(tok, f).is_some()));
    if all_substr {
        let all_in_lead = tokens.iter().all(|tok| {
            fields
                .iter()
                .any(|f| f.is_lead_primary && token_substr_pos(tok, f).is_some())
        });
        let any_in_lead = tokens.iter().any(|tok| {
            fields
                .iter()
                .any(|f| f.is_lead_primary && token_substr_pos(tok, f).is_some())
        });
        let all_in_primary = tokens.iter().all(|tok| {
            fields
                .iter()
                .any(|f| f.is_primary && token_substr_pos(tok, f).is_some())
        });

        let earliest_pos = tokens
            .iter()
            .filter_map(|tok| {
                fields
                    .iter()
                    .filter(|f| !all_in_primary || f.is_primary)
                    .filter_map(|f| token_substr_pos(tok, f))
                    .min()
            })
            .min()
            .unwrap_or(0);
        let pos_bonus = (40_i32 - i32::try_from(earliest_pos).unwrap_or(40)).clamp(0, 40);

        let base = if all_in_lead {
            630
        } else if any_in_lead && all_in_primary {
            590
        } else if all_in_primary {
            540
        } else {
            500
        };
        return Some((base + pos_bonus).clamp(500, 690));
    }

    // Tier 5: Fuzzy Subsequence (100..=450, requiring >= 2 non-whitespace chars).
    let mut best_fuzzy: Option<i32> = None;
    for f in &fields {
        let field_best = fuzzy_subsequence_score(&q_lower, &f.raw)
            .into_iter()
            .chain(fuzzy_subsequence_score(&q_lower, &f.delim))
            .max();
        if let Some(raw_score) = field_best {
            let adjusted = if f.is_primary {
                raw_score
            } else {
                (raw_score - 25).clamp(100, 450)
            };
            best_fuzzy = Some(best_fuzzy.map_or(adjusted, |prev| prev.max(adjusted)));
        }
    }

    best_fuzzy
}

/// Scores an open window `(title, app_id)` against `query` using the unified multi-tier fuzzy
/// scorer. Returns `None` when `query` is empty/whitespace or does not match.
#[must_use]
pub fn score_overview_window_fuzzy(query: &str, title: &str, app_id: &str) -> Option<i32> {
    let leaf = app_id_leaf(app_id);
    score_fuzzy_candidate(query, &[title, leaf, app_id], &[])
}

/// Scores a desktop [`AppCatalogEntry`] against `query` using the unified multi-tier fuzzy scorer.
#[must_use]
pub fn score_app_catalog_entry(query: &str, entry: &AppCatalogEntry) -> Option<i32> {
    let leaf = app_id_leaf(&entry.app_id);
    let primary = [
        entry.name.as_str(),
        leaf,
        entry.app_id.as_str(),
        entry.exec_basename.as_str(),
    ];
    let mut secondary: Vec<&str> = Vec::with_capacity(1 + entry.keywords.len());
    if !entry.generic_name.is_empty() {
        secondary.push(entry.generic_name.as_str());
    }
    for kw in &entry.keywords {
        if !kw.is_empty() {
            secondary.push(kw.as_str());
        }
    }
    score_fuzzy_candidate(query, &primary, &secondary)
}

/// Returns `true` if a window with `(title, app_id)` matches `query` (an empty or whitespace-only
/// `query` matches every window).
#[must_use]
pub fn match_overview_window(query: &str, title: &str, app_id: &str) -> bool {
    if query.trim().is_empty() {
        return true;
    }
    score_overview_window_fuzzy(query, title, app_id).is_some()
}

/// Filters `all_items` against `query` using per-window `(title, app_id)` metadata, preserving
/// canonical `all_items` order and updating selection/hover deterministically.
///
/// Retained for legacy compatibility; global overview uses [`compute_global_overview_layout`].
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
    if query.trim().is_empty() {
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
    let mut best_match: Option<(WindowId, i32)> = None;

    for &id in all_items {
        let (title, app_id) = metadata(id).unwrap_or(("", ""));
        if let Some(score) = score_overview_window_fuzzy(query, title, app_id) {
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

fn sanitize_non_neg(v: f32, fallback: f32) -> f32 {
    if v.is_finite() {
        v.max(0.0)
    } else {
        fallback.max(0.0)
    }
}

fn sanitize_dim(v: f32, fallback: f32) -> f32 {
    if v.is_finite() && v > 0.0 {
        v.max(1.0)
    } else {
        fallback.max(1.0)
    }
}

fn solve_square_window_pose(
    win_w: f32,
    win_h: f32,
    cell_rect: Rect,
    selected: bool,
    card_idx: usize,
) -> (Rect, WindowPose) {
    let w = sanitize_dim(win_w, 1.0);
    let h = sanitize_dim(win_h, 1.0);
    let cell_size = sanitize_dim(cell_rect.width, DEFAULT_OVERVIEW_CELL_SIZE);
    let inner = (cell_size - 2.0 * CELL_INNER_PAD).max(1.0);
    let base_scale = (inner / w).min(inner / h).min(1.0);
    let max_fit_scale = ((cell_size - 4.0).max(1.0) / w.max(h)).min(1.0);
    let scale = if selected {
        (base_scale * OVERVIEW_SELECTED_SCALE_BOOST).min(max_fit_scale)
    } else {
        base_scale
    };
    let vis_w = (w * scale).max(1.0);
    let vis_h = (h * scale).max(1.0);
    let vis_x = cell_rect.x + (cell_size - vis_w) * 0.5;
    let vis_y = cell_rect.y + (cell_size - vis_h) * 0.5;

    // Solve center-anchored `WindowPose` preserving exact logical `(w, h)` for zero client reflow.
    let rect_x = vis_x - (w - vis_w) * 0.5;
    let rect_y = vis_y - (h - vis_h) * 0.5;

    let idx_i32 = i32::try_from(card_idx).unwrap_or(0);
    let z_index = if selected {
        OVERVIEW_SELECTED_Z
    } else {
        OVERVIEW_BASE_Z.saturating_add(idx_i32)
    };
    let opacity = if selected {
        1.0
    } else {
        OVERVIEW_UNSELECTED_OPACITY
    };

    let pose = WindowPose {
        rect: Rect::new(rect_x, rect_y, w, h),
        scale,
        anchor: Anchor { x: 0.5, y: 0.5 },
        rotation: 0.0,
        z_index,
        opacity,
        decorations: DecorationStyle::TilingBorder,
        hidden: false,
        hover_focusable: false,
        tab_strip: None,
    };

    (Rect::new(vis_x, vis_y, vis_w, vis_h), pose)
}

fn compute_grid_cell_metrics(
    out_w: f32,
    target_cell_pref: f32,
    card_gap: f32,
) -> (f32, f32, usize, f32) {
    let raw_avail_w = (out_w - 2.0 * OVERVIEW_SIDE_MARGIN).max(1.0);
    let avail_w = if raw_avail_w >= 320.0 {
        raw_avail_w.min(OVERVIEW_MAX_CONTAINER_WIDTH)
    } else {
        raw_avail_w
    };
    let container_x = (out_w - avail_w) * 0.5;

    let target_cell = if target_cell_pref.is_finite() {
        target_cell_pref.clamp(MIN_OVERVIEW_CELL_SIZE, MAX_OVERVIEW_CELL_SIZE)
    } else {
        DEFAULT_OVERVIEW_CELL_SIZE
    };
    let gap = sanitize_non_neg(card_gap, DEFAULT_OVERVIEW_CARD_GAP);
    let cols = ((avail_w + gap) / (target_cell + gap)).floor().max(1.0) as usize;
    let cell_size = ((avail_w - (cols.saturating_sub(1) as f32) * gap) / (cols as f32))
        .clamp(1.0, MAX_OVERVIEW_CELL_SIZE);

    (avail_w, container_x, cols, cell_size)
}

fn origin_badge_for_window(win: &GlobalOverviewWindow, output_count: usize) -> String {
    if win.stashed {
        "STASH".to_owned()
    } else if output_count > 1
        && let Some(ref name) = win.output_name
        && !name.is_empty()
    {
        format!("WS {} · {name}", win.workspace)
    } else {
        format!("WS {}", win.workspace)
    }
}

/// Ranks matching overview items (ghost apps + open windows) for a non-empty filter query.
///
/// When `filter_query.trim().is_empty()`, returns all windows across `sections` in canonical
/// section order. Otherwise returns up to `max_ghost_cards` strong matching desktop apps first
/// (iff `best_window_score < GOOD_WINDOW_MATCH_THRESHOLD`), followed by matched windows sorted by
/// `(score DESC, is_stash ASC, workspace ASC, canonical_order ASC)`.
#[must_use]
pub fn rank_global_overview_items(
    sections: &[GlobalOverviewSectionInput],
    app_catalog: &[AppCatalogEntry],
    filter_query: &str,
    max_ghost_cards: usize,
) -> Vec<OverviewItemId> {
    let trimmed = filter_query.trim();
    if trimmed.is_empty() {
        let mut out = Vec::new();
        for sec in sections {
            for win in &sec.windows {
                out.push(OverviewItemId::Window(win.id));
            }
        }
        return out;
    }

    struct ScoredWindow<'a> {
        win: &'a GlobalOverviewWindow,
        score: i32,
        canonical_order: usize,
    }

    let mut matched_windows = Vec::new();
    let mut canonical_order = 0usize;
    for sec in sections {
        for win in &sec.windows {
            if let Some(score) = score_overview_window_fuzzy(trimmed, &win.title, &win.app_id) {
                matched_windows.push(ScoredWindow {
                    win,
                    score,
                    canonical_order,
                });
            }
            canonical_order += 1;
        }
    }

    matched_windows.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| a.win.stashed.cmp(&b.win.stashed))
            .then_with(|| a.win.workspace.cmp(&b.win.workspace))
            .then_with(|| a.canonical_order.cmp(&b.canonical_order))
    });

    let best_window_score = matched_windows.first().map_or(0, |m| m.score);
    let max_ghosts = max_ghost_cards.min(MAX_GHOST_CARDS_HARD_CAP);
    let mut matched_apps: Vec<(&AppCatalogEntry, i32)> =
        if max_ghosts > 0 && best_window_score < GOOD_WINDOW_MATCH_THRESHOLD {
            app_catalog
                .iter()
                .filter_map(|app| {
                    let score = score_app_catalog_entry(trimmed, app)?;
                    (score >= GOOD_APP_MATCH_THRESHOLD).then_some((app, score))
                })
                .collect()
        } else {
            Vec::new()
        };

    matched_apps.sort_by(|(a_app, a_score), (b_app, b_score)| {
        b_score
            .cmp(a_score)
            .then_with(|| b_app.pinned.cmp(&a_app.pinned))
            .then_with(|| b_app.recent_rank.cmp(&a_app.recent_rank))
            .then_with(|| a_app.name.to_lowercase().cmp(&b_app.name.to_lowercase()))
            .then_with(|| a_app.desktop_id.cmp(&b_app.desktop_id))
    });

    // Deduplicate by `desktop_id` keeping the highest-ranked entry before enforcing `max_ghosts`.
    let mut seen_desktop_ids = std::collections::BTreeSet::new();
    let mut deduped_apps = Vec::with_capacity(max_ghosts);
    for (app, _) in matched_apps {
        if app.desktop_id.is_empty() || !seen_desktop_ids.insert(app.desktop_id.as_str()) {
            continue;
        }
        deduped_apps.push(app);
        if deduped_apps.len() >= max_ghosts {
            break;
        }
    }

    let mut out = Vec::with_capacity(deduped_apps.len() + matched_windows.len());
    for app in deduped_apps {
        out.push(OverviewItemId::GhostApp(app.desktop_id.clone()));
    }
    for m in matched_windows {
        out.push(OverviewItemId::Window(m.win.id));
    }
    out
}

/// Computes the global multi-workspace uniform-square wrapping overview grid (unfiltered mode)
/// or single vertically centered fuzzy-ranked horizontal row with optional ghost launcher cards
/// (filtered mode).
///
/// All card, header, and window pose coordinates are returned in **content space**; live scroll
/// offset `(-scroll_x, -scroll_y)` is applied centrally by [`crate::SpringReconciler`].
#[must_use]
pub fn compute_global_overview_layout(
    input: &GlobalOverviewLayoutInput<'_>,
) -> GlobalOverviewLayout {
    let out_w = input.output_size.width.max(1) as f32;
    let out_h = input.output_size.height.max(1) as f32;
    let top_inset_f = input.top_inset.max(0) as f32;
    let fallback_win_w = (out_w * 0.5).max(1.0);
    let fallback_win_h = (out_h - top_inset_f).max(1.0);
    let card_gap = sanitize_non_neg(input.card_gap, DEFAULT_OVERVIEW_CARD_GAP);
    let label_height = sanitize_non_neg(input.label_height, DEFAULT_OVERVIEW_LABEL_HEIGHT);
    let label_gap = sanitize_non_neg(input.label_gap, DEFAULT_OVERVIEW_LABEL_GAP);
    let row_block_h = label_gap + label_height;

    let (avail_w, container_x, cols, cell_size) =
        compute_grid_cell_metrics(out_w, input.cell_size, card_gap);
    let total_row_h = cell_size + row_block_h;

    let trimmed_query = input.filter_query.trim();
    if trimmed_query.is_empty() {
        // ── Unfiltered mode: ascending workspaces 1..N + STASH vertical wrapping grid ──
        let avail_top = top_inset_f + OVERVIEW_TOP_MARGIN;
        let avail_h = (out_h - OVERVIEW_BOTTOM_MARGIN - avail_top).max(1.0);
        let viewport_mid_y = avail_top + avail_h * 0.5;

        struct SectionSpan {
            top: f32,
            bottom: f32,
            first_row_mid_y: f32,
            last_row_mid_y: f32,
            is_origin_workspace: bool,
        }

        let mut poses = BTreeMap::new();
        let mut cards = Vec::new();
        let mut sections = Vec::with_capacity(input.sections.len());
        let mut filtered_items = Vec::new();
        let mut spans = Vec::with_capacity(input.sections.len());

        let mut cursor_y = 0.0_f32;
        let mut selected_card_idx: Option<usize> = None;

        for (section_idx, sec) in input.sections.iter().enumerate() {
            let section_top = cursor_y;
            let (label, badge, is_origin_workspace) = match &sec.kind {
                OverviewSectionKind::Workspace {
                    workspace,
                    output_name,
                    is_active,
                } => {
                    let lbl = if input.output_count > 1
                        && let Some(name) = output_name
                        && !name.is_empty()
                    {
                        format!("WORKSPACE {workspace} · {name}")
                    } else {
                        format!("WORKSPACE {workspace}")
                    };
                    let bdg = if *is_active {
                        Some("ACTIVE".to_owned())
                    } else {
                        None
                    };
                    (lbl, bdg, *is_active || *workspace == input.origin_workspace)
                }
                OverviewSectionKind::Stash => ("STASH".to_owned(), None, false),
            };

            let is_empty = sec.windows.is_empty();
            sections.push(OverviewSectionHeaderGeometry {
                kind: sec.kind.clone(),
                label,
                badge,
                rect: Rect::new(container_x, cursor_y, avail_w, SECTION_HEADER_HEIGHT),
                is_empty_placeholder: is_empty,
            });

            cursor_y += SECTION_HEADER_HEIGHT + SECTION_HEADER_GAP;

            let (first_row_mid_y, last_row_mid_y) = if is_empty {
                let mid = cursor_y + EMPTY_SECTION_PLACEHOLDER_HEIGHT * 0.5;
                cursor_y += EMPTY_SECTION_PLACEHOLDER_HEIGHT;
                (mid, mid)
            } else {
                let rows_top = cursor_y;
                let num_rows = sec.windows.len().div_ceil(cols);
                for (i, win) in sec.windows.iter().enumerate() {
                    let row_in_section = i / cols;
                    let col_in_row = i % cols;
                    let cell_x = container_x + (col_in_row as f32) * (cell_size + card_gap);
                    let cell_y = rows_top + (row_in_section as f32) * (total_row_h + ROW_GAP);
                    let cell_rect = Rect::new(cell_x, cell_y, cell_size, cell_size);
                    let item = OverviewItemId::Window(win.id);
                    let selected = input.selected == Some(&item);
                    let hovered = input.hovered == Some(&item);
                    let card_idx = cards.len();
                    if selected {
                        selected_card_idx = Some(card_idx);
                    }
                    let (visual_rect, pose) = solve_square_window_pose(
                        sanitize_dim(win.width, fallback_win_w),
                        sanitize_dim(win.height, fallback_win_h),
                        cell_rect,
                        selected,
                        card_idx,
                    );
                    let label_rect = Rect::new(
                        cell_x,
                        cell_y + cell_size + label_gap,
                        cell_size,
                        label_height,
                    );

                    poses.insert(win.id, pose);
                    cards.push(OverviewCardGeometry {
                        item: item.clone(),
                        cell_rect,
                        visual_rect,
                        label_rect,
                        section_idx,
                        row_in_section,
                        col_in_row,
                        selected,
                        hovered,
                        stashed: win.stashed,
                        suspend_state: win.suspend_state,
                        origin_badge: None,
                    });
                    filtered_items.push(item);
                }

                let first_mid = rows_top + total_row_h * 0.5;
                let last_mid = rows_top
                    + ((num_rows.saturating_sub(1)) as f32) * (total_row_h + ROW_GAP)
                    + total_row_h * 0.5;
                cursor_y = rows_top
                    + (num_rows as f32) * total_row_h
                    + (num_rows.saturating_sub(1) as f32) * ROW_GAP;
                (first_mid, last_mid)
            };

            let section_bottom = cursor_y;
            spans.push(SectionSpan {
                top: section_top,
                bottom: section_bottom,
                first_row_mid_y,
                last_row_mid_y,
                is_origin_workspace,
            });

            if section_idx + 1 < input.sections.len() {
                cursor_y += SECTION_GAP;
            }
        }

        // Compute symmetric vertical centering overscroll bounds `[min_camera_y, max_camera_y]`.
        let (camera_y, min_camera_y, max_camera_y) = if spans.is_empty() {
            (0.0, 0.0, 0.0)
        } else {
            let first = &spans[0];
            let first_h = first.bottom - first.top;
            let min_cam = if first_h <= avail_h {
                (first.top + first.bottom) * 0.5 - viewport_mid_y
            } else {
                (first.first_row_mid_y - viewport_mid_y).min(first.top - avail_top)
            };

            let last = &spans[spans.len() - 1];
            let last_h = last.bottom - last.top;
            let max_cam = if last_h <= avail_h {
                (last.top + last.bottom) * 0.5 - viewport_mid_y
            } else {
                (last.last_row_mid_y - viewport_mid_y).max(last.bottom - (avail_top + avail_h))
            }
            .max(min_cam);

            let cam_y = if input.manual_scroll && input.camera_y.is_finite() {
                input.camera_y.clamp(min_cam, max_cam)
            } else {
                let focus_sec_idx = selected_card_idx
                    .map(|idx| cards[idx].section_idx)
                    .or_else(|| spans.iter().position(|s| s.is_origin_workspace))
                    .unwrap_or(0);
                let span = &spans[focus_sec_idx];
                let sec_h = span.bottom - span.top;
                let target = if sec_h <= avail_h {
                    (span.top + span.bottom) * 0.5 - viewport_mid_y
                } else if let Some(sel_idx) = selected_card_idx
                    && cards[sel_idx].section_idx == focus_sec_idx
                {
                    let row_mid_y = cards[sel_idx].cell_rect.y + total_row_h * 0.5;
                    row_mid_y - viewport_mid_y
                } else {
                    span.first_row_mid_y - viewport_mid_y
                };
                target.clamp(min_cam, max_cam)
            };
            (cam_y, min_cam, max_cam)
        };

        return GlobalOverviewLayout {
            poses,
            cards,
            sections,
            filtered_items,
            camera_x: 0.0,
            camera_y,
            min_camera_y,
            max_camera_y,
            cell_size,
            cols,
        };
    }

    // ── Filtered mode: single vertically centered horizontal row (no section dividers) ──
    let ranked = rank_global_overview_items(
        &input.sections,
        input.app_catalog,
        trimmed_query,
        input.max_ghost_cards,
    );
    let mut win_lookup: BTreeMap<WindowId, &GlobalOverviewWindow> = BTreeMap::new();
    for sec in &input.sections {
        for win in &sec.windows {
            win_lookup.insert(win.id, win);
        }
    }

    let avail_top = top_inset_f + OVERVIEW_FILTER_HUD_INSET + OVERVIEW_TOP_MARGIN;
    let avail_h = (out_h - OVERVIEW_BOTTOM_MARGIN - avail_top).max(1.0);
    let row_top = avail_top + ((avail_h - total_row_h) * 0.5).max(0.0);

    let mut poses = BTreeMap::new();
    let mut cards = Vec::with_capacity(ranked.len());
    let mut filtered_items = Vec::with_capacity(ranked.len());
    let mut selected_center_x: Option<f32> = None;

    for (col_idx, item) in ranked.into_iter().enumerate() {
        let cell_x = (col_idx as f32) * (cell_size + card_gap);
        let cell_y = row_top;
        let cell_rect = Rect::new(cell_x, cell_y, cell_size, cell_size);
        let label_rect = Rect::new(
            cell_x,
            cell_y + cell_size + label_gap,
            cell_size,
            label_height,
        );
        let selected = input.selected == Some(&item);
        let hovered = input.hovered == Some(&item);
        if selected {
            selected_center_x = Some(cell_x + cell_size * 0.5);
        }

        match &item {
            OverviewItemId::GhostApp(_) => {
                let icon_side = GHOST_ICON_LOGICAL_SIZE
                    .min((cell_size - 2.0 * CELL_INNER_PAD).max(1.0))
                    .max(1.0);
                let icon_x = cell_x + (cell_size - icon_side) * 0.5;
                let icon_y = cell_y + (cell_size - icon_side) * 0.5;
                cards.push(OverviewCardGeometry {
                    item: item.clone(),
                    cell_rect,
                    visual_rect: Rect::new(icon_x, icon_y, icon_side, icon_side),
                    label_rect,
                    section_idx: 0,
                    row_in_section: 0,
                    col_in_row: col_idx,
                    selected,
                    hovered,
                    stashed: false,
                    suspend_state: StashSuspendState::Active,
                    origin_badge: None,
                });
                filtered_items.push(item);
            }
            OverviewItemId::Window(wid) => {
                let Some(&win) = win_lookup.get(wid) else {
                    continue;
                };
                let (visual_rect, pose) = solve_square_window_pose(
                    sanitize_dim(win.width, fallback_win_w),
                    sanitize_dim(win.height, fallback_win_h),
                    cell_rect,
                    selected,
                    col_idx,
                );
                poses.insert(win.id, pose);
                cards.push(OverviewCardGeometry {
                    item: item.clone(),
                    cell_rect,
                    visual_rect,
                    label_rect,
                    section_idx: 0,
                    row_in_section: 0,
                    col_in_row: col_idx,
                    selected,
                    hovered,
                    stashed: win.stashed,
                    suspend_state: win.suspend_state,
                    origin_badge: Some(origin_badge_for_window(win, input.output_count)),
                });
                filtered_items.push(item);
            }
        }
    }

    let row_len = cards.len();
    let row_w = if row_len == 0 {
        0.0
    } else {
        (row_len as f32) * cell_size + ((row_len - 1) as f32) * card_gap
    };
    let row_avail_w = (out_w - 2.0 * OVERVIEW_SIDE_MARGIN).max(1.0);
    let camera_x = if row_len == 0 {
        0.0
    } else if row_w <= row_avail_w {
        (row_w - out_w) * 0.5
    } else {
        let min_cam = -OVERVIEW_SIDE_MARGIN;
        let max_cam = row_w - out_w + OVERVIEW_SIDE_MARGIN;
        if input.manual_pan && input.camera_x.is_finite() {
            input.camera_x.clamp(min_cam, max_cam)
        } else if let Some(sel_cx) = selected_center_x {
            (sel_cx - out_w * 0.5).clamp(min_cam, max_cam)
        } else {
            min_cam
        }
    };

    GlobalOverviewLayout {
        poses,
        cards,
        sections: Vec::new(),
        filtered_items,
        camera_x,
        camera_y: 0.0,
        min_camera_y: 0.0,
        max_camera_y: 0.0,
        cell_size,
        cols,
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

    for (idx, &id) in overview.items.iter().enumerate() {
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
        let visual_rect = Rect::new(vis_x, vis_y, vis_w, vis_h);

        cards.push(OverviewCardGeometry {
            item: OverviewItemId::Window(id),
            cell_rect: visual_rect,
            visual_rect,
            label_rect: Rect::new(label_x, label_y, label_w, label_height),
            section_idx: 0,
            row_in_section: 0,
            col_in_row: idx,
            selected: overview.selected == Some(id),
            hovered: overview.hovered == Some(id),
            stashed: false,
            suspend_state: StashSuspendState::Active,
            origin_badge: None,
        });
    }

    cards
}

/// Computes legacy horizontal strip overview [`WindowPose`]s for `overview.items`.
///
/// Retained for compatibility with existing callers/plugins; global multi-workspace overview uses
/// [`compute_global_overview_layout`].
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
        let visual_rect = Rect::new(vis_x, vis_y, m.vis_w, m.vis_h);

        cards.push(OverviewCardGeometry {
            item: OverviewItemId::Window(m.id),
            cell_rect: visual_rect,
            visual_rect,
            label_rect: Rect::new(label_x, label_y, label_w, label_height),
            section_idx: 0,
            row_in_section: 0,
            col_in_row: m.idx,
            selected: m.selected,
            hovered: m.hovered,
            stashed: false,
            suspend_state: StashSuspendState::Active,
            origin_badge: None,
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

    fn sample_window(
        id: u64,
        ws: u32,
        w: f32,
        h: f32,
        title: &str,
        app_id: &str,
        stashed: bool,
    ) -> GlobalOverviewWindow {
        GlobalOverviewWindow {
            id: WindowId(id),
            workspace: ws,
            output_name: Some("DP-1".to_owned()),
            width: w,
            height: h,
            title: title.to_owned(),
            app_id: app_id.to_owned(),
            stashed,
            suspend_state: if stashed {
                StashSuspendState::WaylandSuspended
            } else {
                StashSuspendState::Active
            },
        }
    }

    fn sample_app(
        desktop_id: &str,
        name: &str,
        app_id: &str,
        keywords: &[&str],
    ) -> AppCatalogEntry {
        AppCatalogEntry {
            desktop_id: desktop_id.to_owned(),
            name: name.to_owned(),
            generic_name: String::new(),
            app_id: app_id.to_owned(),
            keywords: keywords.iter().map(|s| (*s).to_owned()).collect(),
            exec_basename: desktop_id.to_owned(),
            icon_name: desktop_id.to_owned(),
            icon_path: None,
            pinned: false,
            recent_rank: 0,
        }
    }

    #[test]
    fn fuzzy_matcher_tiers_and_weak_match_threshold() {
        // Exact (1000) > Prefix (850..=950) > Word-Prefix (700..=840) > Substring (500..=690) > Fuzzy (100..=450)
        let exact = score_overview_window_fuzzy("firefox", "Docs", "org.mozilla.firefox")
            .expect("exact leaf");
        let prefix = score_overview_window_fuzzy("alac", "Alacritty", "Alacritty").expect("prefix");
        let word_prefix =
            score_overview_window_fuzzy("nightly", "Firefox Nightly", "browser").expect("word");
        let substr_title =
            score_overview_window_fuzzy("firefox", "Superfirefox Notes", "notes").expect("sub t");
        let substr_app =
            score_overview_window_fuzzy("firefox", "Unrelated", "com.example.myfirefox")
                .expect("sub a");
        let fuzzy_ffox = score_overview_window_fuzzy("ffox", "Firefox", "browser").expect("ffox");
        let fuzzy_vsc =
            score_overview_window_fuzzy("vsc", "Visual Studio Code", "code").expect("vsc");
        let weak_gimp = score_overview_window_fuzzy("gimp", "GitHub - issue merge pr", "firefox")
            .expect("weak gimp");

        assert_eq!(exact, 1000);
        assert!((850..=950).contains(&prefix), "prefix={prefix}");
        assert!(
            (700..=840).contains(&word_prefix),
            "word_prefix={word_prefix}"
        );
        assert!(
            (500..=690).contains(&substr_title),
            "substr_title={substr_title}"
        );
        assert!((500..=690).contains(&substr_app), "substr_app={substr_app}");
        assert!(substr_title > substr_app);
        assert!((100..=450).contains(&fuzzy_ffox), "ffox={fuzzy_ffox}");
        assert!((100..=450).contains(&fuzzy_vsc), "vsc={fuzzy_vsc}");
        assert!((100..=450).contains(&weak_gimp), "weak_gimp={weak_gimp}");

        // Strong fuzzy matches pass threshold; scattered weak subsequence stays below threshold!
        assert!(fuzzy_ffox >= GOOD_WINDOW_MATCH_THRESHOLD);
        assert!(fuzzy_vsc >= GOOD_WINDOW_MATCH_THRESHOLD);
        assert!(
            weak_gimp < GOOD_WINDOW_MATCH_THRESHOLD,
            "scattered 'gimp' in 'GitHub - issue merge pr' must score < {GOOD_WINDOW_MATCH_THRESHOLD}, got {weak_gimp}"
        );

        // Single-character query never triggers fuzzy subsequence noise.
        assert_eq!(fuzzy_subsequence_score("z", "zoom"), None);
        assert_eq!(score_overview_window_fuzzy("z", "Firefox", "browser"), None);
    }

    #[test]
    fn match_overview_window_handles_case_tokens_and_delimiters() {
        assert!(match_overview_window("", "Any Title", "any.app"));
        assert!(match_overview_window("   \t ", "Any Title", "any.app"));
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
        assert!(match_overview_window("übung", "ÜBUNG 1", "foot"));
        assert!(match_overview_window("ffox", "Firefox", "browser"));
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
                WindowId(1) => Some(("Unrelated", "com.example.myfirefox")),
                WindowId(2) => Some(("Superfirefox Notes", "notes")),
                WindowId(3) => Some(("Firefox Nightly", "browser")),
                WindowId(4) => Some(("Docs", "org.mozilla.firefox")),
                _ => None,
            }
        };

        let res = filter_overview_items(&all, "firefox", None, Some(w2), meta);
        assert_eq!(res.items, vec![w1, w2, w3, w4]);
        assert_eq!(res.selected, Some(w4));
        assert_eq!(res.hovered, Some(w2));

        let res_stable = filter_overview_items(&all, "firefox", Some(w2), Some(w2), meta);
        assert_eq!(res_stable.selected, Some(w2));

        let res_prefix = filter_overview_items(&[w1, w2, w3], "firefox", None, None, meta);
        assert_eq!(res_prefix.selected, Some(w3));

        let res_title_sub = filter_overview_items(&[w1, w2], "firefox", None, None, meta);
        assert_eq!(res_title_sub.selected, Some(w2));

        let res_tie = filter_overview_items(&[w1, w2], "o", None, None, |id| match id {
            WindowId(1) => Some(("foo", "app1")),
            WindowId(2) => Some(("boo", "app2")),
            _ => None,
        });
        assert_eq!(res_tie.items, vec![w1, w2]);
        assert_eq!(res_tie.selected, Some(w1));

        let res_empty = filter_overview_items(&all, "zzzz-no-match", Some(w2), Some(w2), meta);
        assert!(res_empty.items.is_empty());
        assert_eq!(res_empty.selected, None);
        assert_eq!(res_empty.hovered, None);
    }

    #[test]
    fn global_layout_enforces_uniform_square_aspect_fit_vertical_centering_and_zero_reflow() {
        let sections = vec![
            GlobalOverviewSectionInput {
                kind: OverviewSectionKind::Workspace {
                    workspace: 1,
                    output_name: Some("DP-1".to_owned()),
                    is_active: false,
                },
                windows: vec![
                    sample_window(1, 1, 1920.0, 1080.0, "Wide 16:9", "firefox", false),
                    sample_window(2, 1, 600.0, 1080.0, "Tall 9:16", "foot", false),
                ],
            },
            GlobalOverviewSectionInput {
                kind: OverviewSectionKind::Workspace {
                    workspace: 2,
                    output_name: Some("DP-2".to_owned()),
                    is_active: true,
                },
                windows: vec![sample_window(
                    3,
                    2,
                    800.0,
                    800.0,
                    "Square 1:1",
                    "code",
                    false,
                )],
            },
            GlobalOverviewSectionInput {
                kind: OverviewSectionKind::Stash,
                windows: vec![sample_window(
                    4, 1, 1280.0, 720.0, "Discord", "discord", true,
                )],
            },
        ];

        let sel = OverviewItemId::Window(WindowId(3));
        let layout = compute_global_overview_layout(&GlobalOverviewLayoutInput {
            sections,
            app_catalog: &[],
            filter_query: "",
            selected: Some(&sel),
            hovered: None,
            output_size: Size::new(1920, 1080),
            top_inset: 32,
            output_count: 2,
            origin_workspace: 2,
            camera_x: 0.0,
            camera_y: 0.0,
            manual_pan: false,
            manual_scroll: false,
            cell_size: DEFAULT_OVERVIEW_CELL_SIZE,
            card_gap: DEFAULT_OVERVIEW_CARD_GAP,
            label_height: DEFAULT_OVERVIEW_LABEL_HEIGHT,
            label_gap: DEFAULT_OVERVIEW_LABEL_GAP,
            max_ghost_cards: DEFAULT_MAX_GHOST_CARDS,
        });

        assert_eq!(layout.camera_x, 0.0);
        assert_eq!(layout.sections.len(), 3);
        assert_eq!(layout.sections[0].label, "WORKSPACE 1 · DP-1");
        assert_eq!(layout.sections[0].badge, None);
        assert_eq!(layout.sections[1].label, "WORKSPACE 2 · DP-2");
        assert_eq!(layout.sections[1].badge.as_deref(), Some("ACTIVE"));
        assert_eq!(layout.sections[2].label, "STASH");

        let expected_sizes = [
            (WindowId(1), 1920.0_f32, 1080.0_f32),
            (WindowId(2), 600.0, 1080.0),
            (WindowId(3), 800.0, 800.0),
            (WindowId(4), 1280.0, 720.0),
        ];

        let cell_side = layout.cards[0].cell_rect.width;
        for (card, &(wid, orig_w, orig_h)) in layout.cards.iter().zip(&expected_sizes) {
            assert_eq!(card.window_id(), Some(wid));
            // Uniform square invariant
            assert!((card.cell_rect.width - cell_side).abs() < 1e-4);
            assert!((card.cell_rect.height - cell_side).abs() < 1e-4);
            // Aspect-ratio preservation
            let vis_ratio = card.visual_rect.width / card.visual_rect.height;
            let orig_ratio = orig_w / orig_h;
            assert!(
                (vis_ratio - orig_ratio).abs() < 1e-3,
                "aspect ratio mismatch for {wid:?}: {vis_ratio} vs {orig_ratio}"
            );
            // Vertical & horizontal centering inside square cell
            let top_pad = card.visual_rect.y - card.cell_rect.y;
            let bot_pad = (card.cell_rect.y + card.cell_rect.height)
                - (card.visual_rect.y + card.visual_rect.height);
            assert!((top_pad - bot_pad).abs() < 0.5);
            let left_pad = card.visual_rect.x - card.cell_rect.x;
            let right_pad = (card.cell_rect.x + card.cell_rect.width)
                - (card.visual_rect.x + card.visual_rect.width);
            assert!((left_pad - right_pad).abs() < 0.5);
            // Zero reflow on WindowPose
            let pose = &layout.poses[&wid];
            assert_eq!(pose.rect.width, orig_w);
            assert_eq!(pose.rect.height, orig_h);
        }

        // Active section (WORKSPACE 2) must be vertically centered in viewport!
        let avail_top = 32.0 + OVERVIEW_TOP_MARGIN;
        let avail_h = 1080.0 - OVERVIEW_BOTTOM_MARGIN - avail_top;
        let viewport_mid = avail_top + avail_h * 0.5;
        let ws2_top = layout.sections[1].rect.y;
        let ws2_bottom = layout.cards[2].label_rect.y + layout.cards[2].label_rect.height;
        let ws2_screen_mid = (ws2_top + ws2_bottom) * 0.5 - layout.camera_y;
        assert!(
            (ws2_screen_mid - viewport_mid).abs() < 0.5,
            "WS 2 screen mid {ws2_screen_mid} must equal viewport mid {viewport_mid}"
        );

        // Overscroll bounds allow centering both WS 1 (min_camera_y < camera_y) and STASH (max_camera_y > camera_y).
        assert!(layout.min_camera_y < layout.camera_y);
        assert!(layout.max_camera_y > layout.camera_y);

        // Scrolled hit-testing hits WS 2 card at its scrolled screen coordinates!
        let card = &layout.cards[2];
        let screen_cx = card.cell_rect.x + card.cell_rect.width * 0.5 - layout.camera_x;
        let screen_cy = card.cell_rect.y + card.cell_rect.height * 0.5 - layout.camera_y;
        assert_eq!(
            layout.hit_test_card_or_label_scrolled(
                layout.camera_x,
                layout.camera_y,
                screen_cx,
                screen_cy
            ),
            Some(OverviewItemId::Window(WindowId(3)))
        );
    }

    #[test]
    fn filtered_row_hides_sections_ranks_descending_and_triggers_ghost_apps_on_weak_match() {
        let sections = vec![
            GlobalOverviewSectionInput {
                kind: OverviewSectionKind::Workspace {
                    workspace: 1,
                    output_name: Some("DP-1".to_owned()),
                    is_active: true,
                },
                windows: vec![sample_window(
                    1,
                    1,
                    1280.0,
                    720.0,
                    "GitHub - issue merge pr",
                    "firefox",
                    false,
                )],
            },
            GlobalOverviewSectionInput {
                kind: OverviewSectionKind::Stash,
                windows: vec![sample_window(
                    2,
                    2,
                    1280.0,
                    720.0,
                    "Firefox Notes",
                    "org.mozilla.firefox",
                    true,
                )],
            },
        ];

        let catalog = vec![
            sample_app("gimp", "GIMP", "gimp", &["image", "editor"]),
            sample_app("gimp-beta", "GIMP Beta", "gimp-beta", &["image"]),
            sample_app("firefox", "Firefox", "org.mozilla.firefox", &["browser"]),
        ];

        // 1. Weak window match ("gimp" vs "GitHub - issue merge pr" < 300) -> prepends matching
        //    ghost apps at indices 0..k, with weak window match to their right!
        let ghost_sel = OverviewItemId::GhostApp("gimp".to_owned());
        let weak_layout = compute_global_overview_layout(&GlobalOverviewLayoutInput {
            sections: sections.clone(),
            app_catalog: &catalog,
            filter_query: "gimp",
            selected: Some(&ghost_sel),
            hovered: None,
            output_size: Size::new(1920, 1080),
            top_inset: 32,
            output_count: 1,
            origin_workspace: 1,
            camera_x: 0.0,
            camera_y: 120.0,
            manual_pan: false,
            manual_scroll: true,
            cell_size: DEFAULT_OVERVIEW_CELL_SIZE,
            card_gap: DEFAULT_OVERVIEW_CARD_GAP,
            label_height: DEFAULT_OVERVIEW_LABEL_HEIGHT,
            label_gap: DEFAULT_OVERVIEW_LABEL_GAP,
            max_ghost_cards: DEFAULT_MAX_GHOST_CARDS,
        });

        assert!(
            weak_layout.sections.is_empty(),
            "dividers hidden in filter mode"
        );
        assert_eq!(weak_layout.camera_y, 0.0);
        assert_eq!(
            weak_layout.filtered_items,
            vec![
                OverviewItemId::GhostApp("gimp".to_owned()),
                OverviewItemId::GhostApp("gimp-beta".to_owned()),
                OverviewItemId::Window(WindowId(1)),
            ]
        );
        assert_eq!(weak_layout.cards[2].origin_badge.as_deref(), Some("WS 1"));
        // All cards share one centered horizontal row (`y` identical).
        assert_eq!(
            weak_layout.cards[0].cell_rect.y,
            weak_layout.cards[1].cell_rect.y
        );
        assert_eq!(
            weak_layout.cards[1].cell_rect.y,
            weak_layout.cards[2].cell_rect.y
        );

        // 2. Strong window match ("firefox" == 1000 >= 300) suppresses ghost cards completely!
        let strong_layout = compute_global_overview_layout(&GlobalOverviewLayoutInput {
            sections,
            app_catalog: &catalog,
            filter_query: "firefox",
            selected: Some(&OverviewItemId::Window(WindowId(1))),
            hovered: None,
            output_size: Size::new(1920, 1080),
            top_inset: 32,
            output_count: 1,
            origin_workspace: 1,
            camera_x: 0.0,
            camera_y: 0.0,
            manual_pan: false,
            manual_scroll: false,
            cell_size: DEFAULT_OVERVIEW_CELL_SIZE,
            card_gap: DEFAULT_OVERVIEW_CARD_GAP,
            label_height: DEFAULT_OVERVIEW_LABEL_HEIGHT,
            label_gap: DEFAULT_OVERVIEW_LABEL_GAP,
            max_ghost_cards: DEFAULT_MAX_GHOST_CARDS,
        });
        assert!(strong_layout.sections.is_empty());
        assert_eq!(
            strong_layout.filtered_items,
            vec![
                OverviewItemId::Window(WindowId(1)),
                OverviewItemId::Window(WindowId(2)),
            ]
        );
        assert_eq!(strong_layout.cards[0].origin_badge.as_deref(), Some("WS 1"));
        assert_eq!(
            strong_layout.cards[1].origin_badge.as_deref(),
            Some("STASH")
        );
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

        let card_unfiltered = &unfiltered.cards[0];
        let card_filtered = &filtered.cards[0];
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
        assert_eq!(filtered.poses[&w1].rect.width, 1600.0);
        assert_eq!(filtered.poses[&w1].rect.height, 900.0);
    }

    #[test]
    fn tall_section_centers_selected_row_and_manual_scroll_clamps_to_overscroll_bounds() {
        // 12 windows in WS 1 -> 3 rows on 1280x720 (4 cols per row), taller than `avail_h`!
        let ws1_wins: Vec<GlobalOverviewWindow> = (1..=12)
            .map(|i| sample_window(i, 1, 1280.0, 720.0, &format!("Win {i}"), "foot", false))
            .collect();
        let sections = vec![GlobalOverviewSectionInput {
            kind: OverviewSectionKind::Workspace {
                workspace: 1,
                output_name: Some("DP-1".to_owned()),
                is_active: true,
            },
            windows: ws1_wins,
        }];

        let sel_row0 = OverviewItemId::Window(WindowId(1));
        let sel_row2 = OverviewItemId::Window(WindowId(10));
        let base_input = |selected: &OverviewItemId, manual_scroll: bool, cam_y: f32| {
            compute_global_overview_layout(&GlobalOverviewLayoutInput {
                sections: sections.clone(),
                app_catalog: &[],
                filter_query: "",
                selected: Some(selected),
                hovered: None,
                output_size: Size::new(1280, 720),
                top_inset: 32,
                output_count: 1,
                origin_workspace: 1,
                camera_x: 0.0,
                camera_y: cam_y,
                manual_pan: false,
                manual_scroll,
                cell_size: DEFAULT_OVERVIEW_CELL_SIZE,
                card_gap: DEFAULT_OVERVIEW_CARD_GAP,
                label_height: DEFAULT_OVERVIEW_LABEL_HEIGHT,
                label_gap: DEFAULT_OVERVIEW_LABEL_GAP,
                max_ghost_cards: DEFAULT_MAX_GHOST_CARDS,
            })
        };

        let lay_r0 = base_input(&sel_row0, false, 0.0);
        let lay_r2 = base_input(&sel_row2, false, 0.0);
        assert!(lay_r0.cols >= 1);
        assert!(
            lay_r2.cards[9].row_in_section > lay_r0.cards[0].row_in_section,
            "window 10 must wrap onto a lower row than window 1"
        );
        assert!(
            lay_r2.camera_y > lay_r0.camera_y + 100.0,
            "selecting a lower row in a tall section must shift camera_y down to center that row ({} vs {})",
            lay_r0.camera_y,
            lay_r2.camera_y
        );

        // Verify selected row 2 is vertically centered in `[avail_top, out_h - bottom_margin]`.
        let avail_top = 32.0 + OVERVIEW_TOP_MARGIN;
        let avail_h = 720.0 - OVERVIEW_BOTTOM_MARGIN - avail_top;
        let viewport_mid = avail_top + avail_h * 0.5;
        let row2_top = lay_r2.cards[9].cell_rect.y;
        let row2_bottom = lay_r2.cards[9].label_rect.y + lay_r2.cards[9].label_rect.height;
        let row2_screen_mid = (row2_top + row2_bottom) * 0.5 - lay_r2.camera_y;
        assert!(
            (row2_screen_mid - viewport_mid).abs() < 1.0,
            "row 2 screen mid {row2_screen_mid} should center on {viewport_mid}"
        );

        // Manual scroll clamps strictly within `[min_camera_y, max_camera_y]`.
        let clamped_low = base_input(&sel_row0, true, -99_999.0);
        let clamped_high = base_input(&sel_row0, true, 99_999.0);
        assert_eq!(clamped_low.camera_y, clamped_low.min_camera_y);
        assert_eq!(clamped_high.camera_y, clamped_high.max_camera_y);
    }

    #[test]
    fn filtered_row_caps_ghosts_ranks_pinned_recent_and_pans_when_overflowing() {
        let mut catalog: Vec<AppCatalogEntry> = (1..=6)
            .map(|i| {
                let mut app = sample_app(
                    &format!("app-{i}"),
                    &format!("Alpha Tool {i}"),
                    &format!("alpha-{i}"),
                    &[],
                );
                app.recent_rank = i as u32;
                app
            })
            .collect();
        catalog[1].pinned = true; // app-2 pinned should win over higher recent_rank unpinned!

        let layout = compute_global_overview_layout(&GlobalOverviewLayoutInput {
            sections: Vec::new(),
            app_catalog: &catalog,
            filter_query: "alpha",
            selected: None,
            hovered: None,
            output_size: Size::new(1280, 720),
            top_inset: 32,
            output_count: 1,
            origin_workspace: 1,
            camera_x: 0.0,
            camera_y: 0.0,
            manual_pan: false,
            manual_scroll: false,
            cell_size: DEFAULT_OVERVIEW_CELL_SIZE,
            card_gap: DEFAULT_OVERVIEW_CARD_GAP,
            label_height: DEFAULT_OVERVIEW_LABEL_HEIGHT,
            label_gap: DEFAULT_OVERVIEW_LABEL_GAP,
            max_ghost_cards: DEFAULT_MAX_GHOST_CARDS,
        });
        assert_eq!(layout.filtered_items.len(), DEFAULT_MAX_GHOST_CARDS);
        assert_eq!(
            layout.filtered_items[0],
            OverviewItemId::GhostApp("app-2".to_owned()),
            "pinned app must outrank unpinned apps of equal fuzzy score"
        );
        assert_eq!(
            layout.filtered_items[1],
            OverviewItemId::GhostApp("app-6".to_owned()),
            "higher recent_rank must win among equal-score unpinned apps"
        );

        // Overflowing 6-window filtered row auto-centers selected rightmost card and clamps manual pan.
        let wins: Vec<GlobalOverviewWindow> = (1..=6)
            .map(|i| sample_window(i, 1, 1280.0, 720.0, &format!("Term {i}"), "foot", false))
            .collect();
        let sections = vec![GlobalOverviewSectionInput {
            kind: OverviewSectionKind::Workspace {
                workspace: 1,
                output_name: Some("DP-1".to_owned()),
                is_active: true,
            },
            windows: wins,
        }];
        let sel_first = OverviewItemId::Window(WindowId(1));
        let sel_last = OverviewItemId::Window(WindowId(6));
        let lay_first = compute_global_overview_layout(&GlobalOverviewLayoutInput {
            sections: sections.clone(),
            app_catalog: &[],
            filter_query: "foot",
            selected: Some(&sel_first),
            hovered: None,
            output_size: Size::new(1280, 720),
            top_inset: 32,
            output_count: 1,
            origin_workspace: 1,
            camera_x: 0.0,
            camera_y: 0.0,
            manual_pan: false,
            manual_scroll: false,
            cell_size: DEFAULT_OVERVIEW_CELL_SIZE,
            card_gap: DEFAULT_OVERVIEW_CARD_GAP,
            label_height: DEFAULT_OVERVIEW_LABEL_HEIGHT,
            label_gap: DEFAULT_OVERVIEW_LABEL_GAP,
            max_ghost_cards: DEFAULT_MAX_GHOST_CARDS,
        });
        let lay_last = compute_global_overview_layout(&GlobalOverviewLayoutInput {
            sections: sections.clone(),
            app_catalog: &[],
            filter_query: "foot",
            selected: Some(&sel_last),
            hovered: None,
            output_size: Size::new(1280, 720),
            top_inset: 32,
            output_count: 1,
            origin_workspace: 1,
            camera_x: 0.0,
            camera_y: 0.0,
            manual_pan: false,
            manual_scroll: false,
            cell_size: DEFAULT_OVERVIEW_CELL_SIZE,
            card_gap: DEFAULT_OVERVIEW_CARD_GAP,
            label_height: DEFAULT_OVERVIEW_LABEL_HEIGHT,
            label_gap: DEFAULT_OVERVIEW_LABEL_GAP,
            max_ghost_cards: DEFAULT_MAX_GHOST_CARDS,
        });
        assert!(
            lay_last.camera_x > lay_first.camera_x + 100.0,
            "overflowing filtered row must pan camera_x to reveal rightmost card"
        );
        let lay_pan_clamped = compute_global_overview_layout(&GlobalOverviewLayoutInput {
            sections,
            app_catalog: &[],
            filter_query: "foot",
            selected: Some(&sel_first),
            hovered: None,
            output_size: Size::new(1280, 720),
            top_inset: 32,
            output_count: 1,
            origin_workspace: 1,
            camera_x: -99_999.0,
            camera_y: 0.0,
            manual_pan: true,
            manual_scroll: false,
            cell_size: DEFAULT_OVERVIEW_CELL_SIZE,
            card_gap: DEFAULT_OVERVIEW_CARD_GAP,
            label_height: DEFAULT_OVERVIEW_LABEL_HEIGHT,
            label_gap: DEFAULT_OVERVIEW_LABEL_GAP,
            max_ghost_cards: DEFAULT_MAX_GHOST_CARDS,
        });
        assert_eq!(lay_pan_clamped.camera_x, -OVERVIEW_SIDE_MARGIN);
    }

    #[test]
    fn global_layout_sanitizes_non_finite_inputs_and_deduplicates_ghost_desktop_ids() {
        let bad_win = sample_window(1, 1, f32::NAN, f32::INFINITY, "Bad Window", "app", false);
        let sections = vec![GlobalOverviewSectionInput {
            kind: OverviewSectionKind::Workspace {
                workspace: 1,
                output_name: Some("DP-1".to_owned()),
                is_active: true,
            },
            windows: vec![bad_win],
        }];

        // Unfiltered with NaN/Inf fields must stay 100% finite and positive.
        let unfilt = compute_global_overview_layout(&GlobalOverviewLayoutInput {
            sections: sections.clone(),
            app_catalog: &[],
            filter_query: "",
            selected: None,
            hovered: None,
            output_size: Size::new(1280, 720),
            top_inset: 32,
            output_count: 1,
            origin_workspace: 1,
            camera_x: f32::NAN,
            camera_y: f32::INFINITY,
            manual_pan: true,
            manual_scroll: true,
            cell_size: f32::NAN,
            card_gap: f32::INFINITY,
            label_height: f32::NEG_INFINITY,
            label_gap: f32::NAN,
            max_ghost_cards: DEFAULT_MAX_GHOST_CARDS,
        });
        assert!(unfilt.camera_x.is_finite());
        assert!(unfilt.camera_y.is_finite());
        assert!(unfilt.min_camera_y.is_finite());
        assert!(unfilt.max_camera_y.is_finite());
        assert!(unfilt.cell_size.is_finite() && unfilt.cell_size >= 1.0);
        let card = &unfilt.cards[0];
        assert!(card.cell_rect.x.is_finite() && card.cell_rect.y.is_finite());
        assert!(card.visual_rect.width.is_finite() && card.visual_rect.height.is_finite());
        assert!(card.label_rect.y.is_finite() && card.label_rect.height.is_finite());
        let pose = &unfilt.poses[&WindowId(1)];
        assert!(
            pose.rect.x.is_finite()
                && pose.rect.y.is_finite()
                && pose.rect.width >= 1.0
                && pose.rect.height >= 1.0
                && pose.scale.is_finite()
                && pose.scale > 0.0
        );

        // Filtered with duplicate `desktop_id`s deduplicates before enforcing `max_ghost_cards`.
        let mut gimp_low = sample_app("gimp", "GIMP Old", "gimp", &[]);
        gimp_low.recent_rank = 1;
        let mut gimp_high = sample_app("gimp", "GIMP", "gimp", &[]);
        gimp_high.recent_rank = 10;
        let catalog = vec![
            gimp_low,
            gimp_high,
            sample_app("gimp-2", "GIMP Alpha", "gimp-2", &[]),
            sample_app("gimp-3", "GIMP Beta", "gimp-3", &[]),
            sample_app("gimp-4", "GIMP Gamma", "gimp-4", &[]),
        ];
        let filt = compute_global_overview_layout(&GlobalOverviewLayoutInput {
            sections,
            app_catalog: &catalog,
            filter_query: "gimp",
            selected: None,
            hovered: None,
            output_size: Size::new(1280, 720),
            top_inset: 32,
            output_count: 1,
            origin_workspace: 1,
            camera_x: f32::NAN,
            camera_y: f32::NAN,
            manual_pan: true,
            manual_scroll: true,
            cell_size: f32::INFINITY,
            card_gap: f32::NAN,
            label_height: f32::NAN,
            label_gap: f32::INFINITY,
            max_ghost_cards: 4,
        });
        assert!(filt.camera_x.is_finite() && filt.camera_y.is_finite());
        assert_eq!(
            filt.filtered_items,
            vec![
                OverviewItemId::GhostApp("gimp".to_owned()),
                OverviewItemId::GhostApp("gimp-2".to_owned()),
                OverviewItemId::GhostApp("gimp-3".to_owned()),
                OverviewItemId::GhostApp("gimp-4".to_owned()),
            ],
            "duplicate desktop_id must be deduplicated without wasting ghost card slots"
        );
    }
}
