// SPDX-License-Identifier: MIT

//! Window rendering order, pointer hit-testing, layout input snapshots, and tiled slot queries
//! on [`CompositorState`].

use std::collections::BTreeMap;

use crate::geometry::{Rect, WindowId};
use crate::layout_engine::{LayoutInput, LayoutWindow};
use crate::output::OutputId;

use super::{CompositorState, WindowState};

/// Query parameters for locating a tiled drop-target slot on a workspace.
#[derive(Debug, Clone, Copy)]
pub(crate) struct TiledSlotQuery {
    pub(crate) workspace: u32,
    pub(crate) pointer: (f32, f32),
    pub(crate) exclude: WindowId,
}

fn is_active_tiled_on_workspace(win: &WindowState, workspace: u32) -> bool {
    !win.stashed && win.workspace == workspace && !win.floating
}

fn build_layout_window(
    win: &WindowState,
    order: usize,
    focused: bool,
    origin: (f32, f32),
) -> LayoutWindow {
    let fallback_rect = if win.floating && has_positive_extent(win.desired_pose.rect) {
        Some(win.desired_pose.rect)
    } else {
        None
    };
    let floating_rect = win
        .floating_rect
        .or(fallback_rect)
        .map(|r| Rect::new(r.x - origin.0, r.y - origin.1, r.width, r.height));
    let hints = win.size_hints.normalized();
    LayoutWindow {
        id: win.id,
        order,
        focused,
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
    }
}

fn has_positive_extent(rect: Rect) -> bool {
    rect.width >= 1.0 && rect.height >= 1.0
}

impl CompositorState {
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
            return self.overview_window_at((px, py));
        }
        let list = self.windows_back_to_front();
        hit_test_windows_front_to_back(&list, (px, py))
    }

    fn overview_window_at(&self, pointer: (f32, f32)) -> Option<(WindowId, f32, f32)> {
        let camera_pointer = (
            pointer.0 + self.overview.camera_x,
            pointer.1 + self.overview.camera_y,
        );
        let mut list: Vec<&WindowState> = self
            .overview
            .items
            .iter()
            .filter_map(|id| self.windows.get(id))
            .filter(|w| !w.desired_pose.hidden && w.desired_pose.opacity > 0.01)
            .collect();
        list.sort_by_key(|w| (w.desired_pose.z_index, w.id));
        hit_test_windows_front_to_back(&list, camera_pointer)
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
        let origin = self.output_layout_origin(workspace);
        let mut windows = Vec::new();
        for &id in &self.order {
            let Some(win) = self.windows.get(&id) else {
                continue;
            };
            if win.stashed || win.workspace != workspace {
                continue;
            }
            let order = windows.len();
            windows.push(build_layout_window(
                win,
                order,
                self.focused == Some(id),
                origin,
            ));
        }
        let focused = self.focused.filter(|id| {
            self.windows
                .get(id)
                .is_some_and(|w| !w.stashed && w.workspace == workspace)
        });
        let (output_size, top_inset) = self.workspace_output_metrics(workspace);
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

    pub(crate) fn tiled_window_count_on(&self, workspace: u32) -> usize {
        self.windows
            .values()
            .filter(|w| is_active_tiled_on_workspace(w, workspace))
            .count()
    }

    pub(crate) fn tiled_slot_at_on(&self, query: TiledSlotQuery) -> Option<WindowId> {
        self.tiled_slot_at_impl(None, query)
    }

    pub(crate) fn tiled_slot_at_snapshot(
        &self,
        snapshot: &BTreeMap<WindowId, Rect>,
        query: TiledSlotQuery,
    ) -> Option<WindowId> {
        self.tiled_slot_at_impl(Some(snapshot), query)
    }

    fn tiled_slot_at_impl(
        &self,
        snapshot: Option<&BTreeMap<WindowId, Rect>>,
        query: TiledSlotQuery,
    ) -> Option<WindowId> {
        for &id in &self.order {
            if id == query.exclude {
                continue;
            }
            let Some(win) = self.windows.get(&id) else {
                continue;
            };
            let rect = snapshot
                .and_then(|map| map.get(&id).copied())
                .unwrap_or(win.tiled_rect);
            if is_active_tiled_on_workspace(win, query.workspace)
                && rect.contains(query.pointer.0, query.pointer.1)
            {
                return Some(id);
            }
        }
        None
    }
}

fn hit_test_windows_front_to_back(
    list: &[&WindowState],
    pointer: (f32, f32),
) -> Option<(WindowId, f32, f32)> {
    for win in list.iter().rev() {
        if let Some((lx, ly)) = win.desired_pose.hit_test_local(pointer.0, pointer.1) {
            return Some((win.id, lx, ly));
        }
    }
    None
}
