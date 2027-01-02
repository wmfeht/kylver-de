// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use crate::geometry::{ChromeMode, WindowChrome, clamp_workspace_count};
use crate::layout_engine::WorkspaceSummary;
use crate::output::{OutputId, WorkspaceKey};

use super::{
    CompositorState, DEFAULT_MASTER_RATIO, DWINDLE_LAYOUT_ID, FLOATING_LAYOUT_ID, MAX_MASTER_RATIO,
    MIN_MASTER_RATIO, WindowState,
};

#[derive(Debug, Clone, Copy)]
pub(crate) struct MasterRatioClamp {
    pub(crate) key: WorkspaceKey,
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
    #[must_use]
    pub fn workspace_layout_id_for_key(&self, key: WorkspaceKey) -> &str {
        self.workspace_layouts
            .get(&key)
            .map(String::as_str)
            .unwrap_or(self.default_layout_id.as_str())
    }

    #[must_use]
    pub fn workspace_layout_id_on(&self, output: OutputId, ws: u32) -> &str {
        self.workspace_layout_id_for_key(WorkspaceKey::new(output, ws))
    }

    #[must_use]
    pub fn workspace_layout_id(&self, ws: u32) -> &str {
        self.workspace_layout_id_on(self.focused_output, ws)
    }

    #[must_use]
    pub fn workspace_layouts_on(&self, output: OutputId) -> BTreeMap<u32, String> {
        self.workspace_layouts
            .iter()
            .filter(|(k, _)| k.output == output)
            .map(|(k, v)| (k.index, v.clone()))
            .collect()
    }

    #[must_use]
    pub fn workspace_layouts(&self) -> BTreeMap<u32, String> {
        self.workspace_layouts_on(self.focused_output)
    }

    #[must_use]
    pub const fn all_workspace_layouts(&self) -> &BTreeMap<WorkspaceKey, String> {
        &self.workspace_layouts
    }

    #[must_use]
    pub fn active_layout_id_on(&self, output: OutputId) -> &str {
        let ws = self
            .outputs
            .get(&output)
            .map_or(1, |o| o.active_workspace.max(1));
        self.workspace_layout_id_on(output, ws)
    }

    #[must_use]
    pub fn active_layout_id(&self) -> &str {
        self.workspace_layout_id_on(self.focused_output, self.active_workspace)
    }

    #[must_use]
    pub fn is_floating_layout(&self) -> bool {
        self.active_layout_id() == FLOATING_LAYOUT_ID
    }

    #[must_use]
    pub fn is_workspace_key_floating_layout(&self, key: WorkspaceKey) -> bool {
        self.workspace_layout_id_for_key(key) == FLOATING_LAYOUT_ID
    }

    #[must_use]
    pub fn is_workspace_floating_layout(&self, workspace: u32) -> bool {
        self.is_workspace_key_floating_layout(WorkspaceKey::new(self.focused_output, workspace))
    }

    #[must_use]
    pub fn floating_chrome_for_key(&self, key: WorkspaceKey) -> WindowChrome {
        if self.is_workspace_key_floating_layout(key) {
            WindowChrome::Titlebar
        } else {
            WindowChrome::None
        }
    }

    #[must_use]
    pub fn floating_chrome_mode_for_key(&self, key: WorkspaceKey) -> ChromeMode {
        if self.is_workspace_key_floating_layout(key) {
            ChromeMode::Titlebar
        } else {
            ChromeMode::None
        }
    }

    #[must_use]
    pub fn available_layouts(&self) -> &[String] {
        &self.available_layouts
    }

    #[must_use]
    pub fn disabled_layouts(&self) -> &std::collections::BTreeSet<String> {
        &self.disabled_layouts
    }

    #[must_use]
    pub fn is_layout_disabled(&self, layout_id: &str) -> bool {
        let needle = layout_id.trim();
        if needle.is_empty() {
            return false;
        }
        let needle_slug = needle.strip_prefix("kylver.").unwrap_or(needle);
        self.disabled_layouts.iter().any(|entry| {
            let entry = entry.trim();
            let entry_slug = entry.strip_prefix("kylver.").unwrap_or(entry);
            entry.eq_ignore_ascii_case(needle) || entry_slug.eq_ignore_ascii_case(needle_slug)
        })
    }

    #[must_use]
    pub fn enabled_layouts(&self) -> Vec<String> {
        self.available_layouts
            .iter()
            .filter(|id| !self.is_layout_disabled(id))
            .cloned()
            .collect()
    }

    #[must_use]
    pub fn workspace_has_urgent_on(&self, output: OutputId, ws: u32) -> bool {
        let key = WorkspaceKey::new(output, ws);
        self.windows
            .values()
            .any(|w| !w.stashed && w.workspace_key() == key && w.urgent)
    }

    #[must_use]
    pub fn workspace_has_urgent(&self, ws: u32) -> bool {
        self.workspace_has_urgent_on(self.focused_output, ws)
    }

    #[must_use]
    pub const fn workspace_count(&self) -> u32 {
        self.workspace_count
    }

