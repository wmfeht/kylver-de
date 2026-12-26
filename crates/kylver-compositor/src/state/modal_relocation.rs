// SPDX-License-Identifier: MIT

//! Initial workspace routing and pending maximized-state restoration for modal dialogs.

use kylver_core::{Action, OutputId, WindowId, WorkspaceKey};

use super::{KylverState, PendingToplevelPlacement};

struct RelocateWorkspaceSpec<'a> {
    to_move: Vec<WindowId>,
    parent_output: Option<OutputId>,
    parent_ws: u32,
    win_key: WorkspaceKey,
    focused_entry: Option<&'a PendingToplevelPlacement>,
}

impl KylverState {
    fn collect_unmapped_descendants_on_workspace(
        &self,
        root_id: WindowId,
        win_key: WorkspaceKey,
    ) -> Vec<WindowId> {
        let mut to_move = vec![root_id];
        let mut scan_idx = 0usize;
        while scan_idx < to_move.len() {
            let parent_cursor = to_move[scan_idx];
            scan_idx += 1;
            let mut children: Vec<WindowId> = self
                .pending_toplevel_placement
                .keys()
                .copied()
                .filter(|&cand| {
                    !to_move.contains(&cand)
                        && self.window_is_on_workspace_key(cand, win_key)
                        && self.modal_parent_window(cand) == Some(parent_cursor)
                })
                .collect();
            children.sort_unstable();
            to_move.extend(children);
        }
        to_move
    }

    fn filter_restorable_on_workspace(
        &self,
        ids: &[WindowId],
        to_move: &[WindowId],
        win_key: WorkspaceKey,
    ) -> Vec<WindowId> {
        ids.iter()
            .copied()
            .filter(|&wid| !to_move.contains(&wid) && self.window_is_on_workspace_key(wid, win_key))
            .collect()
    }

    fn filter_restorable_single(
        &self,
        candidate: Option<WindowId>,
        to_move: &[WindowId],
        win_key: WorkspaceKey,
    ) -> Option<WindowId> {
        candidate
            .filter(|&wid| !to_move.contains(&wid) && self.window_is_on_workspace_key(wid, win_key))
    }

    fn build_relocate_action(&self, spec: RelocateWorkspaceSpec<'_>) -> (Action, Option<WindowId>) {
        let prev = spec.focused_entry.and_then(|entry| {
            self.resolve_pending_prev_focus(spec.win_key.index, entry.prev_focus)
        });
        let restore_focus = self.filter_restorable_single(prev, &spec.to_move, spec.win_key);
        let restore_fullscreen = spec
            .focused_entry
            .map(|e| {
                self.filter_restorable_on_workspace(
                    &e.exited_fullscreen,
                    &spec.to_move,
                    spec.win_key,
                )
            })
            .unwrap_or_default();
        let restore_last_fullscreen_focus = self.filter_restorable_single(
            spec.focused_entry
                .and_then(|e| e.prev_last_fullscreen_focus),
            &spec.to_move,
            spec.win_key,
        );
        let restore_maximized = spec
            .focused_entry
            .map(|e| {
                self.filter_restorable_on_workspace(
                    &e.exited_maximized,
                    &spec.to_move,
                    spec.win_key,
                )
            })
            .unwrap_or_default();
        let restore_last_maximized_focus = self.filter_restorable_single(
            spec.focused_entry.and_then(|e| e.prev_last_maximized_focus),
            &spec.to_move,
            spec.win_key,
        );
        let action = Action::RelocateWindowToWorkspace {
            windows: spec.to_move,
            output: spec.parent_output,
            workspace: spec.parent_ws,
            restore_focus,
            restore_fullscreen: restore_fullscreen.into_boxed_slice(),
            restore_last_fullscreen_focus,
            restore_maximized: restore_maximized.into_boxed_slice(),
            restore_last_maximized_focus,
        };
        (action, restore_focus)
    }

    fn reset_single_relocated_placement_entry(&mut self, wid: WindowId, parent_ws: u32) {
        let Some(entry) = self.pending_toplevel_placement.get_mut(&wid) else {
            return;
        };
        entry.initial_workspace = parent_ws;
        entry.prev_focus = None;
        entry.exited_fullscreen.clear();
        entry.prev_last_fullscreen_focus = None;
        entry.exited_maximized.clear();
        entry.prev_last_maximized_focus = None;
    }

