//! Pure Elm-style `(State, Action) -> (DesiredState, Effects[])` compositor core, three-geometry
//! window model (configured, committed, visual [`WindowPose`]), critically damped spring
//! reconciliation ([`SpringReconciler`]), inverse hit-testing, interactive move/resize grab state
//! machines, and pluggable [`LayoutEngine`] support.

pub mod astronomy;
pub mod decoration;
pub mod layout_contract;
pub mod night_light;
pub mod output;
pub mod overview;
pub mod session_lock;
pub mod spring;

pub mod action;
pub mod effect;
pub mod geometry;
pub mod layout_engine;
use std::collections::{BTreeMap, BTreeSet};

pub use astronomy::{
    DaylightKind, DaylightTimes, SolarPosition, daylight_times, solar_position, subsolar_point,
};
pub use decoration::{
    BorderDashSpec, BorderGradientSpec, BorderLayerSpec, BorderPaint, BorderPlacement,
    BorderWidths, ColorRef, CompiledDecorationSet, CornerRadiusSpec, DecorationPatch,
    DecorationProvider, DecorationRule, DecorationSpec, DecorationTransitionSpec, GlowLayerSpec,
    GlowPlacement, GlowPulseSpec, GradientKind, GradientStopSpec, MAX_BLEED_PX, MAX_BLUR_PX,
    MAX_BORDER_WIDTH_PX, MAX_DECORATION_BORDERS, MAX_DECORATION_GLOWS,
    MAX_DECORATION_GRADIENT_STOPS, MAX_DECORATION_RULES, MAX_DECORATION_SHADOWS, MAX_OFFSET_PX,
    MAX_RADIUS_PX, MAX_SPREAD_PX, MIN_SPREAD_PX, RadiusKind, RulePredicate, ShadowLayerSpec,
    StringMatcher, WindowDecorationContext,
};
pub use layout_contract::{
    Direction, DragKind, GesturePhase, LayoutEffects, LayoutEvent, LayoutValue, MovedWindow,
    TabEntrySpec, TabPosition, TabStripSpec, WorkspaceMoveRequest, WorkspaceTarget,
};
pub use night_light::{
    DEFAULT_DAY_TEMP_K, DEFAULT_NIGHT_TEMP_K, DEFAULT_TRANSITION_MINS, MAX_NIGHT_LIGHT_TEMP_K,
    MIN_NIGHT_LIGHT_TEMP_K, NightLightConfig, NightLightEvaluation, NightLightMode, clamp_kelvin,
    evaluate_night_light_kelvin,
};
pub use output::{OutputCoreState, OutputId, OutputInsets};
pub use overview::{
    AppCatalogEntry, CELL_INNER_PAD, DEFAULT_MAX_GHOST_CARDS, DEFAULT_OVERVIEW_CARD_GAP,
    DEFAULT_OVERVIEW_CELL_SIZE, DEFAULT_OVERVIEW_LABEL_GAP, DEFAULT_OVERVIEW_LABEL_HEIGHT,
    DEFAULT_OVERVIEW_ZOOM, EMPTY_SECTION_PLACEHOLDER_HEIGHT, GOOD_APP_MATCH_THRESHOLD,
    GOOD_WINDOW_MATCH_THRESHOLD, GlobalOverviewLayout, GlobalOverviewLayoutInput,
    GlobalOverviewSectionInput, GlobalOverviewWindow, MAX_GHOST_CARDS_HARD_CAP,
    MAX_OVERVIEW_CELL_SIZE, MAX_OVERVIEW_FILTER_CHARS, MIN_OVERVIEW_CELL_SIZE,
    OVERVIEW_BOTTOM_MARGIN, OVERVIEW_FILTER_HUD_INSET, OVERVIEW_MAX_CONTAINER_WIDTH,
    OVERVIEW_SIDE_MARGIN, OVERVIEW_TOP_MARGIN, OverviewCardGeometry, OverviewDirection,
    OverviewFilterResult, OverviewItemId, OverviewLayout, OverviewLayoutInput,
    OverviewSectionHeaderGeometry, OverviewSectionKind, OverviewState, OverviewWindow, ROW_GAP,
    SECTION_GAP, SECTION_HEADER_GAP, SECTION_HEADER_HEIGHT, compute_global_overview_layout,
    compute_overview_poses, derive_overview_cards, filter_overview_items, fuzzy_subsequence_score,
    hit_test_card_or_label, hit_test_card_or_label_scrolled, match_overview_window,
    rank_global_overview_items, score_app_catalog_entry, score_fuzzy_candidate,
    score_overview_window_fuzzy,
};
pub use session_lock::{DpmsMode, LidCloseAction, PowerButtonAction, SessionLockPhase};
pub use spring::{ReconciledWindow, SpringConfig, SpringReconciler, SpringScalar};

pub use action::{
    Action, AudioAction, BrightnessAction, BrightnessTarget, KeyChord, KeyModifiers, MediaAction,
    NotificationAction,
};
pub use effect::Effect;
pub use geometry::{
    Anchor, DEFAULT_WORKSPACE_COUNT, DecorationStyle, MAX_WORKSPACE_COUNT, MIN_WORKSPACE_COUNT,
    Rect, Size, WindowId, WindowPose, WindowSizeHints, clamp_workspace_count,
};
pub use layout_engine::{
    LayoutEngine, LayoutInput, LayoutOutput, LayoutWindow, MasterFallbackLayout, WorkspaceSummary,
};

/// Default inner spacing in logical pixels between adjacent tiled windows.
pub const DEFAULT_INNER_GAP: i32 = 10;
/// Default outer spacing in logical pixels between tiled windows and screen edges.
pub const DEFAULT_OUTER_GAP: i32 = 12;
/// Maximum allowed inner or outer window spacing in logical pixels (`0..=64`).
pub const MAX_WINDOW_GAP: i32 = 64;
/// Minimum allowed master split ratio.
pub const MIN_MASTER_RATIO: f32 = 0.20;
/// Maximum allowed master split ratio.
pub const MAX_MASTER_RATIO: f32 = 0.80;
/// Default master layout plugin identifier.
pub const DEFAULT_LAYOUT_ID: &str = "kylver.master";
/// Bundled dwindle layout plugin identifier.
pub const DWINDLE_LAYOUT_ID: &str = "kylver.dwindle";
/// Bundled free-floating layout plugin identifier.
pub const FLOATING_LAYOUT_ID: &str = "kylver.floating";
/// Bundled horizontal scrolling layout plugin identifier.
pub const SCROLL_LAYOUT_ID: &str = "kylver.scroll";
/// Default master split ratio.
pub const DEFAULT_MASTER_RATIO: f32 = 0.55;
/// Minimum floating window width in logical pixels.
pub const MIN_WINDOW_WIDTH: f32 = 160.0;
/// Minimum floating window height in logical pixels.
pub const MIN_WINDOW_HEIGHT: f32 = 100.0;
/// Minimum horizontal pixels of a floating window kept inside the owning output's usable area
/// after interactive moves or explicit rect updates so the window remains reachable.
const MIN_FLOATING_VISIBLE_X: f32 = 48.0;
/// Minimum vertical pixels (covering the titlebar strip) of a floating window kept inside the
/// owning output's usable area so the window remains grabbable.
const MIN_FLOATING_VISIBLE_Y: f32 = 32.0;
/// Drag distance threshold (in logical pixels) before a lone tiled window detaches into floating.
const DETACH_DRAG_THRESHOLD_PX: f32 = 8.0;
/// Elevated `z_index` for maximized tiled windows (above regular tiled slots, below floating).
const MAXIMIZED_TILED_Z: i32 = 50;
/// Elevated `z_index` for floating windows.
pub(crate) const FLOATING_BASE_Z: i32 = 100;
/// Elevated `z_index` for background fullscreen windows behind the active fullscreen window.
const FULLSCREEN_INACTIVE_Z: i32 = FULLSCREEN_Z - 1;
/// Elevated `z_index` for fullscreen windows covering the entire output.
const FULLSCREEN_Z: i32 = 500;
/// Elevated `z_index` for the actively dragged window.
const DRAG_ACTIVE_Z: i32 = 1000;
/// Maximum modal parent chain depth traversed when checking modal ancestry (matches compositor).
const MAX_MODAL_ANCESTOR_HOPS: usize = 16;

/// Adjacent pair of stack windows sharing a horizontal divider during a tiled resize grab.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StackDividerGrab {
    /// Stack window above the moved horizontal divider.
    pub upper: WindowId,
    /// Stack window below the moved horizontal divider.
    pub lower: WindowId,
    /// `upper`'s relative weight at grab start.
    pub start_upper_weight: f32,
    /// `lower`'s relative weight at grab start.
    pub start_lower_weight: f32,
    /// Sum of all stack weights at grab start (preserved constant for exact 1:1 tracking).
    pub total_stack_weight: f32,
    /// Number of windows in the stack column.
    pub stack_count: usize,
}

/// Edges actively pulled during an interactive window resize grab.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct ResizeEdges {
    /// Pulling the left edge (adjusts `x` and `width`, keeping right edge anchored).
    pub left: bool,
    /// Pulling the right edge (adjusts `width`, keeping left edge anchored).
    pub right: bool,
    /// Pulling the top edge (adjusts `y` and `height`, keeping bottom edge anchored).
    pub top: bool,
    /// Pulling the bottom edge (adjusts `height`, keeping top edge anchored).
    pub bottom: bool,
}

impl ResizeEdges {
    /// Top edge only.
    pub const TOP: Self = Self {
        left: false,
        right: false,
        top: true,
        bottom: false,
    };
    /// Bottom edge only.
    pub const BOTTOM: Self = Self {
        left: false,
        right: false,
        top: false,
        bottom: true,
    };
    /// Left edge only.
    pub const LEFT: Self = Self {
        left: true,
        right: false,
        top: false,
        bottom: false,
    };
    /// Right edge only.
    pub const RIGHT: Self = Self {
        left: false,
        right: true,
        top: false,
        bottom: false,
    };
    /// Top-left corner.
    pub const TOP_LEFT: Self = Self {
        left: true,
        right: false,
        top: true,
        bottom: false,
    };
    /// Top-right corner.
    pub const TOP_RIGHT: Self = Self {
        left: false,
        right: true,
        top: true,
        bottom: false,
    };
    /// Bottom-left corner.
    pub const BOTTOM_LEFT: Self = Self {
        left: true,
        right: false,
        top: false,
        bottom: true,
    };
    /// Bottom-right corner.
    pub const BOTTOM_RIGHT: Self = Self {
        left: false,
        right: true,
        top: false,
        bottom: true,
    };

    /// Returns `true` when no edges are selected.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        !self.left && !self.right && !self.top && !self.bottom
    }

    /// Resolves which edges/corners to pull from a pointer position inside `rect` using a 3×3
    /// edge/corner grid (falling back to the nearest corner quadrant in the center cell).
    #[must_use]
    pub fn from_pointer(rect: Rect, pointer: (f32, f32)) -> Self {
        let rx = ((pointer.0 - rect.x) / rect.width.max(1.0)).clamp(0.0, 1.0);
        let ry = ((pointer.1 - rect.y) / rect.height.max(1.0)).clamp(0.0, 1.0);

        let left = rx < (1.0 / 3.0);
        let right = rx > (2.0 / 3.0);
        let top = ry < (1.0 / 3.0);
        let bottom = ry > (2.0 / 3.0);

        if left || right || top || bottom {
            Self {
                left,
                right,
                top,
                bottom,
            }
        } else {
            Self {
                left: rx < 0.5,
                right: rx >= 0.5,
                top: ry < 0.5,
                bottom: ry >= 0.5,
            }
        }
    }
}

/// Active interactive pointer grab state (`Mod+LeftClick-drag` or `Mod+RightClick-drag`).
#[derive(Debug, Clone, PartialEq)]
pub enum ActiveGrab {
    /// Interactive window reposition (`Mod+LeftClick-drag`).
    Move {
        /// Grabbed window ID.
        window: WindowId,
        /// Pointer coordinates when the drag began.
        start_pointer: (f32, f32),
        /// Window rect when the drag began.
        start_rect: Rect,
        /// Latest pointer coordinates.
        current_pointer: (f32, f32),
        /// Tiled window currently hovered as a swap target, if any.
        hovered_target: Option<WindowId>,
        /// Whether the window was already floating when the drag started.
        was_floating: bool,
        /// Output owning the window when the drag began.
        origin_output: OutputId,
        /// Output currently hovered by the pointer during the drag, if any.
        hovered_output: Option<OutputId>,
        /// Pre-drag tiled slot rectangles (`WindowId -> Rect`) snapshotted at [`Action::BeginMove`]
        /// so drop-target hit-testing stays frozen and never oscillates during live layout preview.
        snapshot_tiled_rects: BTreeMap<WindowId, Rect>,
    },
    /// Interactive window resize (`Mod+RightClick-drag`).
    Resize {
        /// Grabbed window ID.
        window: WindowId,
        /// Pointer coordinates when the resize began.
        start_pointer: (f32, f32),
        /// Latest pointer coordinates.
        current_pointer: (f32, f32),
        /// Window rect when the resize began.
        start_rect: Rect,
        /// `master_ratio` when the resize began.
        start_master_ratio: f32,
        /// Signed factor (`-1`, `0`, or `+1`) mapping horizontal pointer delta `dx` to
        /// `master_ratio` delta based on which side of the horizontal split the grabbed window
        /// occupies and which horizontal edge was grabbed.
        horizontal_ratio_sign: i8,
        /// Adjacent stack divider pair when resizing a stack window vertically, if any.
        stack_divider: Option<StackDividerGrab>,
        /// Edges actively pulled during this resize grab.
        edges: ResizeEdges,
        /// Whether the resize operates in free-floating mode vs tiled layout parameters.
        floating_mode: bool,
    },
}

/// Effective suspension state tracked by the host compositor for a stashed window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StashSuspendState {
    /// Normal visible or off-workspace window (not stashed).
    #[default]
    Active,
    /// Stashed, kept active because an exemption matched (media, stream, inhibitor, allowlist).
    StashedExempt,
    /// Stashed with Wayland `xdg_toplevel::State::Suspended` only (e.g. multi-window scope or
    /// `stash.enable_freeze = false`).
    WaylandSuspended,
    /// Stashed with both Wayland `xdg_toplevel::State::Suspended` and OS process freezing via
    /// `systemd --user` `FreezeUnit` / `ThawUnit`.
    ProcessFrozen,
}

impl StashSuspendState {
    /// Returns the canonical wire string representation for IPC snapshots and CLI output.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::StashedExempt => "stashed_exempt",
            Self::WaylandSuspended => "wayland_suspended",
            Self::ProcessFrozen => "process_frozen",
        }
    }
}

/// Resolution mode when closing the `Mod+O` overview.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseOverviewMode {
    /// Cancel overview and restore `origin_output`, `origin_workspace`, and `origin_window`
    /// without rearranging primary slot `0`.
    Cancel,
    /// Confirm the selected item: switch to a normal window's output & workspace and focus it in
    /// place (raising floating windows and scrolling into view on `scroll` without reordering
    /// `dwindle`/`master` slot `0`), or unstash and pull a stashed window into `origin_workspace`
    /// on `origin_output` promoted to primary slot `0`.
    Confirm,
    /// Pull the selected window (normal or stashed) into `origin_workspace` on `origin_output`,
    /// unstashing if needed, and promote/focus it.
    PullToCurrent,
}

/// Three-geometry state tracked per managed toplevel window.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowState {
    /// Unique identifier.
    pub id: WindowId,
    /// 1-based workspace ID owning this window.
    pub workspace: u32,
    /// Last logical size requested via `xdg_toplevel::configure`.
    pub configured_size: Size,
    /// Last buffer size actually committed by the Wayland client.
    pub committed_size: Size,
    /// Target visual pose computed by the active layout engine or interactive grab.
    pub desired_pose: WindowPose,
    /// Last layout-computed tiled rect (used for drop-target hit testing during drags).
    pub tiled_rect: Rect,
    /// Whether the window is currently floating rather than tiled.
    pub floating: bool,
    /// Whether the window is currently fullscreen (covers the entire output including top bar).
    pub fullscreen: bool,
    /// Whether the window is currently maximized (occupies the full usable workspace area).
    pub maximized: bool,
    /// Explicit floating bounds when `floating == true`.
    pub floating_rect: Option<Rect>,
    /// Saved floating bounds prior to maximizing, restored when unmaximizing a floating window.
    pub pre_maximize_floating_rect: Option<Rect>,
    /// Relative layout weight (e.g. stack height weight, default `1.0`).
    pub weight: f32,
    /// Whether the window is currently activated/focused.
    pub activated: bool,
    /// Whether the last configure marked this window as tiled (`TiledLeft|Right|Top|Bottom`).
    pub configured_tiled: bool,
    /// Whether the last configure marked this window as `Fullscreen`.
    pub configured_fullscreen: bool,
    /// Whether the last configure marked this window as `Maximized`.
    pub configured_maximized: bool,
    /// Whether the last configure marked this window as `Suspended` (`xdg-shell` v6+).
    pub configured_suspended: bool,
    /// Whether the window currently resides in the hidden Window Stash (`Mod+S`).
    pub stashed: bool,
    /// Workspace the window occupied immediately before entering the Window Stash.
    pub stash_origin_workspace: Option<u32>,
    /// Effective suspension state mirrored from host compositor feedback.
    pub stash_suspend_state: StashSuspendState,
    /// Whether the window currently demands attention (e.g. rejected activation or system bell).
    pub urgent: bool,
    /// Wayland `app_id` or X11 `WM_CLASS` (empty when unset).
    pub app_id: String,
    /// Window title (empty when unset).
    pub title: String,
    /// Outer-frame size constraints derived from client `min_size` / `max_size` plus active SSD
    /// chrome insets (`0` = unconstrained).
    pub size_hints: WindowSizeHints,
}

/// Pure compositor model driven by [`reduce`] / [`reduce_with_layout`].
#[derive(Debug, Clone)]
pub struct CompositorState {
    outputs: BTreeMap<OutputId, OutputCoreState>,
    focused_output: OutputId,
    workspace_output: BTreeMap<u32, OutputId>,
    output_size: Size,
    top_inset: i32,
    outer_gap: i32,
    inner_gap: i32,
    workspace_master_ratios: BTreeMap<u32, f32>,
    workspace_count: u32,
    active_workspace: u32,
    prev_workspace: u32,
    default_layout_id: String,
    available_layouts: Vec<String>,
    workspace_layouts: BTreeMap<u32, String>,
    next_id: u64,
    order: Vec<WindowId>,
    stash_order: Vec<WindowId>,
    windows: BTreeMap<WindowId, WindowState>,
    focused: Option<WindowId>,
    last_tiled_focus: BTreeMap<u32, WindowId>,
    last_floating_focus: BTreeMap<u32, WindowId>,
    last_fullscreen_focus: BTreeMap<u32, WindowId>,
    last_maximized_focus: BTreeMap<u32, WindowId>,
    workspace_focus_history: BTreeMap<u32, Vec<WindowId>>,
    modal_parents: BTreeMap<WindowId, WindowId>,
    active_grab: Option<ActiveGrab>,
    drag_plugin_handled: bool,
    snap_tiled_springs: bool,
    drop_preview: Option<Rect>,
    overview: OverviewState,
    overview_saved_decorations: BTreeMap<WindowId, DecorationStyle>,
    overview_saved_poses: BTreeMap<WindowId, WindowPose>,
    app_catalog: Vec<AppCatalogEntry>,
    session_lock: SessionLockPhase,
    pre_lock_focus: Option<WindowId>,
    dpms_on: bool,
}

impl CompositorState {
    /// Creates a new compositor state for a single default output ([`OutputId::DEFAULT`]) of
    /// `output_size`.
    #[must_use]
    pub fn new(output_size: Size) -> Self {
        let primary = OutputCoreState::default_primary(output_size);
        let mut outputs = BTreeMap::new();
        outputs.insert(OutputId::DEFAULT, primary);
        let mut workspace_output = BTreeMap::new();
        workspace_output.insert(1, OutputId::DEFAULT);
        Self {
            outputs,
            focused_output: OutputId::DEFAULT,
            workspace_output,
            output_size,
            top_inset: 0,
            outer_gap: DEFAULT_OUTER_GAP,
            inner_gap: DEFAULT_INNER_GAP,
            workspace_master_ratios: BTreeMap::new(),
            workspace_count: DEFAULT_WORKSPACE_COUNT,
            active_workspace: 1,
            prev_workspace: 1,
            default_layout_id: DEFAULT_LAYOUT_ID.to_owned(),
            available_layouts: vec![DEFAULT_LAYOUT_ID.to_owned()],
            workspace_layouts: BTreeMap::new(),
            next_id: 1,
            order: Vec::new(),
            stash_order: Vec::new(),
            windows: BTreeMap::new(),
            focused: None,
            last_tiled_focus: BTreeMap::new(),
            last_floating_focus: BTreeMap::new(),
            last_fullscreen_focus: BTreeMap::new(),
            last_maximized_focus: BTreeMap::new(),
            workspace_focus_history: BTreeMap::new(),
            modal_parents: BTreeMap::new(),
            active_grab: None,
            drag_plugin_handled: false,
            snap_tiled_springs: false,
            drop_preview: None,
            overview: OverviewState::default(),
            overview_saved_decorations: BTreeMap::new(),
            overview_saved_poses: BTreeMap::new(),
            app_catalog: Vec::new(),
            session_lock: SessionLockPhase::Unlocked,
            pre_lock_focus: None,
            dpms_on: true,
        }
    }

    /// Returns `true` when the session is in any locked phase (`Locking`, `Locked`, or
    /// `LockedCrashed`).
    #[must_use]
    pub const fn is_locked(&self) -> bool {
        self.session_lock.is_locked()
    }

    /// Returns the current [`SessionLockPhase`].
    #[must_use]
    pub const fn session_lock_phase(&self) -> SessionLockPhase {
        self.session_lock
    }

    /// Returns `true` when display outputs are powered on (DPMS active).
    #[must_use]
    pub const fn is_dpms_on(&self) -> bool {
        self.dpms_on
    }

    /// Returns the configured inner spacing in logical pixels between adjacent tiled windows
    /// (`0..=MAX_WINDOW_GAP`).
    #[must_use]
    pub const fn inner_gap(&self) -> i32 {
        self.inner_gap
    }

    /// Returns the configured outer spacing in logical pixels between tiled windows and screen
    /// edges (`0..=MAX_WINDOW_GAP`).
    #[must_use]
    pub const fn outer_gap(&self) -> i32 {
        self.outer_gap
    }

    /// Updates tiled window inner and outer spacing (clamped to `0..=MAX_WINDOW_GAP`).
    ///
    /// Returns `true` if either gap changed. Callers driving layouts live should dispatch
    /// [`Action::SetWindowGaps`] so active workspaces are immediately re-laid out and clients
    /// receive updated `ConfigureWindow` effects.
    pub fn set_window_gaps(&mut self, inner_gap: i32, outer_gap: i32) -> bool {
        let clamped_inner = inner_gap.clamp(0, MAX_WINDOW_GAP);
        let clamped_outer = outer_gap.clamp(0, MAX_WINDOW_GAP);
        if self.inner_gap == clamped_inner && self.outer_gap == clamped_outer {
            return false;
        }
        self.inner_gap = clamped_inner;
        self.outer_gap = clamped_outer;
        true
    }

    /// Synchronizes cached focused-output accessors (`output_size`, `top_inset`,
    /// `active_workspace`, `prev_workspace`) from `self.outputs[&self.focused_output]`.
    fn sync_focused_output_cache(&mut self) {
        if let Some(out) = self.outputs.get(&self.focused_output) {
            self.output_size = out.logical_size();
            self.top_inset = out.insets.top.max(0);
            self.active_workspace = out.active_workspace.max(1);
            self.prev_workspace = out.prev_workspace.max(1);
        }
    }

    /// Returns all known outputs indexed by [`OutputId`].
    #[must_use]
    pub const fn outputs(&self) -> &BTreeMap<OutputId, OutputCoreState> {
        &self.outputs
    }

    /// Returns the pure state of a specific output, if registered.
    #[must_use]
    pub fn output(&self, id: OutputId) -> Option<&OutputCoreState> {
        self.outputs.get(&id)
    }

    /// Returns the currently focused [`OutputId`].
    #[must_use]
    pub const fn focused_output(&self) -> OutputId {
        self.focused_output
    }

    /// Returns the [`OutputCoreState`] of the currently focused output, if present.
    #[must_use]
    pub fn focused_output_state(&self) -> Option<&OutputCoreState> {
        self.outputs.get(&self.focused_output)
    }

    /// Returns the independent enabled [`OutputId`] containing global logical point `(px, py)`.
    #[must_use]
    pub fn output_at(&self, px: f32, py: f32) -> Option<OutputId> {
        self.outputs
            .values()
            .find(|out| out.is_independent() && out.logical_rect.contains(px, py))
            .map(|out| out.id)
    }

    /// Returns the owning [`OutputId`] for `workspace`, falling back to [`Self::focused_output`]
    /// when the workspace has not yet been bound to a specific output.
    #[must_use]
    pub fn workspace_output(&self, workspace: u32) -> OutputId {
        if let Some(&id) = self.workspace_output.get(&workspace)
            && self
                .outputs
                .get(&id)
                .is_some_and(OutputCoreState::is_independent)
        {
            return id;
        }
        if let Some(out) = self
            .outputs
            .values()
            .find(|out| out.is_independent() && out.active_workspace == workspace)
        {
            return out.id;
        }
        self.focused_output
    }

    /// Returns the full workspace-to-output ownership map.
    #[must_use]
    pub const fn workspace_output_map(&self) -> &BTreeMap<u32, OutputId> {
        &self.workspace_output
    }

    /// Returns the [`OutputId`] currently displaying `workspace`, if any independent output has it
    /// active.
    #[must_use]
    pub fn output_displaying_workspace(&self, workspace: u32) -> Option<OutputId> {
        self.outputs
            .values()
            .find(|out| out.is_independent() && out.active_workspace == workspace)
            .map(|out| out.id)
    }

    /// Returns `true` if `workspace` is currently visible on at least one independent output.
    #[must_use]
    pub fn is_workspace_visible(&self, workspace: u32) -> bool {
        if self.outputs.is_empty() {
            return workspace == self.active_workspace;
        }
        self.output_displaying_workspace(workspace).is_some()
    }

    /// Returns the owning [`OutputId`] for window `id`, if the window exists.
    #[must_use]
    pub fn output_for_window(&self, id: WindowId) -> Option<OutputId> {
        let win = self.windows.get(&id)?;
        Some(self.workspace_output(win.workspace))
    }

    /// Returns the active workspace IDs across all independent enabled outputs, ordered by
    /// [`OutputId`].
    #[must_use]
    pub fn active_workspaces(&self) -> Vec<u32> {
        self.outputs
            .values()
            .filter(|out| out.is_independent())
            .map(|out| out.active_workspace)
            .collect()
    }

    /// Returns the global logical origin `(x, y)` of the output-local layout space for
    /// `workspace` (`(output.logical_rect.x + insets.left, output.logical_rect.y)`), defaulting
    /// to `(0.0, 0.0)` when no owning output is present.
    #[must_use]
    pub fn output_layout_origin(&self, workspace: u32) -> (f32, f32) {
        self.outputs
            .get(&self.workspace_output(workspace))
            .map_or((0.0, 0.0), |out| {
                let insets = out.insets.clamped();
                (out.logical_rect.x + insets.left as f32, out.logical_rect.y)
            })
    }

    /// Allocates the next monotonic [`WindowId`].
    pub fn allocate_window_id(&mut self) -> WindowId {
        let id = WindowId(self.next_id);
        self.next_id = self.next_id.saturating_add(1);
        id
    }

    /// Returns the current logical output dimensions of the focused output.
    #[must_use]
    pub const fn output_size(&self) -> Size {
        self.output_size
    }

    /// Returns the reserved top strut height (e.g. top status bar) of the focused output in
    /// logical pixels.
    #[must_use]
    pub const fn top_inset(&self) -> i32 {
        self.top_inset
    }

    /// Returns the currently active 1-based workspace ID on the focused output.
    #[must_use]
    pub const fn active_workspace(&self) -> u32 {
        self.active_workspace
    }

    /// Returns the previously active 1-based workspace ID on the focused output (used by
    /// `FocusWorkspacePrevious`).
    #[must_use]
    pub const fn prev_workspace(&self) -> u32 {
        self.prev_workspace
    }

    /// Returns `true` when the active layout plugin requested 1:1 spring snapping for tiled
    /// windows (e.g. during a live touchpad swipe or live interactive resize).
    #[must_use]
    pub const fn snap_tiled_springs(&self) -> bool {
        self.snap_tiled_springs
    }

    /// Returns the optional drop-zone preview rectangle emitted by a stateful layout or
    /// cross-output move drag.
    #[must_use]
    pub const fn drop_preview(&self) -> Option<Rect> {
        self.drop_preview
    }

    /// Returns the current [`OverviewState`].
    #[must_use]
    pub const fn overview(&self) -> &OverviewState {
        &self.overview
    }