    pub const fn set_workspace_count(&mut self, count: u32) -> bool {
        let clamped = clamp_workspace_count(count);
        if self.workspace_count == clamped {
            return false;
        }
        self.workspace_count = clamped;
        true
    }

    #[must_use]
    pub fn max_workspace_id_on(&self, output: OutputId) -> u32 {
        let mut max_ws = clamp_workspace_count(self.workspace_count);
        if let Some(out) = self.outputs.get(&output)
            && out.is_independent()
        {
            max_ws = max_ws.max(out.active_workspace.max(1));
        }
        for win in self
            .windows
            .values()
            .filter(|w| !w.stashed && w.output == output)
        {
            max_ws = max_ws.max(win.workspace.max(1));
        }
        max_ws
    }

    #[must_use]
    pub fn max_workspace_id(&self) -> u32 {
        let mut max_ws = self.max_workspace_id_on(self.focused_output);
        max_ws = max_ws.max(self.active_workspace.max(1));
        max_ws
    }

    #[must_use]
    pub fn configured_workspace_summaries_for_output(
        &self,
        output: OutputId,
    ) -> Vec<WorkspaceSummary> {
        self.workspace_summaries_for_output(output, self.workspace_count)
    }

    #[must_use]
    pub fn workspace_summaries_for_output(
        &self,
        output: OutputId,
        min_slots: u32,
    ) -> Vec<WorkspaceSummary> {
        let mut counts: BTreeMap<u32, usize> = BTreeMap::new();
        for id in 1..=min_slots.max(1) {
            counts.insert(id, 0);
        }
        let active_ws = self
            .outputs
            .get(&output)
            .filter(|o| o.is_independent())
            .map(|o| o.active_workspace.max(1));
        if let Some(ws) = active_ws {
            counts.entry(ws).or_insert(0);
        }
        for win in self
            .windows
            .values()
            .filter(|w| !w.stashed && w.output == output)
        {
            *counts.entry(win.workspace.max(1)).or_insert(0) += 1;
        }
        counts
            .into_iter()
            .map(|(id, window_count)| WorkspaceSummary {
                id,
                window_count,
                active: active_ws == Some(id),
            })
            .collect()
    }

    #[must_use]
    pub fn configured_workspace_summaries(&self) -> Vec<WorkspaceSummary> {
        self.configured_workspace_summaries_for_output(self.focused_output)
    }

    #[must_use]
    pub fn workspace_summaries(&self, min_slots: u32) -> Vec<WorkspaceSummary> {
        self.workspace_summaries_for_output(self.focused_output, min_slots)
    }

    #[must_use]
    pub fn workspace_master_ratio_for_key(&self, key: WorkspaceKey) -> f32 {
        self.workspace_master_ratios
            .get(&key)
            .copied()
            .unwrap_or(DEFAULT_MASTER_RATIO)
    }

    #[must_use]
    pub fn workspace_master_ratio(&self, workspace: u32) -> f32 {
        self.workspace_master_ratio_for_key(WorkspaceKey::new(self.focused_output, workspace))
    }

    #[must_use]
    pub const fn workspace_master_ratios(&self) -> &BTreeMap<WorkspaceKey, f32> {
        &self.workspace_master_ratios
    }

    #[must_use]
    pub fn master_ratio(&self) -> f32 {
        self.workspace_master_ratio_for_key(self.focused_workspace_key())
    }

    pub(crate) fn set_workspace_master_ratio_for_key(&mut self, key: WorkspaceKey, ratio: f32) {
        if !ratio.is_finite() {
            return;
        }
        let clamped = ratio.clamp(MIN_MASTER_RATIO, MAX_MASTER_RATIO);
        if (clamped - DEFAULT_MASTER_RATIO).abs() <= f32::EPSILON {
            self.workspace_master_ratios.remove(&key);
        } else {
            self.workspace_master_ratios.insert(key, clamped);
        }
    }

    pub(crate) fn clamp_master_ratio_for_size_hints(&self, req: MasterRatioClamp) -> f32 {
        let key = req.key;
        let cur_ratio = req.current;
        let target_ratio = req.target;
        let tiled = self.tiled_windows_on_key(key);
        let Some((&master, stack)) = tiled.split_first() else {
            return target_ratio.clamp(MIN_MASTER_RATIO, MAX_MASTER_RATIO);
        };
        if stack.is_empty() {
            return target_ratio.clamp(MIN_MASTER_RATIO, MAX_MASTER_RATIO);
        }

        let (out_size, out_top_inset) = self.output_metrics(key.output);
        let usable_w = (out_size.width - self.outer_gap * 2).max(1);
        let usable_h = (out_size.height - out_top_inset - self.outer_gap * 2).max(1);
        let layout_id = self.workspace_layout_id_for_key(key);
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

    fn tiled_windows_on_key(&self, key: WorkspaceKey) -> Vec<&WindowState> {
        self.order
            .iter()
            .filter_map(|id| self.windows.get(id))
            .filter(|w| !w.is_hidden() && w.workspace_key() == key && !w.floating)
            .collect()
    }
}
