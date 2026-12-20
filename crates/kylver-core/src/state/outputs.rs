// SPDX-License-Identifier: MIT

//! Multi-output topology, workspace-to-output ownership, and output geometry helpers on
//! [`CompositorState`].

use std::collections::BTreeMap;

use crate::geometry::{Rect, Size, WindowId};
use crate::output::{OutputCoreState, OutputId};

use super::CompositorState;

impl CompositorState {
    /// Synchronizes cached focused-output accessors (`output_size`, `top_inset`,
    /// `active_workspace`, `prev_workspace`) from `self.outputs[&self.focused_output]`.
    pub(crate) fn sync_focused_output_cache(&mut self) {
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

    /// Returns the output-local logical dimensions (with left/right/bottom insets subtracted) and
    /// top inset for `workspace`.
    #[must_use]
    pub(crate) fn workspace_output_metrics(&self, workspace: u32) -> (Size, i32) {
        self.outputs.get(&self.workspace_output(workspace)).map_or(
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
        )
    }

    /// Returns the global logical usable workspace rectangle on the output owning `workspace`.
    #[must_use]
    pub(crate) fn usable_rect_for_workspace(&self, workspace: u32) -> Rect {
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

    /// Returns `true` if any window on the focused output's active workspace is currently
    /// fullscreen.
    #[must_use]
    pub fn has_active_fullscreen(&self) -> bool {
        self.has_fullscreen_on_workspace(self.active_workspace)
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
        self.has_fullscreen_on_workspace(out.active_workspace)
    }

    fn has_fullscreen_on_workspace(&self, workspace: u32) -> bool {
        self.windows
            .values()
            .any(|w| !w.stashed && w.workspace == workspace && w.fullscreen)
    }

    fn is_workspace_active_elsewhere(
        &self,
        workspace: u32,
        excluding_output: Option<OutputId>,
    ) -> bool {
        self.outputs.values().any(|out| {
            Some(out.id) != excluding_output
                && out.is_independent()
                && out.active_workspace == workspace
        })
    }

    pub(crate) fn allocate_unused_workspace(&self, excluding_output: Option<OutputId>) -> u32 {
        let mut candidate = 1_u32;
        while candidate < u32::MAX {
            let owned_elsewhere = self
                .workspace_output
                .get(&candidate)
                .is_some_and(|&owner| Some(owner) != excluding_output);
            if !owned_elsewhere && !self.is_workspace_active_elsewhere(candidate, excluding_output)
            {
                return candidate;
            }
            candidate = candidate.saturating_add(1);
        }
        let mut fallback = 1_u32;
        while self.is_workspace_active_elsewhere(fallback, excluding_output) {
            fallback = fallback.saturating_add(1);
        }
        fallback
    }

    pub(crate) fn fallback_independent_output(&self, excluding: OutputId) -> Option<OutputId> {
        self.outputs
            .values()
            .find(|out| out.id != excluding && out.is_independent())
            .map(|out| out.id)
    }
}
