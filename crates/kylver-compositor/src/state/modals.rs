// SPDX-License-Identifier: MIT

//! Acyclic `xdg_dialog_v1` modal parent DAG resolution, modal z-order boosting, and modal
//! presentation/focus restoration on [`KylverState`].

use std::time::Instant;

use kylver_core::{
    Action, Rect, WindowId, WindowSizeHints, WorkspaceKey, rules::centered_floating_rect,
};
use smithay::{
    reexports::wayland_server::Resource, utils::Serial, wayland::shell::xdg::ToplevelSurface,
};

use crate::xwayland::ManagedWindow;

use super::{
    KylverState, MAX_MODAL_CHAIN_DEPTH,
    placement::{DialogSizeSpec, compute_dialog_desired_size},
    raw_wayland_size_hints,
};

pub(super) struct ModalFocusCheck {
    pub(super) id: WindowId,
    pub(super) win_key: WorkspaceKey,
    pub(super) same_ws_parent: Option<WindowId>,
    pub(super) focused: Option<WindowId>,
    pub(super) was_focused_before_restore: bool,
}

fn check_cycle_edge(
    path: &[WindowId],
    next: WindowId,
    window_id: WindowId,
    parent_id: WindowId,
) -> Option<Option<WindowId>> {
    let cycle_start = path.iter().position(|&seen| seen == next)?;
    if cycle_start == 0 && path.iter().copied().min() == Some(window_id) {
        return Some(None);
    }
    Some(Some(parent_id))
}

/// Resolves `window_id`'s immediate parent from `raw_parent` while breaking any directed cycle
/// deterministically (dropping the unique outgoing edge from the lowest [`WindowId`] in the
/// cycle) so the resulting modal-parent graph is strictly a DAG.
pub(super) fn resolve_acyclic_modal_parent(
    window_id: WindowId,
    raw_parent: impl Fn(WindowId) -> Option<WindowId>,
) -> Option<WindowId> {
    let parent_id = raw_parent(window_id)?;
    let mut path = [WindowId(0); MAX_MODAL_CHAIN_DEPTH];
    path[0] = window_id;
    path[1] = parent_id;
    let mut len = 2usize;
    let mut cursor = parent_id;

    while let Some(next) = raw_parent(cursor) {
        if let Some(resolved) = check_cycle_edge(&path[..len], next, window_id, parent_id) {
            return resolved;
        }
        if len >= MAX_MODAL_CHAIN_DEPTH {
            return None;
        }
        path[len] = next;
        len += 1;
        cursor = next;
    }

    Some(parent_id)
}

impl KylverState {
    pub(super) fn window_is_on_workspace(&self, id: WindowId, ws: u32) -> bool {
        self.core.window(id).is_some_and(|w| w.workspace == ws)
    }

    pub(super) fn window_is_on_workspace_key(
        &self,
        id: WindowId,
        key: kylver_core::WorkspaceKey,
    ) -> bool {
        self.core
            .window(id)
            .is_some_and(|w| w.output == key.output && w.workspace == key.index)
    }

    fn live_modal_parent(&self, window_id: WindowId, parent_id: WindowId) -> Option<WindowId> {
        (parent_id != window_id && self.core.window(parent_id).is_some()).then_some(parent_id)
    }

    fn headless_modal_parent(&self, window_id: WindowId) -> Option<WindowId> {
        self.headless_mode
            .then(|| self.headless_modal_parents.get(&window_id).copied())
            .flatten()
    }

    fn raw_modal_parent_window(&self, window_id: WindowId) -> Option<WindowId> {
        let ManagedWindow::Wayland(toplevel) = self.windows.get(&window_id)? else {
            return None;
        };
        let parent_id = match toplevel.parent() {
            Some(parent_surface) => *self.surface_to_window.get(&parent_surface.id())?,
            None => self.headless_modal_parent(window_id)?,
        };
        self.live_modal_parent(window_id, parent_id)
    }