    /// Updates `[overview]` configuration (`cell_size` clamped to
    /// [`MIN_OVERVIEW_CELL_SIZE`]..=[`MAX_OVERVIEW_CELL_SIZE`], `max_ghost_cards` clamped to
    /// `0..=MAX_GHOST_CARDS_HARD_CAP`) and recomputes overview layout immediately if active.
    pub fn set_overview_config(&mut self, cell_size: f32, max_ghost_cards: usize) {
        let clamped_cell = if cell_size.is_finite() {
            cell_size.clamp(MIN_OVERVIEW_CELL_SIZE, MAX_OVERVIEW_CELL_SIZE)
        } else {
            DEFAULT_OVERVIEW_CELL_SIZE
        };
        let clamped_ghosts = max_ghost_cards.min(MAX_GHOST_CARDS_HARD_CAP);
        self.overview.cell_size = clamped_cell;
        self.overview.max_ghost_cards = clamped_ghosts;
        if self.overview.active {
            apply_overview_filter(self, &mut None, false);
            apply_layout(self, &mut None);
        }
    }

    /// Returns the synced Start Menu desktop application catalog used for ghost overview cards.
    #[must_use]
    pub fn app_catalog(&self) -> &[AppCatalogEntry] {
        &self.app_catalog
    }

    /// Returns `true` when the global `Mod+O` overview mode is active.
    #[must_use]
    pub const fn is_overview_active(&self) -> bool {
        self.overview.active
    }

    /// Returns the preserved pre-overview desktop [`WindowPose`] for `id` while overview mode is
    /// active (used by non-focused outputs and isolated window captures so they keep rendering at
    /// their normal desktop geometry instead of the focused output's overview grid coordinates).
    #[must_use]
    pub fn pre_overview_pose(&self, id: WindowId) -> Option<&WindowPose> {
        self.overview_saved_poses.get(&id)
    }

    /// Returns the active layout plugin ID for workspace `ws`.
    #[must_use]
    pub fn workspace_layout_id(&self, ws: u32) -> &str {
        self.workspace_layouts
            .get(&ws)
            .map(String::as_str)
            .unwrap_or(self.default_layout_id.as_str())
    }

    /// Returns the map of explicit per-workspace layout selections (`workspace_id -> layout_id`).
    #[must_use]
    pub const fn workspace_layouts(&self) -> &BTreeMap<u32, String> {
        &self.workspace_layouts
    }

    /// Returns the active layout plugin ID for the focused output's visible workspace.
    #[must_use]
    pub fn active_layout_id(&self) -> &str {
        self.workspace_layout_id(self.active_workspace)
    }

    /// Returns `true` when the focused output's active workspace is using the free-floating layout
    /// plugin.
    #[must_use]
    pub fn is_floating_layout(&self) -> bool {
        self.active_layout_id() == FLOATING_LAYOUT_ID
    }

    /// Returns `true` when `workspace` is using the free-floating layout plugin.
    #[must_use]
    pub fn is_workspace_floating_layout(&self, workspace: u32) -> bool {
        self.workspace_layout_id(workspace) == FLOATING_LAYOUT_ID
    }

    /// Returns the ordered list of layout plugin IDs available for per-workspace cycling.
    #[must_use]
    pub fn available_layouts(&self) -> &[String] {
        &self.available_layouts
    }

    /// Returns `true` if any window on the focused output's active workspace is currently
    /// fullscreen.
    #[must_use]
    pub fn has_active_fullscreen(&self) -> bool {
        self.windows
            .values()
            .any(|w| !w.stashed && w.workspace == self.active_workspace && w.fullscreen)
    }

    /// Returns `true` if any window on `output`'s active workspace is currently fullscreen.
    #[must_use]
    pub fn has_fullscreen_on_output(&self, output: OutputId) -> bool {
        let Some(out) = self.outputs.get(&output) else {
            return false;
        };
        if !out.is_independent() {
            return false;
        }
        self.windows
            .values()
            .any(|w| !w.stashed && w.workspace == out.active_workspace && w.fullscreen)
    }

    /// Records or clears the active modal parent for `child` so fullscreen focus rules keep
    /// a fullscreen ancestor intact while one of its modal dialogs is focused above it.
    pub fn set_modal_parent(&mut self, child: WindowId, parent: Option<WindowId>) {
        match parent {
            Some(pid) if pid != child => {
                self.modal_parents.insert(child, pid);
            }
            _ => {
                self.modal_parents.remove(&child);
            }
        }
    }

    /// Clears all recorded modal parent links (used by the compositor before re-syncing).
    pub fn clear_modal_parents(&mut self) {
        self.modal_parents.clear();
    }

    /// Returns `true` if any managed window on workspace `ws` is currently marked urgent.
    #[must_use]
    pub fn workspace_has_urgent(&self, ws: u32) -> bool {
        self.windows
            .values()
            .any(|w| !w.stashed && w.workspace == ws && w.urgent)
    }

    /// Returns the global logical usable workspace rectangle on the output owning `workspace`.
    #[must_use]
    fn usable_rect_for_workspace(&self, workspace: u32) -> Rect {
        self.outputs
            .get(&self.workspace_output(workspace))
            .map_or_else(
                || {
                    let top = self.top_inset.max(0);
                    Rect::new(
                        0.0,
                        top as f32,
                        self.output_size.width.max(1) as f32,
                        (self.output_size.height - top).max(1) as f32,
                    )
                },
                OutputCoreState::usable_global_rect,
            )
    }

    /// Returns the configured minimum number of persistent workspace slots (`1..=10`, default
    /// [`DEFAULT_WORKSPACE_COUNT`]).
    #[must_use]
    pub const fn workspace_count(&self) -> u32 {
        self.workspace_count
    }

    /// Updates the configured minimum number of persistent workspace slots, clamping `count` into
    /// `1..=10`. Returns `true` if the configured count changed.
    ///
    /// Lowering `workspace_count` never hides or orphans open windows on higher-numbered
    /// workspaces: [`Self::configured_workspace_summaries`] and [`Self::max_workspace_id`]
    /// continue to include any occupied or active workspace above `workspace_count`.
    pub const fn set_workspace_count(&mut self, count: u32) -> bool {
        let clamped = clamp_workspace_count(count);
        if self.workspace_count == clamped {
            return false;
        }
        self.workspace_count = clamped;
        true
    }

    /// Returns the highest reachable workspace ID across [`Self::workspace_count`], active
    /// workspaces on all independent outputs, and any non-stashed open windows.
    #[must_use]
    pub fn max_workspace_id(&self) -> u32 {
        let mut max_ws = clamp_workspace_count(self.workspace_count);
        max_ws = max_ws.max(self.active_workspace.max(1));
        for out in self.outputs.values().filter(|o| o.is_independent()) {
            max_ws = max_ws.max(out.active_workspace.max(1));
        }
        for win in self.windows.values().filter(|w| !w.stashed) {
            max_ws = max_ws.max(win.workspace.max(1));
        }
        max_ws
    }

    /// Returns ordered summaries of workspaces `1..=self.workspace_count()` plus any higher
    /// occupied or active workspaces.
    #[must_use]
    pub fn configured_workspace_summaries(&self) -> Vec<WorkspaceSummary> {
        self.workspace_summaries(self.workspace_count)
    }

    /// Returns ordered summaries of workspaces `1..=min_slots` plus any higher occupied/active
    /// workspaces.
    #[must_use]
    pub fn workspace_summaries(&self, min_slots: u32) -> Vec<WorkspaceSummary> {
        let mut counts: BTreeMap<u32, usize> = BTreeMap::new();
        for id in 1..=min_slots.max(1) {
            counts.insert(id, 0);
        }
        counts.entry(self.active_workspace).or_insert(0);
        for out in self.outputs.values().filter(|o| o.is_independent()) {
            counts.entry(out.active_workspace).or_insert(0);
        }
        for win in self.windows.values().filter(|w| !w.stashed) {
            *counts.entry(win.workspace).or_insert(0) += 1;
        }
        counts
            .into_iter()
            .map(|(id, window_count)| WorkspaceSummary {
                id,
                window_count,
                active: self.is_workspace_visible(id),
            })
            .collect()
    }

    /// Returns the master split ratio for `workspace`, defaulting to [`DEFAULT_MASTER_RATIO`]
    /// when the workspace has not been resized.
    #[must_use]
    pub fn workspace_master_ratio(&self, workspace: u32) -> f32 {
        self.workspace_master_ratios
            .get(&workspace)
            .copied()
            .unwrap_or(DEFAULT_MASTER_RATIO)
    }

    /// Returns the map of explicit per-workspace master split ratios
    /// (`workspace_id -> master_ratio`).
    #[must_use]
    pub const fn workspace_master_ratios(&self) -> &BTreeMap<u32, f32> {
        &self.workspace_master_ratios
    }

    /// Returns the current master split ratio for the focused output's active workspace.
    #[must_use]
    pub fn master_ratio(&self) -> f32 {
        self.workspace_master_ratio(self.active_workspace)
    }

    fn set_workspace_master_ratio(&mut self, workspace: u32, ratio: f32) {
        if !ratio.is_finite() {
            return;
        }
        let clamped = ratio.clamp(MIN_MASTER_RATIO, MAX_MASTER_RATIO);
        if (clamped - DEFAULT_MASTER_RATIO).abs() <= f32::EPSILON {
            self.workspace_master_ratios.remove(&workspace);
        } else {
            self.workspace_master_ratios.insert(workspace, clamped);
        }
    }

    /// Returns the currently focused window, if any.
    #[must_use]
    pub const fn focused_window(&self) -> Option<WindowId> {
        self.focused
    }

    /// Returns the active interactive pointer grab, if any.
    #[must_use]
    pub const fn active_grab(&self) -> Option<&ActiveGrab> {
        self.active_grab.as_ref()
    }

    /// Returns the currently grabbed window ID, if an interactive drag or resize is in progress.
    #[must_use]
    pub const fn grabbed_window(&self) -> Option<WindowId> {
        match &self.active_grab {
            Some(ActiveGrab::Move { window, .. } | ActiveGrab::Resize { window, .. }) => {
                Some(*window)
            }
            None => None,
        }
    }

    /// Returns the hovered drop-target tiled window during a live tiled move drag, if any.
    #[must_use]
    pub const fn active_drop_target(&self) -> Option<WindowId> {
        match &self.active_grab {
            Some(ActiveGrab::Move { hovered_target, .. }) => *hovered_target,
            _ => None,
        }
    }

    /// Returns the ordered list of managed non-stashed window IDs.
    #[must_use]
    pub fn window_order(&self) -> &[WindowId] {
        &self.order
    }

    /// Returns live stashed window IDs in canonical insertion order.
    #[must_use]
    pub fn stashed_window_order(&self) -> Vec<WindowId> {
        self.stash_order
            .iter()
            .copied()
            .filter(|id| self.windows.get(id).is_some_and(|w| w.stashed))
            .collect()
    }

    /// Returns `true` if window `id` exists and is currently in the hidden Window Stash.
    #[must_use]
    pub fn is_window_stashed(&self, id: WindowId) -> bool {
        self.windows.get(&id).is_some_and(|w| w.stashed)
    }

    /// Returns the number of windows currently residing in the hidden Window Stash.
    #[must_use]
    pub fn stash_len(&self) -> usize {
        self.stash_order
            .iter()
            .filter(|id| self.windows.get(id).is_some_and(|w| w.stashed))
            .count()
    }

    /// Returns the state of a specific window.
    #[must_use]
    pub fn window(&self, id: WindowId) -> Option<&WindowState> {
        self.windows.get(&id)
    }

    /// Returns the last focused fullscreen window recorded for `workspace`, if any.
    #[must_use]
    pub fn last_fullscreen_focus(&self, workspace: u32) -> Option<WindowId> {
        self.last_fullscreen_focus.get(&workspace).copied()
    }

    /// Returns the last focused maximized tiled window recorded for `workspace`, if any.
    #[must_use]
    pub fn last_maximized_focus(&self, workspace: u32) -> Option<WindowId> {
        self.last_maximized_focus.get(&workspace).copied()
    }

    /// Returns all currently visible windows across all independent outputs ordered by ascending
    /// `z_index` (back-to-front for rendering).
    #[must_use]
    pub fn windows_back_to_front(&self) -> Vec<&WindowState> {
        let mut list: Vec<&WindowState> = self
            .windows
            .values()
            .filter(|w| !w.stashed && self.is_workspace_visible(w.workspace))
            .collect();
        list.sort_by_key(|w| (w.desired_pose.z_index, w.id));
        list
    }

    /// Returns all visible windows on `output`'s active workspace ordered by ascending `z_index`
    /// (back-to-front for per-output rendering).
    #[must_use]
    pub fn windows_back_to_front_on_output(&self, output: OutputId) -> Vec<&WindowState> {
        let Some(out) = self.outputs.get(&output) else {
            return Vec::new();
        };
        if !out.is_independent() {
            return Vec::new();
        }
        let ws = out.active_workspace;
        let mut list: Vec<&WindowState> = self
            .windows
            .values()
            .filter(|w| !w.stashed && w.workspace == ws)
            .collect();
        list.sort_by_key(|w| (w.desired_pose.z_index, w.id));
        list
    }

    /// Returns ordered window IDs belonging to the currently active workspace.
    #[must_use]
    pub fn active_workspace_window_order(&self) -> Vec<WindowId> {
        self.workspace_window_order(self.active_workspace)
    }

    /// Returns ordered non-stashed window IDs belonging to `workspace`.
    #[must_use]
    pub fn workspace_window_order(&self, workspace: u32) -> Vec<WindowId> {
        self.order
            .iter()
            .copied()
            .filter(|id| {
                self.windows
                    .get(id)
                    .is_some_and(|w| !w.stashed && w.workspace == workspace)
            })
            .collect()
    }

    /// Hit-tests visible windows front-to-back against a global logical pointer position.
    ///
    /// When global overview mode is active, hit-tests all currently matched overview window cards
    /// (`overview.items`) front-to-back after applying `(overview.camera_x, overview.camera_y)`.
    #[must_use]
    pub fn window_at(&self, px: f32, py: f32) -> Option<(WindowId, f32, f32)> {
        if self.overview.active {
            let cx = px + self.overview.camera_x;
            let cy = py + self.overview.camera_y;
            let mut list: Vec<&WindowState> = self
                .overview
                .items
                .iter()
                .filter_map(|id| self.windows.get(id))
                .filter(|w| !w.desired_pose.hidden && w.desired_pose.opacity > 0.01)
                .collect();
            list.sort_by_key(|w| (w.desired_pose.z_index, w.id));
            for win in list.into_iter().rev() {
                if let Some((lx, ly)) = win.desired_pose.hit_test_local(cx, cy) {
                    return Some((win.id, lx, ly));
                }
            }
            return None;
        }
        let mut list = self.windows_back_to_front();
        for win in list.drain(..).rev() {
            if let Some((lx, ly)) = win.desired_pose.hit_test_local(px, py) {
                return Some((win.id, lx, ly));
            }
        }
        None
    }

    /// Builds an output-local [`LayoutInput`] snapshot for all windows on the focused output's
    /// active workspace (both tiled and pinned floating so `.luau` layouts own focus and z-index
    /// behavior).
    #[must_use]
    pub fn layout_input(&self) -> LayoutInput {
        self.layout_input_for_workspace(self.active_workspace)
    }

    /// Builds an output-local [`LayoutInput`] snapshot for all windows on `workspace` (both tiled
    /// and pinned floating so `.luau` layouts own focus and z-index behavior), sized to its owning
    /// output's logical dimensions and insets.
    #[must_use]
    pub fn layout_input_for_workspace(&self, workspace: u32) -> LayoutInput {
        let (origin_x, origin_y) = self.output_layout_origin(workspace);
        let mut windows = Vec::new();
        for &id in &self.order {
            if let Some(win) = self.windows.get(&id)
                && !win.stashed
                && win.workspace == workspace
            {
                let order = windows.len();
                let floating_rect = win
                    .floating_rect
                    .or_else(|| {
                        (win.floating
                            && win.desired_pose.rect.width >= 1.0
                            && win.desired_pose.rect.height >= 1.0)
                            .then_some(win.desired_pose.rect)
                    })
                    .map(|r| Rect::new(r.x - origin_x, r.y - origin_y, r.width, r.height));
                let hints = win.size_hints.normalized();
                windows.push(LayoutWindow {
                    id,
                    order,
                    focused: self.focused == Some(id),
                    weight: win.weight,
                    committed_size: win.committed_size,
                    app_id: win.app_id.clone(),
                    title: win.title.clone(),
                    floating: win.floating,
                    fullscreen: win.fullscreen,
                    floating_rect,
                    min_width: hints.min_width,
                    min_height: hints.min_height,
                    max_width: hints.max_width,
                    max_height: hints.max_height,
                });
            }
        }
        let focused = self.focused.filter(|id| {
            self.windows
                .get(id)
                .is_some_and(|w| !w.stashed && w.workspace == workspace)
        });
        let (output_size, top_inset) = self.outputs.get(&self.workspace_output(workspace)).map_or(
            (self.output_size, self.top_inset),
            |out| {
                let insets = out.insets.clamped();
                let logical = out.logical_size();
                (
                    Size::new(
                        (logical.width - insets.left - insets.right).max(1),
                        (logical.height - insets.bottom).max(1),
                    ),
                    insets.top,
                )
            },
        );
        LayoutInput {
            workspace,
            layout_id: self.workspace_layout_id(workspace).to_owned(),
            output_size,
            top_inset,
            outer_gap: self.outer_gap,
            inner_gap: self.inner_gap,
            master_ratio: self.workspace_master_ratio(workspace),
            focused,
            windows,
        }
    }

    fn tiled_window_count_on(&self, workspace: u32) -> usize {
        self.windows
            .values()
            .filter(|w| !w.stashed && w.workspace == workspace && !w.floating)
            .count()
    }

    /// Updates the outer-frame [`WindowSizeHints`] stored on `id`. Returns `true` if the
    /// normalized hints changed.
    pub fn set_window_size_hints(&mut self, id: WindowId, hints: WindowSizeHints) -> bool {
        let normalized = hints.normalized();
        let Some(win) = self.windows.get_mut(&id) else {
            return false;
        };
        if win.size_hints == normalized {
            return false;
        }
        win.size_hints = normalized;
        true
    }

    /// Clamps a candidate `master_ratio` for `workspace` against the tiled windows'
    /// [`WindowSizeHints`] (both `min` and `max` bounds) without ever inverting `lo > hi`.
    fn clamp_master_ratio_for_size_hints(
        &self,
        workspace: u32,
        cur_ratio: f32,
        target_ratio: f32,
    ) -> f32 {
        let tiled: Vec<&WindowState> = self
            .order
            .iter()
            .filter_map(|id| self.windows.get(id))
            .filter(|w| !w.stashed && w.workspace == workspace && !w.floating)
            .collect();
        if tiled.len() < 2 {
            return target_ratio.clamp(MIN_MASTER_RATIO, MAX_MASTER_RATIO);
        }

        let (out_size, out_top_inset) = self.outputs.get(&self.workspace_output(workspace)).map_or(
            (self.output_size, self.top_inset),
            |out| {
                let insets = out.insets.clamped();
                let logical = out.logical_size();
                (
                    Size::new(
                        (logical.width - insets.left - insets.right).max(1),
                        (logical.height - insets.bottom).max(1),
                    ),
                    insets.top,
                )
            },
        );
        let usable_w = (out_size.width - self.outer_gap * 2).max(1);
        let usable_h = (out_size.height - out_top_inset - self.outer_gap * 2).max(1);
        let layout_id = self.workspace_layout_id(workspace);
        let vertical_first_split = layout_id == DWINDLE_LAYOUT_ID && usable_h > usable_w;
        let avail = if vertical_first_split {
            (usable_h - self.inner_gap).max(2) as f32
        } else {
            (usable_w - self.inner_gap).max(2) as f32
        };

        let master_hints = tiled[0].size_hints.normalized();
        let stack = &tiled[1..];
        let (master_min, master_max, stack_min, stack_max) = if vertical_first_split {
            let m_min = master_hints.min_height as f32;
            let m_max = (master_hints.max_height > 0).then_some(master_hints.max_height as f32);
            let s_min = stack
                .iter()
                .map(|w| w.size_hints.normalized().min_height)
                .max()
                .unwrap_or(0) as f32;
            let s_max = if stack.len() == 1 {
                let mh = stack[0].size_hints.normalized().max_height;
                (mh > 0).then_some(mh as f32)
            } else {
                None
            };
            (m_min, m_max, s_min, s_max)
        } else {
            let m_min = master_hints.min_width as f32;
            let m_max = (master_hints.max_width > 0).then_some(master_hints.max_width as f32);
            let s_min = stack
                .iter()
                .map(|w| w.size_hints.normalized().min_width)
                .max()
                .unwrap_or(0) as f32;
            let s_max = if stack.len() == 1 || layout_id != DWINDLE_LAYOUT_ID {
                stack
                    .iter()
                    .filter_map(|w| {
                        let mw = w.size_hints.normalized().max_width;
                        (mw > 0).then_some(mw as f32)
                    })
                    .reduce(f32::min)
            } else {
                None
            };
            (m_min, m_max, s_min, s_max)
        };

        let soft_min_lo = if master_min > 0.0 {
            master_min / avail
        } else {
            MIN_MASTER_RATIO
        };
        let soft_min_hi = if stack_min > 0.0 {
            (avail - stack_min) / avail
        } else {
            MAX_MASTER_RATIO
        };
        let soft_max_hi = master_max.map(|m| m / avail);
        let soft_max_lo = stack_max.map(|s| (avail - s) / avail);

        clamp_bounded_value(
            cur_ratio,
            target_ratio,
            MIN_MASTER_RATIO,
            MAX_MASTER_RATIO,
            soft_min_lo,
            soft_min_hi,
            soft_max_lo,
            soft_max_hi,
        )
    }

    fn tiled_slot_at_on(
        &self,
        workspace: u32,
        px: f32,
        py: f32,
        exclude: WindowId,
    ) -> Option<WindowId> {
        for &id in &self.order {
            if id == exclude {
                continue;
            }
            if let Some(win) = self.windows.get(&id)
                && !win.stashed
                && win.workspace == workspace
                && !win.floating
                && win.tiled_rect.contains(px, py)
            {
                return Some(id);
            }
        }
        None
    }

    fn tiled_slot_at_snapshot(
        &self,
        snapshot: &BTreeMap<WindowId, Rect>,
        workspace: u32,
        px: f32,
        py: f32,
        exclude: WindowId,
    ) -> Option<WindowId> {
        for &id in &self.order {
            if id == exclude {
                continue;
            }
            if let Some(win) = self.windows.get(&id)
                && !win.stashed
                && win.workspace == workspace
                && !win.floating
                && snapshot
                    .get(&id)
                    .copied()
                    .unwrap_or(win.tiled_rect)
                    .contains(px, py)
            {
                return Some(id);
            }
        }
        None
    }

    fn allocate_unused_workspace(&self, excluding_output: Option<OutputId>) -> u32 {
        let mut candidate = 1_u32;
        loop {
            let active_elsewhere = self.outputs.values().any(|out| {
                Some(out.id) != excluding_output
                    && out.is_independent()
                    && out.active_workspace == candidate
            });
            let owned_elsewhere = self
                .workspace_output
                .get(&candidate)
                .is_some_and(|&owner| Some(owner) != excluding_output);
            if !active_elsewhere && !owned_elsewhere {
                return candidate;
            }
            candidate = candidate.saturating_add(1);
            if candidate == u32::MAX {
                break;
            }
        }
        let mut fallback = 1_u32;
        while self.outputs.values().any(|out| {
            Some(out.id) != excluding_output
                && out.is_independent()
                && out.active_workspace == fallback
        }) {
            fallback = fallback.saturating_add(1);
        }
        fallback
    }

    fn fallback_independent_output(&self, excluding: OutputId) -> Option<OutputId> {
        self.outputs
            .values()
            .find(|out| out.id != excluding && out.is_independent())
            .map(|out| out.id)
    }
}

/// Returns `true` when `action` must be suppressed as a strict no-op while
/// [`CompositorState::is_locked`] is `true`.
const fn is_blocked_while_locked(action: &Action) -> bool {
    match action {
        Action::SwitchWorkspace(_)
        | Action::SwitchWorkspaceOnOutput { .. }
        | Action::FocusWorkspaceDelta(_)
        | Action::FocusWorkspacePrevious
        | Action::MoveFocusedToWorkspace(_)
        | Action::MoveWindowsToWorkspace { .. }
        | Action::MoveWindowToOutput { .. }
        | Action::FocusOutput { .. }
        | Action::FocusOutputDirection(_)
        | Action::CycleWorkspaceLayout
        | Action::SetWorkspaceLayout(_)
        | Action::LayoutCommand { .. }
        | Action::LayoutGesture { .. }
        | Action::LayoutScrollAxis { .. }
        | Action::FocusWindow { .. }
        | Action::FocusNext
        | Action::FocusPrev
        | Action::FocusDirection(_)
        | Action::MoveDirection(_)
        | Action::SwapMaster
        | Action::CloseFocused
        | Action::ToggleFloating { .. }
        | Action::ToggleFocusedFloating
        | Action::ToggleFullscreen
        | Action::ToggleMaximize
        | Action::SwitchFocusBetweenFloatingAndTiling
        | Action::ResizeFocused { .. }
        | Action::ResizeMaster { .. }
        | Action::BeginMove { .. }
        | Action::BeginResize { .. }
        | Action::UpdateGrab { .. }
        | Action::EndGrab
        | Action::CancelGrab
        | Action::ToggleOverview
        | Action::OpenOverview
        | Action::CloseOverview { .. }
        | Action::StashFocused
        | Action::StashWindow(_)
        | Action::UnstashWindow { .. }
        | Action::ToggleStashSelectedInOverview
        | Action::OverviewSelectDelta(_)
        | Action::OverviewMoveSelection(_)
        | Action::OverviewJumpSection(_)
        | Action::OverviewSelectIndex(_)
        | Action::OverviewSelectItem(_)
        | Action::OverviewSelectWindow(_)
        | Action::OverviewHoverItem(_)
        | Action::OverviewHoverWindow(_)
        | Action::OverviewPanCamera(_)
        | Action::OverviewScrollY(_)
        | Action::OverviewSwitchWorkspaceDelta(_)
        | Action::OverviewFilterAppend(_)
        | Action::OverviewFilterPop
        | Action::OverviewFilterPopWord
        | Action::OverviewFilterClear
        | Action::OverviewSetFilter(_)
        | Action::Spawn { .. }
        | Action::ToggleLauncher
        | Action::OpenSettings { .. }
        | Action::OpenWallpaperPicker
        | Action::NextWallpaper
        | Action::OpenCaptureOverlay { .. }
        | Action::ToggleScreenRecording
        | Action::Notifications(_)
        | Action::ToggleBar
        | Action::OpenPowerMenu
        | Action::OpenShellModal { .. } => true,
        Action::OutputResized(_)
        | Action::SetTopInset(_)
        | Action::SetWindowGaps { .. }
        | Action::OutputAdded(_)
        | Action::OutputUpdated(_)
        | Action::OutputRemoved { .. }
        | Action::SetOutputInsets { .. }
        | Action::SetAvailableLayouts { .. }
        | Action::SetWorkspaceLayouts(_)
        | Action::SetWorkspaceCount(_)
        | Action::Relayout
        | Action::WindowAdded { .. }
        | Action::WindowAddedOnWorkspace { .. }
        | Action::RelocateWindowToWorkspace { .. }
        | Action::WindowRemoved { .. }
        | Action::WindowCommittedSize { .. }
        | Action::SetWindowSizeHints { .. }
        | Action::WindowMetadataChanged { .. }
        | Action::WindowSuspendStateChanged { .. }
        | Action::SyncAppCatalog(_)
        | Action::SetFloatingRect { .. }
        | Action::UpdateFloatingRect { .. }
        | Action::SetFullscreen { .. }
        | Action::SetMaximized { .. }
        | Action::SetUrgent { .. }
        | Action::Quit
        | Action::LockSession
        | Action::SessionLockConfirmed
        | Action::SessionLockCrashed
        | Action::SessionUnlocked
        | Action::SetDpms(_)
        | Action::CycleKeyboardLayout { .. }
        | Action::SetKeyboardLayoutIndex(_)
        | Action::Audio(_)
        | Action::Media(_)
        | Action::Brightness(_) => false,
    }
}

/// Pure Elm-style reducer using the built-in [`MasterFallbackLayout`].
#[must_use]
pub fn reduce(state: &mut CompositorState, action: Action) -> Vec<Effect> {
    reduce_with_layout(state, action, None)
}