    fn reset_relocated_placement_entries(
        &mut self,
        to_move: &[WindowId],
        parent_ws: u32,
        restore_focus: Option<WindowId>,
    ) {
        for &wid in to_move {
            self.reset_single_relocated_placement_entry(wid, parent_ws);
        }
        for entry in self
            .pending_toplevel_placement
            .values_mut()
            .filter(|e| e.prev_focus.is_some_and(|fid| to_move.contains(&fid)))
        {
            entry.prev_focus = restore_focus;
        }
    }

    pub(super) fn relocate_unmapped_child_to_parent_workspace(&mut self, id: WindowId) -> bool {
        let Some((parent_out, parent_ws)) = self
            .modal_parent_window(id)
            .and_then(|pid| self.core.window(pid))
            .map(|w| (w.output, w.workspace))
        else {
            return false;
        };
        self.relocate_unmapped_window_to_target(id, Some(parent_out), parent_ws)
    }

    /// Route a launch or rescued dialog without treating initial placement as a user move.
    pub(super) fn route_window_to_workspace_key(&mut self, id: WindowId, target_key: WorkspaceKey) {
        if self.relocate_unmapped_window_to_target(id, Some(target_key.output), target_key.index) {
            return;
        }
        if !self.window_is_on_workspace_key(id, target_key) {
            self.dispatch(Action::RelocateWindowToWorkspace {
                windows: vec![id],
                output: Some(target_key.output),
                workspace: target_key.index,
                restore_focus: None,
                restore_fullscreen: Box::new([]),
                restore_last_fullscreen_focus: None,
                restore_maximized: Box::new([]),
                restore_last_maximized_focus: None,
            });
        }
        self.finish_child_placement(id, false);
    }

    fn relocate_unmapped_window_to_target(
        &mut self,
        id: WindowId,
        parent_output: Option<OutputId>,
        parent_ws: u32,
    ) -> bool {
        if !self.pending_toplevel_placement.contains_key(&id) {
            return false;
        }
        let Some((win_out, win_ws)) = self.core.window(id).map(|w| (w.output, w.workspace)) else {
            return false;
        };
        let target_out = parent_output.unwrap_or(win_out);
        if win_out == target_out && win_ws == parent_ws {
            return false;
        }

        let win_key = WorkspaceKey::new(win_out, win_ws);
        let to_move = self.collect_unmapped_descendants_on_workspace(id, win_key);
        let focused_entry = self
            .core
            .focused_window()
            .filter(|fid| to_move.contains(fid))
            .and_then(|fid| self.pending_toplevel_placement.get(&fid))
            .filter(|entry| entry.initial_workspace == win_ws)
            .cloned();

        let (action, restore_focus) = self.build_relocate_action(RelocateWorkspaceSpec {
            to_move: to_move.clone(),
            parent_output,
            parent_ws,
            win_key,
            focused_entry: focused_entry.as_ref(),
        });
        self.dispatch(action);
        self.reset_relocated_placement_entries(&to_move, parent_ws, restore_focus);

        for &wid in &to_move {
            self.finish_child_placement(wid, false);
        }
        true
    }

    fn try_restore_maximized_window(
        &mut self,
        mid: WindowId,
        excluded: WindowId,
        key: WorkspaceKey,
    ) -> bool {
        if mid == excluded {
            return false;
        }
        let needs_restore = self
            .core
            .window(mid)
            .is_some_and(|w| w.output == key.output && w.workspace == key.index && !w.maximized);
        if !needs_restore {
            return false;
        }
        self.dispatch(Action::SetMaximized {
            id: mid,
            maximized: true,
        });
        true
    }

    pub(super) fn restore_pending_maximized_for_modal(&mut self, id: WindowId) -> bool {
        let Some(win_key) = self
            .core
            .window(id)
            .map(|w| WorkspaceKey::new(w.output, w.workspace))
        else {
            return false;
        };
        let Some((exited_maximized, prev_last_maximized_focus)) = self
            .pending_toplevel_placement
            .get_mut(&id)
            .filter(|entry| {
                entry.initial_workspace == win_key.index && !entry.exited_maximized.is_empty()
            })
            .map(|entry| {
                (
                    std::mem::take(&mut entry.exited_maximized),
                    entry.prev_last_maximized_focus.take(),
                )
            })
        else {
            return false;
        };

        let mut restored_any = false;
        for &mid in &exited_maximized {
            if Some(mid) != prev_last_maximized_focus
                && self.try_restore_maximized_window(mid, id, win_key)
            {
                restored_any = true;
            }
        }
        let restore_last = prev_last_maximized_focus.filter(|lmf| exited_maximized.contains(lmf));
        if let Some(lmf) = restore_last {
            restored_any |= self.try_restore_maximized_window(lmf, id, win_key);
        }
        restored_any
    }
}
