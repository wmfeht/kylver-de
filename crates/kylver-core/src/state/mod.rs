// SPDX-License-Identifier: MIT

//! Pure compositor state model (`CompositorState`, `WindowState`) and layout/stacking constants.

pub mod grab;
mod outputs;
mod queries;
mod workspace;

use std::collections::BTreeMap;

use crate::geometry::{
    DEFAULT_WORKSPACE_COUNT, DecorationStyle, Rect, Size, WindowId, WindowPose, WindowSizeHints,
};
use crate::output::{OutputCoreState, OutputId, ReturnHomeBookmark, WorkspaceKey};
use crate::overview::{
    AppCatalogEntry, DEFAULT_OVERVIEW_CELL_SIZE, MAX_GHOST_CARDS_HARD_CAP, MAX_OVERVIEW_CELL_SIZE,
    MIN_OVERVIEW_CELL_SIZE, OVERVIEW_BOTTOM_MARGIN, OVERVIEW_FILTER_HUD_INSET, OverviewItemId,
    OverviewState, is_overview_card_in_viewport,
};
use crate::session_lock::SessionLockPhase;
use kylver_tokens::{MonitorIdentity, MonitorKey, WorkspaceSwitchingMode};

pub use grab::{ActiveGrab, CloseOverviewMode, ResizeEdges, StackDividerGrab, StashSuspendState};
pub(crate) use queries::TiledSlotQuery;
pub(crate) use workspace::MasterRatioClamp;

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
pub(crate) const MIN_FLOATING_VISIBLE_X: f32 = 48.0;
/// Minimum vertical pixels (covering the titlebar strip) of a floating window kept inside the
/// owning output's usable area so the window remains grabbable.
pub(crate) const MIN_FLOATING_VISIBLE_Y: f32 = 32.0;
/// Drag distance threshold (in logical pixels) before a lone tiled window detaches into floating.
pub(crate) const DETACH_DRAG_THRESHOLD_PX: f32 = 8.0;
/// Elevated `z_index` for maximized tiled windows (above regular tiled slots, below floating).
pub(crate) const MAXIMIZED_TILED_Z: i32 = 50;
/// Elevated `z_index` for floating windows.
pub(crate) const FLOATING_BASE_Z: i32 = 100;
/// Elevated `z_index` for background fullscreen windows behind the active fullscreen window.
pub(crate) const FULLSCREEN_INACTIVE_Z: i32 = FULLSCREEN_Z - 1;
/// Elevated `z_index` for fullscreen windows covering the entire output.
pub(crate) const FULLSCREEN_Z: i32 = 500;
/// Elevated `z_index` for the actively dragged window.
pub(crate) const DRAG_ACTIVE_Z: i32 = 1000;
/// Maximum modal parent chain depth traversed when checking modal ancestry (matches compositor).
pub(crate) const MAX_MODAL_ANCESTOR_HOPS: usize = 16;

/// Three-geometry state tracked per managed toplevel window.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowState {
    /// Unique identifier.
    pub id: WindowId,
    /// Owning display output ID.
    pub output: OutputId,
    /// 1-based workspace ID owning this window on `self.output`.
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
    /// Output the window occupied immediately before entering the Window Stash.
    pub stash_origin_output: Option<OutputId>,
    pub stash_origin_output_name: Option<String>,
    pub stash_origin_output_missing: bool,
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

impl WindowState {
    #[must_use]
    pub const fn workspace_key(&self) -> WorkspaceKey {
        WorkspaceKey::new(self.output, self.workspace)
    }
}

/// The tiled slot survives fullscreen and maximization. Its chrome can differ from both
/// the current visual pose and the last configure sent to the client.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct WindowDecorations {
    pub(crate) tiled: Option<DecorationStyle>,
    pub(crate) configured: DecorationStyle,
}