/// Pure Elm-style reducer using an optional pluggable [`LayoutEngine`] (falling back to
/// [`MasterFallbackLayout`] if `layout` is `None` or returns an error).
#[must_use]
pub fn reduce_with_layout(
    state: &mut CompositorState,
    action: Action,
    mut layout: Option<&mut dyn LayoutEngine>,
) -> Vec<Effect> {
    if state.is_locked() && is_blocked_while_locked(&action) {
        return Vec::new();
    }

    let mut effects = Vec::new();
    let mut layout_dirty = false;
    let mut configure_dirty = false;
    let mut force_focus_event = false;
    let mut check_obstructing_visibility = false;
    let prev_focus = state.focused;

    match action {
        Action::OutputResized(size) => {
            if state.output_size != size {
                state.output_size = size;
                if let Some(out) = state.outputs.get_mut(&state.focused_output) {
                    out.logical_rect.width = size.width.max(1) as f32;
                    out.logical_rect.height = size.height.max(1) as f32;
                }
                reconcile_focused_output_floating_rects(state);
                layout_dirty = true;
            }
        }
        Action::SetTopInset(inset) => {
            let clamped = inset.max(0);
            if state.top_inset != clamped {
                state.top_inset = clamped;
                if let Some(out) = state.outputs.get_mut(&state.focused_output) {
                    out.insets.top = clamped;
                }
                reconcile_focused_output_floating_rects(state);
                layout_dirty = true;
            }
        }
        Action::SetWindowGaps {
            inner_gap,
            outer_gap,
        } => {
            if state.set_window_gaps(inner_gap, outer_gap) {
                layout_dirty = true;
            }
        }
        Action::OutputAdded(spec) => {
            handle_output_added(state, spec, &mut effects, &mut layout_dirty);
        }
        Action::OutputUpdated(spec) => {
            handle_output_updated(state, spec, &mut effects, &mut layout_dirty);
        }
        Action::OutputRemoved { id } => {
            handle_output_removed(state, id, &mut effects, &mut layout_dirty);
        }
        Action::FocusOutput { id } => {
            focus_output_internal(state, id, &mut effects, &mut layout_dirty);
        }
        Action::FocusOutputDirection(dir) => {
            if let Some(target_id) = find_output_in_direction(state, dir) {
                focus_output_internal(state, target_id, &mut effects, &mut layout_dirty);
            }
        }
        Action::MoveWindowToOutput { window, output } => {
            handle_move_window_to_output(
                state,
                window,
                output,
                &mut layout,
                &mut effects,
                &mut layout_dirty,
            );
        }
        Action::SetOutputInsets { output, insets } => {
            let clamped = insets.clamped();
            if let Some(out) = state.outputs.get_mut(&output)
                && out.insets != clamped
            {
                out.insets = clamped;
                if output == state.focused_output {
                    state.sync_focused_output_cache();
                }
                reconcile_output_floating_rects(state, output, None, None);
                layout_dirty = true;
            }
        }
        Action::SwitchWorkspaceOnOutput { output, workspace } => {
            switch_workspace_on_output_internal(
                state,
                output,
                workspace.max(1),
                &mut layout,
                &mut effects,
                &mut layout_dirty,
            );
        }
        Action::SwitchWorkspace(ws) => {
            let target_ws = ws.max(1);
            switch_workspace_internal(
                state,
                target_ws,
                &mut layout,
                &mut effects,
                &mut layout_dirty,
            );
        }
        Action::FocusWorkspaceDelta(delta) => {
            let max_ws = i64::from(state.max_workspace_id());
            let target_ws = u32::try_from(
                (i64::from(state.active_workspace) + i64::from(delta)).clamp(1, max_ws),
            )
            .unwrap_or(1);
            switch_workspace_internal(
                state,
                target_ws,
                &mut layout,
                &mut effects,
                &mut layout_dirty,
            );
        }
        Action::FocusWorkspacePrevious => {
            let target_ws = state.prev_workspace.max(1);
            switch_workspace_internal(
                state,
                target_ws,
                &mut layout,
                &mut effects,
                &mut layout_dirty,
            );
        }
        Action::SetWorkspaceCount(count) => {
            let _ = state.set_workspace_count(count);
        }
        Action::SetAvailableLayouts {
            layouts,
            default_layout,
        } => {
            let clean: Vec<String> = layouts.into_iter().filter(|id| !id.is_empty()).collect();
            if !clean.is_empty() {
                state.default_layout_id = if clean.contains(&default_layout) {
                    default_layout
                } else {
                    clean[0].clone()
                };
                state.available_layouts = clean;
                // Keep per-workspace assignments valid if a plugin was removed on reload.
                let available = &state.available_layouts;
                state
                    .workspace_layouts
                    .retain(|_, id| available.iter().any(|cand| cand == id));
                layout_dirty = true;
                check_obstructing_visibility = true;
            }
        }
        Action::CycleWorkspaceLayout => {
            if state.available_layouts.len() > 1 {
                cycle_active_workspace_layout(state);
                layout_dirty = true;
                check_obstructing_visibility = true;
            }
        }
        Action::SetWorkspaceLayout(layout_id) => {
            if !layout_id.is_empty()
                && state.available_layouts.iter().any(|id| id == &layout_id)
                && state.active_layout_id() != layout_id
            {
                state
                    .workspace_layouts
                    .insert(state.active_workspace, layout_id);
                layout_dirty = true;
                check_obstructing_visibility = true;
            }
        }
        Action::SetWorkspaceLayouts(layouts) => {
            let prev_active_layout = state.active_layout_id().to_owned();
            let mut next = BTreeMap::new();
            for (ws, layout_id) in layouts {
                if ws >= 1 && state.available_layouts.iter().any(|id| id == &layout_id) {
                    next.insert(ws, layout_id);
                }
            }
            if state.workspace_layouts != next {
                state.workspace_layouts = next;
                if state.active_layout_id() != prev_active_layout {
                    layout_dirty = true;
                    check_obstructing_visibility = true;
                }
            }
        }
        Action::SetFloatingRect { id, rect } => {
            if let Some((ws, is_stashed)) = state.windows.get(&id).map(|w| (w.workspace, w.stashed))
            {
                let usable = state.usable_rect_for_workspace(ws);
                let clamped = ensure_floating_rect_visible(rect, usable);
                let is_visible_ws = !is_stashed && state.is_workspace_visible(ws);
                let in_overview = state.overview.active;
                if let Some(win) = state.windows.get_mut(&id) {
                    win.floating = true;
                    win.maximized = false;
                    win.pre_maximize_floating_rect = None;
                    win.floating_rect = Some(clamped);
                    if !in_overview && !is_stashed {
                        win.desired_pose.rect = clamped;
                        if is_visible_ws {
                            layout_dirty = true;
                        }
                    }
                }
                if state.last_maximized_focus.get(&ws) == Some(&id) {
                    state.last_maximized_focus.remove(&ws);
                }
            }
        }
        Action::UpdateFloatingRect { id, rect } => {
            if let Some((ws, is_stashed, is_floating, is_fullscreen, is_maximized)) =
                state.windows.get(&id).map(|w| {
                    (
                        w.workspace,
                        w.stashed,
                        w.floating,
                        w.fullscreen,
                        w.maximized,
                    )
                })
                && !is_fullscreen
                && !is_maximized
                && (is_floating || state.is_workspace_floating_layout(ws))
            {
                let usable = state.usable_rect_for_workspace(ws);
                let clamped = ensure_floating_rect_visible(rect, usable);
                let is_visible_ws = !is_stashed && state.is_workspace_visible(ws);
                let in_overview = state.overview.active;
                if let Some(win) = state.windows.get_mut(&id) {
                    win.floating_rect = Some(clamped);
                    if !in_overview && !is_stashed {
                        win.desired_pose.rect = clamped;
                        if is_visible_ws {
                            layout_dirty = true;
                        }
                    }
                }
            }
        }
        Action::SetWindowSizeHints { id, hints } => {
            if state.set_window_size_hints(id, hints)
                && state
                    .windows
                    .get(&id)
                    .is_some_and(|w| !w.stashed && state.is_workspace_visible(w.workspace))
            {
                layout_dirty = true;
            }
        }
        Action::WindowMetadataChanged { id, app_id, title } => {
            let mut changed = false;
            if let Some(win) = state.windows.get_mut(&id)
                && (win.app_id != app_id || win.title != title)
            {
                win.app_id = app_id;
                win.title = title;
                changed = true;
            }
            if changed && state.overview.active && state.overview.is_filtered() {
                let prev_items = state.overview.filtered_items.clone();
                let prev_selected = state.overview.selected_item.clone();
                let prev_hovered = state.overview.hovered_item.clone();
                apply_overview_filter(state, &mut layout, false);
                if state.overview.filtered_items != prev_items
                    || state.overview.selected_item != prev_selected
                    || state.overview.hovered_item != prev_hovered
                {
                    layout_dirty = true;
                }
            }
        }
        Action::MoveFocusedToWorkspace(ws) => {
            if let Some(focused_id) = state.focused {
                move_windows_to_workspace_internal(
                    state,
                    &[focused_id],
                    ws.max(1),
                    None,
                    &mut layout,
                    &mut effects,
                    &mut layout_dirty,
                );
            }
        }
        Action::MoveWindowsToWorkspace { windows, workspace } => {
            move_windows_to_workspace_internal(
                state,
                &windows,
                workspace.max(1),
                None,
                &mut layout,
                &mut effects,
                &mut layout_dirty,
            );
        }
        Action::RelocateWindowToWorkspace {
            windows,
            workspace,
            restore_focus,
            restore_fullscreen,
            restore_last_fullscreen_focus,
            restore_maximized,
            restore_last_maximized_focus,
        } => {
            let target_ws = workspace.max(1);
            let moved_held_focus = prev_focus.is_some_and(|fid| windows.contains(&fid));
            move_windows_to_workspace_internal(
                state,
                &windows,
                target_ws,
                None,
                &mut layout,
                &mut effects,
                &mut layout_dirty,
            );
            if moved_held_focus && target_ws != state.active_workspace && !state.is_locked() {
                let active_ws = state.active_workspace;
                if !state.overview.active && !restore_maximized.is_empty() {
                    let usable = state.usable_rect_for_workspace(active_ws);
                    let is_floating_ws = state.is_workspace_floating_layout(active_ws);
                    for max_id in restore_maximized {
                        if let Some(win) = state.windows.get_mut(&max_id)
                            && win.workspace == active_ws
                            && !win.maximized
                        {
                            let treat_as_floating = win.floating || is_floating_ws;
                            if treat_as_floating {
                                let saved = win.floating_rect.or_else(|| {
                                    (win.desired_pose.rect.width >= 1.0
                                        && win.desired_pose.rect.height >= 1.0)
                                        .then_some(win.desired_pose.rect)
                                });
                                win.pre_maximize_floating_rect = saved;
                                win.floating_rect = Some(usable);
                                win.desired_pose.rect = usable;
                            }
                            win.maximized = true;
                            layout_dirty = true;
                        }
                    }
                    if let Some(lmf) = restore_last_maximized_focus
                        && state
                            .windows
                            .get(&lmf)
                            .is_some_and(|w| w.workspace == active_ws && w.maximized && !w.floating)
                    {
                        state.last_maximized_focus.insert(active_ws, lmf);
                    }
                }
                if !state.overview.active && !restore_fullscreen.is_empty() {
                    for fs_id in restore_fullscreen {
                        if let Some(win) = state.windows.get_mut(&fs_id)
                            && !win.stashed
                            && win.workspace == active_ws
                            && !win.fullscreen
                        {
                            win.fullscreen = true;
                            layout_dirty = true;
                        }
                    }
                    if let Some(lff) = restore_last_fullscreen_focus
                        && state
                            .windows
                            .get(&lff)
                            .is_some_and(|w| !w.stashed && w.workspace == active_ws && w.fullscreen)
                    {
                        state.last_fullscreen_focus.insert(active_ws, lff);
                    }
                }
                if let Some(restore_id) = restore_focus
                    && state
                        .windows
                        .get(&restore_id)
                        .is_some_and(|w| !w.stashed && w.workspace == active_ws)
                {
                    state.focused = Some(restore_id);
                } else if let Some(fs_id) = preferred_fullscreen_on_workspace(state, active_ws) {
                    state.focused = Some(fs_id);
                } else if !state.is_workspace_floating_layout(active_ws)
                    && let Some(max_id) = preferred_maximized_tiled_on_workspace(state, active_ws)
                {
                    state.focused = Some(max_id);
                }
            }
        }
        Action::WindowAdded { id } => {
            let ws = state.active_workspace;
            add_window_on_workspace_internal(
                state,
                id,
                ws,
                &mut layout,
                &mut effects,
                &mut layout_dirty,
            );
        }
        Action::WindowAddedOnWorkspace { id, workspace } => {
            add_window_on_workspace_internal(
                state,
                id,
                workspace.max(1),
                &mut layout,
                &mut effects,
                &mut layout_dirty,
            );
        }
        Action::WindowRemoved { id } => {
            if let Some(removed) = state.windows.remove(&id) {
                let removed_ws = removed.workspace;
                let was_stashed = removed.stashed;
                let was_focused = state.focused == Some(id);
                state.order.retain(|w| *w != id);
                state.stash_order.retain(|w| *w != id);
                state.last_tiled_focus.retain(|_, w| *w != id);
                state.last_floating_focus.retain(|_, w| *w != id);
                state.last_fullscreen_focus.retain(|_, w| *w != id);
                state.last_maximized_focus.retain(|_, w| *w != id);
                prune_window_from_focus_history(state, id);
                state.modal_parents.remove(&id);
                state.modal_parents.retain(|_, p| *p != id);
                state.overview_saved_decorations.remove(&id);
                state.overview_saved_poses.remove(&id);
                if state.pre_lock_focus == Some(id) {
                    state.pre_lock_focus = None;
                }
                clear_grab_references_for_window(state, id);
                if was_focused {
                    state.focused = None;
                }
                if !was_stashed {
                    let _ = dispatch_layout_event(
                        state,
                        &mut layout,
                        removed_ws,
                        &LayoutEvent::WindowRemoved { id },
                        &mut effects,
                        &mut layout_dirty,
                    );
                }
                if was_focused && !state.is_locked() {
                    state.focused =
                        resolve_focus_after_loss(state, state.active_workspace, state.focused);
                }
                if state.overview.active {
                    let removed_item = OverviewItemId::Window(id);
                    state.overview.all_items.retain(|w| *w != id);
                    if let Some(pos) = state
                        .overview
                        .filtered_items
                        .iter()
                        .position(|item| *item == removed_item)
                    {
                        state.overview.filtered_items.remove(pos);
                        if state.overview.selected_item.as_ref() == Some(&removed_item) {
                            state.overview.selected_item =
                                if state.overview.filtered_items.is_empty() {
                                    None
                                } else {
                                    let next_idx = pos.min(state.overview.filtered_items.len() - 1);
                                    Some(state.overview.filtered_items[next_idx].clone())
                                };
                        }
                    }
                    if state.overview.hovered_item.as_ref() == Some(&removed_item) {
                        state.overview.hovered_item = None;
                    }
                    if state.overview.is_filtered() {
                        apply_overview_filter(state, &mut layout, false);
                    } else {
                        state.overview.sync_window_mirrors();
                    }
                }
                layout_dirty = true;
            }
        }
        Action::WindowCommittedSize { id, size } => {
            if let Some(win) = state.windows.get_mut(&id) {
                win.committed_size = size;
            }
        }
        Action::FocusWindow { id } => {
            if let Some(ws) = state
                .windows
                .get(&id)
                .filter(|w| !w.stashed)
                .map(|w| w.workspace)
                && state.is_workspace_visible(ws)
            {
                if let Some(out_id) = state.output_displaying_workspace(ws)
                    && out_id != state.focused_output
                {
                    state.focused_output = out_id;
                    state.sync_focused_output_cache();
                    effects.push(Effect::OutputFocusChanged { output: out_id });
                }
                state.focused = Some(id);
                check_obstructing_visibility = true;
            }
        }
        Action::FocusNext => {
            focus_cycle(state, &mut layout, true);
        }
        Action::FocusPrev => {
            focus_cycle(state, &mut layout, false);
        }
        Action::FocusDirection(dir) => {
            let ws = state.active_workspace;
            let handled = dispatch_layout_event(
                state,
                &mut layout,
                ws,
                &LayoutEvent::FocusDirection { dir },
                &mut effects,
                &mut layout_dirty,
            );
            if !handled {
                focus_direction_fallback(state, &mut layout, dir);
            }
        }
        Action::MoveDirection(dir) => {
            let ws = state.active_workspace;
            let handled = dispatch_layout_event(
                state,
                &mut layout,
                ws,
                &LayoutEvent::MoveDirection { dir },
                &mut effects,
                &mut layout_dirty,
            );
            if !handled && move_direction_fallback(state, dir) {
                layout_dirty = true;
            }
        }
        Action::LayoutCommand { command, args } => {
            let ws = state.active_workspace;
            let maybe_fx = if let Some(engine) = layout.as_deref_mut() {
                let input = state.layout_input_for_workspace(ws);
                engine.on_command(ws, &command, &args, &input).ok()
            } else {
                None
            };
            if let Some(fx) = maybe_fx {
                let should_relayout = fx.handled;
                apply_layout_effects(
                    state,
                    &mut layout,
                    ws,
                    fx,
                    false,
                    &mut effects,
                    &mut layout_dirty,
                );
                if should_relayout {
                    layout_dirty = true;
                }
            }
        }
        Action::LayoutGesture {
            phase,
            fingers,
            dx,
            dy,
            vx,
            vy,
        } => {
            let ws = state.active_workspace;
            let _ = dispatch_layout_event(
                state,
                &mut layout,
                ws,
                &LayoutEvent::GestureSwipe {
                    phase,
                    fingers,
                    dx,
                    dy,
                    vx,
                    vy,
                },
                &mut effects,
                &mut layout_dirty,
            );
            if matches!(phase, GesturePhase::End | GesturePhase::Cancel) {
                state.snap_tiled_springs = false;
            }
        }
        Action::LayoutScrollAxis { dx, dy, modifiers } => {
            let ws = state.active_workspace;
            let _ = dispatch_layout_event(
                state,
                &mut layout,
                ws,
                &LayoutEvent::ScrollAxis { dx, dy, modifiers },
                &mut effects,
                &mut layout_dirty,
            );
        }
        Action::SwapMaster => {
            let ws = state.active_workspace;
            let skip_swap = state.is_workspace_floating_layout(ws)
                || layout.as_deref_mut().is_some_and(|engine| {
                    let input = state.layout_input_for_workspace(ws);
                    engine.overview_order(ws, &input).is_some()
                });
            if !skip_swap {
                let tiled: Vec<WindowId> = state
                    .layout_input()
                    .windows
                    .into_iter()
                    .filter(|w| !w.floating)
                    .map(|w| w.id)
                    .collect();
                if tiled.len() >= 2
                    && let Some(focused) = state.focused
                {
                    if focused == tiled[0] {
                        swap_window_order(&mut state.order, tiled[0], tiled[1]);
                        layout_dirty = true;
                    } else if tiled.contains(&focused) {
                        swap_window_order(&mut state.order, tiled[0], focused);
                        layout_dirty = true;
                    }
                }
            }
        }
        Action::CloseFocused => {
            if let Some(id) = state.focused {
                effects.push(Effect::CloseWindow { id });
            }
        }
        Action::ToggleFloating { id } => {
            if let Some((ws, floating)) = toggle_window_floating(state, id) {
                let _ = dispatch_layout_event(
                    state,
                    &mut layout,
                    ws,
                    &LayoutEvent::WindowFloatingChanged { id, floating },
                    &mut effects,
                    &mut layout_dirty,
                );
                if state.is_workspace_visible(ws) {
                    if !floating && state.focused == Some(id) {
                        check_obstructing_visibility = true;
                    }
                    layout_dirty = true;
                }
            }
        }
        Action::ToggleFocusedFloating => {
            if let Some(id) = state.focused
                && let Some((ws, floating)) = toggle_window_floating(state, id)
            {
                let _ = dispatch_layout_event(
                    state,
                    &mut layout,
                    ws,
                    &LayoutEvent::WindowFloatingChanged { id, floating },
                    &mut effects,
                    &mut layout_dirty,
                );
                if !floating {
                    check_obstructing_visibility = true;
                }
                layout_dirty = true;
            }
        }
        Action::ToggleFullscreen => {
            if let Some(id) = state.focused
                && let Some(win) = state.windows.get_mut(&id)
                && !win.stashed
            {
                let ws = win.workspace;
                win.fullscreen = !win.fullscreen;
                let now_fullscreen = win.fullscreen;
                if now_fullscreen {
                    state.last_fullscreen_focus.insert(ws, id);
                    clear_grab_references_for_window(state, id);
                } else {
                    if state.last_fullscreen_focus.get(&ws) == Some(&id) {
                        state.last_fullscreen_focus.remove(&ws);
                    }
                    check_obstructing_visibility = true;
                }
                layout_dirty = true;
            }
        }
        Action::SwitchFocusBetweenFloatingAndTiling => {
            let ws = state.active_workspace;
            let currently_floating = state
                .focused
                .and_then(|id| state.windows.get(&id))
                .is_some_and(|w| !w.stashed && w.floating);
            let target = if currently_floating {
                state
                    .last_tiled_focus
                    .get(&ws)
                    .copied()
                    .filter(|id| {
                        state
                            .windows
                            .get(id)
                            .is_some_and(|w| !w.stashed && w.workspace == ws && !w.floating)
                    })
                    .or_else(|| {
                        state.order.iter().copied().find(|id| {
                            state
                                .windows
                                .get(id)
                                .is_some_and(|w| !w.stashed && w.workspace == ws && !w.floating)
                        })
                    })
            } else {
                state
                    .last_floating_focus
                    .get(&ws)
                    .copied()
                    .filter(|id| {
                        state
                            .windows
                            .get(id)
                            .is_some_and(|w| !w.stashed && w.workspace == ws && w.floating)
                    })
                    .or_else(|| {
                        state.order.iter().copied().find(|id| {
                            state
                                .windows
                                .get(id)
                                .is_some_and(|w| !w.stashed && w.workspace == ws && w.floating)
                        })
                    })
            };
            if let Some(next) = target {
                state.focused = Some(next);
            }
        }
        Action::ResizeFocused { dx, dy } => {
            let ws = state.active_workspace;
            let handled = dispatch_layout_event(
                state,
                &mut layout,
                ws,
                &LayoutEvent::ResizeFocused { dx, dy },
                &mut effects,
                &mut layout_dirty,
            );
            if !handled
                && let Some(id) = state.focused
                && apply_keyboard_resize(state, id, dx, dy)
            {
                layout_dirty = true;
                configure_dirty = true;
            }
        }
        Action::ResizeMaster { delta } => {
            if delta.is_finite() {
                let ws = state.active_workspace;
                let cur = state.workspace_master_ratio(ws);
                let effective_cur = state.clamp_master_ratio_for_size_hints(ws, cur, cur);
                let next = state.clamp_master_ratio_for_size_hints(
                    ws,
                    effective_cur,
                    effective_cur + delta,
                );
                if (next - cur).abs() > f32::EPSILON {
                    state.set_workspace_master_ratio(ws, next);
                    layout_dirty = true;
                }
            }
        }
        Action::Spawn { program, args } => {
            if !program.trim().is_empty() {
                effects.push(Effect::SpawnProcess { program, args });
            }
        }
        Action::Quit => {
            effects.push(Effect::QuitCompositor);
        }
        Action::BeginMove { window, pointer } => {
            if !state.overview.active
                && let Some(win) = state.windows.get(&window)
                && !win.stashed
                && !win.fullscreen
                && state.is_workspace_visible(win.workspace)
            {
                let ws = win.workspace;
                let start_rect = win.desired_pose.rect;
                let origin_output = state
                    .output_displaying_workspace(ws)
                    .unwrap_or_else(|| state.workspace_output(ws));
                let hovered_output = state
                    .output_at(pointer.0, pointer.1)
                    .or(Some(origin_output));
                let was_floating = win.floating || state.is_workspace_floating_layout(ws);
                if origin_output != state.focused_output
                    && state
                        .outputs
                        .get(&origin_output)
                        .is_some_and(OutputCoreState::is_independent)
                {
                    state.focused_output = origin_output;
                    state.sync_focused_output_cache();
                    effects.push(Effect::OutputFocusChanged {
                        output: origin_output,
                    });
                }
                state.focused = Some(window);
                let handled = if !was_floating {
                    let (ox, oy) = state.output_layout_origin(ws);
                    let local_pointer = (pointer.0 - ox, pointer.1 - oy);
                    dispatch_layout_event(
                        state,
                        &mut layout,
                        ws,
                        &LayoutEvent::DragBegin {
                            kind: DragKind::Move,
                            window,
                            pointer: local_pointer,
                            edges: None,
                        },
                        &mut effects,
                        &mut layout_dirty,
                    )
                } else {
                    false
                };
                let snapshot_tiled_rects: BTreeMap<WindowId, Rect> = if !was_floating && !handled {
                    state
                        .order
                        .iter()
                        .filter_map(|&id| {
                            let w = state.windows.get(&id)?;
                            (!w.stashed && w.workspace == ws && !w.floating)
                                .then_some((id, w.tiled_rect))
                        })
                        .collect()
                } else {
                    BTreeMap::new()
                };
                state.drag_plugin_handled = handled;
                state.active_grab = Some(ActiveGrab::Move {
                    window,
                    start_pointer: pointer,
                    start_rect,
                    current_pointer: pointer,
                    hovered_target: None,
                    was_floating,
                    origin_output,
                    hovered_output,
                    snapshot_tiled_rects,
                });
                if handled {
                    layout_dirty = true;
                } else {
                    apply_active_move_pose(state);
                }
            }
        }
        Action::BeginResize {
            window,
            pointer,
            edges,
        } => {
            if !state.overview.active
                && let Some(win) = state.windows.get(&window)
                && !win.stashed
                && !win.fullscreen
                && state.is_workspace_visible(win.workspace)
            {
                let ws = win.workspace;
                let start_rect = win.desired_pose.rect;
                let win_floating = win.floating;
                let floating_layout = state.is_workspace_floating_layout(ws);
                let origin_output = state
                    .output_displaying_workspace(ws)
                    .unwrap_or_else(|| state.workspace_output(ws));
                if origin_output != state.focused_output
                    && state
                        .outputs
                        .get(&origin_output)
                        .is_some_and(OutputCoreState::is_independent)
                {
                    state.focused_output = origin_output;
                    state.sync_focused_output_cache();
                    effects.push(Effect::OutputFocusChanged {
                        output: origin_output,
                    });
                }
                let resolved_edges = edges
                    .filter(|e| !e.is_empty())
                    .unwrap_or_else(|| ResizeEdges::from_pointer(start_rect, pointer));
                let handled = if !win_floating && !floating_layout {
                    let (ox, oy) = state.output_layout_origin(ws);
                    let local_pointer = (pointer.0 - ox, pointer.1 - oy);
                    dispatch_layout_event(
                        state,
                        &mut layout,
                        ws,
                        &LayoutEvent::DragBegin {
                            kind: DragKind::Resize,
                            window,
                            pointer: local_pointer,
                            edges: Some(resolved_edges),
                        },
                        &mut effects,
                        &mut layout_dirty,
                    )
                } else {
                    false
                };
                state.focused = Some(window);
                state.drag_plugin_handled = handled;
                if handled {
                    state.active_grab = Some(ActiveGrab::Resize {
                        window,
                        start_pointer: pointer,
                        current_pointer: pointer,
                        start_rect,
                        start_master_ratio: state.workspace_master_ratio(ws),
                        horizontal_ratio_sign: 0,
                        stack_divider: None,
                        edges: resolved_edges,
                        floating_mode: false,
                    });
                    layout_dirty = true;
                } else {
                    let floating_mode =
                        win_floating || floating_layout || state.tiled_window_count_on(ws) <= 1;
                    let hints = state
                        .windows
                        .get(&window)
                        .map_or(WindowSizeHints::UNCONSTRAINED, |w| {
                            w.size_hints.normalized()
                        });
                    if floating_mode {
                        let can_resize_x = (resolved_edges.left || resolved_edges.right)
                            && !hints.is_fixed_width();
                        let can_resize_y = (resolved_edges.top || resolved_edges.bottom)
                            && !hints.is_fixed_height();
                        if !can_resize_x && !can_resize_y {
                            // Fixed-size window (or dragging only a fixed axis): keep rect fixed
                            // and do not start an interactive resize grab.
                            layout_dirty = false;
                        } else {
                            if let Some(win_mut) = state.windows.get_mut(&window) {
                                if !floating_layout {
                                    win_mut.floating = true;
                                }
                                win_mut.floating_rect = Some(start_rect);
                            }
                            state.active_grab = Some(ActiveGrab::Resize {
                                window,
                                start_pointer: pointer,
                                current_pointer: pointer,
                                start_rect,
                                start_master_ratio: state.workspace_master_ratio(ws),
                                horizontal_ratio_sign: 0,
                                stack_divider: None,
                                edges: resolved_edges,
                                floating_mode: true,
                            });
                        }
                    } else {
                        let horizontal_ratio_sign = {
                            let is_master = state
                                .order
                                .iter()
                                .filter_map(|id| state.windows.get(id))
                                .find(|w| !w.stashed && w.workspace == ws && !w.floating)
                                .is_some_and(|w| w.id == window);
                            tiled_horizontal_ratio_sign(is_master, resolved_edges)
                        };
                        let stack_divider = if resolved_edges.top == resolved_edges.bottom {
                            None
                        } else {
                            let probe_y = if resolved_edges.top {
                                start_rect.y
                            } else {
                                start_rect.y + start_rect.height
                            };
                            compute_stack_divider_grab(state, window, start_rect, probe_y)
                        };
                        let cur_ratio = state.workspace_master_ratio(ws);
                        let start_master_ratio =
                            state.clamp_master_ratio_for_size_hints(ws, cur_ratio, cur_ratio);
                        state.active_grab = Some(ActiveGrab::Resize {
                            window,
                            start_pointer: pointer,
                            current_pointer: pointer,
                            start_rect,
                            start_master_ratio,
                            horizontal_ratio_sign,
                            stack_divider,
                            edges: resolved_edges,
                            floating_mode: false,
                        });
                    }
                }
            }
        }
        Action::UpdateGrab { pointer } => {
            if state.drag_plugin_handled {
                let hovered_out = state.output_at(pointer.0, pointer.1);
                let drag_info = match &mut state.active_grab {
                    Some(ActiveGrab::Move {
                        window,
                        current_pointer,
                        origin_output,
                        hovered_output,
                        ..
                    }) => {
                        *current_pointer = pointer;
                        *hovered_output = hovered_out;
                        Some((DragKind::Move, *window, Some((*origin_output, hovered_out))))
                    }
                    Some(ActiveGrab::Resize {
                        window,
                        current_pointer,
                        ..
                    }) => {
                        *current_pointer = pointer;
                        Some((DragKind::Resize, *window, None))
                    }
                    None => None,
                };
                if let Some((kind, window, cross_info)) = drag_info {
                    let ws = state
                        .windows
                        .get(&window)
                        .map_or(state.active_workspace, |w| w.workspace);
                    let (ox, oy) = state.output_layout_origin(ws);
                    let local_pointer = (pointer.0 - ox, pointer.1 - oy);
                    let _ = dispatch_layout_event(
                        state,
                        &mut layout,
                        ws,
                        &LayoutEvent::DragUpdate {
                            kind,
                            window,
                            pointer: local_pointer,
                        },
                        &mut effects,
                        &mut layout_dirty,
                    );
                    if let Some((origin_out, Some(target_out))) = cross_info
                        && target_out != origin_out
                    {
                        state.drop_preview = state
                            .outputs
                            .get(&target_out)
                            .map(OutputCoreState::usable_global_rect);
                    }
                }
            } else {
                match state.active_grab.clone() {
                    Some(ActiveGrab::Move {
                        window,
                        start_pointer,
                        start_rect,
                        was_floating,
                        origin_output,
                        hovered_target: prev_hovered_target,
                        hovered_output: prev_hovered_output,
                        snapshot_tiled_rects,
                        ..
                    }) => {
                        let hovered_output = state.output_at(pointer.0, pointer.1);
                        let target_out = hovered_output.unwrap_or(origin_output);
                        let origin_ws = state
                            .windows
                            .get(&window)
                            .map_or(state.active_workspace, |w| w.workspace);
                        let target_ws = state
                            .outputs
                            .get(&target_out)
                            .filter(|o| o.is_independent())
                            .map_or(state.active_workspace, |o| o.active_workspace);
                        let same_output = target_out == origin_output && target_ws == origin_ws;
                        let prev_same_output =
                            prev_hovered_output.unwrap_or(origin_output) == origin_output;
                        let hovered_target = if was_floating {
                            None
                        } else if same_output && !snapshot_tiled_rects.is_empty() {
                            state.tiled_slot_at_snapshot(
                                &snapshot_tiled_rects,
                                target_ws,
                                pointer.0,
                                pointer.1,
                                window,
                            )
                        } else {
                            state.tiled_slot_at_on(target_ws, pointer.0, pointer.1, window)
                        };
                        if !was_floating && target_out != origin_output {
                            state.drop_preview = hovered_target
                                .and_then(|tid| state.windows.get(&tid).map(|w| w.tiled_rect))
                                .or_else(|| {
                                    state
                                        .outputs
                                        .get(&target_out)
                                        .map(OutputCoreState::usable_global_rect)
                                });
                        } else {
                            state.drop_preview = None;
                        }
                        state.active_grab = Some(ActiveGrab::Move {
                            window,
                            start_pointer,
                            start_rect,
                            current_pointer: pointer,
                            hovered_target,
                            was_floating,
                            origin_output,
                            hovered_output,
                            snapshot_tiled_rects,
                        });
                        if !was_floating
                            && (hovered_target != prev_hovered_target
                                || same_output != prev_same_output)
                        {
                            layout_dirty = true;
                        } else {
                            apply_active_move_pose(state);
                        }
                    }
                    Some(ActiveGrab::Resize {
                        window,
                        start_pointer,
                        start_rect,
                        start_master_ratio,
                        horizontal_ratio_sign,
                        stack_divider,
                        edges,
                        floating_mode,
                        ..
                    }) => {
                        if let Some(ActiveGrab::Resize {
                            current_pointer, ..
                        }) = &mut state.active_grab
                        {
                            *current_pointer = pointer;
                        }
                        let dx = pointer.0 - start_pointer.0;
                        let dy = pointer.1 - start_pointer.1;
                        let ws = state
                            .windows
                            .get(&window)
                            .map_or(state.active_workspace, |w| w.workspace);
                        if floating_mode {
                            let hints = state
                                .windows
                                .get(&window)
                                .map_or(WindowSizeHints::UNCONSTRAINED, |w| {
                                    w.size_hints.normalized()
                                });
                            let (new_x, new_w) = if hints.is_fixed_width() {
                                (start_rect.x.round(), start_rect.width.round())
                            } else if edges.left && !edges.right {
                                let anchor_r = (start_rect.x + start_rect.width).round();
                                let w = hints.clamp_floating_width((start_rect.width - dx).round());
                                (anchor_r - w, w)
                            } else if edges.right && !edges.left {
                                (
                                    start_rect.x.round(),
                                    hints.clamp_floating_width((start_rect.width + dx).round()),
                                )
                            } else {
                                (start_rect.x.round(), start_rect.width.round())
                            };
                            let (new_y, new_h) = if hints.is_fixed_height() {
                                (start_rect.y.round(), start_rect.height.round())
                            } else if edges.top && !edges.bottom {
                                let anchor_b = (start_rect.y + start_rect.height).round();
                                let h =
                                    hints.clamp_floating_height((start_rect.height - dy).round());
                                (anchor_b - h, h)
                            } else if edges.bottom && !edges.top {
                                (
                                    start_rect.y.round(),
                                    hints.clamp_floating_height((start_rect.height + dy).round()),
                                )
                            } else {
                                (start_rect.y.round(), start_rect.height.round())
                            };
                            let new_rect = Rect::new(new_x, new_y, new_w, new_h);
                            let keep_tiled_membership = state.is_workspace_floating_layout(ws);
                            if let Some(win) = state.windows.get_mut(&window) {
                                if !keep_tiled_membership {
                                    win.floating = true;
                                }
                                win.floating_rect = Some(new_rect);
                                win.desired_pose.rect = new_rect;
                                win.desired_pose.decorations = DecorationStyle::FloatingTitlebar;
                            }
                            configure_dirty = true;
                        } else {
                            let (out_size, out_top_inset) = state
                                .outputs
                                .get(&state.workspace_output(ws))
                                .map_or((state.output_size, state.top_inset), |out| {
                                    let insets = out.insets.clamped();
                                    let logical = out.logical_size();
                                    (
                                        Size::new(
                                            (logical.width - insets.left - insets.right).max(1),
                                            (logical.height - insets.bottom).max(1),
                                        ),
                                        insets.top,
                                    )
                                });
                            // Tiled horizontal resize: exact 1:1 tracking respecting which side
                            // of the split the grabbed window occupies and which edge was grabbed.
                            if horizontal_ratio_sign != 0 {
                                let usable_w = (out_size.width - state.outer_gap * 2).max(1);
                                let avail_w = (usable_w - state.inner_gap).max(2) as f32;
                                let signed_dx = dx * f32::from(horizontal_ratio_sign);
                                let next = state.clamp_master_ratio_for_size_hints(
                                    ws,
                                    start_master_ratio,
                                    start_master_ratio + signed_dx / avail_w,
                                );
                                state.set_workspace_master_ratio(ws, next);
                            }

                            // Tiled vertical resize: transfer weight conservatively between the two
                            // stack windows sharing the moved horizontal divider so `total_weight`
                            // stays constant and pulling any grabbed edge outward/inward tracks
                            // `dy` 1:1 in both directions.
                            if let Some(div) = stack_divider {
                                let vertical_upper_sign =
                                    tiled_vertical_upper_sign(window == div.upper, edges);
                                if vertical_upper_sign != 0 {
                                    let usable_h =
                                        (out_size.height - out_top_inset - state.outer_gap * 2)
                                            .max(1);
                                    let stack_count_i32 =
                                        i32::try_from(div.stack_count).unwrap_or(2);
                                    let inner_total = state
                                        .inner_gap
                                        .saturating_mul(stack_count_i32.saturating_sub(1));
                                    let avail_h =
                                        (usable_h - inner_total).max(stack_count_i32) as f32;

                                    let pair_sum = div.start_upper_weight + div.start_lower_weight;
                                    let upper_hints = state
                                        .windows
                                        .get(&div.upper)
                                        .map_or(WindowSizeHints::UNCONSTRAINED, |w| w.size_hints);
                                    let lower_hints = state
                                        .windows
                                        .get(&div.lower)
                                        .map_or(WindowSizeHints::UNCONSTRAINED, |w| w.size_hints);
                                    let signed_dy = dy * f32::from(vertical_upper_sign);
                                    let delta_weight =
                                        (signed_dy / avail_h) * div.total_stack_weight;
                                    let new_upper = clamp_stack_divider_upper_weight(
                                        upper_hints,
                                        lower_hints,
                                        avail_h,
                                        div.total_stack_weight,
                                        div.start_upper_weight,
                                        pair_sum,
                                        div.start_upper_weight + delta_weight,
                                    );
                                    let new_lower = pair_sum - new_upper;

                                    if let Some(upper_win) = state.windows.get_mut(&div.upper) {
                                        upper_win.weight = new_upper;
                                    }
                                    if let Some(lower_win) = state.windows.get_mut(&div.lower) {
                                        lower_win.weight = new_lower;
                                    }
                                }
                            }
                            layout_dirty = true;
                        }
                    }
                    None => {}
                }
            }
        }
        Action::EndGrab => {
            if let Some(grab) = state.active_grab.take() {
                if state.drag_plugin_handled {
                    state.drag_plugin_handled = false;
                    state.snap_tiled_springs = false;
                    state.drop_preview = None;
                    let (kind, window, pointer, cross_target) = match grab {
                        ActiveGrab::Move {
                            window,
                            current_pointer,
                            origin_output,
                            hovered_output,
                            ..
                        } => {
                            let target = hovered_output.filter(|&id| {
                                id != origin_output
                                    && state
                                        .outputs
                                        .get(&id)
                                        .is_some_and(OutputCoreState::is_independent)
                            });
                            (DragKind::Move, window, current_pointer, target)
                        }
                        ActiveGrab::Resize {
                            window,
                            current_pointer,
                            ..
                        } => (DragKind::Resize, window, current_pointer, None),
                    };
                    let ws = state
                        .windows
                        .get(&window)
                        .map_or(state.active_workspace, |w| w.workspace);
                    let (ox, oy) = state.output_layout_origin(ws);
                    let local_pointer = (pointer.0 - ox, pointer.1 - oy);
                    let _ = dispatch_layout_event(
                        state,
                        &mut layout,
                        ws,
                        &LayoutEvent::DragEnd {
                            kind,
                            window,
                            pointer: local_pointer,
                            cancelled: cross_target.is_some(),
                        },
                        &mut effects,
                        &mut layout_dirty,
                    );
                    if let Some(target_out) = cross_target
                        && let Some(target_ws) =
                            state.outputs.get(&target_out).map(|o| o.active_workspace)
                    {
                        move_windows_to_workspace_internal(
                            state,
                            &[window],
                            target_ws,
                            None,
                            &mut layout,
                            &mut effects,
                            &mut layout_dirty,
                        );
                        focus_output_internal(state, target_out, &mut effects, &mut layout_dirty);
                        state.focused = Some(window);
                    }
                    state.drop_preview = None;
                    state.snap_tiled_springs = false;
                    layout_dirty = true;
                } else {
                    state.drop_preview = None;
                    match grab {
                        ActiveGrab::Move {
                            window,
                            start_pointer,
                            start_rect,
                            current_pointer,
                            hovered_target,
                            was_floating,
                            origin_output,
                            hovered_output,
                            snapshot_tiled_rects: _,
                        } => {
                            let dx = current_pointer.0 - start_pointer.0;
                            let dy = current_pointer.1 - start_pointer.1;
                            let moved_rect = Rect::new(
                                (start_rect.x + dx).round(),
                                (start_rect.y + dy).round(),
                                start_rect.width.round().max(1.0),
                                start_rect.height.round().max(1.0),
                            );
                            let cross_target = hovered_output.filter(|&id| {
                                id != origin_output
                                    && state
                                        .outputs
                                        .get(&id)
                                        .is_some_and(OutputCoreState::is_independent)
                            });

                            if let Some(target_out) = cross_target {
                                let target_ws = state.outputs[&target_out].active_workspace;
                                move_windows_to_workspace_internal(
                                    state,
                                    &[window],
                                    target_ws,
                                    None,
                                    &mut layout,
                                    &mut effects,
                                    &mut layout_dirty,
                                );
                                if was_floating {
                                    let usable = state.usable_rect_for_workspace(target_ws);
                                    let clamped = ensure_floating_rect_visible(moved_rect, usable);
                                    if let Some(win) = state.windows.get_mut(&window) {
                                        win.floating_rect = Some(clamped);
                                    }
                                } else if let Some(target_win) = hovered_target {
                                    swap_window_order(&mut state.order, window, target_win);
                                }
                                focus_output_internal(
                                    state,
                                    target_out,
                                    &mut effects,
                                    &mut layout_dirty,
                                );
                                state.focused = Some(window);
                            } else if was_floating {
                                let ws = state
                                    .windows
                                    .get(&window)
                                    .map_or(state.active_workspace, |w| w.workspace);
                                let usable = state.usable_rect_for_workspace(ws);
                                let clamped = ensure_floating_rect_visible(moved_rect, usable);
                                if let Some(win) = state.windows.get_mut(&window) {
                                    win.floating_rect = Some(clamped);
                                }
                            } else if let Some(target) = hovered_target {
                                swap_window_order(&mut state.order, window, target);
                            } else {
                                let ws = state
                                    .windows
                                    .get(&window)
                                    .map_or(state.active_workspace, |w| w.workspace);
                                if state.tiled_window_count_on(ws) <= 1
                                    && dx.hypot(dy) >= DETACH_DRAG_THRESHOLD_PX
                                {
                                    let usable = state.usable_rect_for_workspace(ws);
                                    let clamped = ensure_floating_rect_visible(moved_rect, usable);
                                    if let Some(win) = state.windows.get_mut(&window) {
                                        win.floating = true;
                                        win.floating_rect = Some(clamped);
                                    }
                                }
                            }
                            layout_dirty = true;
                        }
                        ActiveGrab::Resize { .. } => {
                            layout_dirty = true;
                        }
                    }
                }
            }
        }
        Action::CancelGrab => {
            if let Some(grab) = state.active_grab.take() {
                state.drop_preview = None;
                state.snap_tiled_springs = false;
                if state.drag_plugin_handled {
                    state.drag_plugin_handled = false;
                    let (kind, window, pointer) = match grab {
                        ActiveGrab::Move {
                            window,
                            current_pointer,
                            ..
                        } => (DragKind::Move, window, current_pointer),
                        ActiveGrab::Resize {
                            window,
                            current_pointer,
                            ..
                        } => (DragKind::Resize, window, current_pointer),
                    };
                    let ws = state
                        .windows
                        .get(&window)
                        .map_or(state.active_workspace, |w| w.workspace);
                    let (ox, oy) = state.output_layout_origin(ws);
                    let local_pointer = (pointer.0 - ox, pointer.1 - oy);
                    let _ = dispatch_layout_event(
                        state,
                        &mut layout,
                        ws,
                        &LayoutEvent::DragEnd {
                            kind,
                            window,
                            pointer: local_pointer,
                            cancelled: true,
                        },
                        &mut effects,
                        &mut layout_dirty,
                    );
                    state.drop_preview = None;
                    state.snap_tiled_springs = false;
                } else if let ActiveGrab::Resize {
                    window,
                    start_rect,
                    start_master_ratio,
                    stack_divider,
                    floating_mode,
                    ..
                } = grab
                {
                    let ws = state
                        .windows
                        .get(&window)
                        .map_or(state.active_workspace, |w| w.workspace);
                    if floating_mode {
                        if let Some(win) = state.windows.get_mut(&window) {
                            win.floating_rect = Some(start_rect);
                        }
                    } else {
                        state.set_workspace_master_ratio(ws, start_master_ratio);
                        if let Some(div) = stack_divider {
                            if let Some(upper) = state.windows.get_mut(&div.upper) {
                                upper.weight = div.start_upper_weight;
                            }
                            if let Some(lower) = state.windows.get_mut(&div.lower) {
                                lower.weight = div.start_lower_weight;
                            }
                        }
                    }
                }
                layout_dirty = true;
            }
        }
        Action::Relayout => {
            layout_dirty = true;
        }
        Action::ToggleLauncher => {
            effects.push(Effect::ToggleLauncher);
        }
        Action::OpenSettings { page } => {
            effects.push(Effect::OpenSettings { page });
        }
        Action::OpenWallpaperPicker => {
            effects.push(Effect::OpenWallpaperPicker);
        }
        Action::NextWallpaper => {
            effects.push(Effect::NextWallpaper);
        }
        Action::OpenCaptureOverlay { mode } => {
            effects.push(Effect::OpenCaptureOverlay { mode });
        }
        Action::ToggleScreenRecording => {
            effects.push(Effect::ToggleScreenRecording);
        }
        Action::SetFullscreen { id, fullscreen } => {
            if let Some(win) = state.windows.get_mut(&id)
                && !win.stashed
                && win.fullscreen != fullscreen
            {
                let ws = win.workspace;
                win.fullscreen = fullscreen;
                if fullscreen {
                    state.last_fullscreen_focus.insert(ws, id);
                    clear_grab_references_for_window(state, id);
                } else if state.last_fullscreen_focus.get(&ws) == Some(&id) {
                    state.last_fullscreen_focus.remove(&ws);
                }
                if state.is_workspace_visible(ws) && !state.overview.active {
                    if fullscreen && !state.is_locked() {
                        state.focused = Some(id);
                    } else if !fullscreen && state.focused == Some(id) {
                        check_obstructing_visibility = true;
                    }
                    layout_dirty = true;
                }
            }
        }
        Action::ToggleOverview => {
            if state.overview.active {
                close_overview_internal(
                    state,
                    CloseOverviewMode::Cancel,
                    &mut layout,
                    &mut effects,
                    &mut layout_dirty,
                    &mut force_focus_event,
                );
                check_obstructing_visibility = true;
            } else {
                open_overview_internal(state, &mut layout, &mut layout_dirty);
            }
        }
        Action::OpenOverview => {
            if !state.overview.active {
                open_overview_internal(state, &mut layout, &mut layout_dirty);
            }
        }
        Action::CloseOverview { mode } => {
            if state.overview.active {
                close_overview_internal(
                    state,
                    mode,
                    &mut layout,
                    &mut effects,
                    &mut layout_dirty,
                    &mut force_focus_event,
                );
                check_obstructing_visibility = true;
            }
        }
        Action::StashFocused => {
            if let Some(id) = state.focused {
                let _ =
                    stash_window_internal(state, id, &mut layout, &mut effects, &mut layout_dirty);
            }
        }
        Action::StashWindow(id) => {
            let _ = stash_window_internal(state, id, &mut layout, &mut effects, &mut layout_dirty);
        }
        Action::UnstashWindow {
            id,
            target_workspace,
        } => {
            let focus_window = !state.overview.active;
            if unstash_window_internal(
                state,
                id,
                target_workspace,
                focus_window,
                &mut layout,
                &mut effects,
                &mut layout_dirty,
            ) && focus_window
                && !state.is_locked()
            {
                force_focus_event = true;
            }
        }
        Action::ToggleStashSelectedInOverview => {
            if state.overview.active
                && let Some(OverviewItemId::Window(id)) = state.overview.selected_item
            {
                if state.is_window_stashed(id) {
                    let origin_ws = state.overview.origin_workspace;
                    let _ = unstash_window_internal(
                        state,
                        id,
                        origin_ws,
                        false,
                        &mut layout,
                        &mut effects,
                        &mut layout_dirty,
                    );
                } else {
                    let _ = stash_window_internal(
                        state,
                        id,
                        &mut layout,
                        &mut effects,
                        &mut layout_dirty,
                    );
                }
            }
        }
        Action::WindowSuspendStateChanged {
            id,
            state: suspend_state,
        } => {
            if let Some(win) = state.windows.get_mut(&id) {
                win.stash_suspend_state = suspend_state;
                win.configured_suspended = matches!(
                    suspend_state,
                    StashSuspendState::WaylandSuspended | StashSuspendState::ProcessFrozen
                );
            }
            if state.overview.active {
                layout_dirty = true;
            }
        }
        Action::SyncAppCatalog(entries) => {
            let mut seen = BTreeSet::new();
            state.app_catalog = entries
                .into_iter()
                .filter(|e| !e.desktop_id.is_empty() && seen.insert(e.desktop_id.clone()))
                .collect();
            if state.overview.active && state.overview.is_filtered() {
                apply_overview_filter(state, &mut layout, false);
                layout_dirty = true;
            }
        }
        Action::OverviewSelectDelta(delta) => {
            if state.overview.active && !state.overview.filtered_items.is_empty() {
                let len = state.overview.filtered_items.len() as i64;
                let cur = state
                    .overview
                    .selected_item
                    .as_ref()
                    .and_then(|sel| {
                        state
                            .overview
                            .filtered_items
                            .iter()
                            .position(|item| item == sel)
                    })
                    .map_or(0, |idx| idx as i64);
                let next = (cur + i64::from(delta)).rem_euclid(len) as usize;
                let next_item = state.overview.filtered_items[next].clone();
                select_overview_item(state, next_item, true);
                layout_dirty = true;
            }
        }
        Action::OverviewMoveSelection(direction) => {
            if state.overview.active && move_overview_selection_2d(state, direction) {
                layout_dirty = true;
            }
        }
        Action::OverviewJumpSection(delta) => {
            if state.overview.active && jump_overview_section(state, delta) {
                layout_dirty = true;
            }
        }
        Action::OverviewSelectIndex(idx) => {
            if state.overview.active
                && let Some(item) = state.overview.filtered_items.get(idx).cloned()
            {
                select_overview_item(state, item, true);
                layout_dirty = true;
            }
        }
        Action::OverviewSelectItem(item) => {
            if state.overview.active && state.overview.filtered_items.contains(&item) {
                select_overview_item(state, item, true);
                layout_dirty = true;
            }
        }
        Action::OverviewSelectWindow(id) => {
            let item = OverviewItemId::Window(id);
            if state.overview.active && state.overview.filtered_items.contains(&item) {
                select_overview_item(state, item, true);
                layout_dirty = true;
            }
        }
        Action::OverviewHoverItem(hovered) => {
            if state.overview.active {
                let next = hovered.filter(|item| state.overview.filtered_items.contains(item));
                if state.overview.hovered_item != next {
                    state.overview.hovered_item = next;
                    state.overview.sync_window_mirrors();
                    layout_dirty = true;
                }
            }
        }
        Action::OverviewHoverWindow(hovered) => {
            if state.overview.active {
                let next = hovered
                    .map(OverviewItemId::Window)
                    .filter(|item| state.overview.filtered_items.contains(item));
                if state.overview.hovered_item != next {
                    state.overview.hovered_item = next;
                    state.overview.sync_window_mirrors();
                    layout_dirty = true;
                }
            }
        }
        Action::OverviewPanCamera(dx) => {
            if state.overview.active && state.overview.is_filtered() && dx.is_finite() {
                state.overview.camera_x += dx;
                state.overview.manual_pan = true;
                layout_dirty = true;
            }
        }
        Action::OverviewScrollY(dy) => {
            if state.overview.active && dy.is_finite() && !state.overview.is_filtered() {
                state.overview.camera_y += dy;
                state.overview.manual_scroll = true;
                layout_dirty = true;
            }
        }
        Action::OverviewSwitchWorkspaceDelta(delta) => {
            if state.overview.active {
                let max_ws = i64::from(state.max_workspace_id());
                let target_ws = u32::try_from(
                    (i64::from(state.overview.workspace) + i64::from(delta)).clamp(1, max_ws),
                )
                .unwrap_or(1);
                switch_workspace_internal(
                    state,
                    target_ws,
                    &mut layout,
                    &mut effects,
                    &mut layout_dirty,
                );
            }
        }
        Action::OverviewFilterAppend(text) => {
            if state.overview.active {
                let mut count = state.overview.filter_query.chars().count();
                let mut appended = false;
                for ch in text.chars().filter(|c| !c.is_control()) {
                    if state.overview.filter_query.is_empty() && ch.is_whitespace() {
                        continue;
                    }
                    if count >= MAX_OVERVIEW_FILTER_CHARS {
                        break;
                    }
                    state.overview.filter_query.push(ch);
                    count += 1;
                    appended = true;
                }
                if appended {
                    state.overview.manual_pan = false;
                    state.overview.manual_scroll = false;
                    apply_overview_filter(state, &mut layout, true);
                    layout_dirty = true;
                }
            }
        }
        Action::OverviewFilterPop => {
            if state.overview.active && state.overview.filter_query.pop().is_some() {
                state.overview.manual_pan = false;
                state.overview.manual_scroll = false;
                apply_overview_filter(state, &mut layout, true);
                layout_dirty = true;
            }
        }
        Action::OverviewFilterPopWord => {
            if state.overview.active && !state.overview.filter_query.is_empty() {
                let prev_len = state.overview.filter_query.len();
                while state
                    .overview
                    .filter_query
                    .chars()
                    .next_back()
                    .is_some_and(char::is_whitespace)
                {
                    state.overview.filter_query.pop();
                }
                while state
                    .overview
                    .filter_query
                    .chars()
                    .next_back()
                    .is_some_and(|c| !c.is_whitespace())
                {
                    state.overview.filter_query.pop();
                }
                if state.overview.filter_query.len() != prev_len {
                    state.overview.manual_pan = false;
                    state.overview.manual_scroll = false;
                    apply_overview_filter(state, &mut layout, true);
                    layout_dirty = true;
                }
            }
        }
        Action::OverviewFilterClear => {
            if state.overview.active && !state.overview.filter_query.is_empty() {
                state.overview.filter_query.clear();
                state.overview.manual_pan = false;
                state.overview.manual_scroll = false;
                apply_overview_filter(state, &mut layout, true);
                layout_dirty = true;
            }
        }
        Action::OverviewSetFilter(query) => {
            if state.overview.active {
                let sanitized: String = query
                    .chars()
                    .filter(|c| !c.is_control())
                    .skip_while(|c| c.is_whitespace())
                    .take(MAX_OVERVIEW_FILTER_CHARS)
                    .collect();
                if state.overview.filter_query != sanitized {
                    state.overview.filter_query = sanitized;
                    state.overview.manual_pan = false;
                    state.overview.manual_scroll = false;
                    apply_overview_filter(state, &mut layout, true);
                    layout_dirty = true;
                }
            }
        }
        Action::LockSession => {
            if state.session_lock == SessionLockPhase::Unlocked {
                if state.overview.active {
                    close_overview_internal(
                        state,
                        CloseOverviewMode::Cancel,
                        &mut layout,
                        &mut effects,
                        &mut layout_dirty,
                        &mut force_focus_event,
                    );
                }
                if let Some(grab) = state.active_grab.take() {
                    let was_plugin = state.drag_plugin_handled;
                    state.drag_plugin_handled = false;
                    state.snap_tiled_springs = false;
                    state.drop_preview = None;
                    if was_plugin {
                        let (kind, window, pointer) = match grab {
                            ActiveGrab::Move {
                                window,
                                current_pointer,
                                ..
                            } => (DragKind::Move, window, current_pointer),
                            ActiveGrab::Resize {
                                window,
                                current_pointer,
                                ..
                            } => (DragKind::Resize, window, current_pointer),
                        };
                        let ws = state
                            .windows
                            .get(&window)
                            .map_or(state.active_workspace, |w| w.workspace);
                        let (ox, oy) = state.output_layout_origin(ws);
                        let _ = dispatch_layout_event(
                            state,
                            &mut layout,
                            ws,
                            &LayoutEvent::DragEnd {
                                kind,
                                window,
                                pointer: (pointer.0 - ox, pointer.1 - oy),
                                cancelled: true,
                            },
                            &mut effects,
                            &mut layout_dirty,
                        );
                        state.drop_preview = None;
                        state.snap_tiled_springs = false;
                    }
                    layout_dirty = true;
                }
                state.pre_lock_focus = state.focused;
                state.focused = None;
                state.session_lock = SessionLockPhase::Locking;
                effects.push(Effect::LockSession);
                if prev_focus.is_none() {
                    effects.push(Effect::SetKeyboardFocus { id: None });
                }
            }
        }
        Action::SessionLockConfirmed => {
            if matches!(
                state.session_lock,
                SessionLockPhase::Locking | SessionLockPhase::LockedCrashed
            ) {
                state.session_lock = SessionLockPhase::Locked;
            }
        }
        Action::SessionLockCrashed => {
            if matches!(
                state.session_lock,
                SessionLockPhase::Locking | SessionLockPhase::Locked
            ) {
                state.session_lock = SessionLockPhase::LockedCrashed;
                effects.push(Effect::RespawnBuiltInLocker);
            }
        }
        Action::SessionUnlocked => {
            if state.session_lock.is_locked() {
                state.session_lock = SessionLockPhase::Unlocked;
                let active_ws = state.active_workspace;
                let restored = state
                    .pre_lock_focus
                    .take()
                    .filter(|id| {
                        state
                            .windows
                            .get(id)
                            .is_some_and(|w| !w.stashed && w.workspace == active_ws)
                    })
                    .or_else(|| preferred_fullscreen_on_workspace(state, active_ws))
                    .or_else(|| mru_focus_on_workspace(state, active_ws))
                    .or_else(|| state.active_workspace_window_order().last().copied());
                state.focused = restored;
                if state.focused == prev_focus {
                    effects.push(Effect::SetKeyboardFocus { id: state.focused });
                }
            }
        }
        Action::SetDpms(mode) => {
            let powered = mode.resolve(state.dpms_on);
            state.dpms_on = powered;
            effects.push(Effect::ApplyDpms { powered });
        }
        Action::SetMaximized { id, maximized } => {
            set_window_maximized(state, id, maximized, &mut layout_dirty);
        }
        Action::ToggleMaximize => {
            if let Some(id) = state.focused
                && let Some(win) = state.windows.get(&id)
            {
                let target = !win.maximized || win.fullscreen;
                set_window_maximized(state, id, target, &mut layout_dirty);
            }
        }
        Action::SetUrgent { id, urgent } => {
            if let Some((ws, stashed)) = state.windows.get(&id).map(|w| (w.workspace, w.stashed)) {
                let focused_and_visible =
                    !stashed && state.focused == Some(id) && state.is_workspace_visible(ws);
                if urgent && focused_and_visible {
                    // An already-focused visible window is never marked urgent.
                } else if let Some(win) = state.windows.get_mut(&id) {
                    win.urgent = urgent;
                }
            }
        }
        Action::CycleKeyboardLayout { delta } => {
            effects.push(Effect::CycleKeyboardLayout { delta });
        }
        Action::SetKeyboardLayoutIndex(index) => {
            effects.push(Effect::SetKeyboardLayoutIndex(index));
        }
        Action::Audio(cmd) => {
            effects.push(Effect::Audio(cmd));
        }
        Action::Media(cmd) => {
            effects.push(Effect::Media(cmd));
        }
        Action::Brightness(cmd) => {
            effects.push(Effect::Brightness(cmd));
        }
        Action::Notifications(cmd) => {
            effects.push(Effect::Notifications(cmd));
        }
        Action::ToggleBar => {
            effects.push(Effect::ToggleBar);
        }
        Action::OpenPowerMenu => {
            effects.push(Effect::OpenPowerMenu);
        }
        Action::OpenShellModal {
            modal_id,
            args_json,
        } => {
            effects.push(Effect::OpenShellModal {
                modal_id,
                args_json,
            });
        }
    }

    if state.is_locked() {
        state.focused = None;
    }

    if !state.overview.active
        && !state.is_locked()
        && (state.focused != prev_focus || check_obstructing_visibility)
        && let Some(fid) = state.focused
        && exit_obstructing_visibility_for_focus(state, fid)
    {
        layout_dirty = true;
    }

    if (state.focused != prev_focus || force_focus_event)
        && !state.overview.active
        && !state.is_locked()
    {
        let ws = state.active_workspace;
        let _ = dispatch_layout_event(
            state,
            &mut layout,
            ws,
            &LayoutEvent::WindowFocused {
                id: state.focused,
                prev_id: prev_focus,
            },
            &mut effects,
            &mut layout_dirty,
        );
        // Focus-driven layouts (e.g. `kylver.scroll`) shift window poses when focus changes.
        layout_dirty = true;
        if let Some(fid) = state.focused
            && exit_obstructing_visibility_for_focus(state, fid)
        {
            layout_dirty = true;
        }
    }

    // Defense-in-depth: never allow layout hooks or post-action logic to assign window focus
    // while locked.
    if state.is_locked() {
        state.focused = None;
    }

    let focus_changed = state.focused != prev_focus;

    // Track last focused tiled/floating/fullscreen/maximized window per workspace AFTER
    // `WindowFocused` dispatch so any focus override returned by the layout plugin is recorded
    // accurately, and clear urgency automatically whenever a window holds or receives focus.
    if let Some(fid) = state.focused {
        let visible = state
            .windows
            .get(&fid)
            .is_some_and(|w| state.is_workspace_visible(w.workspace));
        let mut focused_ws = None;
        if let Some(win) = state.windows.get_mut(&fid) {
            let ws = win.workspace;
            focused_ws = Some(ws);
            if focus_changed || visible {
                win.urgent = false;
            }
            if win.fullscreen {
                state.last_fullscreen_focus.insert(ws, fid);
            }
            if win.maximized && !win.fullscreen && !win.floating {
                state.last_maximized_focus.insert(ws, fid);
            }
            if win.floating {
                state.last_floating_focus.insert(ws, fid);
            } else {
                state.last_tiled_focus.insert(ws, fid);
            }
        }
        if let Some(ws) = focused_ws {
            record_focus_history(state, ws, fid);
        }
    }

    if layout_dirty {
        apply_layout(state, &mut layout);
        // Keep any active move grab (both stateless layouts and stateful plugins like `scroll`)
        // pinned 1:1 to the cursor while surrounding tiled windows preview their post-drop slots.
        apply_active_move_pose(state);
        configure_dirty = true;
    }

    if state.is_locked() {
        state.focused = None;
    }

    if focus_changed {
        effects.push(Effect::SetKeyboardFocus { id: state.focused });
        configure_dirty = true;
    }

    // CRITICAL INVARIANT: While overview or an interactive move grab is active, never emit
    // `ConfigureWindow` size changes so windows animate smoothly via GPU transforms/springs
    // with zero client reflows. Interactive resize grabs (`ActiveGrab::Resize`) MUST continue
    // emitting `ConfigureWindow` live.
    let move_grab_active = matches!(state.active_grab, Some(ActiveGrab::Move { .. }));
    if configure_dirty && !state.overview.active && !move_grab_active {
        let visible_workspaces: Vec<u32> = if state.outputs.is_empty() {
            vec![state.active_workspace]
        } else {
            state.active_workspaces()
        };
        let floating_ws: Vec<u32> = visible_workspaces
            .iter()
            .copied()
            .filter(|&ws| state.is_workspace_floating_layout(ws))
            .collect();
        for &id in &state.order {
            let Some(win) = state.windows.get_mut(&id) else {
                continue;
            };
            if win.stashed {
                continue;
            }
            if visible_workspaces.contains(&win.workspace) {
                let is_floating_layout = floating_ws.contains(&win.workspace);
                let should_activate = state.focused == Some(id);
                let should_tile = !win.floating && !win.fullscreen && !is_floating_layout;
                let should_fullscreen = win.fullscreen;
                let should_maximized = win.maximized && !win.fullscreen;
                let should_suspend = false;
                let target_size = Size::new(
                    (win.desired_pose.rect.width.round() as i32).max(1),
                    (win.desired_pose.rect.height.round() as i32).max(1),
                );
                if win.configured_size != target_size
                    || win.activated != should_activate
                    || win.configured_tiled != should_tile
                    || win.configured_fullscreen != should_fullscreen
                    || win.configured_maximized != should_maximized
                    || win.configured_suspended != should_suspend
                {
                    win.configured_size = target_size;
                    win.activated = should_activate;
                    win.configured_tiled = should_tile;
                    win.configured_fullscreen = should_fullscreen;
                    win.configured_maximized = should_maximized;
                    win.configured_suspended = should_suspend;
                    effects.push(Effect::ConfigureWindow {
                        id,
                        size: target_size,
                        activated: should_activate,
                        tiled: should_tile,
                        fullscreen: should_fullscreen,
                        maximized: should_maximized,
                        suspended: should_suspend,
                    });
                }
            } else if win.activated || win.configured_suspended {
                win.activated = false;
                win.configured_suspended = false;
                effects.push(Effect::ConfigureWindow {
                    id,
                    size: win.configured_size,
                    activated: false,
                    tiled: win.configured_tiled,
                    fullscreen: win.configured_fullscreen,
                    maximized: win.configured_maximized,
                    suspended: false,
                });
            }
        }
    }

    effects
}

