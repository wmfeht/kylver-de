// SPDX-License-Identifier: MIT

//! Multi-output topology, monitor identity, zero-output limbo, and output geometry helpers on
//! [`CompositorState`].

use std::collections::BTreeMap;

use kylver_tokens::{MonitorIdentity, MonitorKey, WorkspaceSwitchingMode};

use crate::geometry::{Rect, Size, WindowId};
use crate::monitor_identity::resolve_monitor_keys;
use crate::output::{OutputCoreState, OutputId, ReturnHomeBookmark, WorkspaceKey};
use crate::overview::StashRestorePlan;

use super::CompositorState;

impl CompositorState {
    pub(crate) fn sync_focused_output_cache(&mut self) {
        if let Some(out) = self.outputs.get(&self.focused_output) {
            self.output_size = out.logical_size();
            self.top_inset = out.insets.top.max(0);
            self.active_workspace = out.active_workspace.max(1);
            self.prev_workspace = out.prev_workspace.max(1);
        }
    }

    pub(crate) fn refresh_monitor_keys(&mut self) {
        let mut ids = Vec::with_capacity(self.outputs.len());
        let mut identities = Vec::with_capacity(self.outputs.len());
        for (&id, out) in &self.outputs {
            let ident = self
                .output_identities
                .get(&id)
                .cloned()
                .unwrap_or_else(|| MonitorIdentity::connector_only(&out.name));
            ids.push(id);
            identities.push(ident);
        }
        let keys = resolve_monitor_keys(&identities);
        self.output_monitor_keys.clear();
        for (id, key) in ids.into_iter().zip(keys) {
            self.output_monitor_keys.insert(id, key);
        }
    }

    #[must_use]
    pub const fn outputs(&self) -> &BTreeMap<OutputId, OutputCoreState> {
        &self.outputs
    }

    #[must_use]
    pub fn output(&self, id: OutputId) -> Option<&OutputCoreState> {
        self.outputs.get(&id)
    }

    #[must_use]
    pub const fn focused_output(&self) -> OutputId {
        self.focused_output
    }

    #[must_use]
    pub fn focused_output_state(&self) -> Option<&OutputCoreState> {
        self.outputs.get(&self.focused_output)
    }

    #[must_use]
    pub const fn focused_workspace_key(&self) -> WorkspaceKey {
        WorkspaceKey::new(self.focused_output, self.active_workspace)
    }

    #[must_use]
    pub const fn is_zero_output_limbo(&self) -> bool {
        self.zero_output_limbo
    }

    #[must_use]
    pub const fn workspace_switching(&self) -> WorkspaceSwitchingMode {
        self.workspace_switching
    }

    #[must_use]
    pub fn output_identity(&self, id: OutputId) -> Option<&MonitorIdentity> {
        self.output_identities.get(&id)
    }

    #[must_use]
    pub fn monitor_key_for_output(&self, id: OutputId) -> Option<&MonitorKey> {
        self.output_monitor_keys.get(&id)
    }

    #[must_use]
    pub fn return_home_bookmark(&self, id: WindowId) -> Option<&ReturnHomeBookmark> {
        self.return_home_bookmarks.get(&id)
    }

    #[must_use]
    pub const fn return_home_bookmarks(&self) -> &BTreeMap<WindowId, ReturnHomeBookmark> {
        &self.return_home_bookmarks
    }

    #[must_use]
    pub fn output_at(&self, px: f32, py: f32) -> Option<OutputId> {
        self.outputs
            .values()
            .find(|out| out.is_independent() && out.logical_rect.contains(px, py))
            .map(|out| out.id)
    }

    #[must_use]
    pub fn workspace_output(&self, _workspace: u32) -> OutputId {
        self.focused_output
    }

    #[must_use]
    pub fn output_displaying_workspace(&self, workspace: u32) -> Option<OutputId> {
        self.outputs
            .get(&self.focused_output)
            .filter(|out| out.is_independent() && out.active_workspace == workspace)
            .map(|out| out.id)
            .or_else(|| {
                self.outputs
                    .values()
                    .find(|out| out.is_independent() && out.active_workspace == workspace)
                    .map(|out| out.id)
            })
    }

