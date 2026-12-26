// SPDX-License-Identifier: MIT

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
    WorkspaceKey,
};

mod global;
mod ranking;
mod scoring;
mod strip;

pub use global::compute_global_overview_layout;
pub use ranking::rank_global_overview_items;
pub use scoring::{
    fuzzy_subsequence_score, match_overview_window, score_app_catalog_entry, score_fuzzy_candidate,
    score_overview_window_fuzzy,
};
pub use strip::{compute_overview_poses, derive_overview_cards};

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
pub const OVERVIEW_FILTER_BAR_TOP_MARGIN: i32 = 16;
pub const OVERVIEW_FILTER_HUD_INSET: f32 = 56.0;
pub const OVERVIEW_TARGET_STRIP_BOTTOM_MARGIN: i32 = 8;
pub const MAX_PENDING_OVERVIEW_LAUNCHES: usize = 16;

/// Score returned for an exact match against a primary searchable field.
pub const EXACT_MATCH_SCORE: i32 = 1000;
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
/// Bottom margin (logical px) reserved for the stash target strip (56), its bottom margin (8),
/// and an 8 px gap above it.
pub const OVERVIEW_BOTTOM_MARGIN: f32 = 72.0;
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

/// Identifies a guarded destructive overview action targeting the selected window card.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OverviewTargetAction {
    /// Request graceful close on the selected window.
    Close,
    /// Toggle stash membership on the selected window.
    Stash,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OverviewSelectionNoticeKind {
    WindowClosed,
    SelectionChanged,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct OverviewSelectionNotice {
    pub kind: OverviewSelectionNoticeKind,
    pub title: String,
    pub app_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverviewLaunchAttempt {
    pub request_id: u64,
    pub desktop_id: String,
    pub app_label: String,
    pub target_workspace: u32,
    pub target_output: OutputId,
    pub origin_window: Option<WindowId>,
    pub filter_query: String,
    pub stash_only: bool,
    pub selected_item: OverviewItemId,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverviewLaunchFailure {
    pub attempt: OverviewLaunchAttempt,
    pub error: String,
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
    pub is_preview: bool,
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StashRestorePlan {
    pub source_output_name: Option<String>,
    pub source_workspace: u32,
    pub source_output_missing: bool,
    pub origin_target_key: Option<WorkspaceKey>,
    pub origin_target_output_name: Option<String>,
    pub here_target_key: Option<WorkspaceKey>,
    pub here_target_output_name: Option<String>,
    pub show_output_names: bool,
}

fn non_empty_trimmed(s: Option<&str>) -> Option<&str> {
    s.map(str::trim).filter(|s| !s.is_empty())
}

struct WorkspaceTarget<'a> {
    show_output: bool,
    output_name: Option<&'a str>,
    workspace: u32,
}

impl WorkspaceTarget<'_> {
    fn format_dest(self) -> String {
        let ws = self.workspace.max(1);
        match self
            .show_output
            .then_some(non_empty_trimmed(self.output_name))
            .flatten()
        {
            Some(name) => format!("{name} · WS {ws}"),
            None => format!("WS {ws}"),
        }
    }

    fn format_prefixed(self, prefix: &str) -> String {
        format!("{prefix} {}", self.format_dest())
    }
}

impl StashRestorePlan {
    fn here_target(&self) -> Option<WorkspaceTarget<'_>> {
        let key = self.here_target_key?;
        Some(WorkspaceTarget {
            show_output: self.show_output_names,
            output_name: self.here_target_output_name.as_deref(),
            workspace: key.index,
        })
    }

    #[must_use]
    pub fn source_label(&self) -> String {
        WorkspaceTarget {
            show_output: self.show_output_names,
            output_name: self.source_output_name.as_deref(),
            workspace: self.source_workspace,
        }
        .format_prefixed("From")
    }

    #[must_use]
    pub fn here_destination_label(&self) -> Option<String> {
        self.here_target().map(WorkspaceTarget::format_dest)
    }

    #[must_use]
    pub fn here_label(&self) -> Option<String> {
        self.here_target()
            .map(|target| target.format_prefixed("Restore here ·"))
    }

    #[must_use]
    pub fn origin_label(&self) -> Option<String> {
        let key = self.origin_target_key?;
        Some(
            WorkspaceTarget {
                show_output: self.show_output_names,
                output_name: self.origin_target_output_name.as_deref(),
                workspace: key.index,
            }
            .format_prefixed("Original ·"),
        )
    }

    #[must_use]
    pub fn matches_here(&self) -> bool {
        !self.source_output_missing
            && self.origin_target_key.is_some()
            && self.origin_target_key == self.here_target_key
    }

    #[must_use]
    pub fn destination_missing(&self) -> bool {
        self.here_target_key.is_none() || self.origin_target_key.is_none()
    }

    #[must_use]
    pub fn fallback_note(&self) -> Option<String> {
        let Some(origin_key) = self.origin_target_key else {
            return Some("No active output available".to_owned());
        };
        if !self.source_output_missing {
            return None;
        }
        let missing =
            non_empty_trimmed(self.source_output_name.as_deref()).unwrap_or("Original output");
        let fallback_dest = WorkspaceTarget {
            show_output: true,
            output_name: self.origin_target_output_name.as_deref(),
            workspace: origin_key.index,
        }
        .format_dest();
        Some(format!("{missing} missing · restores to {fallback_dest}"))
    }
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
    pub stash_origin_output_missing: bool,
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
    pub stash_only: bool,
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
    pub preview_workspace: Option<u32>,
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
    pub stash_only: bool,
    /// Horizontal camera scroll offset in logical pixels (`0.0` in unfiltered vertical grid).
    pub camera_x: f32,
    /// Vertical camera scroll offset in logical pixels (`0.0` in filtered single centered row).
    pub camera_y: f32,
    /// When `true`, preserves manual horizontal panning rather than auto-centering `selected_item`.
    pub manual_pan: bool,
    /// When `true`, preserves manual vertical scroll rather than auto-centering the active section.
    pub manual_scroll: bool,
    /// Guarded command currently revealing an off-screen selected window before a fresh press.
    pub reveal_action: Option<OverviewTargetAction>,
    pub selection_notice: Option<OverviewSelectionNotice>,
    pub next_launch_request_id: u64,
    pub pending_launches: Vec<OverviewLaunchAttempt>,
    pub launch_failure: Option<OverviewLaunchFailure>,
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
            stash_only: false,
            camera_x: 0.0,
            camera_y: 0.0,
            manual_pan: false,
            manual_scroll: false,
            reveal_action: None,
            selection_notice: None,
            next_launch_request_id: 1,
            pending_launches: Vec::new(),
            launch_failure: None,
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
        self.stash_only || !self.filter_query.trim().is_empty()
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

    /// Hit-tests the most recently computed overview cards (window preview and label, plus the
    /// visible square frame for ghost launcher cards) against output-space `(px, py)` at live
    /// overview scroll offset `(scroll_x, scroll_y)`.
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

/// Hit-tests a slice of [`OverviewCardGeometry`] entries (preview `visual_rect` and underneath
/// `label_rect` for window cards; full visible square `cell_rect` and `label_rect` for ghost
/// launcher cards) against output-space point `(px, py)` after applying live overview scroll
/// offset `(scroll_x, scroll_y)`.
#[must_use]
pub fn hit_test_card_or_label_scrolled(
    cards: &[OverviewCardGeometry],
    scroll_x: f32,
    scroll_y: f32,
    px: f32,
    py: f32,
) -> Option<OverviewItemId> {
    if ![scroll_x, scroll_y, px, py].into_iter().all(f32::is_finite) {
        return None;
    }
    let cx = px + scroll_x;
    let cy = py + scroll_y;

    let contains = |card: &OverviewCardGeometry| {
        let hit_frame =
            matches!(card.item, OverviewItemId::GhostApp(_)) && card.cell_rect.contains(cx, cy);
        hit_frame || card.visual_rect.contains(cx, cy) || card.label_rect.contains(cx, cy)
    };

    // Check selected card first since it renders with elevated z-index (`50`).
    cards
        .iter()
        .filter(|card| card.selected)
        .chain(cards.iter().rev().filter(|card| !card.selected))
        .find(|card| contains(card))
        .map(|card| card.item.clone())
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

#[derive(Clone, Copy)]
struct AxisSpan {
    start: f32,
    end: f32,
}

impl AxisSpan {
    fn in_viewport(self, viewport: Self, eps: f32) -> bool {
        let span = self.end - self.start;
        let vp_span = (viewport.end - viewport.start).max(0.0);
        if span <= vp_span + eps {
            self.start >= viewport.start - eps && self.end <= viewport.end + eps
        } else {
            let mid = (self.start + self.end) * 0.5;
            mid >= viewport.start - eps && mid <= viewport.end + eps
        }
    }
}

/// Returns `true` when `card` (including its underneath label pill) lies inside `viewport`
/// after subtracting `origin` and live overview scroll `(scroll_x, scroll_y)`.
#[must_use]
pub fn is_overview_card_in_viewport(
    card: &OverviewCardGeometry,
    origin: (f32, f32),
    scroll: (f32, f32),
    viewport: Rect,
) -> bool {
    const EPS: f32 = 1.0;
    if ![
        origin.0,
        origin.1,
        scroll.0,
        scroll.1,
        viewport.x,
        viewport.y,
        viewport.width,
        viewport.height,
    ]
    .into_iter()
    .all(f32::is_finite)
    {
        return false;
    }
    let left = card.cell_rect.x - origin.0 - scroll.0;
    let x = AxisSpan {
        start: left,
        end: left + card.cell_rect.width,
    };
    let top = card.cell_rect.y - origin.1 - scroll.1;
    let bottom = (card.label_rect.y + card.label_rect.height)
        .max(card.cell_rect.y + card.cell_rect.height)
        - origin.1
        - scroll.1;
    let y = AxisSpan {
        start: top,
        end: bottom,
    };
    let vp_x = AxisSpan {
        start: viewport.x,
        end: viewport.x + viewport.width,
    };
    let vp_y = AxisSpan {
        start: viewport.y,
        end: viewport.y + viewport.height,
    };
    x.in_viewport(vp_x, EPS) && y.in_viewport(vp_y, EPS)
}

impl OverviewFilterResult {
    fn from_matches(
        items: Vec<WindowId>,
        current_selected: Option<WindowId>,
        current_hovered: Option<WindowId>,
        best_match: Option<(WindowId, i32)>,
    ) -> Self {
        let selected = current_selected
            .filter(|id| items.contains(id))
            .or_else(|| best_match.map(|(id, _)| id))
            .or_else(|| items.first().copied());
        let hovered = current_hovered.filter(|id| items.contains(id));
        Self {
            items,
            selected,
            hovered,
        }
    }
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
        return OverviewFilterResult::from_matches(
            all_items.to_vec(),
            current_selected,
            current_hovered,
            None,
        );
    }

    let mut items = Vec::with_capacity(all_items.len());
    let mut best_match: Option<(WindowId, i32)> = None;

    for &id in all_items {
        let (title, app_id) = metadata(id).unwrap_or(("", ""));
        let Some(score) = score_overview_window_fuzzy(query, title, app_id) else {
            continue;
        };
        items.push(id);
        // Keep the first canonical match on a tie.
        if best_match.is_none_or(|(_, best_score)| score > best_score) {
            best_match = Some((id, score));
        }
    }

    if items.is_empty() {
        return OverviewFilterResult {
            items,
            selected: None,
            hovered: None,
        };
    }

    OverviewFilterResult::from_matches(items, current_selected, current_hovered, best_match)
}

fn preview_pose(rect: Rect, scale: f32, selected: bool, card_idx: usize) -> WindowPose {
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

    WindowPose {
        rect,
        scale,
        anchor: Anchor { x: 0.5, y: 0.5 },
        rotation: 0.0,
        z_index,
        opacity,
        decorations: DecorationStyle::TilingBorder,
        hidden: false,
        hover_focusable: false,
        tab_strip: None,
        ..WindowPose::default()
    }
}

struct HorizontalViewport {
    width: f32,
    padding: f32,
}

impl HorizontalViewport {
    fn camera(&self, content_width: f32, manual: Option<f32>, selected_center: Option<f32>) -> f32 {
        let available = (self.width - 2.0 * self.padding).max(1.0);
        if content_width <= available {
            return (content_width - self.width) * 0.5;
        }
        let min_cam = -self.padding;
        let max_cam = content_width - self.width + self.padding;
        if let Some(x) = manual {
            x.clamp(min_cam, max_cam)
        } else if let Some(center) = selected_center {
            (center - self.width * 0.5).clamp(min_cam, max_cam)
        } else {
            min_cam
        }
    }
}

#[cfg(test)]
mod tests;