fn unmaximize_window_state(state: &mut CompositorState, id: WindowId) -> bool {
    let Some((ws, was_maximized, is_floating)) = state
        .windows
        .get(&id)
        .map(|w| (w.workspace, w.maximized, w.floating))
    else {
        return false;
    };
    if !was_maximized {
        return false;
    }
    let treat_as_floating = is_floating || state.is_workspace_floating_layout(ws);
    let usable = state.usable_rect_for_workspace(ws);
    if let Some(win) = state.windows.get_mut(&id) {
        win.maximized = false;
        if treat_as_floating {
            if let Some(prev) = win.pre_maximize_floating_rect.take() {
                let restored = clamp_floating_rect_to_usable(prev, usable);
                win.floating_rect = Some(restored);
                win.desired_pose.rect = restored;
            }
        } else {
            win.pre_maximize_floating_rect = None;
        }
    }
    if state.last_maximized_focus.get(&ws) == Some(&id) {
        state.last_maximized_focus.remove(&ws);
    }
    true
}

fn set_window_maximized(
    state: &mut CompositorState,
    id: WindowId,
    maximized: bool,
    layout_dirty: &mut bool,
) {
    let Some((ws, was_maximized, was_fullscreen, is_floating, cur_floating_rect, cur_pose_rect)) =
        state.windows.get(&id).filter(|w| !w.stashed).map(|w| {
            (
                w.workspace,
                w.maximized,
                w.fullscreen,
                w.floating,
                w.floating_rect,
                w.desired_pose.rect,
            )
        })
    else {
        return;
    };

    let treat_as_floating = is_floating || state.is_workspace_floating_layout(ws);
    if maximized {
        let usable = state.usable_rect_for_workspace(ws);
        let changed = !was_maximized || was_fullscreen;
        if let Some(win) = state.windows.get_mut(&id) {
            if !was_maximized && treat_as_floating {
                let saved = cur_floating_rect.or_else(|| {
                    (cur_pose_rect.width >= 1.0 && cur_pose_rect.height >= 1.0)
                        .then_some(cur_pose_rect)
                });
                win.pre_maximize_floating_rect = saved;
            }
            win.fullscreen = false;
            if state.last_fullscreen_focus.get(&ws) == Some(&id) {
                state.last_fullscreen_focus.remove(&ws);
            }
            win.maximized = true;
            if !treat_as_floating {
                state.last_maximized_focus.insert(ws, id);
            }
            if treat_as_floating {
                win.floating_rect = Some(usable);
                win.desired_pose.rect = usable;
            }
            if changed {
                *layout_dirty = true;
            }
        }
        if changed
            && ws == state.active_workspace
            && !state.overview.active
            && !state.is_locked()
            && !state
                .focused
                .is_some_and(|fid| is_modal_descendant_of(state, fid, id))
        {
            state.focused = Some(id);
        }
        if state.focused == Some(id)
            && !state.overview.active
            && !state.is_locked()
            && exit_obstructing_visibility_for_focus(state, id)
        {
            *layout_dirty = true;
        }
    } else if was_maximized {
        if unmaximize_window_state(state, id) {
            *layout_dirty = true;
        }
        if state.focused == Some(id)
            && !state.overview.active
            && !state.is_locked()
            && exit_obstructing_visibility_for_focus(state, id)
        {
            *layout_dirty = true;
        }
    }
}