    /// Returns the immediate managed parent [`WindowId`] of a Wayland `xdg_toplevel` window, if
    /// `xdg_toplevel::set_parent` points to a distinct live managed window.
    ///
    /// Cycles in `xdg_toplevel::set_parent` (e.g. `A <-> B`) are broken deterministically by
    /// ignoring the outgoing edge from the lowest [`WindowId`] in the cycle so the effective
    /// modal-parent relation is strictly a DAG.
    #[must_use]
    pub fn modal_parent_window(&self, window_id: WindowId) -> Option<WindowId> {
        resolve_acyclic_modal_parent(window_id, |id| self.raw_modal_parent_window(id))
    }

    fn highest_z_direct_modal_child(
        &self,
        parent: WindowId,
        parent_key: WorkspaceKey,
        visited: &[WindowId],
    ) -> Option<WindowId> {
        let mut next_child: Option<(i32, WindowId)> = None;
        for &candidate in &self.modal_windows {
            if visited.contains(&candidate) || self.modal_parent_window(candidate) != Some(parent) {
                continue;
            }
            let Some(win) = self.core.window(candidate) else {
                continue;
            };
            if win.workspace_key() != parent_key {
                continue;
            }
            let z = self
                .visual_pose(candidate)
                .map_or(win.desired_pose.z_index, |pose| pose.z_index);
            if next_child.is_none_or(|cur| (z, candidate) > cur) {
                next_child = Some((z, candidate));
            }
        }
        next_child.map(|(_, id)| id)
    }

    /// Resolves the topmost active mapped `xdg_dialog_v1` modal descendant of `window_id` on the
    /// same workspace (walking transitive modal chains with bounded depth and cycle protection).
    ///
    /// Returns `None` if `window_id` has no active modal children on its workspace.
    #[must_use]
    pub fn topmost_modal_descendant(&self, window_id: WindowId) -> Option<WindowId> {
        if self.modal_windows.is_empty() {
            return None;
        }
        let parent_key = self.core.window(window_id)?.workspace_key();
        let mut visited = [WindowId(0); MAX_MODAL_CHAIN_DEPTH];
        visited[0] = window_id;

        let mut current = window_id;
        let mut deepest: Option<WindowId> = None;

        for visited_len in 1..=MAX_MODAL_CHAIN_DEPTH {
            let Some(child_id) =
                self.highest_z_direct_modal_child(current, parent_key, &visited[..visited_len])
            else {
                break;
            };
            deepest = Some(child_id);
            if visited_len >= MAX_MODAL_CHAIN_DEPTH {
                break;
            }
            visited[visited_len] = child_id;
            current = child_id;
        }

        deepest
    }

    /// Returns `true` when `window_id` currently has at least one active mapped modal child on
    /// the same workspace (used for parent dim scrims and focus interception).
    #[must_use]
    pub fn has_active_modal_child(&self, window_id: WindowId) -> bool {
        self.topmost_modal_descendant(window_id).is_some()
    }

    fn next_same_workspace_modal_ancestor(
        &self,
        cursor: WindowId,
        win_key: WorkspaceKey,
        chain: &[(WindowId, i32)],
    ) -> Option<(WindowId, i32)> {
        let parent_id = self.modal_parent_window(cursor)?;
        if chain.iter().any(|&(seen, _)| seen == parent_id) {
            return None;
        }
        let parent_win = self.core.window(parent_id)?;
        if parent_win.workspace_key() != win_key {
            return None;
        }
        let parent_z = self
            .reconciler
            .visual_pose_ref(parent_id)
            .map_or(parent_win.desired_pose.z_index, |(pose, _, _)| pose.z_index);
        Some((parent_id, parent_z))
    }

    pub(crate) fn is_elevated_dialog(&self, win_id: WindowId) -> bool {
        self.modal_windows.contains(&win_id)
            || self.has_cross_client_parent(win_id)
            || (self.has_xdg_dialog_role(win_id) && self.modal_parent_window(win_id).is_some())
    }

    pub(crate) fn has_elevated_dialogs(&self) -> bool {
        !self.modal_windows.is_empty() || self.core.has_dialog_parents()
    }