    #[must_use]
    pub fn is_workspace_key_visible(&self, key: WorkspaceKey) -> bool {
        if self.outputs.is_empty() {
            return key.output == self.focused_output && key.index == self.active_workspace;
        }
        self.outputs
            .get(&key.output)
            .is_some_and(|out| out.is_independent() && out.active_workspace == key.index)
    }

    #[must_use]
    pub fn is_workspace_visible(&self, workspace: u32) -> bool {
        self.is_workspace_key_visible(WorkspaceKey::new(self.focused_output, workspace))
    }

    #[must_use]
    pub fn is_window_visible(&self, id: WindowId) -> bool {
        self.windows
            .get(&id)
            .is_some_and(|w| !w.stashed && self.is_workspace_key_visible(w.workspace_key()))
    }

    #[must_use]
    pub fn output_for_window(&self, id: WindowId) -> Option<OutputId> {
        self.windows.get(&id).map(|w| w.output)
    }

    #[must_use]
    pub fn active_workspace_keys(&self) -> Vec<WorkspaceKey> {
        self.outputs
            .values()
            .filter(|out| out.is_independent())
            .map(|out| WorkspaceKey::new(out.id, out.active_workspace))
            .collect()
    }

    #[must_use]
    pub fn active_workspaces(&self) -> Vec<u32> {
        self.outputs
            .values()
            .filter(|out| out.is_independent())
            .map(|out| out.active_workspace)
            .collect()
    }

    #[must_use]
    pub fn independent_output_ids_ordered(&self) -> Vec<OutputId> {
        let mut outs: Vec<&OutputCoreState> = self
            .outputs
            .values()
            .filter(|out| out.is_independent())
            .collect();
        outs.sort_by(|a, b| {
            let ax = a.logical_rect.x.round() as i32;
            let ay = a.logical_rect.y.round() as i32;
            let bx = b.logical_rect.x.round() as i32;
            let by = b.logical_rect.y.round() as i32;
            (ax, ay, a.name.as_str(), a.id).cmp(&(bx, by, b.name.as_str(), b.id))
        });
        outs.into_iter().map(|out| out.id).collect()
    }

    #[must_use]
    pub fn output_layout_origin_for_output(&self, output: OutputId) -> (f32, f32) {
        self.outputs.get(&output).map_or((0.0, 0.0), |out| {
            let insets = out.insets.clamped();
            (out.logical_rect.x + insets.left as f32, out.logical_rect.y)
        })
    }

    #[must_use]
    pub fn output_layout_origin(&self, _workspace: u32) -> (f32, f32) {
        self.output_layout_origin_for_output(self.focused_output)
    }

    #[must_use]
    pub(crate) fn output_metrics(&self, output: OutputId) -> (Size, i32) {
        self.outputs
            .get(&output)
            .map_or((self.output_size, self.top_inset), |out| {
                let insets = out.insets.clamped();
                let logical = out.logical_size();
                (
                    Size::new(
                        (logical.width - insets.left - insets.right).max(1),
                        (logical.height - insets.bottom).max(1),
                    ),
                    insets.top,
                )
            })
    }

