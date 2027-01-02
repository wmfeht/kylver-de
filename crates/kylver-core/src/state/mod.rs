// SPDX-License-Identifier: MIT

pub mod grab;
mod outputs;
mod queries;
mod workspace;

use std::collections::{BTreeMap, BTreeSet};

use crate::geometry::{
    ChromeMode, DEFAULT_WORKSPACE_COUNT, Rect, Size, WindowChrome, WindowId, WindowPose,
    WindowSizeHints,
};
use crate::output::{OutputCoreState, OutputId, OutputInsets, ReturnHomeBookmark, WorkspaceKey};
use crate::overview::{
    AppCatalogEntry, DEFAULT_OVERVIEW_CELL_SIZE, MAX_GHOST_CARDS_HARD_CAP, MAX_OVERVIEW_CELL_SIZE,
    MIN_OVERVIEW_CELL_SIZE, OVERVIEW_BOTTOM_MARGIN, OVERVIEW_FILTER_HUD_INSET, OverviewItemId,
    OverviewState, is_overview_card_in_viewport,
};
use crate::power::{DesiredOutputPower, PowerOutputInput, PowerState, resolve_output_power};
use crate::session_lock::SessionLockPhase;
use kylver_tokens::{MonitorIdentity, MonitorKey, WorkspaceSwitchingMode};

pub use grab::{ActiveGrab, CloseOverviewMode, ResizeEdges, StackDividerGrab, StashSuspendState};
pub(crate) use queries::TiledSlotQuery;
pub(crate) use workspace::MasterRatioClamp;

pub const DEFAULT_INNER_GAP: i32 = 10;
pub const DEFAULT_OUTER_GAP: i32 = 12;
pub const MAX_WINDOW_GAP: i32 = 64;
pub const MIN_MASTER_RATIO: f32 = 0.20;
pub const MAX_MASTER_RATIO: f32 = 0.80;
pub const DEFAULT_LAYOUT_ID: &str = "kylver.master";
pub const DWINDLE_LAYOUT_ID: &str = "kylver.dwindle";
pub const FLOATING_LAYOUT_ID: &str = "kylver.floating";
pub const SCROLL_LAYOUT_ID: &str = "kylver.scroll";
pub const DEFAULT_MASTER_RATIO: f32 = 0.55;
pub const MIN_WINDOW_WIDTH: f32 = 160.0;
pub const MIN_WINDOW_HEIGHT: f32 = 100.0;
pub(crate) const MIN_FLOATING_VISIBLE_X: f32 = 48.0;
pub(crate) const MIN_FLOATING_VISIBLE_Y: f32 = 32.0;
pub(crate) const DETACH_DRAG_THRESHOLD_PX: f32 = 8.0;
pub(crate) const MAXIMIZED_TILED_Z: i32 = 50;
pub(crate) const FLOATING_BASE_Z: i32 = 100;
pub(crate) const FULLSCREEN_INACTIVE_Z: i32 = FULLSCREEN_Z - 1;
pub(crate) const FULLSCREEN_Z: i32 = 500;
pub(crate) const DRAG_ACTIVE_Z: i32 = 1000;
pub(crate) const MAX_MODAL_ANCESTOR_HOPS: usize = 16;

#[derive(Debug, Clone, PartialEq)]
pub struct WindowState {
    pub id: WindowId,
    pub output: OutputId,
    pub workspace: u32,
    pub configured_size: Size,
    pub committed_size: Size,
    pub desired_pose: WindowPose,
    pub tiled_rect: Rect,
    pub floating: bool,
    pub fullscreen: bool,
    pub maximized: bool,
    pub floating_rect: Option<Rect>,
    pub pre_maximize_floating_rect: Option<Rect>,
    pub weight: f32,
    pub activated: bool,
    pub configured_tiled: bool,
    pub configured_fullscreen: bool,
    pub configured_maximized: bool,
    pub configured_suspended: bool,
    pub stashed: bool,
    pub minimized: bool,
    pub stash_origin_workspace: Option<u32>,
    pub stash_origin_output: Option<OutputId>,
    pub stash_origin_output_name: Option<String>,
    pub stash_origin_output_missing: bool,
    pub stash_suspend_state: StashSuspendState,
    pub urgent: bool,
    pub app_id: String,
    pub title: String,
    pub size_hints: WindowSizeHints,
}

impl WindowState {
    #[must_use]
    pub const fn is_hidden(&self) -> bool {
        self.minimized || self.stashed
    }