/// Pure compositor model driven by [`crate::reduce`] / [`crate::reduce_with_layout`].
#[derive(Debug, Clone)]
pub struct CompositorState {
    pub(crate) outputs: BTreeMap<OutputId, OutputCoreState>,
    pub(crate) output_identities: BTreeMap<OutputId, MonitorIdentity>,
    pub(crate) output_monitor_keys: BTreeMap<OutputId, MonitorKey>,
    pub(crate) focused_output: OutputId,
    pub(crate) zero_output_limbo: bool,
    pub(crate) return_home_bookmarks: BTreeMap<WindowId, ReturnHomeBookmark>,
    pub(crate) limbo_window_monitors: BTreeMap<WindowId, MonitorKey>,
    pub(crate) output_size: Size,
    pub(crate) top_inset: i32,
    pub(crate) outer_gap: i32,
    pub(crate) inner_gap: i32,
    pub(crate) workspace_master_ratios: BTreeMap<WorkspaceKey, f32>,
    pub(crate) workspace_count: u32,
    pub(crate) workspace_switching: WorkspaceSwitchingMode,
    pub(crate) active_workspace: u32,
    pub(crate) prev_workspace: u32,
    pub(crate) default_layout_id: String,
    pub(crate) available_layouts: Vec<String>,
    pub(crate) workspace_layouts: BTreeMap<WorkspaceKey, String>,
    pub(crate) next_id: u64,
    pub(crate) order: Vec<WindowId>,
    pub(crate) stash_order: Vec<WindowId>,
    pub(crate) windows: BTreeMap<WindowId, WindowState>,
    pub(crate) window_decorations: BTreeMap<WindowId, WindowDecorations>,
    pub(crate) focused: Option<WindowId>,
    pub(crate) last_tiled_focus: BTreeMap<WorkspaceKey, WindowId>,
    pub(crate) last_floating_focus: BTreeMap<WorkspaceKey, WindowId>,
    pub(crate) last_fullscreen_focus: BTreeMap<WorkspaceKey, WindowId>,
    pub(crate) last_maximized_focus: BTreeMap<WorkspaceKey, WindowId>,
    pub(crate) workspace_focus_history: BTreeMap<WorkspaceKey, Vec<WindowId>>,
    pub(crate) modal_parents: BTreeMap<WindowId, WindowId>,
    pub(crate) dialog_parents: BTreeMap<WindowId, WindowId>,
    pub(crate) active_grab: Option<ActiveGrab>,
    pub(crate) drag_plugin_handled: bool,
    pub(crate) snap_tiled_springs: bool,
    pub(crate) drop_preview: Option<Rect>,
    pub(crate) overview: OverviewState,
    pub(crate) overview_saved_decorations: BTreeMap<WindowId, DecorationStyle>,
    pub(crate) overview_saved_poses: BTreeMap<WindowId, WindowPose>,
    pub(crate) app_catalog: Vec<AppCatalogEntry>,
    pub(crate) session_lock: SessionLockPhase,
    pub(crate) pre_lock_focus: Option<WindowId>,
    pub(crate) dpms_on: bool,
}