    #[must_use]
    pub fn usable_rect_for_output(&self, output: OutputId) -> Rect {
        self.outputs.get(&output).map_or_else(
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

    #[must_use]
    pub(crate) fn usable_rect_for_key(&self, key: WorkspaceKey) -> Rect {
        self.usable_rect_for_output(key.output)
    }

    #[must_use]
    pub fn usable_rect_for_workspace(&self, workspace: u32) -> Rect {
        self.usable_rect_for_output(self.workspace_output(workspace))
    }

    #[must_use]
    pub const fn output_size(&self) -> Size {
        self.output_size
    }

    #[must_use]
    pub const fn top_inset(&self) -> i32 {
        self.top_inset
    }

    #[must_use]
    pub const fn active_workspace(&self) -> u32 {
        self.active_workspace
    }

    #[must_use]
    pub fn active_workspace_on(&self, output: OutputId) -> u32 {
        self.outputs
            .get(&output)
            .map_or(self.active_workspace, |o| o.active_workspace.max(1))
    }

    #[must_use]
    pub const fn prev_workspace(&self) -> u32 {
        self.prev_workspace
    }

    #[must_use]
    pub fn has_active_fullscreen(&self) -> bool {
        self.has_fullscreen_on_key(self.focused_workspace_key())
    }

    #[must_use]
    pub fn has_fullscreen_on_output(&self, output: OutputId) -> bool {
        let Some(out) = self.outputs.get(&output) else {
            return false;
        };
        if !out.is_independent() {
            return false;
        }
        self.has_fullscreen_on_key(WorkspaceKey::new(output, out.active_workspace))
    }

    fn has_fullscreen_on_key(&self, key: WorkspaceKey) -> bool {
        self.windows
            .values()
            .any(|w| !w.stashed && w.workspace_key() == key && w.fullscreen)
    }

    pub(crate) fn fallback_independent_output(&self, excluding: OutputId) -> Option<OutputId> {
        self.outputs
            .values()
            .find(|out| out.id != excluding && out.is_independent())
            .map(|out| out.id)
    }

    pub(crate) fn fallback_monitor_key(&self, id: OutputId, name: &str) -> MonitorKey {
        self.output_monitor_keys
            .get(&id)
            .cloned()
            .unwrap_or_else(|| MonitorKey::ConnectorName(name.trim().to_owned()))
    }

    pub(crate) fn resolve_live_independent_output(&self, preferred: OutputId) -> Option<OutputId> {
        self.outputs
            .get(&preferred)
            .filter(|o| o.is_independent())
            .or_else(|| {
                self.outputs
                    .get(&self.focused_output)
                    .filter(|o| o.is_independent())
            })
            .or_else(|| self.outputs.values().find(|o| o.is_independent()))
            .map(|o| o.id)
    }

    fn resolve_here_target(&self) -> Option<(WorkspaceKey, Option<String>)> {
        let (out_id, ws) = if self.overview.active {
            (
                self.overview.origin_output,
                self.overview.origin_workspace.max(1),
            )
        } else {
            (self.focused_output, self.active_workspace.max(1))
        };
        let resolved_id = self.resolve_live_independent_output(out_id)?;
        let resolved = self.outputs.get(&resolved_id)?;
        Some((
            WorkspaceKey::new(resolved.id, ws),
            Some(resolved.name.clone()),
        ))
    }

    #[must_use]
    pub fn stash_restore_plan(&self, id: WindowId) -> Option<StashRestorePlan> {
        let win = self.windows.get(&id).filter(|w| w.stashed)?;
        let source_workspace = win.stash_origin_workspace.unwrap_or(win.workspace).max(1);
        let stored_out = win.stash_origin_output.unwrap_or(win.output);
        let live_origin = self.outputs.get(&stored_out).filter(|o| o.is_independent());
        let source_output_missing = win.stash_origin_output_missing || live_origin.is_none();
        let source_output_name = if source_output_missing {
            win.stash_origin_output_name
                .clone()
                .or_else(|| self.outputs.get(&stored_out).map(|o| o.name.clone()))
        } else {
            live_origin
                .map(|o| o.name.clone())
                .or_else(|| win.stash_origin_output_name.clone())
        };
        let here = self.resolve_here_target();
        let origin_target = if !source_output_missing {
            live_origin.map(|o| {
                (
                    WorkspaceKey::new(o.id, source_workspace),
                    Some(o.name.clone()),
                )
            })
        } else {
            live_origin
                .or_else(|| self.outputs.values().find(|o| o.is_independent()))
                .map(|o| {
                    (
                        WorkspaceKey::new(o.id, source_workspace),
                        Some(o.name.clone()),
                    )
                })
        };
        let independent_count = self.outputs.values().filter(|o| o.is_independent()).count();
        let show_output_names = independent_count > 1 || source_output_missing;
        Some(StashRestorePlan {
            source_output_name,
            source_workspace,
            source_output_missing,
            origin_target_key: origin_target.as_ref().map(|(k, _)| *k),
            origin_target_output_name: origin_target.and_then(|(_, n)| n),
            here_target_key: here.as_ref().map(|(k, _)| *k),
            here_target_output_name: here.and_then(|(_, n)| n),
            show_output_names,
        })
    }
}