    #[must_use]
    pub const fn workspace_key(&self) -> WorkspaceKey {
        WorkspaceKey::new(self.output, self.workspace)
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct WindowDecorations {
    pub(crate) tiled: Option<ChromeMode>,
    pub(crate) configured: ChromeMode,
}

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
    pub(crate) disabled_layouts: BTreeSet<String>,
    pub(crate) workspace_layouts: BTreeMap<WorkspaceKey, String>,
    pub(crate) next_id: u64,
    pub(crate) order: Vec<WindowId>,
    pub(crate) minimized_order: Vec<WindowId>,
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
    pub(crate) overview_show_top_chrome: bool,
    pub(crate) overview_saved_decorations: BTreeMap<WindowId, WindowChrome>,
    pub(crate) overview_saved_poses: BTreeMap<WindowId, WindowPose>,
    pub(crate) app_catalog: Vec<AppCatalogEntry>,
    pub(crate) session_lock: SessionLockPhase,
    pub(crate) pre_lock_focus: Option<WindowId>,
    pub(crate) power: PowerState,
}

impl CompositorState {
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
            disabled_layouts: BTreeSet::new(),
            workspace_layouts: BTreeMap::new(),
            next_id: 1,
            order: Vec::new(),
            minimized_order: Vec::new(),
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
            overview_show_top_chrome: true,
            overview_saved_decorations: BTreeMap::new(),
            overview_saved_poses: BTreeMap::new(),
            app_catalog: Vec::new(),
            session_lock: SessionLockPhase::Unlocked,
            pre_lock_focus: None,
            power: PowerState::new(),
        }
    }

    #[must_use]
    pub const fn is_locked(&self) -> bool {
        self.session_lock.is_locked()
    }

    #[must_use]
    pub const fn session_lock_phase(&self) -> SessionLockPhase {
        self.session_lock
    }

    #[must_use]
    pub fn is_dpms_on(&self) -> bool {
        let outputs = self.power_output_inputs();
        self.power.any_powered(&outputs)
    }

    #[must_use]
    pub const fn power(&self) -> &PowerState {
        &self.power
    }

    #[must_use]
    pub fn power_output_inputs(&self) -> Vec<PowerOutputInput> {
        self.outputs
            .values()
            .map(PowerOutputInput::from_core)
            .collect()
    }

    #[must_use]
    pub fn desired_output_power(&self, id: OutputId) -> Option<DesiredOutputPower> {
        let out = self.outputs.get(&id)?;
        let all = self.power_output_inputs();
        Some(resolve_output_power(
            PowerOutputInput::from_core(out),
            &self.power,
            &all,
        ))
    }

    #[must_use]
    pub fn output_id_by_name(&self, name: &str) -> Option<OutputId> {
        self.outputs
            .iter()
            .find(|(_, out)| out.name == name)
            .map(|(&id, _)| id)
    }

    pub(crate) fn sync_power_outputs(&mut self) {
        let outputs = self.power_output_inputs();
        self.power.on_outputs_changed(&outputs);
    }

    #[must_use]
    pub const fn inner_gap(&self) -> i32 {
        self.inner_gap
    }

    #[must_use]
    pub const fn outer_gap(&self) -> i32 {
        self.outer_gap
    }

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

    pub fn allocate_window_id(&mut self) -> WindowId {
        let id = WindowId(self.next_id);
        self.next_id = self.next_id.saturating_add(1);
        id
    }

    #[must_use]
    pub const fn snap_tiled_springs(&self) -> bool {
        self.snap_tiled_springs
    }

    #[must_use]
    pub const fn drop_preview(&self) -> Option<Rect> {
        self.drop_preview
    }

    #[must_use]
    pub const fn overview(&self) -> &OverviewState {
        &self.overview
    }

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

    #[must_use]
    pub const fn overview_show_top_chrome(&self) -> bool {
        self.overview_show_top_chrome
    }

    pub fn set_overview_show_top_chrome(&mut self, show: bool) {
        if self.overview_show_top_chrome == show {
            return;
        }
        self.overview_show_top_chrome = show;
        if self.overview.active {
            crate::reducer::layout_apply::apply_layout(self, &mut None);
        }
    }

    #[must_use]
    pub fn effective_overview_insets(&self, output_id: OutputId) -> OutputInsets {
        if !self.overview_show_top_chrome {
            return OutputInsets::default();
        }
        self.outputs.get(&output_id).map_or_else(
            || {
                if self.outputs.is_empty() && output_id == self.focused_output {
                    OutputInsets::new(self.top_inset, 0, 0, 0)
                } else {
                    OutputInsets::default()
                }
            },
            |out| out.insets.clamped(),
        )
    }

    #[must_use]
    pub fn app_catalog(&self) -> &[AppCatalogEntry] {
        &self.app_catalog
    }

    #[must_use]
    pub const fn is_overview_active(&self) -> bool {
        self.overview.active
    }

    #[must_use]
    pub fn overview_target_viewport(&self) -> ((f32, f32), Rect) {
        let top_hud_inset = OVERVIEW_FILTER_HUD_INSET;
        let insets = self.effective_overview_insets(self.focused_output);
        let (origin, out_w, out_h) = self.focused_output_state().map_or_else(
            || {
                (
                    (0.0, 0.0),
                    self.output_size.width.max(1) as f32,
                    self.output_size.height.max(1) as f32,
                )
            },
            |out| {
                (
                    (out.logical_rect.x, out.logical_rect.y),
                    out.logical_rect.width.max(1.0),
                    out.logical_rect.height.max(1.0),
                )
            },
        );
        let vp_x = insets.left as f32;
        let vp_w = (out_w - insets.left as f32 - insets.right as f32).max(1.0);
        let vp_top = insets.top as f32 + top_hud_inset;
        let vp_bottom = (out_h - insets.bottom as f32 - OVERVIEW_BOTTOM_MARGIN).max(vp_top + 1.0);
        (origin, Rect::new(vp_x, vp_top, vp_w, vp_bottom - vp_top))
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

    #[must_use]
    pub fn pre_overview_pose(&self, id: WindowId) -> Option<&WindowPose> {
        self.overview_saved_poses.get(&id)
    }

    #[must_use]
    pub fn configured_chrome(&self, id: WindowId) -> Option<ChromeMode> {
        self.window_decorations.get(&id).map(|d| d.configured)
    }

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

    #[must_use]
    pub const fn focused_window(&self) -> Option<WindowId> {
        self.focused
    }

    #[must_use]
    pub const fn active_grab(&self) -> Option<&ActiveGrab> {
        self.active_grab.as_ref()
    }

    #[must_use]
    pub const fn grabbed_window(&self) -> Option<WindowId> {
        match &self.active_grab {
            Some(ActiveGrab::Move { window, .. } | ActiveGrab::Resize { window, .. }) => {
                Some(*window)
            }
            None => None,
        }
    }

    #[must_use]
    pub const fn move_grabbed_window(&self) -> Option<WindowId> {
        match &self.active_grab {
            Some(ActiveGrab::Move { window, .. }) => Some(*window),
            _ => None,
        }
    }

    #[must_use]
    pub fn tiled_move_displaced_windows(&self) -> Vec<WindowId> {
        let Some(ActiveGrab::Move {
            window: grabbed_id,
            was_floating: false,
            ..
        }) = &self.active_grab
        else {
            return Vec::new();
        };
        let Some(grabbed_ws) = self.windows.get(grabbed_id).map(|w| w.workspace_key()) else {
            return Vec::new();
        };
        self.windows
            .values()
            .filter(|win| {
                win.id != *grabbed_id
                    && !win.floating
                    && !win.fullscreen
                    && !win.is_hidden()
                    && win.workspace_key() == grabbed_ws
                    && win.desired_pose.rect != win.tiled_rect
            })
            .map(|win| win.id)
            .collect()
    }

    #[must_use]
    pub const fn active_drop_target(&self) -> Option<WindowId> {
        match &self.active_grab {
            Some(ActiveGrab::Move { hovered_target, .. }) => *hovered_target,
            _ => None,
        }
    }

    #[must_use]
    pub fn stashed_window_order(&self) -> Vec<WindowId> {
        self.stash_order
            .iter()
            .copied()
            .filter(|id| self.windows.get(id).is_some_and(|w| w.stashed))
            .collect()
    }

    #[must_use]
    pub fn is_window_stashed(&self, id: WindowId) -> bool {
        self.windows.get(&id).is_some_and(|w| w.stashed)
    }

    #[must_use]
    pub fn stash_len(&self) -> usize {
        self.stash_order
            .iter()
            .filter(|id| self.windows.get(id).is_some_and(|w| w.stashed))
            .count()
    }

    #[must_use]
    pub fn window(&self, id: WindowId) -> Option<&WindowState> {
        self.windows.get(&id)
    }

    #[must_use]
    pub fn last_fullscreen_focus(&self, workspace: u32) -> Option<WindowId> {
        self.last_fullscreen_focus
            .get(&WorkspaceKey::new(self.focused_output, workspace))
            .copied()
    }

    #[must_use]
    pub fn last_maximized_focus(&self, workspace: u32) -> Option<WindowId> {
        self.last_maximized_focus
            .get(&WorkspaceKey::new(self.focused_output, workspace))
            .copied()
    }

    pub fn set_fullscreen_restore_maximized(&mut self, id: WindowId, maximized: bool) {
        let Some(win) = self
            .windows
            .get(&id)
            .filter(|w| w.fullscreen && !w.is_hidden())
        else {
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

    pub fn set_window_weight(&mut self, id: WindowId, weight: f32) -> bool {
        if !weight.is_finite() {
            return false;
        }
        let clamped = weight.clamp(0.1, 100.0);
        let Some(win) = self.windows.get_mut(&id) else {
            return false;
        };
        if (win.weight - clamped).abs() <= f32::EPSILON {
            return false;
        }
        win.weight = clamped;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Action;
    use crate::reducer::reduce;

    fn state_with_four_edge_insets(origin_x: f32) -> CompositorState {
        let mut state = CompositorState::new(Size::new(1920, 1080));
        let out = state
            .outputs
            .get_mut(&OutputId::DEFAULT)
            .expect("default output present");
        out.logical_rect = Rect::new(origin_x, 0.0, 1920.0, 1080.0);
        out.insets = OutputInsets::new(32, 48, 64, 24);
        state.sync_focused_output_cache();
        state
    }

    #[test]
    fn overview_show_top_chrome_defaults_true_and_controls_effective_insets() {
        let mut state = state_with_four_edge_insets(100.0);
        assert!(state.overview_show_top_chrome());
        assert_eq!(
            state.effective_overview_insets(OutputId::DEFAULT),
            OutputInsets::new(32, 48, 64, 24)
        );
        assert_eq!(
            state.overview_target_viewport(),
            (
                (100.0, 0.0),
                Rect::new(
                    64.0,
                    32.0 + OVERVIEW_FILTER_HUD_INSET,
                    1832.0,
                    1080.0 - 48.0 - OVERVIEW_BOTTOM_MARGIN - (32.0 + OVERVIEW_FILTER_HUD_INSET),
                ),
            )
        );

        state.set_overview_config(280.0, 2);
        assert_eq!(state.overview().cell_size, 280.0);
        assert_eq!(state.overview().max_ghost_cards, 2);
        assert!(state.overview_show_top_chrome());

        state.set_overview_show_top_chrome(false);
        assert!(!state.overview_show_top_chrome());
        assert_eq!(
            state.effective_overview_insets(OutputId::DEFAULT),
            OutputInsets::default()
        );
        assert_eq!(
            state.overview_target_viewport(),
            (
                (100.0, 0.0),
                Rect::new(
                    0.0,
                    OVERVIEW_FILTER_HUD_INSET,
                    1920.0,
                    1080.0 - OVERVIEW_BOTTOM_MARGIN - OVERVIEW_FILTER_HUD_INSET,
                ),
            )
        );
    }

    #[test]
    fn overview_layout_respects_all_four_insets_and_live_chrome_toggle() {
        let mut state = state_with_four_edge_insets(100.0);
        let id = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id });
        if let Some(win) = state.windows.get_mut(&id) {
            win.title = "Term".to_owned();
            win.app_id = "foot".to_owned();
        }
        let _ = reduce(&mut state, Action::ToggleOverview);
        assert!(state.is_overview_active());

        let with_chrome_center_x = {
            let sec = &state.overview().sections[0];
            sec.rect.x + sec.rect.width * 0.5
        };
        assert!(
            (with_chrome_center_x - (100.0 + 64.0 + 1832.0 * 0.5)).abs() < 0.1,
            "section center {with_chrome_center_x} must center within left/right insets"
        );
        assert!(state.is_overview_selected_window_in_viewport((0.0, state.overview().camera_y)));

        let with_chrome_cam_y = state.overview().camera_y;
        state.set_overview_show_top_chrome(false);
        let without_chrome_center_x = {
            let sec = &state.overview().sections[0];
            sec.rect.x + sec.rect.width * 0.5
        };
        assert!(
            (without_chrome_center_x - (100.0 + 1920.0 * 0.5)).abs() < 0.1,
            "section center {without_chrome_center_x} must center across full output when chrome hidden"
        );
        assert_ne!(state.overview().camera_y, with_chrome_cam_y);
        assert!(state.is_overview_selected_window_in_viewport((0.0, state.overview().camera_y)));

        state.set_overview_show_top_chrome(true);
        let _ = reduce(&mut state, Action::OverviewSetFilter("term".to_owned()));
        let card = &state.overview().cards[0];
        let screen_center_x =
            card.cell_rect.x + card.cell_rect.width * 0.5 - state.overview().camera_x;
        assert!(
            (screen_center_x - (100.0 + 64.0 + 1832.0 * 0.5)).abs() < 0.1,
            "filtered card center {screen_center_x} must center within left/right insets"
        );
        assert!(state.is_overview_selected_window_in_viewport((state.overview().camera_x, 0.0)));
    }

    #[test]
    fn effective_overview_insets_handles_missing_and_empty_outputs() {
        let mut state = state_with_four_edge_insets(0.0);
        assert_eq!(
            state.effective_overview_insets(OutputId(99)),
            OutputInsets::default()
        );

        state.outputs.clear();
        state.top_inset = 36;
        assert_eq!(
            state.effective_overview_insets(state.focused_output),
            OutputInsets::new(36, 0, 0, 0)
        );
        state.set_overview_show_top_chrome(false);
        assert_eq!(
            state.effective_overview_insets(state.focused_output),
            OutputInsets::default()
        );
    }
}