fn canonical_workspace_window_order(
    state: &CompositorState,
    layout: &mut Option<&mut dyn LayoutEngine>,
    workspace: u32,
) -> Vec<WindowId> {
    let fallback = state.workspace_window_order(workspace);
    let mut order = Vec::with_capacity(fallback.len());

    if let Some(engine) = layout.as_deref_mut() {
        let input = state.layout_input_for_workspace(workspace);
        if let Some(plugin_order) = engine.overview_order(workspace, &input) {
            for id in plugin_order {
                if state
                    .windows
                    .get(&id)
                    .is_some_and(|w| w.workspace == workspace)
                    && !order.contains(&id)
                {
                    order.push(id);
                }
            }
        }
    }

    for id in fallback {
        if !order.contains(&id) {
            order.push(id);
        }
    }

    order
}

fn focus_cycle(
    state: &mut CompositorState,
    layout: &mut Option<&mut dyn LayoutEngine>,
    forward: bool,
) {
    let visible = canonical_workspace_window_order(state, layout, state.active_workspace);
    if visible.is_empty() {
        return;
    }
    let len = visible.len();
    let idx = state
        .focused
        .and_then(|cur| visible.iter().position(|id| *id == cur))
        .map_or(0, |cur_idx| {
            if forward {
                (cur_idx + 1) % len
            } else {
                (cur_idx + len - 1) % len
            }
        });
    state.focused = Some(visible[idx]);
}

fn rect_center(rect: Rect) -> Option<(f32, f32)> {
    if !rect.x.is_finite()
        || !rect.y.is_finite()
        || !rect.width.is_finite()
        || !rect.height.is_finite()
    {
        return None;
    }
    Some((rect.x + rect.width * 0.5, rect.y + rect.height * 0.5))
}

fn find_window_in_direction(state: &CompositorState, dir: Direction) -> Option<WindowId> {
    let ws = state.active_workspace;
    let cur_id = state.focused?;
    let cur = state.windows.get(&cur_id)?;
    if cur.workspace != ws {
        return None;
    }
    let cur_rect = spatial_rect_for_focus(cur);
    let (cx, cy) = rect_center(cur_rect)?;
    let floating_ws = state.is_workspace_floating_layout(ws);

    let mut best: Option<(bool, f32, f32, WindowId)> = None;

    for other in state.windows.values() {
        if other.id == cur_id || other.stashed || other.workspace != ws || other.desired_pose.hidden
        {
            continue;
        }
        // Keep directional navigation within the focused window's layer (floating vs tiled) on
        // mixed workspaces so floating focus never jumps into the background tiled strip.
        if !floating_ws && other.floating != cur.floating {
            continue;
        }
        let other_rect = spatial_rect_for_focus(other);
        let Some((ox, oy)) = rect_center(other_rect) else {
            continue;
        };
        let (primary, cross, primary_sep, cross_overlap, cross_center_to_span) = match dir {
            Direction::Left => (
                cx - ox,
                (oy - cy).abs(),
                cur_rect.x - (other_rect.x + other_rect.width),
                (cur_rect.y + cur_rect.height).min(other_rect.y + other_rect.height)
                    - cur_rect.y.max(other_rect.y),
                (other_rect.y - cy)
                    .max(cy - (other_rect.y + other_rect.height))
                    .max(0.0),
            ),
            Direction::Right => (
                ox - cx,
                (oy - cy).abs(),
                other_rect.x - (cur_rect.x + cur_rect.width),
                (cur_rect.y + cur_rect.height).min(other_rect.y + other_rect.height)
                    - cur_rect.y.max(other_rect.y),
                (other_rect.y - cy)
                    .max(cy - (other_rect.y + other_rect.height))
                    .max(0.0),
            ),
            Direction::Up => (
                cy - oy,
                (ox - cx).abs(),
                cur_rect.y - (other_rect.y + other_rect.height),
                (cur_rect.x + cur_rect.width).min(other_rect.x + other_rect.width)
                    - cur_rect.x.max(other_rect.x),
                (other_rect.x - cx)
                    .max(cx - (other_rect.x + other_rect.width))
                    .max(0.0),
            ),
            Direction::Down => (
                oy - cy,
                (ox - cx).abs(),
                other_rect.y - (cur_rect.y + cur_rect.height),
                (cur_rect.x + cur_rect.width).min(other_rect.x + other_rect.width)
                    - cur_rect.x.max(other_rect.x),
                (other_rect.x - cx)
                    .max(cx - (other_rect.x + other_rect.width))
                    .max(0.0),
            ),
        };
        if primary <= 0.0 {
            continue;
        }
        let off_axis = cross_overlap <= 0.0;
        // Accept candidates past the focused window's facing edge in `dir`, or overlapping
        // windows whose center displacement is predominantly along `dir`.
        if primary_sep < -1.0 && (off_axis || primary < cross) {
            continue;
        }

        let primary_score = primary_sep.max(0.0) + cross_center_to_span * 2.0;
        let center_score = primary + cross * 2.0;
        let is_better = match best {
            None => true,
            Some((best_off_axis, best_primary, best_center, best_id)) => {
                (off_axis != best_off_axis && !off_axis)
                    || (off_axis == best_off_axis
                        && (primary_score < best_primary - f32::EPSILON
                            || ((primary_score - best_primary).abs() <= f32::EPSILON
                                && (center_score < best_center - f32::EPSILON
                                    || ((center_score - best_center).abs() <= f32::EPSILON
                                        && other.id < best_id)))))
            }
        };
        if is_better {
            best = Some((off_axis, primary_score, center_score, other.id));
        }
    }

    best.map(|(_, _, _, id)| id)
}

fn focus_direction_fallback(
    state: &mut CompositorState,
    layout: &mut Option<&mut dyn LayoutEngine>,
    dir: Direction,
) {
    let ws = state.active_workspace;
    let has_focused_on_ws = state
        .focused
        .and_then(|id| state.windows.get(&id))
        .is_some_and(|w| w.workspace == ws);
    if has_focused_on_ws {
        if let Some(target) = find_window_in_direction(state, dir) {
            state.focused = Some(target);
        }
        return;
    }
    match dir {
        Direction::Left | Direction::Up => focus_cycle(state, layout, false),
        Direction::Right | Direction::Down => focus_cycle(state, layout, true),
    }
}

fn move_direction_fallback(state: &mut CompositorState, dir: Direction) -> bool {
    let ws = state.active_workspace;
    if state.is_workspace_floating_layout(ws) {
        return false;
    }
    let Some(focused) = state.focused else {
        return false;
    };
    let Some(cur) = state.windows.get(&focused) else {
        return false;
    };
    if cur.workspace != ws || cur.floating || cur.desired_pose.hidden {
        return false;
    }
    let Some(target) = find_window_in_direction(state, dir) else {
        return false;
    };
    let Some(target_win) = state.windows.get(&target) else {
        return false;
    };
    if target_win.workspace != ws || target_win.floating || target_win.desired_pose.hidden {
        return false;
    }
    swap_window_order(&mut state.order, focused, target);
    true
}

fn dispatch_layout_event(
    state: &mut CompositorState,
    layout: &mut Option<&mut dyn LayoutEngine>,
    workspace: u32,
    event: &LayoutEvent,
    effects: &mut Vec<Effect>,
    layout_dirty: &mut bool,
) -> bool {
    let maybe_fx = if let Some(engine) = layout.as_deref_mut() {
        let input = state.layout_input_for_workspace(workspace);
        engine.on_event(workspace, event, &input).ok()
    } else {
        None
    };
    let Some(fx) = maybe_fx else {
        return false;
    };
    let is_drag_event = matches!(
        event,
        LayoutEvent::DragBegin { .. }
            | LayoutEvent::DragUpdate { .. }
            | LayoutEvent::DragEnd { .. }
    );
    let handled = fx.handled;
    apply_layout_effects(
        state,
        layout,
        workspace,
        fx,
        is_drag_event,
        effects,
        layout_dirty,
    );
    handled
}

fn apply_layout_effects(
    state: &mut CompositorState,
    layout: &mut Option<&mut dyn LayoutEngine>,
    workspace: u32,
    fx: LayoutEffects,
    is_drag_event: bool,
    effects: &mut Vec<Effect>,
    layout_dirty: &mut bool,
) {
    if state.is_locked() {
        if fx.handled {
            *layout_dirty = true;
        }
        return;
    }
    if fx.handled || fx.snap_springs {
        state.snap_tiled_springs = fx.snap_springs;
    }
    if fx.drop_preview.is_some() || (is_drag_event && fx.handled) {
        let (ox, oy) = state.output_layout_origin(workspace);
        state.drop_preview = fx.drop_preview.map(|mut r| {
            r.x += ox;
            r.y += oy;
            r
        });
    }
    if fx.handled {
        *layout_dirty = true;
    }
    for close_id in fx.close {
        if state.windows.contains_key(&close_id) {
            effects.push(Effect::CloseWindow { id: close_id });
        }
    }
    if let Some(float_id) = fx.toggle_floating
        && let Some((ws, floating)) = toggle_window_floating(state, float_id)
    {
        if let Some(engine) = layout.as_deref_mut() {
            let input = state.layout_input_for_workspace(ws);
            let _ = engine.on_event(
                ws,
                &LayoutEvent::WindowFloatingChanged {
                    id: float_id,
                    floating,
                },
                &input,
            );
        }
        if state.is_workspace_visible(ws) {
            if !floating
                && state.focused == Some(float_id)
                && !state.overview.active
                && !state.is_locked()
            {
                let _ = exit_obstructing_visibility_for_focus(state, float_id);
            }
            *layout_dirty = true;
        }
    }
    if let Some((fs_id, fullscreen)) = fx.set_fullscreen
        && let Some(win) = state.windows.get_mut(&fs_id)
        && !win.stashed
        && win.fullscreen != fullscreen
    {
        let ws = win.workspace;
        let on_active_ws = ws == state.active_workspace;
        win.fullscreen = fullscreen;
        if fullscreen {
            state.last_fullscreen_focus.insert(ws, fs_id);
            clear_grab_references_for_window(state, fs_id);
        } else if state.last_fullscreen_focus.get(&ws) == Some(&fs_id) {
            state.last_fullscreen_focus.remove(&ws);
        }
        if on_active_ws && !state.overview.active {
            if fullscreen {
                state.focused = Some(fs_id);
            } else if state.focused == Some(fs_id) {
                let _ = exit_obstructing_visibility_for_focus(state, fs_id);
            }
            *layout_dirty = true;
        }
    }
    if let Some(mv) = fx.move_to_workspace {
        let target_ws = mv.target.resolve(workspace);
        let source_layout_id = state.workspace_layout_id(workspace).to_owned();
        move_windows_to_workspace_internal(
            state,
            &mv.windows,
            target_ws,
            mv.metadata
                .as_ref()
                .map(|meta| (source_layout_id.as_str(), meta)),
            layout,
            effects,
            layout_dirty,
        );
    }
    if let Some(target) = fx.switch_workspace {
        let target_ws = target.resolve(state.active_workspace);
        switch_workspace_internal(state, target_ws, layout, effects, layout_dirty);
    }
    if let Some(focus_id) = fx.focus
        && state
            .windows
            .get(&focus_id)
            .is_some_and(|w| !w.stashed && w.workspace == state.active_workspace)
    {
        state.focused = Some(focus_id);
    }
}

fn spatial_rect_for_focus(win: &WindowState) -> Rect {
    if win.fullscreen || win.maximized {
        if win.floating {
            if let Some(rect) = win
                .pre_maximize_floating_rect
                .filter(|r| win.maximized && r.width >= 1.0 && r.height >= 1.0)
                .or(win.floating_rect)
                && rect.width >= 1.0
                && rect.height >= 1.0
            {
                return rect;
            }
        } else if win.tiled_rect.width >= 1.0 && win.tiled_rect.height >= 1.0 {
            return win.tiled_rect;
        } else if let Some(rect) = win
            .pre_maximize_floating_rect
            .filter(|r| win.maximized && r.width >= 1.0 && r.height >= 1.0)
            .or(win.floating_rect)
            && rect.width >= 1.0
            && rect.height >= 1.0
        {
            return rect;
        }
    }
    win.desired_pose.rect
}

fn is_modal_descendant_of(state: &CompositorState, child: WindowId, ancestor: WindowId) -> bool {
    let Some(ws) = state.windows.get(&child).map(|w| w.workspace) else {
        return false;
    };
    let mut cur = child;
    for _ in 0..MAX_MODAL_ANCESTOR_HOPS {
        let Some(&parent) = state.modal_parents.get(&cur) else {
            return false;
        };
        if state.windows.get(&parent).map(|w| w.workspace) != Some(ws) {
            return false;
        }
        if parent == ancestor {
            return true;
        }
        cur = parent;
    }
    false
}

fn fullscreen_modal_ancestor(
    state: &CompositorState,
    child: WindowId,
    ws: u32,
) -> Option<WindowId> {
    let mut cur = child;
    for _ in 0..MAX_MODAL_ANCESTOR_HOPS {
        let &parent = state.modal_parents.get(&cur)?;
        let pwin = state.windows.get(&parent)?;
        if pwin.workspace != ws {
            return None;
        }
        if pwin.fullscreen {
            return Some(parent);
        }
        cur = parent;
    }
    None
}

fn maximized_tiled_modal_ancestor(
    state: &CompositorState,
    child: WindowId,
    ws: u32,
) -> Option<WindowId> {
    let mut cur = child;
    for _ in 0..MAX_MODAL_ANCESTOR_HOPS {
        let &parent = state.modal_parents.get(&cur)?;
        let pwin = state.windows.get(&parent)?;
        if pwin.workspace != ws {
            return None;
        }
        if pwin.maximized && !pwin.fullscreen && !pwin.floating {
            return Some(parent);
        }
        cur = parent;
    }
    None
}

fn exit_obstructing_fullscreen_for_focus(
    state: &mut CompositorState,
    focused_id: WindowId,
) -> bool {
    let Some((ws, is_fullscreen)) = state
        .windows
        .get(&focused_id)
        .filter(|w| !w.stashed)
        .map(|w| (w.workspace, w.fullscreen))
    else {
        return false;
    };
    if is_fullscreen {
        return false;
    }
    let to_exit: Vec<WindowId> = state
        .windows
        .values()
        .filter(|w| {
            !w.stashed
                && w.workspace == ws
                && w.id != focused_id
                && w.fullscreen
                && !is_modal_descendant_of(state, focused_id, w.id)
        })
        .map(|w| w.id)
        .collect();
    if to_exit.is_empty() {
        return false;
    }
    for id in to_exit {
        if let Some(win) = state.windows.get_mut(&id) {
            win.fullscreen = false;
        }
        if state.last_fullscreen_focus.get(&ws) == Some(&id) {
            state.last_fullscreen_focus.remove(&ws);
        }
    }
    true
}

fn exit_obstructing_maximized_for_focus(state: &mut CompositorState, focused_id: WindowId) -> bool {
    let Some((ws, is_fullscreen, is_floating, is_maximized)) = state
        .windows
        .get(&focused_id)
        .map(|w| (w.workspace, w.fullscreen, w.floating, w.maximized))
    else {
        return false;
    };
    if state.is_workspace_floating_layout(ws) || is_fullscreen || is_floating {
        return false;
    }
    let to_exit: Vec<WindowId> = state
        .windows
        .values()
        .filter(|w| {
            !w.stashed
                && w.workspace == ws
                && w.id != focused_id
                && w.maximized
                && !w.fullscreen
                && (!is_maximized || w.floating)
        })
        .map(|w| w.id)
        .collect();
    if to_exit.is_empty() {
        return false;
    }
    let mut changed = false;
    for id in to_exit {
        if unmaximize_window_state(state, id) {
            changed = true;
        }
    }
    changed
}

fn exit_obstructing_visibility_for_focus(
    state: &mut CompositorState,
    focused_id: WindowId,
) -> bool {
    let exited_fs = exit_obstructing_fullscreen_for_focus(state, focused_id);
    let exited_max = exit_obstructing_maximized_for_focus(state, focused_id);
    exited_fs || exited_max
}

fn record_focus_history(state: &mut CompositorState, ws: u32, id: WindowId) {
    let stack = state.workspace_focus_history.entry(ws).or_default();
    if stack.last() == Some(&id) {
        return;
    }
    stack.retain(|&w| w != id);
    stack.push(id);
}

fn prune_window_from_focus_history(state: &mut CompositorState, id: WindowId) {
    state.workspace_focus_history.retain(|_, stack| {
        stack.retain(|&w| w != id);
        !stack.is_empty()
    });
}

fn mru_focus_on_workspace(state: &CompositorState, ws: u32) -> Option<WindowId> {
    state
        .workspace_focus_history
        .get(&ws)?
        .iter()
        .rev()
        .copied()
        .find(|id| {
            state
                .windows
                .get(id)
                .is_some_and(|w| !w.stashed && w.workspace == ws)
        })
}

fn preferred_fullscreen_on_workspace(state: &CompositorState, ws: u32) -> Option<WindowId> {
    state
        .last_fullscreen_focus
        .get(&ws)
        .copied()
        .filter(|id| {
            state
                .windows
                .get(id)
                .is_some_and(|w| !w.stashed && w.workspace == ws && w.fullscreen)
        })
        .or_else(|| {
            state
                .workspace_focus_history
                .get(&ws)?
                .iter()
                .rev()
                .copied()
                .find(|id| {
                    state
                        .windows
                        .get(id)
                        .is_some_and(|w| !w.stashed && w.workspace == ws && w.fullscreen)
                })
        })
        .or_else(|| {
            state.order.iter().rev().copied().find(|id| {
                state
                    .windows
                    .get(id)
                    .is_some_and(|w| !w.stashed && w.workspace == ws && w.fullscreen)
            })
        })
}

fn preferred_maximized_tiled_on_workspace(state: &CompositorState, ws: u32) -> Option<WindowId> {
    let is_max_tiled = |id: &WindowId| {
        state.windows.get(id).is_some_and(|w| {
            !w.stashed && w.workspace == ws && w.maximized && !w.fullscreen && !w.floating
        })
    };
    state
        .last_maximized_focus
        .get(&ws)
        .copied()
        .filter(is_max_tiled)
        .or_else(|| {
            state
                .workspace_focus_history
                .get(&ws)?
                .iter()
                .rev()
                .copied()
                .find(is_max_tiled)
        })
        .or_else(|| state.order.iter().rev().copied().find(is_max_tiled))
}