    /// Computes the effective stacking `z_index` for `win_id`, guaranteeing that every active
    /// `xdg_dialog_v1` modal or non-modal dialog stacks strictly above its parent (including
    /// fullscreen or floating parents and transitive chains) with zero heap allocation and cycle
    /// safety.
    #[must_use]
    pub(crate) fn effective_modal_z_index(&self, win_id: WindowId, base_z: i32) -> i32 {
        if !self.is_elevated_dialog(win_id) {
            return base_z;
        }
        let Some(win_key) = self.core.window(win_id).map(|w| w.workspace_key()) else {
            return base_z;
        };

        let mut chain = [(win_id, base_z); MAX_MODAL_CHAIN_DEPTH];
        let mut len = 1usize;
        let mut cursor = win_id;

        while len < MAX_MODAL_CHAIN_DEPTH {
            let Some((parent_id, parent_z)) =
                self.next_same_workspace_modal_ancestor(cursor, win_key, &chain[..len])
            else {
                break;
            };
            chain[len] = (parent_id, parent_z);
            len += 1;
            cursor = parent_id;
            if !self.is_elevated_dialog(parent_id) {
                break;
            }
        }

        let mut effective = chain[len - 1].1;
        for idx in (0..len - 1).rev() {
            effective = chain[idx].1.max(effective.saturating_add(1));
        }
        effective
    }

    /// Mirrors the current acyclic modal and non-modal dialog parent graphs into
    /// `kylver_core::CompositorState` so fullscreen focus rules preserve a fullscreen ancestor
    /// while its dialog child is focused, without enabling modal scrim or focus trapping.
    pub(crate) fn sync_core_modal_parents(&mut self) {
        let mut modal_links = Vec::new();
        let mut dialog_links = Vec::new();
        for &win_id in self.windows.keys() {
            let Some(parent_id) = self.modal_parent_window(win_id) else {
                continue;
            };
            if self.modal_windows.contains(&win_id) {
                modal_links.push((win_id, parent_id));
            } else if self.is_elevated_dialog(win_id) {
                dialog_links.push((win_id, parent_id));
            }
        }
        self.core.clear_modal_parents();
        for (modal_id, parent_id) in modal_links {
            self.core.set_modal_parent(modal_id, Some(parent_id));
        }
        self.core.clear_dialog_parents();
        for (dialog_id, parent_id) in dialog_links {
            self.core.set_dialog_parent(dialog_id, Some(parent_id));
        }
    }

    pub(super) fn modal_anchor_rect(&self, same_ws_parent: Option<WindowId>, usable: Rect) -> Rect {
        same_ws_parent
            .and_then(|pid| {
                self.core
                    .window(pid)
                    .map(|pw| pw.desired_pose.rect)
                    .filter(|r| r.width >= 1.0 && r.height >= 1.0)
                    .or_else(|| {
                        self.reconciler
                            .visual_pose_ref(pid)
                            .map(|(pose, _, _)| pose.rect)
                            .filter(|r| r.width >= 1.0 && r.height >= 1.0)
                    })
            })
            .unwrap_or(usable)
    }

    pub(super) fn modal_desired_size(
        &self,
        id: WindowId,
        toplevel: &ToplevelSurface,
        anchor_rect: Rect,
    ) -> (f32, f32) {
        let Some(win) = self.core.window(id) else {
            return (360.0, 240.0);
        };
        let insets = crate::ssd_input::floating_window_ssd_insets(
            self,
            id,
            kylver_ssd::SsdNegotiationPolicy::default(),
        );
        let raw_hints = raw_wayland_size_hints(toplevel.wl_surface());
        let non_fixed_hints = if raw_hints.is_fixed_size() {
            WindowSizeHints::UNCONSTRAINED
        } else {
            raw_hints
        };
        compute_dialog_desired_size(
            anchor_rect,
            &DialogSizeSpec {
                insets,
                committed_size: win.committed_size,
                rule_size: None,
                raw_hints: non_fixed_hints,
                existing_floating_rect: win.floating_rect,
            },
        )
    }

    pub(super) fn modal_can_take_focus(&self, check: &ModalFocusCheck) -> bool {
        if self.core.is_locked() || self.core.is_overview_active() {
            return false;
        }
        if !self.core.is_window_visible(check.id) {
            return false;
        }
        if check.was_focused_before_restore || check.focused == Some(check.id) {
            return true;
        }
        if check
            .same_ws_parent
            .is_some_and(|pid| check.focused == Some(pid))
        {
            return true;
        }
        check.focused.is_none()
            && check.win_key.output == self.core.focused_output()
            && check.win_key.index == self.core.active_workspace_on(check.win_key.output)
    }