impl CompositorState {
    /// Creates a new compositor state for a single default output ([`OutputId::DEFAULT`]) of
    /// `output_size`.
    #[must_use]
    pub fn new(output_size: Size) -> Self {
        let primary = OutputCoreState::default_primary(output_size);
        let default_name = primary.name.clone();
        let mut outputs = BTreeMap::new();
        outputs.insert(OutputId::DEFAULT, primary);
        let mut output_identities = BTreeMap::new();
        output_identities.insert(
            OutputId::DEFAULT,
            MonitorIdentity::connector_only(&default_name),
        );
        let mut output_monitor_keys = BTreeMap::new();
        output_monitor_keys.insert(OutputId::DEFAULT, MonitorKey::ConnectorName(default_name));
        Self {
            outputs,
            output_identities,
            output_monitor_keys,
            focused_output: OutputId::DEFAULT,
            zero_output_limbo: false,
            return_home_bookmarks: BTreeMap::new(),
            limbo_window_monitors: BTreeMap::new(),
            output_size,
            top_inset: 0,
            outer_gap: DEFAULT_OUTER_GAP,
            inner_gap: DEFAULT_INNER_GAP,
            workspace_master_ratios: BTreeMap::new(),
            workspace_count: DEFAULT_WORKSPACE_COUNT,
            workspace_switching: WorkspaceSwitchingMode::default(),
            active_workspace: 1,
            prev_workspace: 1,
            default_layout_id: DEFAULT_LAYOUT_ID.to_owned(),
            available_layouts: vec![DEFAULT_LAYOUT_ID.to_owned()],
            workspace_layouts: BTreeMap::new(),
            next_id: 1,
            order: Vec::new(),
            stash_order: Vec::new(),
            windows: BTreeMap::new(),
            window_decorations: BTreeMap::new(),
            focused: None,
            last_tiled_focus: BTreeMap::new(),
            last_floating_focus: BTreeMap::new(),
            last_fullscreen_focus: BTreeMap::new(),
            last_maximized_focus: BTreeMap::new(),
            workspace_focus_history: BTreeMap::new(),
            modal_parents: BTreeMap::new(),
            dialog_parents: BTreeMap::new(),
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
    /// [`crate::Action::SetWindowGaps`] so active workspaces are immediately re-laid out and
    /// clients receive updated `ConfigureWindow` effects.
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

    /// Allocates the next monotonic [`WindowId`].
    pub fn allocate_window_id(&mut self) -> WindowId {
        let id = WindowId(self.next_id);
        self.next_id = self.next_id.saturating_add(1);
        id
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
            crate::reducer::overview::apply_overview_filter(self, &mut None, false);
            crate::reducer::layout_apply::apply_layout(self, &mut None);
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

    #[must_use]
    pub fn overview_target_viewport(&self) -> ((f32, f32), Rect) {
        let top_hud_inset = OVERVIEW_FILTER_HUD_INSET;
        let (origin, out_w, out_h, top_inset) = self.focused_output_state().map_or_else(
            || {
                (
                    (0.0, 0.0),
                    self.output_size.width.max(1) as f32,
                    self.output_size.height.max(1) as f32,
                    self.top_inset.max(0) as f32,
                )
            },
            |out| {
                (
                    (out.logical_rect.x, out.logical_rect.y),
                    out.logical_rect.width.max(1.0),
                    out.logical_rect.height.max(1.0),
                    out.insets.top.max(0) as f32,
                )
            },
        );
        let vp_top = top_inset + top_hud_inset;
        let vp_bottom = (out_h - OVERVIEW_BOTTOM_MARGIN).max(vp_top + 1.0);
        (origin, Rect::new(0.0, vp_top, out_w, vp_bottom - vp_top))
    }

    #[must_use]
    pub fn is_overview_selected_window_in_viewport(&self, scroll: (f32, f32)) -> bool {
        if !self.overview.active {
            return true;
        }
        let Some(OverviewItemId::Window(win_id)) = self.overview.selected_item else {
            return true;
        };
        let Some(card) = self
            .overview
            .cards
            .iter()
            .find(|c| c.item == OverviewItemId::Window(win_id))
        else {
            return false;
        };
        let (origin, viewport) = self.overview_target_viewport();
        is_overview_card_in_viewport(card, origin, scroll, viewport)
    }

    #[must_use]
    pub fn overview_offscreen_selected_window(&self, scroll: (f32, f32)) -> Option<WindowId> {
        if !self.overview.active {
            return None;
        }
        let Some(OverviewItemId::Window(win_id)) = self.overview.selected_item else {
            return None;
        };
        (!self.is_overview_selected_window_in_viewport(scroll)).then_some(win_id)
    }

    pub fn clear_overview_reveal_action(&mut self) {
        self.overview.reveal_action = None;
    }

    /// Returns the preserved pre-overview desktop [`WindowPose`] for `id` while overview mode is
    /// active (used by non-focused outputs and isolated window captures so they keep rendering at
    /// their normal desktop geometry instead of the focused output's overview grid coordinates).
    #[must_use]
    pub fn pre_overview_pose(&self, id: WindowId) -> Option<&WindowPose> {
        self.overview_saved_poses.get(&id)
    }

    /// Decoration style paired with the last configured outer frame, before SSD negotiation.
    #[must_use]
    pub fn configured_decoration(&self, id: WindowId) -> Option<DecorationStyle> {
        self.window_decorations.get(&id).map(|d| d.configured)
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

    pub fn set_dialog_parent(&mut self, child: WindowId, parent: Option<WindowId>) {
        match parent {
            Some(pid) if pid != child => {
                self.dialog_parents.insert(child, pid);
            }
            _ => {
                self.dialog_parents.remove(&child);
            }
        }
    }

    pub fn clear_dialog_parents(&mut self) {
        self.dialog_parents.clear();
    }

    #[must_use]
    pub fn has_dialog_parents(&self) -> bool {
        !self.dialog_parents.is_empty()
    }

    pub fn dialog_child_ids(&self) -> impl Iterator<Item = WindowId> + '_ {
        self.dialog_parents.keys().copied()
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

    /// Returns the last focused fullscreen window recorded for `workspace` on the focused output,
    /// if any.
    #[must_use]
    pub fn last_fullscreen_focus(&self, workspace: u32) -> Option<WindowId> {
        self.last_fullscreen_focus
            .get(&WorkspaceKey::new(self.focused_output, workspace))
            .copied()
    }

    /// Returns the last focused maximized tiled window recorded for `workspace` on the focused
    /// output, if any.
    #[must_use]
    pub fn last_maximized_focus(&self, workspace: u32) -> Option<WindowId> {
        self.last_maximized_focus
            .get(&WorkspaceKey::new(self.focused_output, workspace))
            .copied()
    }

    /// Reconcile the restore mode of a fullscreen window after initial placement changes.
    /// Unlike `Action::SetMaximized`, this leaves fullscreen, its pose and focus intact.
    pub fn set_fullscreen_restore_maximized(&mut self, id: WindowId, maximized: bool) {
        let Some(win) = self.windows.get(&id).filter(|w| w.fullscreen && !w.stashed) else {
            return;
        };
        let key = win.workspace_key();
        let usable = self.usable_rect_for_key(key);
        let Some(win) = self
            .windows
            .get_mut(&id)
            .filter(|w| w.maximized != maximized)
        else {
            return;
        };
        win.maximized = maximized;
        if maximized {
            // On the first move from tiling there may be no floating geometry yet.
            // The live pose is fullscreen; use the underlying slot instead.
            let slot = win.tiled_rect;
            let valid_slot = slot.width >= 1.0 && slot.height >= 1.0;
            let previous = win.floating_rect.replace(usable);
            win.pre_maximize_floating_rect = previous.or(valid_slot.then_some(slot));
        } else {
            win.floating_rect = win.pre_maximize_floating_rect.take();
            if self.last_maximized_focus.get(&key) == Some(&id) {
                self.last_maximized_focus.remove(&key);
            }
        }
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
}