fn resolve_focus_after_loss(
    state: &CompositorState,
    ws: u32,
    plugin_suggested: Option<WindowId>,
) -> Option<WindowId> {
    let valid_suggestion = plugin_suggested.filter(|fid| {
        state
            .windows
            .get(fid)
            .is_some_and(|w| !w.stashed && w.workspace == ws)
    });
    if let Some(fs_id) = preferred_fullscreen_on_workspace(state, ws) {
        if let Some(fid) = valid_suggestion
            && state
                .windows
                .get(&fid)
                .is_some_and(|w| !w.stashed && w.fullscreen)
        {
            return Some(fid);
        }
        return Some(fs_id);
    }
    if !state.is_workspace_floating_layout(ws)
        && let Some(max_id) = preferred_maximized_tiled_on_workspace(state, ws)
    {
        if let Some(fid) = valid_suggestion
            && state
                .windows
                .get(&fid)
                .is_some_and(|w| w.floating || w.maximized)
        {
            return Some(fid);
        }
        if valid_suggestion.is_none()
            && let Some(mru_id) = mru_focus_on_workspace(state, ws)
            && state.windows.get(&mru_id).is_some_and(|w| w.floating)
        {
            return Some(mru_id);
        }
        return Some(max_id);
    }
    valid_suggestion
        .or_else(|| mru_focus_on_workspace(state, ws))
        .or_else(|| state.workspace_window_order(ws).last().copied())
}

fn top_fullscreen_on_workspace(state: &CompositorState, ws: u32) -> Option<WindowId> {
    if let Some(fid) = state.focused
        && let Some(fwin) = state.windows.get(&fid)
        && !fwin.stashed
        && fwin.workspace == ws
    {
        if fwin.fullscreen {
            return Some(fid);
        }
        if let Some(fs_ancestor) = fullscreen_modal_ancestor(state, fid, ws) {
            return Some(fs_ancestor);
        }
    }
    preferred_fullscreen_on_workspace(state, ws)
}

fn top_maximized_tiled_on_workspace(state: &CompositorState, ws: u32) -> Option<WindowId> {
    if let Some(fid) = state.focused
        && let Some(fwin) = state.windows.get(&fid)
        && fwin.workspace == ws
    {
        if fwin.maximized && !fwin.fullscreen && !fwin.floating {
            return Some(fid);
        }
        if let Some(max_ancestor) = maximized_tiled_modal_ancestor(state, fid, ws) {
            return Some(max_ancestor);
        }
    }
    preferred_maximized_tiled_on_workspace(state, ws)
}

fn resolve_focus_for_workspace(state: &CompositorState, ws: u32) -> Option<WindowId> {
    preferred_fullscreen_on_workspace(state, ws)
        .or_else(|| {
            if !state.is_workspace_floating_layout(ws)
                && let Some(max_id) = preferred_maximized_tiled_on_workspace(state, ws)
            {
                if let Some(mru_id) = mru_focus_on_workspace(state, ws)
                    && state
                        .windows
                        .get(&mru_id)
                        .is_some_and(|w| w.floating || w.maximized)
                {
                    return Some(mru_id);
                }
                return Some(max_id);
            }
            None
        })
        .or_else(|| mru_focus_on_workspace(state, ws))
        .or_else(|| {
            state.last_tiled_focus.get(&ws).copied().filter(|id| {
                state
                    .windows
                    .get(id)
                    .is_some_and(|w| !w.stashed && w.workspace == ws)
            })
        })
        .or_else(|| {
            state.last_floating_focus.get(&ws).copied().filter(|id| {
                state
                    .windows
                    .get(id)
                    .is_some_and(|w| !w.stashed && w.workspace == ws)
            })
        })
        .or_else(|| state.workspace_window_order(ws).last().copied())
}

/// Clamps `rect` so it fits completely inside `usable`, shrinking oversized dimensions to
/// `usable` when the window no longer fits (e.g. after an output shrinks or changes scale).
fn clamp_floating_rect_to_usable(rect: Rect, usable: Rect) -> Rect {
    let uw = usable.width.max(1.0);
    let uh = usable.height.max(1.0);
    let w = if rect.width.is_finite() {
        rect.width.clamp(1.0, uw)
    } else {
        uw
    };
    let h = if rect.height.is_finite() {
        rect.height.clamp(1.0, uh)
    } else {
        uh
    };
    let max_x = (usable.x + uw - w).max(usable.x);
    let max_y = (usable.y + uh - h).max(usable.y);
    let x = if rect.x.is_finite() {
        rect.x.clamp(usable.x, max_x)
    } else {
        usable.x
    };
    let y = if rect.y.is_finite() {
        rect.y.clamp(usable.y, max_y)
    } else {
        usable.y
    };
    Rect::new(x, y, w, h)
}

/// Ensures at least a grabbable portion of `rect` (including its top edge) stays within `usable`
/// without snapping windows that are only partially near the left, right, or bottom edge.
fn ensure_floating_rect_visible(rect: Rect, usable: Rect) -> Rect {
    let uw = usable.width.max(1.0);
    let uh = usable.height.max(1.0);
    let w = if rect.width.is_finite() {
        rect.width.max(1.0)
    } else {
        uw
    };
    let h = if rect.height.is_finite() {
        rect.height.max(1.0)
    } else {
        uh
    };
    let vis_x = MIN_FLOATING_VISIBLE_X.min(w).min(uw);
    let vis_y = MIN_FLOATING_VISIBLE_Y.min(h).min(uh);
    let min_x = usable.x + vis_x - w;
    let max_x = usable.x + uw - vis_x;
    let min_y = usable.y;
    let max_y = (usable.y + uh - vis_y).max(min_y);
    let x = if rect.x.is_finite() {
        rect.x.clamp(min_x, max_x)
    } else {
        usable.x
    };
    let y = if rect.y.is_finite() {
        rect.y.clamp(min_y, max_y)
    } else {
        usable.y
    };
    Rect::new(x, y, w, h)
}

fn translate_rect_between_outputs(
    rect: Rect,
    from_logical: Rect,
    to_logical: Rect,
    to_usable: Rect,
) -> Rect {
    let shifted = Rect::new(
        rect.x + (to_logical.x - from_logical.x),
        rect.y + (to_logical.y - from_logical.y),
        rect.width,
        rect.height,
    );
    clamp_floating_rect_to_usable(shifted, to_usable)
}

fn reconcile_window_floating_rects(
    win: &mut WindowState,
    is_floating_ws: bool,
    translation: Option<(Rect, Rect)>,
    usable: Rect,
    skip_pose: bool,
) {
    let adjust = |rect: Rect| -> Rect {
        if let Some((from_logical, to_logical)) = translation {
            translate_rect_between_outputs(rect, from_logical, to_logical, usable)
        } else {
            clamp_floating_rect_to_usable(rect, usable)
        }
    };

    if let Some(rect) = win.floating_rect {
        let updated = if win.maximized && (win.floating || is_floating_ws) {
            usable
        } else {
            adjust(rect)
        };
        win.floating_rect = Some(updated);
        if !skip_pose && (win.floating || is_floating_ws) && !win.fullscreen {
            win.desired_pose.rect = updated;
        }
    }
    if let Some(pre) = win.pre_maximize_floating_rect {
        win.pre_maximize_floating_rect = Some(adjust(pre));
    }
}

fn reconcile_workspace_floating_rects(
    state: &mut CompositorState,
    workspace: u32,
    translation: Option<(Rect, Rect)>,
    usable: Rect,
) {
    let is_floating_ws = state.is_workspace_floating_layout(workspace);
    let skip_pose = state.overview.active;
    for win in state.windows.values_mut() {
        if !win.stashed && win.workspace == workspace {
            reconcile_window_floating_rects(win, is_floating_ws, translation, usable, skip_pose);
        }
    }
}

fn reconcile_output_floating_rects(
    state: &mut CompositorState,
    output_id: OutputId,
    prev_logical: Option<Rect>,
    exclude_workspace: Option<u32>,
) {
    let Some((new_logical, new_usable)) = state
        .outputs
        .get(&output_id)
        .filter(|o| o.is_independent())
        .map(|o| (o.logical_rect, o.usable_global_rect()))
    else {
        return;
    };
    let translation = prev_logical.map(|from| (from, new_logical));
    let skip_pose = state.overview.active;
    let ids: Vec<(WindowId, u32)> = state
        .windows
        .values()
        .filter(|w| {
            !w.stashed
                && exclude_workspace != Some(w.workspace)
                && state.workspace_output(w.workspace) == output_id
        })
        .map(|w| (w.id, w.workspace))
        .collect();
    for (id, ws) in ids {
        let is_floating_ws = state.is_workspace_floating_layout(ws);
        if let Some(win) = state.windows.get_mut(&id) {
            reconcile_window_floating_rects(
                win,
                is_floating_ws,
                translation,
                new_usable,
                skip_pose,
            );
        }
    }
}

fn reconcile_focused_output_floating_rects(state: &mut CompositorState) {
    if state.outputs.is_empty() {
        let usable = state.usable_rect_for_workspace(state.active_workspace);
        let overview_ws = state.overview.active.then_some(state.overview.workspace);
        let ids: Vec<(WindowId, u32)> = state
            .windows
            .values()
            .map(|w| (w.id, w.workspace))
            .collect();
        for (id, ws) in ids {
            let is_floating_ws = state.is_workspace_floating_layout(ws);
            let skip_pose = overview_ws == Some(ws);
            if let Some(win) = state.windows.get_mut(&id) {
                reconcile_window_floating_rects(win, is_floating_ws, None, usable, skip_pose);
            }
        }
    } else {
        reconcile_output_floating_rects(state, state.focused_output, None, None);
    }
}

fn close_overview_abruptly(state: &mut CompositorState) {
    if state.overview.active {
        state.overview.active = false;
        state.overview.selected = None;
        state.overview.hovered = None;
        state.overview.selected_item = None;
        state.overview.hovered_item = None;
        state.overview.filter_query.clear();
        state.overview.items.clear();
        state.overview.filtered_items.clear();
        state.overview.all_items.clear();
        state.overview.sections.clear();
        state.overview.cards.clear();
        state.overview.manual_pan = false;
        state.overview.manual_scroll = false;
        state.overview.preferred_col = None;
        state.overview.camera_x = 0.0;
        state.overview.camera_y = 0.0;
    }
}

fn handle_output_added(
    state: &mut CompositorState,
    mut spec: OutputCoreState,
    effects: &mut Vec<Effect>,
    layout_dirty: &mut bool,
) {
    spec.insets = spec.insets.clamped();
    spec.active_workspace = spec.active_workspace.max(1);
    spec.prev_workspace = spec.prev_workspace.max(1);

    let mut adopted_ws_prev_logical: Option<(u32, Rect)> = None;
    if spec.is_independent() {
        let collision = state.outputs.values().any(|other| {
            other.id != spec.id
                && other.is_independent()
                && other.active_workspace == spec.active_workspace
        });
        if collision {
            let assigned = state.allocate_unused_workspace(Some(spec.id));
            spec.active_workspace = assigned;
            spec.prev_workspace = assigned;
        }
        let prev_owner = state.workspace_output(spec.active_workspace);
        if prev_owner != spec.id
            && let Some(prev_out) = state.outputs.get(&prev_owner)
            && prev_out.is_independent()
        {
            adopted_ws_prev_logical = Some((spec.active_workspace, prev_out.logical_rect));
        }
        state
            .workspace_output
            .insert(spec.active_workspace, spec.id);
    }

    let added_id = spec.id;
    let is_indep = spec.is_independent();
    let new_logical = spec.logical_rect;
    let new_usable = spec.usable_global_rect();
    state.outputs.insert(added_id, spec);

    let focused_is_valid = state
        .outputs
        .get(&state.focused_output)
        .is_some_and(OutputCoreState::is_independent);
    if !focused_is_valid && is_indep {
        state.focused_output = added_id;
        state.sync_focused_output_cache();
        state.focused = resolve_focus_for_workspace(state, state.active_workspace);
        effects.push(Effect::OutputFocusChanged { output: added_id });
    } else {
        state.sync_focused_output_cache();
    }

    if is_indep {
        let excluded_ws = if let Some((adopted_ws, prev_logical)) = adopted_ws_prev_logical {
            reconcile_workspace_floating_rects(
                state,
                adopted_ws,
                Some((prev_logical, new_logical)),
                new_usable,
            );
            Some(adopted_ws)
        } else {
            None
        };
        reconcile_output_floating_rects(state, added_id, None, excluded_ws);
    }
    *layout_dirty = true;
}

fn handle_output_updated(
    state: &mut CompositorState,
    mut spec: OutputCoreState,
    effects: &mut Vec<Effect>,
    layout_dirty: &mut bool,
) {
    spec.insets = spec.insets.clamped();
    let Some(prev) = state.outputs.get(&spec.id).cloned() else {
        handle_output_added(state, spec, effects, layout_dirty);
        return;
    };

    let was_independent = prev.is_independent();
    let now_independent = spec.is_independent();

    if spec.active_workspace == 0 {
        spec.active_workspace = prev.active_workspace.max(1);
    }
    if spec.prev_workspace == 0 {
        spec.prev_workspace = prev.prev_workspace.max(1);
    }

    let mut adopted_ws_prev_logical: Option<(u32, Rect)> = None;
    if now_independent {
        let collision = state.outputs.values().any(|other| {
            other.id != spec.id
                && other.is_independent()
                && other.active_workspace == spec.active_workspace
        });
        if collision {
            spec.active_workspace = if !was_independent {
                state.allocate_unused_workspace(Some(spec.id))
            } else {
                prev.active_workspace.max(1)
            };
        }
        let prev_owner = state.workspace_output(spec.active_workspace);
        if prev_owner != spec.id
            && let Some(prev_out) = state.outputs.get(&prev_owner)
            && prev_out.is_independent()
        {
            adopted_ws_prev_logical = Some((spec.active_workspace, prev_out.logical_rect));
        }
        state
            .workspace_output
            .insert(spec.active_workspace, spec.id);
    }

    let id = spec.id;
    let new_logical = spec.logical_rect;
    let new_insets = spec.insets;
    let new_usable = spec.usable_global_rect();
    state.outputs.insert(id, spec);

    if was_independent && !now_independent {
        migrate_output_workspaces(state, id, &prev, effects);
    }

    let focused_is_valid = state
        .outputs
        .get(&state.focused_output)
        .is_some_and(OutputCoreState::is_independent);
    if !focused_is_valid && now_independent {
        state.focused_output = id;
        state.sync_focused_output_cache();
        state.focused = resolve_focus_for_workspace(state, state.active_workspace);
        effects.push(Effect::OutputFocusChanged { output: id });
    } else {
        state.sync_focused_output_cache();
    }

    if now_independent {
        let excluded_ws = if let Some((adopted_ws, prev_owner_logical)) = adopted_ws_prev_logical {
            reconcile_workspace_floating_rects(
                state,
                adopted_ws,
                Some((prev_owner_logical, new_logical)),
                new_usable,
            );
            Some(adopted_ws)
        } else {
            None
        };
        if was_independent {
            if prev.logical_rect != new_logical || prev.insets != new_insets {
                reconcile_output_floating_rects(state, id, Some(prev.logical_rect), excluded_ws);
            }
        } else {
            reconcile_output_floating_rects(state, id, None, excluded_ws);
        }
    }
    *layout_dirty = true;
}

fn handle_output_removed(
    state: &mut CompositorState,
    id: OutputId,
    effects: &mut Vec<Effect>,
    layout_dirty: &mut bool,
) {
    let Some(removed) = state.outputs.remove(&id) else {
        return;
    };

    migrate_output_workspaces(state, id, &removed, effects);

    if let Some(ActiveGrab::Move { origin_output, .. }) = &state.active_grab
        && *origin_output == id
    {
        state.active_grab = None;
        state.drag_plugin_handled = false;
        state.snap_tiled_springs = false;
        state.drop_preview = None;
    }

    state.sync_focused_output_cache();
    *layout_dirty = true;
}

fn migrate_output_workspaces(
    state: &mut CompositorState,
    from: OutputId,
    removed: &OutputCoreState,
    effects: &mut Vec<Effect>,
) {
    let fallback_id = state.fallback_independent_output(from);

    let mut migrated: Vec<u32> = state
        .workspace_output
        .iter()
        .filter_map(|(&ws, &owner)| (owner == from).then_some(ws))
        .collect();
    if removed.is_independent() && !migrated.contains(&removed.active_workspace) {
        migrated.push(removed.active_workspace);
    }
    migrated.sort_unstable();
    migrated.dedup();

    if state.focused_output == from {
        close_overview_abruptly(state);
    }

    if let Some(to) = fallback_id {
        let target_logical = state.outputs[&to].logical_rect;
        let target_usable = state.outputs[&to].usable_global_rect();
        for &ws in &migrated {
            state.workspace_output.insert(ws, to);
            reconcile_workspace_floating_rects(
                state,
                ws,
                Some((removed.logical_rect, target_logical)),
                target_usable,
            );
        }
        if !migrated.is_empty() {
            effects.push(Effect::WorkspacesMigrated {
                from,
                to,
                workspaces: migrated,
            });
        }
        if state.focused_output == from {
            state.focused_output = to;
            state.sync_focused_output_cache();
            state.focused = resolve_focus_for_workspace(state, state.active_workspace);
            effects.push(Effect::OutputFocusChanged { output: to });
        }
    } else {
        state.workspace_output.retain(|_, owner| *owner != from);
    }
}

fn focus_output_internal(
    state: &mut CompositorState,
    id: OutputId,
    effects: &mut Vec<Effect>,
    layout_dirty: &mut bool,
) {
    let Some(target) = state.outputs.get(&id) else {
        return;
    };
    if !target.is_independent() {
        return;
    }
    if state.focused_output != id {
        state.focused_output = id;
        state.sync_focused_output_cache();
        state.focused = resolve_focus_for_workspace(state, state.active_workspace);
        effects.push(Effect::OutputFocusChanged { output: id });
        *layout_dirty = true;
    }
}

fn find_output_in_direction(state: &CompositorState, dir: Direction) -> Option<OutputId> {
    let current = state.outputs.get(&state.focused_output)?;
    let (cx, cy) = current.center();
    let mut best: Option<(f32, OutputId)> = None;

    for other in state.outputs.values() {
        if other.id == current.id || !other.is_independent() {
            continue;
        }
        let (ox, oy) = other.center();
        let (primary, cross) = match dir {
            Direction::Left => (cx - ox, (oy - cy).abs()),
            Direction::Right => (ox - cx, (oy - cy).abs()),
            Direction::Up => (cy - oy, (ox - cx).abs()),
            Direction::Down => (oy - cy, (ox - cx).abs()),
        };
        if primary <= 0.0 {
            continue;
        }
        let score = primary + cross * 2.0;
        let is_better = match best {
            None => true,
            Some((best_score, best_id)) => {
                score < best_score
                    || ((score - best_score).abs() <= f32::EPSILON && other.id < best_id)
            }
        };
        if is_better {
            best = Some((score, other.id));
        }
    }

    best.map(|(_, id)| id)
}

fn handle_move_window_to_output(
    state: &mut CompositorState,
    window: WindowId,
    output: OutputId,
    layout: &mut Option<&mut dyn LayoutEngine>,
    effects: &mut Vec<Effect>,
    layout_dirty: &mut bool,
) {
    let Some(target_out) = state.outputs.get(&output).filter(|o| o.is_independent()) else {
        return;
    };
    let target_ws = target_out.active_workspace;

    let Some(src_ws) = state
        .windows
        .get(&window)
        .filter(|w| !w.stashed)
        .map(|w| w.workspace)
    else {
        return;
    };
    if src_ws == target_ws {
        return;
    }

    move_windows_to_workspace_internal(
        state,
        &[window],
        target_ws,
        None,
        layout,
        effects,
        layout_dirty,
    );
}

fn switch_workspace_internal(
    state: &mut CompositorState,
    target_ws: u32,
    layout: &mut Option<&mut dyn LayoutEngine>,
    effects: &mut Vec<Effect>,
    layout_dirty: &mut bool,
) {
    let focused_output = state.focused_output;
    switch_workspace_on_output_internal(
        state,
        focused_output,
        target_ws,
        layout,
        effects,
        layout_dirty,
    );
}

fn switch_workspace_on_output_internal(
    state: &mut CompositorState,
    output: OutputId,
    target_ws: u32,
    layout: &mut Option<&mut dyn LayoutEngine>,
    effects: &mut Vec<Effect>,
    layout_dirty: &mut bool,
) {
    let target_ws = target_ws.max(1);

    let current_ws = if let Some(out) = state.outputs.get(&output) {
        if !out.is_independent() {
            return;
        }
        out.active_workspace
    } else if state.outputs.is_empty() && output == state.focused_output {
        state.active_workspace
    } else {
        return;
    };

    // If another independent output already displays `target_ws`, focus that output rather than
    // duplicating the workspace on two screens (unless overview is active, in which case preview
    // `target_ws` in overview without prematurely shifting output focus before confirmation).
    if let Some(other_output) = state.output_displaying_workspace(target_ws)
        && other_output != output
    {
        if output == state.focused_output && state.overview.active {
            state.overview.workspace = target_ws;
            state.overview.filter_query.clear();
            refresh_overview_items(state, layout);
            state.overview.selected_item = state
                .workspace_window_order(target_ws)
                .first()
                .copied()
                .map(OverviewItemId::Window)
                .filter(|item| state.overview.filtered_items.contains(item));
            state.overview.hovered_item = None;
            state.overview.manual_pan = false;
            state.overview.manual_scroll = false;
            state.overview.preferred_col = None;
            state.overview.camera_x = 0.0;
            state.overview.sync_window_mirrors();
            *layout_dirty = true;
            return;
        }
        focus_output_internal(state, other_output, effects, layout_dirty);
        return;
    }

    if current_ws != target_ws {
        let old_ws = current_ws;
        if let Some(engine) = layout.as_deref_mut() {
            let old_input = state.layout_input_for_workspace(old_ws);
            let _ = engine.on_event(old_ws, &LayoutEvent::WorkspaceDeactivated, &old_input);
        }
        let prev_owner = state.workspace_output(target_ws);
        if prev_owner != output
            && let (Some(prev_logical), Some((new_logical, new_usable))) = (
                state
                    .outputs
                    .get(&prev_owner)
                    .filter(|o| o.is_independent())
                    .map(|o| o.logical_rect),
                state
                    .outputs
                    .get(&output)
                    .filter(|o| o.is_independent())
                    .map(|o| (o.logical_rect, o.usable_global_rect())),
            )
        {
            reconcile_workspace_floating_rects(
                state,
                target_ws,
                Some((prev_logical, new_logical)),
                new_usable,
            );
        }
        if let Some(out) = state.outputs.get_mut(&output) {
            out.prev_workspace = old_ws;
            out.active_workspace = target_ws;
        }
        state.workspace_output.insert(target_ws, output);

        if output == state.focused_output {
            state.prev_workspace = old_ws;
            state.active_grab = None;
            state.drag_plugin_handled = false;
            state.snap_tiled_springs = false;
            state.drop_preview = None;
            state.active_workspace = target_ws;
            state.focused = resolve_focus_for_workspace(state, target_ws);
        }

        if let Some(engine) = layout.as_deref_mut() {
            let new_input = state.layout_input_for_workspace(target_ws);
            let _ = engine.on_event(target_ws, &LayoutEvent::WorkspaceActivated, &new_input);
        }
        if output == state.focused_output && state.overview.active {
            state.overview.workspace = target_ws;
            state.overview.filter_query.clear();
            refresh_overview_items(state, layout);
            state.overview.selected_item = state
                .focused
                .map(OverviewItemId::Window)
                .filter(|item| state.overview.filtered_items.contains(item))
                .or_else(|| {
                    state
                        .workspace_window_order(target_ws)
                        .first()
                        .copied()
                        .map(OverviewItemId::Window)
                        .filter(|item| state.overview.filtered_items.contains(item))
                });
            state.overview.hovered_item = None;
            state.overview.manual_pan = false;
            state.overview.manual_scroll = false;
            state.overview.preferred_col = None;
            state.overview.camera_x = 0.0;
            state.overview.sync_window_mirrors();
        }
        *layout_dirty = true;
    }
}

fn add_window_on_workspace_internal(
    state: &mut CompositorState,
    id: WindowId,
    workspace: u32,
    layout: &mut Option<&mut dyn LayoutEngine>,
    effects: &mut Vec<Effect>,
    layout_dirty: &mut bool,
) {
    if state.windows.contains_key(&id) {
        return;
    }
    let ws = workspace.max(1);
    state.order.push(id);
    state.windows.insert(
        id,
        WindowState {
            id,
            workspace: ws,
            configured_size: Size::default(),
            committed_size: Size::default(),
            desired_pose: WindowPose::default(),
            tiled_rect: Rect::default(),
            floating: false,
            fullscreen: false,
            maximized: false,
            floating_rect: None,
            pre_maximize_floating_rect: None,
            weight: 1.0,
            activated: false,
            configured_tiled: false,
            configured_fullscreen: false,
            configured_maximized: false,
            configured_suspended: false,
            stashed: false,
            stash_origin_workspace: None,
            stash_suspend_state: StashSuspendState::Active,
            urgent: false,
            app_id: String::new(),
            title: String::new(),
            size_hints: WindowSizeHints::UNCONSTRAINED,
        },
    );
    if ws == state.active_workspace && !state.is_locked() {
        state.focused = Some(id);
        if !state.overview.active && exit_obstructing_visibility_for_focus(state, id) {
            *layout_dirty = true;
        }
    }
    let _ = dispatch_layout_event(
        state,
        layout,
        ws,
        &LayoutEvent::WindowAdded {
            id,
            app_id: String::new(),
            title: String::new(),
        },
        effects,
        layout_dirty,
    );
    if state.overview.active {
        refresh_overview_items(state, layout);
    }
    if state.is_workspace_visible(ws) {
        *layout_dirty = true;
    }
}

fn move_windows_to_workspace_internal(
    state: &mut CompositorState,
    win_ids: &[WindowId],
    target_ws: u32,
    metadata: Option<(&str, &LayoutValue)>,
    layout: &mut Option<&mut dyn LayoutEngine>,
    _effects: &mut Vec<Effect>,
    layout_dirty: &mut bool,
) {
    let target_ws = target_ws.max(1);
    let mut moved_any = false;
    let mut moved_from_active = false;
    let moved_to_active = target_ws == state.active_workspace;
    let mut suggested_focus: Option<WindowId> = None;
    let mut moved_tiled: Vec<MovedWindow> = Vec::new();
    let mut moved_floating: Vec<MovedWindow> = Vec::new();

    for &id in win_ids {
        let Some((old_ws, is_floating, app_id, title)) = state.windows.get(&id).and_then(|win| {
            if win.stashed || win.workspace == target_ws {
                None
            } else {
                Some((
                    win.workspace,
                    win.floating,
                    win.app_id.clone(),
                    win.title.clone(),
                ))
            }
        }) else {
            continue;
        };

        let src_out = state.workspace_output(old_ws);
        let dst_out = state.workspace_output(target_ws);
        let cross_output_geom = if src_out != dst_out {
            state
                .outputs
                .get(&src_out)
                .filter(|o| o.is_independent())
                .zip(state.outputs.get(&dst_out).filter(|o| o.is_independent()))
                .map(|(src, dst)| (src.logical_rect, dst.logical_rect, dst.usable_global_rect()))
        } else {
            None
        };
        let is_target_floating_ws = state.is_workspace_floating_layout(target_ws);
        let skip_pose = state.overview.active && state.overview.workspace == target_ws;

        if let Some(win) = state.windows.get_mut(&id) {
            win.workspace = target_ws;
            if let Some((src_logical, dst_logical, dst_usable)) = cross_output_geom {
                reconcile_window_floating_rects(
                    win,
                    is_target_floating_ws,
                    Some((src_logical, dst_logical)),
                    dst_usable,
                    skip_pose,
                );
            }
        }
        prune_window_from_focus_history(state, id);
        if state.last_tiled_focus.get(&old_ws) == Some(&id) {
            state.last_tiled_focus.remove(&old_ws);
        }
        if state.last_floating_focus.get(&old_ws) == Some(&id) {
            state.last_floating_focus.remove(&old_ws);
        }
        if state.last_fullscreen_focus.get(&old_ws) == Some(&id) {
            state.last_fullscreen_focus.remove(&old_ws);
        }
        if state.last_maximized_focus.get(&old_ws) == Some(&id) {
            state.last_maximized_focus.remove(&old_ws);
        }
        clear_grab_references_for_window(state, id);
        if old_ws == state.active_workspace {
            moved_from_active = true;
        }
        moved_any = true;

        if let Some(engine) = layout.as_deref_mut() {
            let old_input = state.layout_input_for_workspace(old_ws);
            if let Ok(fx) = engine.on_event(old_ws, &LayoutEvent::WindowRemoved { id }, &old_input)
                && old_ws == state.active_workspace
                && let Some(focus_id) = fx.focus
            {
                suggested_focus = Some(focus_id);
            }
        }
        if is_floating {
            moved_floating.push(MovedWindow { id, app_id, title });
        } else {
            moved_tiled.push(MovedWindow { id, app_id, title });
        }
    }

    // Re-sync active workspace focus before notifying an inactive destination workspace so the
    // destination's `LayoutInput` never sees a phantom `focused = true` on a just-moved window.
    if moved_from_active && !moved_to_active {
        let active_still_valid = state.focused.is_some_and(|fid| {
            state
                .windows
                .get(&fid)
                .is_some_and(|w| !w.stashed && w.workspace == state.active_workspace)
        });
        if !active_still_valid {
            state.focused =
                resolve_focus_after_loss(state, state.active_workspace, suggested_focus);
        }
    }

    if (!moved_tiled.is_empty() || !moved_floating.is_empty())
        && let Some(engine) = layout.as_deref_mut()
    {
        if !moved_tiled.is_empty() {
            let target_input = state.layout_input_for_workspace(target_ws);
            let matching_metadata = metadata.and_then(|(source_layout_id, meta)| {
                (source_layout_id == target_input.layout_id).then(|| meta.clone())
            });

            let mut handled_batch = false;
            if matching_metadata.is_some() {
                let event = LayoutEvent::WindowsMovedIn {
                    windows: moved_tiled.clone(),
                    metadata: matching_metadata,
                };
                if let Ok(fx) = engine.on_event(target_ws, &event, &target_input)
                    && fx.handled
                {
                    handled_batch = true;
                    if let Some(focus_id) = fx.focus {
                        if moved_to_active {
                            suggested_focus = Some(focus_id);
                        } else if state
                            .windows
                            .get(&focus_id)
                            .is_some_and(|w| !w.stashed && w.workspace == target_ws && !w.floating)
                        {
                            state.last_tiled_focus.insert(target_ws, focus_id);
                            record_focus_history(state, target_ws, focus_id);
                        }
                    }
                }
            }

            if !handled_batch {
                let mut remaining: BTreeSet<WindowId> = moved_tiled.iter().map(|w| w.id).collect();
                for moved in moved_tiled {
                    remaining.remove(&moved.id);
                    let mut new_input = state.layout_input_for_workspace(target_ws);
                    if !remaining.is_empty() {
                        new_input.windows.retain(|w| !remaining.contains(&w.id));
                        for (order, win) in new_input.windows.iter_mut().enumerate() {
                            win.order = order;
                        }
                    }
                    if let Ok(fx) = engine.on_event(
                        target_ws,
                        &LayoutEvent::WindowAdded {
                            id: moved.id,
                            app_id: moved.app_id,
                            title: moved.title,
                        },
                        &new_input,
                    ) && moved_to_active
                        && let Some(focus_id) = fx.focus
                    {
                        suggested_focus = Some(focus_id);
                    }
                }
            }
        }

        for moved in moved_floating {
            let new_input = state.layout_input_for_workspace(target_ws);
            if let Ok(fx) = engine.on_event(
                target_ws,
                &LayoutEvent::WindowAdded {
                    id: moved.id,
                    app_id: moved.app_id,
                    title: moved.title,
                },
                &new_input,
            ) && moved_to_active
                && let Some(focus_id) = fx.focus
            {
                suggested_focus = Some(focus_id);
            }
        }
    }

    if moved_any {
        state.last_fullscreen_focus.retain(|&ws, w| {
            state
                .windows
                .get(w)
                .is_some_and(|win| !win.stashed && win.workspace == ws && win.fullscreen)
        });
        state.last_maximized_focus.retain(|&ws, w| {
            state
                .windows
                .get(w)
                .is_some_and(|win| win.workspace == ws && win.maximized && !win.floating)
        });
        if moved_from_active || moved_to_active {
            let active_still_valid = state.focused.is_some_and(|fid| {
                state
                    .windows
                    .get(&fid)
                    .is_some_and(|w| !w.stashed && w.workspace == state.active_workspace)
            });
            if !active_still_valid {
                state.focused =
                    resolve_focus_after_loss(state, state.active_workspace, suggested_focus);
            }
        }
        if state.overview.active {
            refresh_overview_items(state, layout);
        }
        *layout_dirty = true;
    }
}