    /// Finish parent placement before deciding whether a startup maximize can take effect.
    pub(super) fn finish_child_placement(&mut self, id: WindowId, was_focused: bool) {
        if self.modal_windows.contains(&id)
            && let Some(ManagedWindow::Wayland(toplevel)) = self.windows.get(&id).cloned()
        {
            self.apply_modal_presentation(id, &toplevel, was_focused);
        } else if self.has_cross_client_parent(id)
            || self.pending_toplevel_placement.contains_key(&id)
        {
            let _ = self.apply_auto_float_placement(id, true);
        }
        self.reconcile_initial_maximize(id);
    }

    fn position_modal(
        &mut self,
        id: WindowId,
        toplevel: &ToplevelSurface,
        parent: Option<WindowId>,
    ) {
        // SetFloatingRect also unmaximizes and discards the saved restore rectangle.
        // Reparenting an already maximized dialog must preserve both, regardless of owner.
        if let Some(win) = self.core.window(id).filter(|w| w.maximized) {
            if !win.floating {
                self.dispatch(Action::ToggleFloating { id });
            }
            return;
        }
        let usable = self.usable_rect_for_window(id);
        let anchor_rect = self.modal_anchor_rect(parent, usable);
        let desired = self.modal_desired_size(id, toplevel, anchor_rect);
        let rect = centered_floating_rect(usable, anchor_rect, desired);
        self.dispatch(Action::SetFloatingRect { id, rect });
    }

    fn apply_modal_presentation(
        &mut self,
        id: WindowId,
        toplevel: &ToplevelSurface,
        was_focused_before_restore: bool,
    ) {
        let Some(win_key) = self.core.window(id).map(|w| w.workspace_key()) else {
            return;
        };
        let same_ws_parent = self
            .modal_parent_window(id)
            .filter(|&pid| self.window_is_on_workspace_key(pid, win_key));
        let focused = self.core.focused_window();
        self.position_modal(id, toplevel, same_ws_parent);
        let focus_check = ModalFocusCheck {
            id,
            win_key,
            same_ws_parent,
            focused,
            was_focused_before_restore,
        };
        if self.modal_can_take_focus(&focus_check) {
            self.dispatch(Action::FocusWindow { id });
        } else if !self.core.is_locked() {
            self.dispatch(Action::SetUrgent { id, urgent: true });
        }
        self.decorations_dirty = true;
        self.needs_redraw = true;
    }

    pub(super) fn restore_focus_after_modal(
        &mut self,
        parent_id: Option<WindowId>,
        was_focused: bool,
    ) {
        self.decorations_dirty = true;
        self.needs_redraw = true;
        let blocked = !was_focused || self.core.is_locked() || self.core.is_overview_active();
        if blocked {
            return;
        }
        if let Some(pid) = parent_id
            && self.core.is_window_visible(pid)
        {
            let target = self.topmost_modal_descendant(pid).unwrap_or(pid);
            self.dispatch(Action::FocusWindow { id: target });
        }
    }

    fn restore_stashed_modal_on_parent_activation(
        &mut self,
        modal_id: WindowId,
        serial: Serial,
    ) -> bool {
        let Some(key) = self
            .core
            .window(modal_id)
            .filter(|w| w.stashed)
            .map(kylver_core::WindowState::workspace_key)
        else {
            return false;
        };
        if self.core.focused_output() != key.output {
            self.dispatch(Action::FocusOutput { id: key.output });
        }
        self.dispatch(Action::UnstashWindow {
            id: modal_id,
            target_workspace: key.index,
        });
        self.record_visual_bell_pulse(Instant::now());
        self.sync_keyboard_focus_to_focused_window(serial);
        self.needs_redraw = true;
        true
    }

    pub(super) fn redirect_focus_to_modal(&mut self, modal_id: WindowId, serial: Serial) {
        if self.core.is_locked() {
            return;
        }
        if self.restore_stashed_modal_on_parent_activation(modal_id, serial) {
            return;
        }
        self.dispatch(Action::FocusWindow { id: modal_id });
        self.record_visual_bell_pulse(Instant::now());
        self.sync_keyboard_focus_to_focused_window(serial);
        self.needs_redraw = true;
    }
}
