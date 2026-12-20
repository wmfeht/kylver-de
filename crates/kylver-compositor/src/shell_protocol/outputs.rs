// SPDX-License-Identifier: MIT

//! Per-output insets, configuration and membership of pinned and floating panels.

use std::time::Instant;

use kylver_core::{OutputId, OutputInsets};
use kylver_gpu::PanelId;
use kylver_protocol::wayland::server::kylver_shell_manager_v1::Edge;
use smithay::{output::Output, reexports::wayland_server::Resource};

use super::{ShellPanelRecord, ShellProtocolState};

pub(super) struct PanelOutput<'a> {
    width: u32,
    height: u32,
    scale_120: u32,
    name: &'a str,
}

impl<'a> PanelOutput<'a> {
    pub(super) fn new(width: u32, height: u32, scale_120: u32, name: &'a str) -> Self {
        Self {
            width,
            height,
            scale_120: scale_120.max(60),
            name,
        }
    }

    pub(super) fn configure(&self, panel: &mut ShellPanelRecord) {
        panel.output_name = Some(self.name.to_owned());
        panel.scale_120 = self.scale_120;
        if panel.resource.is_alive() {
            panel.resource.configure(
                self.width,
                self.height,
                self.scale_120,
                self.name.to_owned(),
            );
        }
    }
}

impl ShellProtocolState {
    /// Computes the top-edge exclusive zone thickness across all currently visible panels.
    #[must_use]
    pub fn top_exclusive_inset(&self) -> i32 {
        self.panels
            .values()
            .filter(|panel| panel.visible && panel.exclusive_edge == Edge::Top)
            .map(|panel| panel.exclusive_size.max(0))
            .max()
            .unwrap_or(0)
    }

    /// Computes the per-edge exclusive zone [`OutputInsets`] contributed by visible panels bound
    /// to `output_id` (plus unpinned panels without a transient override when
    /// `output_id == focused_output`).
    #[must_use]
    pub fn exclusive_insets_for_output(
        &self,
        output_id: OutputId,
        focused_output: OutputId,
    ) -> OutputInsets {
        let mut top = 0_i32;
        let mut bottom = 0_i32;
        let mut left = 0_i32;
        let mut right = 0_i32;

        for panel in self.panels.values() {
            if !panel.visible {
                continue;
            }
            let effective_output = panel.effective_output_id().unwrap_or(focused_output);
            if effective_output != output_id {
                continue;
            }
            let size = panel.exclusive_size.max(0);
            match panel.exclusive_edge {
                Edge::Top => top = top.max(size),
                Edge::Bottom => bottom = bottom.max(size),
                Edge::Left => left = left.max(size),
                Edge::Right => right = right.max(size),
                _ => {}
            }
        }

        OutputInsets::new(top, bottom, left, right)
    }

    /// Closes and removes all panels explicitly pinned to `output_id` (emitting
    /// `kylver_shell_panel_v1.closed` for every live panel resource), returning the removed
    /// [`PanelId`]s. Unpinned panels (`output_id == None`, including transiently pinned overlays)
    /// are left untouched so callers can close/re-anchor them cleanly.
    pub fn close_panels_for_output(&mut self, output_id: OutputId) -> Vec<PanelId> {
        let doomed: Vec<PanelId> = self
            .panels
            .iter()
            .filter_map(|(&id, panel)| (panel.output_id == Some(output_id)).then_some(id))
            .collect();
        for &id in &doomed {
            if let Some(panel) = self.panels.remove(&id) {
                if panel.resource.is_alive() {
                    panel.resource.closed();
                }
                self.removed_panel_ids.push(id);
            }
        }
        doomed
    }

    pub(super) fn reanchor_panels(
        &mut self,
        target_output: &Output,
        output: PanelOutput<'_>,
        all_outputs: &[&Output],
        now: Instant,
    ) {
        for panel in self.panels.values_mut() {
            if panel.output_id.is_some() {
                continue;
            }
            if panel.pinned_output_override.is_some() {
                if panel.visible {
                    continue;
                }
                if panel.pinned_open_deadline.is_some_and(|d| now < d) {
                    continue;
                }
                panel.pinned_output_override = None;
                panel.pinned_open_deadline = None;
            }
            reanchor(panel, target_output, all_outputs);
            output.configure(panel);
        }
    }
}

fn reanchor(panel: &ShellPanelRecord, target_output: &Output, all_outputs: &[&Output]) {
    for &out in all_outputs {
        if out != target_output {
            out.leave(&panel.surface);
        }
    }
    target_output.enter(&panel.surface);
}