fn clear_grab_references_for_window(state: &mut CompositorState, id: WindowId) {
    if state.grabbed_window() == Some(id) {
        state.active_grab = None;
        state.drag_plugin_handled = false;
        state.snap_tiled_springs = false;
        state.drop_preview = None;
    } else if let Some(ActiveGrab::Move {
        hovered_target,
        snapshot_tiled_rects,
        ..
    }) = &mut state.active_grab
    {
        snapshot_tiled_rects.remove(&id);
        if *hovered_target == Some(id) {
            *hovered_target = None;
        }
    } else if let Some(ActiveGrab::Resize { stack_divider, .. }) = &mut state.active_grab
        && stack_divider
            .as_ref()
            .is_some_and(|div| div.upper == id || div.lower == id)
    {
        *stack_divider = None;
    }
}

fn reconcile_unstashed_floating_rects(
    state: &mut CompositorState,
    id: WindowId,
    src_ws: u32,
    dest_ws: u32,
) {
    let src_output = state.workspace_output(src_ws);
    let dest_output = state.workspace_output(dest_ws);
    let translation = if src_output != dest_output {
        state
            .outputs
            .get(&src_output)
            .filter(|o| o.is_independent())
            .zip(
                state
                    .outputs
                    .get(&dest_output)
                    .filter(|o| o.is_independent()),
            )
            .map(|(src, dst)| (src.logical_rect, dst.logical_rect))
    } else {
        None
    };
    let dest_usable = state.usable_rect_for_workspace(dest_ws);
    let is_dest_floating_ws = state.is_workspace_floating_layout(dest_ws);
    let skip_pose = state.overview.active;
    if let Some(win) = state.windows.get_mut(&id) {
        reconcile_window_floating_rects(
            win,
            is_dest_floating_ws,
            translation,
            dest_usable,
            skip_pose,
        );
    }
}

/// Promotes `id` on its destination workspace according to per-layout semantics:
///
/// - Floating windows remain `floating == true` and move to the top (end) of their workspace's
///   floating z-order without disturbing tiled window ordering.
/// - `kylver.floating` windows move to the end of their workspace order (top of z-order).
/// - `kylver.scroll` windows retain scroll-owned column ordering (ensuring `id` is in `order`).
/// - `kylver.master`, `kylver.dwindle`, and fallback layouts insert `id` at slot `0` of its
///   workspace in `state.order`, shifting the previous primary to slot `1` while preserving the
///   relative order of all other tiled windows on that workspace.
fn promote_window_to_primary_slot(state: &mut CompositorState, id: WindowId) {
    let Some((ws, floating)) = state
        .windows
        .get(&id)
        .filter(|w| !w.stashed)
        .map(|w| (w.workspace, w.floating))
    else {
        return;
    };

    if floating || state.is_workspace_floating_layout(ws) {
        state.order.retain(|&w| w != id);
        let insert_idx = state
            .order
            .iter()
            .rposition(|&w| {
                state
                    .windows
                    .get(&w)
                    .is_some_and(|win| !win.stashed && win.workspace == ws)
            })
            .map_or(state.order.len(), |last| last + 1);
        state.order.insert(insert_idx, id);
        return;
    }

    if state.workspace_layout_id(ws) == SCROLL_LAYOUT_ID {
        if !state.order.contains(&id) {
            state.order.push(id);
        }
        return;
    }

    state.order.retain(|&w| w != id);
    let insert_idx = state
        .order
        .iter()
        .position(|&w| {
            state
                .windows
                .get(&w)
                .is_some_and(|win| !win.stashed && win.workspace == ws)
        })
        .unwrap_or(state.order.len());
    state.order.insert(insert_idx, id);
}

fn stash_window_internal(
    state: &mut CompositorState,
    id: WindowId,
    layout: &mut Option<&mut dyn LayoutEngine>,
    effects: &mut Vec<Effect>,
    layout_dirty: &mut bool,
) -> bool {
    let Some(old_ws) = state
        .windows
        .get(&id)
        .filter(|w| !w.stashed)
        .map(|w| w.workspace)
    else {
        return false;
    };

    let was_focused = state.focused == Some(id);
    clear_grab_references_for_window(state, id);

    if let Some(win) = state.windows.get_mut(&id) {
        win.fullscreen = false;
        win.stashed = true;
        win.stash_origin_workspace = Some(old_ws);
        win.activated = false;
        win.configured_fullscreen = false;
    }

    state.order.retain(|w| *w != id);
    state.last_tiled_focus.retain(|_, w| *w != id);
    state.last_floating_focus.retain(|_, w| *w != id);
    state.last_fullscreen_focus.retain(|_, w| *w != id);
    state.last_maximized_focus.retain(|_, w| *w != id);
    prune_window_from_focus_history(state, id);
    if !state.stash_order.contains(&id) {
        state.stash_order.push(id);
    }
    if was_focused {
        state.focused = None;
    }

    // Explicitly notify the origin workspace's layout engine so stateful layouts (e.g.
    // `kylver.scroll` column lists and `kylver.floating` MRU z_order stacks) cleanly drop the
    // stashed window ID instead of retaining stale entries.
    let _ = dispatch_layout_event(
        state,
        layout,
        old_ws,
        &LayoutEvent::WindowRemoved { id },
        effects,
        layout_dirty,
    );

    if was_focused && !state.is_locked() {
        state.focused = resolve_focus_after_loss(state, state.active_workspace, state.focused);
    }

    effects.push(Effect::EvaluateWindowStashSuspend { id });
    if state.overview.active {
        refresh_overview_items(state, layout);
    }
    *layout_dirty = true;
    true
}

fn unstash_window_internal(
    state: &mut CompositorState,
    id: WindowId,
    target_workspace: u32,
    focus_window: bool,
    layout: &mut Option<&mut dyn LayoutEngine>,
    effects: &mut Vec<Effect>,
    layout_dirty: &mut bool,
) -> bool {
    let target_ws = target_workspace.max(1);
    let Some((src_ws, app_id, title)) = state.windows.get(&id).filter(|w| w.stashed).map(|w| {
        (
            w.stash_origin_workspace.unwrap_or(w.workspace),
            w.app_id.clone(),
            w.title.clone(),
        )
    }) else {
        return false;
    };

    if focus_window && !state.overview.active {
        if let Some(out_id) = state.output_displaying_workspace(target_ws) {
            if out_id != state.focused_output {
                focus_output_internal(state, out_id, effects, layout_dirty);
            }
        } else if state.active_workspace != target_ws {
            switch_workspace_internal(state, target_ws, layout, effects, layout_dirty);
        }
    }

    state.stash_order.retain(|w| *w != id);
    if let Some(win) = state.windows.get_mut(&id) {
        win.stashed = false;
        win.stash_origin_workspace = None;
        win.workspace = target_ws;
        win.stash_suspend_state = StashSuspendState::Active;
    }

    reconcile_unstashed_floating_rects(state, id, src_ws, target_ws);
    promote_window_to_primary_slot(state, id);

    // Notify destination workspace's layout engine so stateful layouts (e.g. `kylver.scroll`
    // inserting a column adjacent to focus, or `kylver.floating` tracking z_order) incorporate
    // the unstashed window cleanly.
    let _ = dispatch_layout_event(
        state,
        layout,
        target_ws,
        &LayoutEvent::WindowAdded { id, app_id, title },
        effects,
        layout_dirty,
    );

    effects.push(Effect::ResumeStashedWindow { id });

    if focus_window && !state.is_locked() {
        state.focused = Some(id);
    }
    if state.overview.active {
        refresh_overview_items(state, layout);
    }
    *layout_dirty = true;
    true
}

fn open_overview_internal(
    state: &mut CompositorState,
    layout: &mut Option<&mut dyn LayoutEngine>,
    layout_dirty: &mut bool,
) {
    let ws = state.active_workspace;
    if let Some(grab) = state.active_grab.take() {
        let was_plugin = state.drag_plugin_handled;
        state.drag_plugin_handled = false;
        state.snap_tiled_springs = false;
        state.drop_preview = None;
        if was_plugin {
            let (kind, window, pointer) = match grab {
                ActiveGrab::Move {
                    window,
                    current_pointer,
                    ..
                } => (DragKind::Move, window, current_pointer),
                ActiveGrab::Resize {
                    window,
                    current_pointer,
                    ..
                } => (DragKind::Resize, window, current_pointer),
            };
            let grab_ws = state.windows.get(&window).map_or(ws, |w| w.workspace);
            let (ox, oy) = state.output_layout_origin(grab_ws);
            if let Some(engine) = layout.as_deref_mut() {
                let input = state.layout_input_for_workspace(grab_ws);
                let _ = engine.on_event(
                    grab_ws,
                    &LayoutEvent::DragEnd {
                        kind,
                        window,
                        pointer: (pointer.0 - ox, pointer.1 - oy),
                        cancelled: true,
                    },
                    &input,
                );
            }
        }
    } else {
        state.drag_plugin_handled = false;
        state.snap_tiled_springs = false;
        state.drop_preview = None;
    }
    state.overview_saved_decorations.clear();
    state.overview_saved_poses.clear();
    state.overview.active = true;
    state.overview.workspace = ws;
    state.overview.origin_output = state.focused_output;
    state.overview.origin_workspace = ws;
    state.overview.origin_window = state.focused;
    state.overview.hovered_item = None;
    state.overview.manual_pan = false;
    state.overview.manual_scroll = false;
    state.overview.preferred_col = None;
    state.overview.camera_x = 0.0;
    state.overview.camera_y = 0.0;
    state.overview.filter_query.clear();
    refresh_overview_items(state, layout);
    let initial_selected = state
        .focused
        .map(OverviewItemId::Window)
        .filter(|item| state.overview.filtered_items.contains(item))
        .or_else(|| {
            state
                .workspace_window_order(ws)
                .first()
                .copied()
                .map(OverviewItemId::Window)
                .filter(|item| state.overview.filtered_items.contains(item))
        });
    state.overview.selected_item = initial_selected;
    state.overview.sync_window_mirrors();
    *layout_dirty = true;
}

fn restore_overview_saved_decorations(state: &mut CompositorState) {
    for (id, saved_pose) in std::mem::take(&mut state.overview_saved_poses) {
        if let Some(win) = state.windows.get_mut(&id) {
            win.desired_pose = saved_pose;
        }
    }
    for (id, decorations) in std::mem::take(&mut state.overview_saved_decorations) {
        if let Some(win) = state.windows.get_mut(&id) {
            win.desired_pose.decorations = decorations;
        }
    }
}

fn close_overview_internal(
    state: &mut CompositorState,
    mode: CloseOverviewMode,
    layout: &mut Option<&mut dyn LayoutEngine>,
    effects: &mut Vec<Effect>,
    layout_dirty: &mut bool,
    force_focus_event: &mut bool,
) {
    let origin_output = state.overview.origin_output;
    let origin_workspace = state.overview.origin_workspace;
    let origin_window = state.overview.origin_window;
    let preview_workspace = state.overview.workspace;
    let selected_item = state.overview.selected_item.clone();

    state.overview.active = false;
    state.overview.hovered_item = None;
    state.overview.hovered = None;
    state.overview.manual_pan = false;
    state.overview.manual_scroll = false;
    state.overview.preferred_col = None;
    state.overview.camera_x = 0.0;
    state.overview.camera_y = 0.0;
    state.overview.filter_query.clear();
    state.overview.sections.clear();
    state.overview.cards.clear();
    state.overview.filtered_items.clear();
    state.overview.items.clear();
    state.overview.selected_item = None;
    state.overview.selected = None;
    restore_overview_saved_decorations(state);

    match mode {
        CloseOverviewMode::Cancel => {
            if state.focused_output != origin_output {
                focus_output_internal(state, origin_output, effects, layout_dirty);
            }
            if state.active_workspace != origin_workspace {
                switch_workspace_internal(state, origin_workspace, layout, effects, layout_dirty);
            }
            if let Some(win_id) = origin_window
                && state
                    .windows
                    .get(&win_id)
                    .is_some_and(|w| !w.stashed && w.workspace == state.active_workspace)
            {
                state.focused = Some(win_id);
            }
            *layout_dirty = true;
        }
        CloseOverviewMode::Confirm | CloseOverviewMode::PullToCurrent => {
            if let Some(OverviewItemId::GhostApp(desktop_id)) = selected_item {
                if state.focused_output != origin_output {
                    focus_output_internal(state, origin_output, effects, layout_dirty);
                }
                if state.active_workspace != origin_workspace {
                    switch_workspace_internal(
                        state,
                        origin_workspace,
                        layout,
                        effects,
                        layout_dirty,
                    );
                }
                effects.push(Effect::LaunchDesktopApp {
                    desktop_id,
                    target_workspace: origin_workspace,
                    target_output: origin_output,
                });
                *layout_dirty = true;
                return;
            }

            let selected_win = selected_item.and_then(|item| item.window_id());
            let Some(win_id) = selected_win.filter(|id| state.windows.contains_key(id)) else {
                if mode == CloseOverviewMode::PullToCurrent {
                    if state.focused_output != origin_output {
                        focus_output_internal(state, origin_output, effects, layout_dirty);
                    }
                    if state.active_workspace != origin_workspace {
                        switch_workspace_internal(
                            state,
                            origin_workspace,
                            layout,
                            effects,
                            layout_dirty,
                        );
                    }
                } else if state.active_workspace != preview_workspace {
                    switch_workspace_internal(
                        state,
                        preview_workspace,
                        layout,
                        effects,
                        layout_dirty,
                    );
                }
                *layout_dirty = true;
                return;
            };

            let is_stashed = state.is_window_stashed(win_id);
            let should_pull = is_stashed || mode == CloseOverviewMode::PullToCurrent;

            if should_pull {
                if state.focused_output != origin_output {
                    focus_output_internal(state, origin_output, effects, layout_dirty);
                }
                if state.active_workspace != origin_workspace {
                    switch_workspace_internal(
                        state,
                        origin_workspace,
                        layout,
                        effects,
                        layout_dirty,
                    );
                }
                let dest_ws = state.active_workspace;

                if is_stashed {
                    if unstash_window_internal(
                        state,
                        win_id,
                        dest_ws,
                        true,
                        layout,
                        effects,
                        layout_dirty,
                    ) && !state.is_locked()
                    {
                        *force_focus_event = true;
                    }
                } else {
                    let src_ws = state.windows.get(&win_id).map_or(dest_ws, |w| w.workspace);
                    if src_ws != dest_ws {
                        move_windows_to_workspace_internal(
                            state,
                            &[win_id],
                            dest_ws,
                            None,
                            layout,
                            effects,
                            layout_dirty,
                        );
                    }
                    promote_window_to_primary_slot(state, win_id);
                    state.focused = Some(win_id);
                    *force_focus_event = true;
                    *layout_dirty = true;
                }
            } else {
                // `Confirm` on a normal window on `(M, W)`: focus output `M`, switch to workspace
                // `W`, and focus `win_id` in place without rearranging tiled slot `0` in
                // `dwindle`/`master` (still raises floating windows and emits `WindowFocused` so
                // `kylver.floating` raises MRU z-order and `kylver.scroll` scrolls into view).
                let target_ws = state
                    .windows
                    .get(&win_id)
                    .map_or(preview_workspace, |w| w.workspace);
                let target_output = state.workspace_output(target_ws);
                if state.focused_output != target_output {
                    focus_output_internal(state, target_output, effects, layout_dirty);
                }
                if state.active_workspace != target_ws {
                    switch_workspace_on_output_internal(
                        state,
                        state.focused_output,
                        target_ws,
                        layout,
                        effects,
                        layout_dirty,
                    );
                }
                if state
                    .windows
                    .get(&win_id)
                    .is_some_and(|w| w.floating || state.is_workspace_floating_layout(target_ws))
                {
                    promote_window_to_primary_slot(state, win_id);
                }
                state.focused = Some(win_id);
                *force_focus_event = true;
                *layout_dirty = true;
            }
        }
    }
}

fn select_overview_item(
    state: &mut CompositorState,
    item: OverviewItemId,
    update_preferred_col: bool,
) {
    if update_preferred_col {
        state.overview.preferred_col = state
            .overview
            .cards
            .iter()
            .find(|c| c.item == item)
            .map(|c| c.col_in_row);
    }
    state.overview.selected_item = Some(item);
    state.overview.manual_pan = false;
    state.overview.manual_scroll = false;
    state.overview.sync_window_mirrors();
}

fn move_overview_selection_2d(state: &mut CompositorState, direction: OverviewDirection) -> bool {
    if state.overview.cards.is_empty() {
        return false;
    }

    let cur_idx = state
        .overview
        .selected_item
        .as_ref()
        .and_then(|sel| state.overview.cards.iter().position(|c| &c.item == sel));

    let Some(cur_idx) = cur_idx else {
        if state.overview.is_filtered() {
            let target = match direction {
                OverviewDirection::Down | OverviewDirection::Right => state.overview.cards.first(),
                OverviewDirection::Up | OverviewDirection::Left => state.overview.cards.last(),
            };
            if let Some(card) = target {
                let item = card.item.clone();
                select_overview_item(state, item, true);
                return true;
            }
            return false;
        }

        // Unfiltered with `selected_item == None` (e.g. empty `origin_workspace` centered between
        // earlier workspaces above and later workspaces / Stash below): anchor relative to
        // `origin_sec` so `Down`/`Right` enter the first section below and `Up`/`Left` enter the
        // nearest section above!
        let origin_sec = state
            .overview
            .sections
            .iter()
            .position(|s| {
                matches!(
                    s.kind,
                    OverviewSectionKind::Workspace {
                        is_active: true,
                        ..
                    }
                )
            })
            .unwrap_or(0);

        match direction {
            OverviewDirection::Down | OverviewDirection::Right => {
                let target_card = state
                    .overview
                    .cards
                    .iter()
                    .find(|c| c.section_idx > origin_sec)
                    .or_else(|| state.overview.cards.first());
                if let Some(card) = target_card {
                    let item = card.item.clone();
                    select_overview_item(state, item, true);
                    return true;
                }
            }
            OverviewDirection::Up | OverviewDirection::Left => {
                let prev_sec = state
                    .overview
                    .cards
                    .iter()
                    .rev()
                    .find(|c| c.section_idx < origin_sec)
                    .map(|c| c.section_idx);
                let target_card = if let Some(sec) = prev_sec {
                    let last_row = state
                        .overview
                        .cards
                        .iter()
                        .filter(|c| c.section_idx == sec)
                        .map(|c| c.row_in_section)
                        .max()
                        .unwrap_or(0);
                    let last_row_cards: Vec<&OverviewCardGeometry> = state
                        .overview
                        .cards
                        .iter()
                        .filter(|c| c.section_idx == sec && c.row_in_section == last_row)
                        .collect();
                    let col = if direction == OverviewDirection::Left {
                        last_row_cards.len().saturating_sub(1)
                    } else {
                        state
                            .overview
                            .preferred_col
                            .unwrap_or(0)
                            .min(last_row_cards.len().saturating_sub(1))
                    };
                    last_row_cards.get(col).copied()
                } else {
                    state.overview.cards.last()
                };
                if let Some(card) = target_card {
                    let item = card.item.clone();
                    select_overview_item(state, item, direction == OverviewDirection::Left);
                    return true;
                }
            }
        }
        return false;
    };

    if state.overview.is_filtered() {
        let next_idx = match direction {
            OverviewDirection::Left | OverviewDirection::Up => cur_idx.saturating_sub(1),
            OverviewDirection::Right | OverviewDirection::Down => {
                (cur_idx + 1).min(state.overview.cards.len() - 1)
            }
        };
        let next_item = state.overview.cards[next_idx].item.clone();
        select_overview_item(state, next_item, true);
        return true;
    }

    match direction {
        OverviewDirection::Left => {
            let next_idx = cur_idx.saturating_sub(1);
            let next_item = state.overview.cards[next_idx].item.clone();
            select_overview_item(state, next_item, true);
            true
        }
        OverviewDirection::Right => {
            let next_idx = (cur_idx + 1).min(state.overview.cards.len() - 1);
            let next_item = state.overview.cards[next_idx].item.clone();
            select_overview_item(state, next_item, true);
            true
        }
        OverviewDirection::Up | OverviewDirection::Down => {
            // Group cards into contiguous visual rows `(section_idx, row_in_section)`.
            let mut rows: Vec<(usize, usize)> = Vec::new();
            let mut cur_row_pos = 0usize;
            let mut idx = 0usize;
            while idx < state.overview.cards.len() {
                let sec = state.overview.cards[idx].section_idx;
                let row = state.overview.cards[idx].row_in_section;
                let start = idx;
                while idx < state.overview.cards.len()
                    && state.overview.cards[idx].section_idx == sec
                    && state.overview.cards[idx].row_in_section == row
                {
                    if idx == cur_idx {
                        cur_row_pos = rows.len();
                    }
                    idx += 1;
                }
                rows.push((start, idx - start));
            }

            let pref_col = state
                .overview
                .preferred_col
                .unwrap_or(state.overview.cards[cur_idx].col_in_row);
            state.overview.preferred_col = Some(pref_col);

            let target_row_pos = match direction {
                OverviewDirection::Up => cur_row_pos.saturating_sub(1),
                OverviewDirection::Down => (cur_row_pos + 1).min(rows.len() - 1),
                OverviewDirection::Left | OverviewDirection::Right => cur_row_pos,
            };
            let (row_start, row_len) = rows[target_row_pos];
            let target_col = pref_col.min(row_len.saturating_sub(1));
            let next_item = state.overview.cards[row_start + target_col].item.clone();
            select_overview_item(state, next_item, false);
            true
        }
    }
}

fn jump_overview_section(state: &mut CompositorState, delta: i32) -> bool {
    if delta == 0 || state.overview.is_filtered() || state.overview.cards.is_empty() {
        return false;
    }

    let mut populated_sections: Vec<usize> = Vec::new();
    for card in &state.overview.cards {
        if populated_sections.last().copied() != Some(card.section_idx) {
            populated_sections.push(card.section_idx);
        }
    }
    if populated_sections.is_empty() {
        return false;
    }

    let cur_card = state
        .overview
        .selected_item
        .as_ref()
        .and_then(|sel| state.overview.cards.iter().find(|c| &c.item == sel));

    let (target_sec, pref_col) = if let Some(card) = cur_card {
        let pref = state.overview.preferred_col.unwrap_or(card.col_in_row);
        let cur_pos = populated_sections
            .iter()
            .position(|&s| s == card.section_idx)
            .unwrap_or(0);
        let next_pos = (cur_pos as i64 + i64::from(delta))
            .clamp(0, (populated_sections.len() - 1) as i64) as usize;
        if next_pos == cur_pos {
            return false;
        }
        (populated_sections[next_pos], pref)
    } else {
        let origin_sec = state
            .overview
            .sections
            .iter()
            .position(|s| {
                matches!(
                    s.kind,
                    OverviewSectionKind::Workspace {
                        is_active: true,
                        ..
                    }
                )
            })
            .unwrap_or(0);
        let sec = if delta < 0 {
            populated_sections
                .iter()
                .rev()
                .copied()
                .find(|&s| s < origin_sec)
                .unwrap_or(populated_sections[0])
        } else {
            populated_sections
                .iter()
                .copied()
                .find(|&s| s > origin_sec)
                .unwrap_or(*populated_sections.last().unwrap_or(&0))
        };
        (sec, state.overview.preferred_col.unwrap_or(0))
    };

    state.overview.preferred_col = Some(pref_col);

    // Pick `min(pref_col, row0_len - 1)` in row 0 of `target_sec`.
    let row0_cards: Vec<&OverviewCardGeometry> = state
        .overview
        .cards
        .iter()
        .filter(|c| c.section_idx == target_sec && c.row_in_section == 0)
        .collect();
    if let Some(target_card) = row0_cards.get(pref_col.min(row0_cards.len().saturating_sub(1))) {
        let next_item = target_card.item.clone();
        select_overview_item(state, next_item, false);
        return true;
    }
    false
}

fn collect_global_overview_sections(
    state: &CompositorState,
    layout: &mut Option<&mut dyn LayoutEngine>,
) -> Vec<GlobalOverviewSectionInput> {
    let mut workspaces = BTreeSet::new();
    for win in state.windows.values().filter(|w| !w.stashed) {
        workspaces.insert(win.workspace);
    }
    workspaces.insert(state.overview.origin_workspace);

    let fallback_w = (state.output_size.width.max(1) as f32 * 0.5).max(1.0);
    let fallback_h = (state.output_size.height - state.top_inset.max(0)).max(1) as f32;

    let build_win = |id: WindowId| -> Option<GlobalOverviewWindow> {
        let win = state.windows.get(&id)?;
        let width = if win.desired_pose.rect.width >= 1.0 {
            win.desired_pose.rect.width
        } else if win.configured_size.width > 0 {
            win.configured_size.width as f32
        } else {
            fallback_w
        };
        let height = if win.desired_pose.rect.height >= 1.0 {
            win.desired_pose.rect.height
        } else if win.configured_size.height > 0 {
            win.configured_size.height as f32
        } else {
            fallback_h
        };
        let out_id = state.workspace_output(win.workspace);
        let output_name = state.outputs.get(&out_id).map(|o| o.name.clone());
        Some(GlobalOverviewWindow {
            id,
            workspace: win.workspace,
            output_name,
            width,
            height,
            title: win.title.clone(),
            app_id: win.app_id.clone(),
            stashed: win.stashed,
            suspend_state: win.stash_suspend_state,
        })
    };

    let mut sections = Vec::with_capacity(workspaces.len() + 1);
    for ws in workspaces {
        let fallback = state.workspace_window_order(ws);
        let mut ws_ids = Vec::with_capacity(fallback.len());
        if let Some(engine) = layout.as_deref_mut() {
            let input = state.layout_input_for_workspace(ws);
            if let Some(plugin_order) = engine.overview_order(ws, &input) {
                for id in plugin_order {
                    if state
                        .windows
                        .get(&id)
                        .is_some_and(|w| !w.stashed && w.workspace == ws)
                        && !ws_ids.contains(&id)
                    {
                        ws_ids.push(id);
                    }
                }
            }
        }
        for id in fallback {
            if !ws_ids.contains(&id) {
                ws_ids.push(id);
            }
        }

        let out_id = state.workspace_output(ws);
        let output_name = state.outputs.get(&out_id).map(|o| o.name.clone());
        let windows = ws_ids.into_iter().filter_map(build_win).collect();
        sections.push(GlobalOverviewSectionInput {
            kind: OverviewSectionKind::Workspace {
                workspace: ws,
                output_name,
                is_active: ws == state.overview.origin_workspace,
            },
            windows,
        });
    }

    let stashed_ids = state.stashed_window_order();
    if !stashed_ids.is_empty() {
        let windows = stashed_ids.into_iter().filter_map(build_win).collect();
        sections.push(GlobalOverviewSectionInput {
            kind: OverviewSectionKind::Stash,
            windows,
        });
    }

    sections
}

