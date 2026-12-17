// SPDX-License-Identifier: MIT

//! Workspace summaries, layout selection, master ratio bounds, and size-hint clamping on
//! [`CompositorState`].

use std::collections::BTreeMap;

use crate::geometry::clamp_workspace_count;
use crate::layout_engine::WorkspaceSummary;

use super::{
    CompositorState, DEFAULT_MASTER_RATIO, DWINDLE_LAYOUT_ID, FLOATING_LAYOUT_ID, MAX_MASTER_RATIO,
    MIN_MASTER_RATIO, WindowState,
};

/// Parameters for clamping a workspace's candidate master ratio against tiled window size hints.
#[derive(Debug, Clone, Copy)]
pub(crate) struct MasterRatioClamp {
    pub(crate) workspace: u32,
    pub(crate) current: f32,
    pub(crate) target: f32,
}

#[derive(Debug, Clone, Copy)]
struct SplitAxisHints {
    master_min: f32,
    master_max: Option<f32>,
    stack_min: f32,
    stack_max: Option<f32>,
}

fn vertical_split_hints(master: &WindowState, stack: &[&WindowState]) -> SplitAxisHints {
    let master_h = master.size_hints.normalized();
    let stack_min = stack
        .iter()
        .map(|w| w.size_hints.normalized().min_height)
        .max()
        .unwrap_or(0) as f32;
    let stack_max = if stack.len() == 1 {
        let mh = stack[0].size_hints.normalized().max_height;
        (mh > 0).then_some(mh as f32)
    } else {
        None
    };
    SplitAxisHints {
        master_min: master_h.min_height as f32,
        master_max: (master_h.max_height > 0).then_some(master_h.max_height as f32),
        stack_min,
        stack_max,
    }
}

fn horizontal_split_hints(
    master: &WindowState,
    stack: &[&WindowState],
    layout_id: &str,
) -> SplitAxisHints {
    let master_h = master.size_hints.normalized();
    let stack_min = stack
        .iter()
        .map(|w| w.size_hints.normalized().min_width)
        .max()
        .unwrap_or(0) as f32;
    let stack_max = if stack.len() == 1 || layout_id != DWINDLE_LAYOUT_ID {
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
    SplitAxisHints {
        master_min: master_h.min_width as f32,
        master_max: (master_h.max_width > 0).then_some(master_h.max_width as f32),
        stack_min,
        stack_max,
    }
}

impl CompositorState {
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

    /// Returns `true` if any managed window on workspace `ws` is currently marked urgent.
    #[must_use]
    pub fn workspace_has_urgent(&self, ws: u32) -> bool {
        self.windows
            .values()
            .any(|w| !w.stashed && w.workspace == ws && w.urgent)
    }

    /// Returns the configured minimum number of persistent workspace slots (`1..=10`, default
    /// [`crate::DEFAULT_WORKSPACE_COUNT`]).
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

    pub(crate) fn set_workspace_master_ratio(&mut self, workspace: u32, ratio: f32) {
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

    /// Clamps a candidate `master_ratio` for `workspace` against the tiled windows'
    /// [`crate::WindowSizeHints`] (both `min` and `max` bounds) without ever inverting `lo > hi`.
    pub(crate) fn clamp_master_ratio_for_size_hints(&self, req: MasterRatioClamp) -> f32 {
        let workspace = req.workspace;
        let cur_ratio = req.current;
        let target_ratio = req.target;
        let tiled = self.tiled_windows_on(workspace);
        let Some((&master, stack)) = tiled.split_first() else {
            return target_ratio.clamp(MIN_MASTER_RATIO, MAX_MASTER_RATIO);
        };
        if stack.is_empty() {
            return target_ratio.clamp(MIN_MASTER_RATIO, MAX_MASTER_RATIO);
        }

        let (out_size, out_top_inset) = self.workspace_output_metrics(workspace);
        let usable_w = (out_size.width - self.outer_gap * 2).max(1);
        let usable_h = (out_size.height - out_top_inset - self.outer_gap * 2).max(1);
        let layout_id = self.workspace_layout_id(workspace);
        let vertical_first_split = layout_id == DWINDLE_LAYOUT_ID && usable_h > usable_w;
        let avail = if vertical_first_split {
            (usable_h - self.inner_gap).max(2) as f32
        } else {
            (usable_w - self.inner_gap).max(2) as f32
        };

        let hints = if vertical_first_split {
            vertical_split_hints(master, stack)
        } else {
            horizontal_split_hints(master, stack, layout_id)
        };

        let soft_min_lo = if hints.master_min > 0.0 {
            hints.master_min / avail
        } else {
            MIN_MASTER_RATIO
        };
        let soft_min_hi = if hints.stack_min > 0.0 {
            (avail - hints.stack_min) / avail
        } else {
            MAX_MASTER_RATIO
        };
        let soft_max_hi = hints.master_max.map(|m| m / avail);
        let soft_max_lo = hints.stack_max.map(|s| (avail - s) / avail);

        crate::reducer::resize::clamp_bounded_value(
            crate::reducer::resize::ScalarStep {
                current: cur_ratio,
                target: target_ratio,
            },
            crate::reducer::resize::BoundedInterval {
                hard_lo: MIN_MASTER_RATIO,
                hard_hi: MAX_MASTER_RATIO,
                soft_min_lo,
                soft_min_hi,
                soft_max_lo,
                soft_max_hi,
            },
        )
    }

    fn tiled_windows_on(&self, workspace: u32) -> Vec<&WindowState> {
        self.order
            .iter()
            .filter_map(|id| self.windows.get(id))
            .filter(|w| !w.stashed && w.workspace == workspace && !w.floating)
            .collect()
    }
}