fn refresh_overview_items(state: &mut CompositorState, layout: &mut Option<&mut dyn LayoutEngine>) {
    let sections = collect_global_overview_sections(state, layout);
    let mut all_items = Vec::new();
    for sec in &sections {
        for win in &sec.windows {
            if !all_items.contains(&win.id) {
                all_items.push(win.id);
            }
        }
    }
    state.overview.all_items = all_items;
    apply_overview_filter_for_sections(state, &sections, false);
}

fn apply_overview_filter(
    state: &mut CompositorState,
    layout: &mut Option<&mut dyn LayoutEngine>,
    reset_selection_to_top: bool,
) {
    let sections = collect_global_overview_sections(state, layout);
    apply_overview_filter_for_sections(state, &sections, reset_selection_to_top);
}

fn apply_overview_filter_for_sections(
    state: &mut CompositorState,
    sections: &[GlobalOverviewSectionInput],
    reset_selection_to_top: bool,
) {
    let ranked = rank_global_overview_items(
        sections,
        &state.app_catalog,
        &state.overview.filter_query,
        state.overview.max_ghost_cards,
    );

    let next_selected = if ranked.is_empty() {
        None
    } else if reset_selection_to_top {
        if state.overview.is_filtered() {
            // Whenever filter_query mutates to non-empty, auto-select index 0 (top match / ghost 0).
            state.overview.preferred_col = Some(0);
            ranked.first().cloned()
        } else {
            // Clearing filter restores the full grid centered on `origin_workspace`.
            // When `origin_workspace` is empty, restore `selected_item = None` so the empty
            // active workspace returns cleanly to vertical center instead of jumping to WS 1.
            state.overview.preferred_col = None;
            state
                .overview
                .origin_window
                .map(OverviewItemId::Window)
                .filter(|item| {
                    ranked.contains(item)
                        && item.window_id().is_some_and(|id| {
                            state.windows.get(&id).is_some_and(|w| {
                                !w.stashed && w.workspace == state.overview.origin_workspace
                            })
                        })
                })
                .or_else(|| {
                    state
                        .workspace_window_order(state.overview.origin_workspace)
                        .first()
                        .copied()
                        .map(OverviewItemId::Window)
                        .filter(|item| ranked.contains(item))
                })
        }
    } else {
        state
            .overview
            .selected_item
            .as_ref()
            .filter(|item| ranked.contains(item))
            .cloned()
            .or_else(|| ranked.first().cloned())
    };

    let next_hovered = state
        .overview
        .hovered_item
        .as_ref()
        .filter(|item| ranked.contains(item))
        .cloned();

    state.overview.filtered_items = ranked;
    state.overview.selected_item = next_selected;
    state.overview.hovered_item = next_hovered;
    state.overview.sync_window_mirrors();
}

fn cycle_active_workspace_layout(state: &mut CompositorState) {
    if state.available_layouts.len() <= 1 {
        return;
    }
    let current = state.active_layout_id().to_owned();
    let next_idx = state
        .available_layouts
        .iter()
        .position(|id| id == &current)
        .map_or(0, |idx| (idx + 1) % state.available_layouts.len());
    let next_id = state.available_layouts[next_idx].clone();
    state
        .workspace_layouts
        .insert(state.active_workspace, next_id);
}

fn apply_layout(state: &mut CompositorState, layout: &mut Option<&mut dyn LayoutEngine>) {
    if state.overview.active {
        let sections = collect_global_overview_sections(state, layout);
        let mut all_items = Vec::new();
        let mut sizes = BTreeMap::new();
        for sec in &sections {
            for win in &sec.windows {
                if !all_items.contains(&win.id) {
                    all_items.push(win.id);
                }
                sizes.insert(win.id, (win.width, win.height));
            }
        }
        state.overview.all_items = all_items;

        let output_count = state
            .outputs
            .values()
            .filter(|out| out.is_independent())
            .count()
            .max(1);
        let ov = compute_global_overview_layout(&GlobalOverviewLayoutInput {
            sections,
            app_catalog: &state.app_catalog,
            filter_query: &state.overview.filter_query,
            selected: state.overview.selected_item.as_ref(),
            hovered: state.overview.hovered_item.as_ref(),
            output_size: state.output_size,
            top_inset: state.top_inset,
            output_count,
            origin_workspace: state.overview.origin_workspace,
            camera_x: state.overview.camera_x,
            camera_y: state.overview.camera_y,
            manual_pan: state.overview.manual_pan,
            manual_scroll: state.overview.manual_scroll,
            cell_size: state.overview.cell_size,
            card_gap: state.overview.card_gap,
            label_height: state.overview.label_height,
            label_gap: state.overview.label_gap,
            max_ghost_cards: state.overview.max_ghost_cards,
        });

        let (ov_origin_x, ov_origin_y) = state
            .focused_output_state()
            .map_or((0.0, 0.0), |out| (out.logical_rect.x, out.logical_rect.y));
        state.overview.camera_x = ov.camera_x;
        state.overview.camera_y = ov.camera_y;
        state.overview.filtered_items = ov.filtered_items;
        state.overview.sync_window_mirrors();
        state.overview.sections = ov
            .sections
            .into_iter()
            .map(|mut sec| {
                sec.rect.x += ov_origin_x;
                sec.rect.y += ov_origin_y;
                sec
            })
            .collect();
        state.overview.cards = ov
            .cards
            .into_iter()
            .map(|mut card| {
                card.cell_rect.x += ov_origin_x;
                card.cell_rect.y += ov_origin_y;
                card.visual_rect.x += ov_origin_x;
                card.visual_rect.y += ov_origin_y;
                card.label_rect.x += ov_origin_x;
                card.label_rect.y += ov_origin_y;
                card
            })
            .collect();
        for (id, mut pose) in ov.poses {
            pose.rect.x += ov_origin_x;
            pose.rect.y += ov_origin_y;
            if let Some(win) = state.windows.get_mut(&id) {
                state
                    .overview_saved_poses
                    .entry(id)
                    .or_insert_with(|| win.desired_pose.clone());
                state
                    .overview_saved_decorations
                    .entry(id)
                    .or_insert(win.desired_pose.decorations);
                win.desired_pose = pose;
            }
        }

        // Apply dismissed fade-out poses for filtered-out windows (`all_items \ items`),
        // preserving exact `(x, y, width, height)` so zero client reflow ever occurs.
        for &id in &state.overview.all_items {
            if state.overview.items.contains(&id) {
                continue;
            }
            if let Some(win) = state.windows.get_mut(&id) {
                state
                    .overview_saved_poses
                    .entry(id)
                    .or_insert_with(|| win.desired_pose.clone());
                let (orig_w, orig_h) = sizes.get(&id).copied().unwrap_or((
                    win.desired_pose.rect.width.max(1.0),
                    win.desired_pose.rect.height.max(1.0),
                ));
                let already_dismissed =
                    win.desired_pose.opacity == 0.0 && win.desired_pose.z_index == -10;
                let dismissed_scale = if already_dismissed {
                    win.desired_pose.scale.clamp(0.08, 1.0)
                } else {
                    (win.desired_pose.scale * 0.88).max(0.08)
                };
                win.desired_pose.rect.width = orig_w.max(1.0);
                win.desired_pose.rect.height = orig_h.max(1.0);
                win.desired_pose.opacity = 0.0;
                win.desired_pose.scale = dismissed_scale;
                win.desired_pose.z_index = -10;
                win.desired_pose.hidden = false;
                win.desired_pose.hover_focusable = false;
                win.desired_pose.tab_strip = None;
            }
        }
        return;
    }

    let targets: Vec<(u32, Rect, OutputInsets)> = if state.outputs.is_empty() {
        vec![(
            state.active_workspace,
            Rect::new(
                0.0,
                0.0,
                state.output_size.width.max(1) as f32,
                state.output_size.height.max(1) as f32,
            ),
            OutputInsets::new(state.top_inset, 0, 0, 0),
        )]
    } else {
        state
            .outputs
            .values()
            .filter(|out| out.is_independent())
            .map(|out| (out.active_workspace, out.logical_rect, out.insets.clamped()))
            .collect()
    };

    let active_tiled_move_ws: Option<u32> = if let Some(ActiveGrab::Move {
        window,
        was_floating: false,
        ..
    }) = &state.active_grab
    {
        state
            .windows
            .get(window)
            .filter(|w| !w.stashed && !w.floating)
            .map(|w| w.workspace)
    } else {
        None
    };

    let preview_swap: Option<(u32, WindowId, WindowId)> = if !state.drag_plugin_handled
        && let Some(ActiveGrab::Move {
            window,
            hovered_target: Some(target),
            was_floating: false,
            origin_output,
            hovered_output,
            ..
        }) = &state.active_grab
        && hovered_output.unwrap_or(*origin_output) == *origin_output
        && *window != *target
    {
        match (state.windows.get(window), state.windows.get(target)) {
            (Some(w), Some(t))
                if !w.stashed
                    && !t.stashed
                    && !w.floating
                    && !t.floating
                    && w.workspace == t.workspace =>
            {
                Some((w.workspace, *window, *target))
            }
            _ => None,
        }
    } else {
        None
    };

    for (ws, out_rect, insets) in targets {
        if state.overview.active && ws == state.overview.workspace {
            continue;
        }
        let mut input = state.layout_input_for_workspace(ws);
        let is_preview_ws = if let Some((pws, a, b)) = preview_swap
            && pws == ws
        {
            swap_layout_input_windows(&mut input.windows, a, b)
        } else {
            false
        };
        let preserve_tiled_rect = is_preview_ws || active_tiled_move_ws == Some(ws);
        let computed_poses = if let Some(engine) = layout.as_deref_mut() {
            match engine.compute(&input) {
                Ok(poses) => poses,
                Err(_) => MasterFallbackLayout.compute(&input).unwrap_or_default(),
            }
        } else {
            MasterFallbackLayout.compute(&input).unwrap_or_default()
        };

        let out_w = (out_rect.width.round() as i32).max(1);
        let out_h = (out_rect.height.round() as i32).max(1);
        let usable_rect = Rect::new(
            out_rect.x + insets.left as f32,
            out_rect.y + insets.top as f32,
            (out_w - insets.left - insets.right).max(1) as f32,
            (out_h - insets.top - insets.bottom).max(1) as f32,
        );

        let offset_x = out_rect.x + insets.left as f32;
        let offset_y = out_rect.y;
        let is_floating_ws = state.is_workspace_floating_layout(ws);
        let top_maximized_tiled = top_maximized_tiled_on_workspace(state, ws);
        let mut max_tiled_z = MAXIMIZED_TILED_Z;
        let mut handled_floating = BTreeSet::new();
        for (id, mut pose) in computed_poses {
            pose.rect.x += offset_x;
            pose.rect.y += offset_y;
            if let Some(win) = state.windows.get_mut(&id)
                && !win.stashed
                && win.workspace == ws
            {
                if win.floating {
                    if win.maximized && !win.fullscreen {
                        pose.rect = usable_rect;
                        pose.hidden = false;
                        pose.scale = 1.0;
                        pose.opacity = 1.0;
                        pose.rotation = 0.0;
                        win.floating_rect = Some(usable_rect);
                    } else if let Some(saved) = win.floating_rect
                        && (pose.rect.width <= 1.0 || pose.rect.height <= 1.0)
                    {
                        pose.rect = saved;
                    }
                    win.desired_pose = pose;
                    handled_floating.insert(id);
                } else if is_floating_ws {
                    // Preserve user-dragged/resized floating bounds while honoring floating z-order.
                    if win.maximized && !win.fullscreen {
                        pose.rect = usable_rect;
                        pose.hidden = false;
                        pose.scale = 1.0;
                        pose.opacity = 1.0;
                        pose.rotation = 0.0;
                        pose.hover_focusable = true;
                        win.floating_rect = Some(usable_rect);
                    } else if let Some(saved) = win.floating_rect {
                        pose.rect = saved;
                    }
                    win.desired_pose = pose;
                } else {
                    if !preserve_tiled_rect {
                        win.tiled_rect = pose.rect;
                    }
                    if win.maximized && !win.fullscreen {
                        let z = if top_maximized_tiled == Some(id) {
                            FLOATING_BASE_Z - 1
                        } else {
                            let cur = max_tiled_z.min(FLOATING_BASE_Z - 2);
                            max_tiled_z = (max_tiled_z + 1).min(FLOATING_BASE_Z - 2);
                            cur
                        };
                        win.desired_pose = WindowPose {
                            rect: usable_rect,
                            z_index: z,
                            decorations: DecorationStyle::TilingBorder,
                            ..WindowPose::default()
                        };
                    } else {
                        win.desired_pose = pose;
                    }
                }
            }
        }

        // Fallback for custom/third-party layout plugins that omit poses for pinned floating windows.
        let mut floating_z = if is_floating_ws { 1 } else { FLOATING_BASE_Z };
        for &id in &state.order {
            if !handled_floating.contains(&id)
                && let Some(win) = state.windows.get_mut(&id)
                && !win.stashed
                && win.workspace == ws
                && win.floating
                && !win.fullscreen
            {
                let rect = if win.maximized {
                    win.floating_rect = Some(usable_rect);
                    usable_rect
                } else {
                    win.floating_rect.unwrap_or(win.desired_pose.rect)
                };
                let z = if state.focused == Some(id) {
                    floating_z + 50
                } else {
                    floating_z
                };
                win.desired_pose = WindowPose {
                    rect,
                    z_index: z,
                    decorations: DecorationStyle::FloatingTitlebar,
                    hover_focusable: !is_floating_ws,
                    ..WindowPose::default()
                };
                floating_z += 1;
            }
        }

        // Fullscreen windows cover the entire output (including the top status bar).
        let fs_rect = Rect::new(
            out_rect.x,
            out_rect.y,
            out_rect.width.max(1.0),
            out_rect.height.max(1.0),
        );
        let top_fullscreen = top_fullscreen_on_workspace(state, ws);
        for &id in &state.order {
            if let Some(win) = state.windows.get_mut(&id)
                && !win.stashed
                && win.workspace == ws
                && win.fullscreen
            {
                let z_index = if top_fullscreen == Some(id) {
                    FULLSCREEN_Z
                } else {
                    FULLSCREEN_INACTIVE_Z
                };
                win.desired_pose = WindowPose {
                    rect: fs_rect,
                    z_index,
                    decorations: DecorationStyle::None,
                    ..WindowPose::default()
                };
            }
        }
    }
}

fn swap_layout_input_windows(windows: &mut [LayoutWindow], a: WindowId, b: WindowId) -> bool {
    let Some(ia) = windows.iter().position(|w| w.id == a) else {
        return false;
    };
    let Some(ib) = windows.iter().position(|w| w.id == b) else {
        return false;
    };
    if ia == ib {
        return false;
    }
    windows.swap(ia, ib);
    windows[ia].order = ia;
    windows[ib].order = ib;
    true
}

fn apply_active_move_pose(state: &mut CompositorState) {
    let Some(&ActiveGrab::Move {
        window,
        start_pointer,
        start_rect,
        current_pointer,
        was_floating,
        ..
    }) = state.active_grab.as_ref()
    else {
        return;
    };

    let is_floating_ws = state
        .windows
        .get(&window)
        .is_some_and(|w| state.is_workspace_floating_layout(w.workspace));

    if let Some(win) = state.windows.get_mut(&window)
        && !win.fullscreen
    {
        let dx = current_pointer.0 - start_pointer.0;
        let dy = current_pointer.1 - start_pointer.1;
        win.desired_pose.rect = Rect::new(
            start_rect.x + dx,
            start_rect.y + dy,
            start_rect.width,
            start_rect.height,
        );
        win.desired_pose.z_index = DRAG_ACTIVE_Z;
        win.desired_pose.opacity = 0.94;
        win.desired_pose.hidden = false;
        win.desired_pose.tab_strip = None;
        if win.desired_pose.decorations == DecorationStyle::None {
            win.desired_pose.decorations = if was_floating || win.floating || is_floating_ws {
                DecorationStyle::FloatingTitlebar
            } else {
                DecorationStyle::TilingBorder
            };
        }
    }
}

fn toggle_window_floating(state: &mut CompositorState, id: WindowId) -> Option<(u32, bool)> {
    let ws = state
        .windows
        .get(&id)
        .filter(|w| !w.stashed)
        .map(|w| w.workspace)?;
    clear_grab_references_for_window(state, id);
    let usable = state.usable_rect_for_workspace(ws);
    let win = state.windows.get_mut(&id)?;
    win.floating = !win.floating;
    if win.floating {
        if win.maximized {
            let base = if win.tiled_rect.width >= 1.0 && win.tiled_rect.height >= 1.0 {
                win.tiled_rect
            } else {
                win.desired_pose.rect
            };
            let w = (base.width * 0.75).round().max(MIN_WINDOW_WIDTH);
            let h = (base.height * 0.75).round().max(MIN_WINDOW_HEIGHT);
            let x = (base.x + (base.width - w) * 0.5).round();
            let y = (base.y + (base.height - h) * 0.5).round();
            win.pre_maximize_floating_rect =
                Some(clamp_floating_rect_to_usable(Rect::new(x, y, w, h), usable));
            win.floating_rect = Some(clamp_floating_rect_to_usable(win.desired_pose.rect, usable));
        } else {
            let cur = win.desired_pose.rect;
            let hints = win.size_hints.normalized();
            let rect = win.floating_rect.unwrap_or_else(|| {
                let raw_w = (cur.width * 0.75).round().max(MIN_WINDOW_WIDTH);
                let raw_h = (cur.height * 0.75).round().max(MIN_WINDOW_HEIGHT);
                let w = hints.clamp_floating_width(raw_w).min(usable.width.max(1.0));
                let h = hints
                    .clamp_floating_height(raw_h)
                    .min(usable.height.max(1.0));
                let x = (cur.x + (cur.width - w) * 0.5).round();
                let y = (cur.y + (cur.height - h) * 0.5).round();
                Rect::new(x, y, w, h)
            });
            win.floating_rect = Some(clamp_floating_rect_to_usable(rect, usable));
        }
    } else {
        if let Some(prev) = win.pre_maximize_floating_rect.take() {
            win.floating_rect = Some(clamp_floating_rect_to_usable(prev, usable));
        }
        win.maximized = false;
    }
    let floating = win.floating;
    if state.last_maximized_focus.get(&ws) == Some(&id) {
        state.last_maximized_focus.remove(&ws);
    }
    Some((ws, floating))
}

/// Clamps `target` within `[hard_lo, hard_hi]` while honoring higher-priority minimum bounds
/// `[soft_min_lo, soft_min_hi]` and optional maximum bounds `[soft_max_lo, soft_max_hi]` without
/// ever panicking on inverted bounds (`lo > hi`).
#[expect(
    clippy::too_many_arguments,
    reason = "pure scalar interval-clamping helper grouping hard, min-hint, and max-hint bounds"
)]
fn clamp_bounded_value(
    cur: f32,
    target: f32,
    hard_lo: f32,
    hard_hi: f32,
    soft_min_lo: f32,
    soft_min_hi: f32,
    soft_max_lo: Option<f32>,
    soft_max_hi: Option<f32>,
) -> f32 {
    if hard_lo >= hard_hi {
        return hard_lo;
    }
    let cur_c = cur.clamp(hard_lo, hard_hi);
    let tgt_c = target.clamp(hard_lo, hard_hi);
    let lo_min = soft_min_lo.clamp(hard_lo, hard_hi);
    let hi_min = soft_min_hi.clamp(hard_lo, hard_hi);

    if lo_min <= hi_min {
        let eff_max_lo = soft_max_lo.map_or(lo_min, |v| v.clamp(hard_lo, hard_hi));
        let eff_max_hi = soft_max_hi.map_or(hi_min, |v| v.clamp(hard_lo, hard_hi));
        let combined_lo = lo_min.max(eff_max_lo);
        let combined_hi = hi_min.min(eff_max_hi);
        if combined_lo <= combined_hi {
            return tgt_c.clamp(combined_lo, combined_hi);
        }
        let base = tgt_c.clamp(lo_min, hi_min);
        let cur_in_min = cur_c.clamp(lo_min, hi_min);
        if base > cur_in_min
            && let Some(mh) = soft_max_hi
        {
            let cap = mh.clamp(lo_min, hi_min).max(cur_in_min);
            return base.min(cap);
        }
        if base < cur_in_min
            && let Some(ml) = soft_max_lo
        {
            let floor = ml.clamp(lo_min, hi_min).min(cur_in_min);
            return base.max(floor);
        }
        return base;
    }

    // Impossible to satisfy both sides' minimum bounds simultaneously (`lo_min > hi_min`).
    // Never move deeper into an already-undersized side.
    if cur_c < hi_min {
        tgt_c.clamp(cur_c, hi_min)
    } else if cur_c > lo_min {
        tgt_c.clamp(lo_min, cur_c)
    } else {
        cur_c
    }
}

fn clamp_stack_divider_upper_weight(
    upper_hints: WindowSizeHints,
    lower_hints: WindowSizeHints,
    avail_h: f32,
    total_stack_weight: f32,
    start_upper_weight: f32,
    pair_sum: f32,
    target_upper_weight: f32,
) -> f32 {
    let base_min_weight =
        ((MIN_WINDOW_HEIGHT / avail_h) * total_stack_weight).clamp(0.05, pair_sum * 0.45);
    let hard_lo = base_min_weight;
    let hard_hi = (pair_sum - base_min_weight).max(hard_lo);
    let upper_h = upper_hints.normalized();
    let lower_h = lower_hints.normalized();

    let soft_min_lo = if upper_h.min_height > 0 {
        ((upper_h.min_height as f32 / avail_h) * total_stack_weight).max(hard_lo)
    } else {
        hard_lo
    };
    let soft_min_hi = if lower_h.min_height > 0 {
        pair_sum - ((lower_h.min_height as f32 / avail_h) * total_stack_weight).max(hard_lo)
    } else {
        hard_hi
    };
    let soft_max_hi = (upper_h.max_height > 0)
        .then(|| (upper_h.max_height as f32 / avail_h) * total_stack_weight);
    let soft_max_lo = (lower_h.max_height > 0)
        .then(|| pair_sum - (lower_h.max_height as f32 / avail_h) * total_stack_weight);

    clamp_bounded_value(
        start_upper_weight,
        target_upper_weight,
        hard_lo,
        hard_hi,
        soft_min_lo,
        soft_min_hi,
        soft_max_lo,
        soft_max_hi,
    )
}

fn apply_keyboard_resize(state: &mut CompositorState, id: WindowId, dx: f32, dy: f32) -> bool {
    if !dx.is_finite() || !dy.is_finite() {
        return false;
    }
    let Some(win) = state.windows.get(&id) else {
        return false;
    };
    let ws = win.workspace;
    let start_rect = win.desired_pose.rect;
    let hints = win.size_hints.normalized();

    if win.floating || state.is_workspace_floating_layout(ws) {
        let new_w = if dx.abs() <= f32::EPSILON || hints.is_fixed_width() {
            start_rect.width
        } else {
            hints.clamp_floating_width(start_rect.width + dx)
        };
        let new_h = if dy.abs() <= f32::EPSILON || hints.is_fixed_height() {
            start_rect.height
        } else {
            hints.clamp_floating_height(start_rect.height + dy)
        };
        if (new_w - start_rect.width).abs() <= f32::EPSILON
            && (new_h - start_rect.height).abs() <= f32::EPSILON
        {
            return false;
        }
        let new_rect = Rect::new(start_rect.x, start_rect.y, new_w, new_h);
        if let Some(win_mut) = state.windows.get_mut(&id) {
            win_mut.floating_rect = Some(new_rect);
            win_mut.desired_pose.rect = new_rect;
        }
        return true;
    }

    if state.tiled_window_count_on(ws) <= 1 {
        return false;
    }

    let (out_size, out_top_inset) = state.outputs.get(&state.workspace_output(ws)).map_or(
        (state.output_size, state.top_inset),
        |out| {
            let insets = out.insets.clamped();
            let logical = out.logical_size();
            (
                Size::new(
                    (logical.width - insets.left - insets.right).max(1),
                    (logical.height - insets.bottom).max(1),
                ),
                insets.top,
            )
        },
    );

    let mut changed = false;

    if dx.abs() > f32::EPSILON {
        let usable_w = (out_size.width - state.outer_gap * 2).max(1);
        let avail_w = (usable_w - state.inner_gap).max(2) as f32;
        let cur = state.workspace_master_ratio(ws);
        let effective_cur = state.clamp_master_ratio_for_size_hints(ws, cur, cur);
        let next = state.clamp_master_ratio_for_size_hints(
            ws,
            effective_cur,
            effective_cur + dx / avail_w,
        );
        if (next - cur).abs() > f32::EPSILON {
            state.set_workspace_master_ratio(ws, next);
            changed = true;
        }
    }

    if dy.abs() > f32::EPSILON
        && let Some(div) = compute_stack_divider_grab(
            state,
            id,
            start_rect,
            start_rect.y + start_rect.height * 0.75,
        )
    {
        let usable_h = (out_size.height - out_top_inset - state.outer_gap * 2).max(1);
        let stack_count_i32 = i32::try_from(div.stack_count).unwrap_or(2);
        let inner_total = state
            .inner_gap
            .saturating_mul(stack_count_i32.saturating_sub(1));
        let avail_h = (usable_h - inner_total).max(stack_count_i32) as f32;

        let pair_sum = div.start_upper_weight + div.start_lower_weight;
        let upper_hints = state
            .windows
            .get(&div.upper)
            .map_or(WindowSizeHints::UNCONSTRAINED, |w| w.size_hints);
        let lower_hints = state
            .windows
            .get(&div.lower)
            .map_or(WindowSizeHints::UNCONSTRAINED, |w| w.size_hints);
        let delta_weight = (dy / avail_h) * div.total_stack_weight;
        let new_upper = clamp_stack_divider_upper_weight(
            upper_hints,
            lower_hints,
            avail_h,
            div.total_stack_weight,
            div.start_upper_weight,
            pair_sum,
            div.start_upper_weight + delta_weight,
        );
        let new_lower = pair_sum - new_upper;

        if (new_upper - div.start_upper_weight).abs() > f32::EPSILON {
            if let Some(upper_win) = state.windows.get_mut(&div.upper) {
                upper_win.weight = new_upper;
            }
            if let Some(lower_win) = state.windows.get_mut(&div.lower) {
                lower_win.weight = new_lower;
            }
            changed = true;
        }
    }

    changed
}

const fn tiled_horizontal_ratio_sign(is_master: bool, edges: ResizeEdges) -> i8 {
    if edges.right && !edges.left {
        if is_master { 1 } else { -1 }
    } else if edges.left && !edges.right {
        if is_master { -1 } else { 1 }
    } else {
        0
    }
}

const fn tiled_vertical_upper_sign(is_upper: bool, edges: ResizeEdges) -> i8 {
    if edges.bottom && !edges.top {
        if is_upper { 1 } else { -1 }
    } else if edges.top && !edges.bottom {
        if is_upper { -1 } else { 1 }
    } else {
        0
    }
}

fn compute_stack_divider_grab(
    state: &CompositorState,
    window: WindowId,
    start_rect: Rect,
    pointer_y: f32,
) -> Option<StackDividerGrab> {
    let ws = state.windows.get(&window)?.workspace;
    let tiled: Vec<LayoutWindow> = state
        .layout_input_for_workspace(ws)
        .windows
        .into_iter()
        .filter(|w| !w.floating)
        .collect();
    if tiled.len() < 3 {
        // Need master + at least 2 stack windows to have a horizontal stack divider.
        return None;
    }
    let stack = &tiled[1..];
    let stack_idx = stack.iter().position(|w| w.id == window)?;
    let (upper_idx, lower_idx) = if stack_idx == 0 {
        (0, 1)
    } else if stack_idx + 1 == stack.len() || pointer_y < start_rect.y + start_rect.height * 0.5 {
        (stack_idx - 1, stack_idx)
    } else {
        (stack_idx, stack_idx + 1)
    };

    let upper = &stack[upper_idx];
    let lower = &stack[lower_idx];
    let start_upper_weight = upper.weight.max(0.1);
    let start_lower_weight = lower.weight.max(0.1);
    let total_stack_weight: f32 = stack
        .iter()
        .map(|w| w.weight.max(0.1))
        .sum::<f32>()
        .max(0.1);

    Some(StackDividerGrab {
        upper: upper.id,
        lower: lower.id,
        start_upper_weight,
        start_lower_weight,
        total_stack_weight,
        stack_count: stack.len(),
    })
}

fn swap_window_order(order: &mut [WindowId], a: WindowId, b: WindowId) {
    let pos_a = order.iter().position(|id| *id == a);
    let pos_b = order.iter().position(|id| *id == b);
    if let (Some(ia), Some(ib)) = (pos_a, pos_b) {
        order.swap(ia, ib);
    }
}

#[cfg(test)]
mod tests;
