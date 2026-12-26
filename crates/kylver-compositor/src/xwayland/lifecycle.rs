// SPDX-License-Identifier: MIT

//! Mapping, registration and teardown of X11 toplevels and override-redirect popups.

use kylver_core::{Action, WindowId};
use smithay::{reexports::wayland_server::Resource, xwayland::X11Surface};
use tracing::info;

use super::{ManagedWindow, should_auto_float_x11};
use crate::state::KylverState;

impl KylverState {
    pub(super) fn map_x11_popup(&mut self, window: X11Surface) {
        let x11_id = window.window_id();
        if let Some(wl) = window.wl_surface() {
            let bounds = self.x11_surface_logical_rect(&window);
            self.update_surface_outputs(&wl, bounds);
        }
        if !self
            .override_redirect_windows
            .iter()
            .any(|w| w.window_id() == x11_id)
        {
            self.override_redirect_windows.push(window);
            self.bump_structure();
        }
        self.sync_pointer_focus_if_changed(self.elapsed_ms());
        self.needs_redraw = true;
    }

    pub(super) fn register_managed_x11_window(&mut self, window: X11Surface) {
        let x11_id = window.window_id();
        if self.x11_to_window.contains_key(&x11_id) {
            return;
        }

        let id = self.core.allocate_window_id();
        // WindowAdded can overwrite the X11 state before floating placement is known.
        let requested_maximized = window.is_maximized();
        let auto_float = should_auto_float_x11(&window);
        let initial_raw_geo = window.geometry();
        let title = window.title();
        let class = window.class();
        let transient_parent = window
            .is_transient_for()
            .and_then(|parent_x11_id| self.x11_to_window.get(&parent_x11_id).copied())
            .filter(|&pid| pid != id && self.core.window(pid).is_some());
        let target_workspace =
            transient_parent.and_then(|pid| self.core.window(pid).map(|w| w.workspace));
        let predicted_output = transient_parent
            .and_then(|pid| self.core.output_for_window(pid))
            .or_else(|| Some(self.core.focused_output()));
        let initial_geo = self.initial_x11_geometry(initial_raw_geo, predicted_output);
        if let Some(wl) = window.wl_surface() {
            self.surface_to_window.insert(wl.id(), id);
        }

        self.x11_to_window.insert(x11_id, id);
        self.windows.insert(id, ManagedWindow::X11(window));
        info!(target: super::LOG_TARGET,
            ?id,
            x11_id,
            %class,
            %title,
            auto_float,
            ?transient_parent,
            ?target_workspace,
            "mapped X11 window"
        );
        let placement = self.plan_x11_placement(
            initial_geo,
            auto_float,
            transient_parent.zip(target_workspace),
        );
        if let Some(workspace) = target_workspace {
            self.dispatch(Action::WindowAddedOnWorkspace { id, workspace });
        } else {
            self.dispatch(Action::WindowAdded { id });
        }
        let was_focused_after_add = self.core.focused_window() == Some(id);
        self.foreign_toplevels
            .register::<Self>(&mut self.foreign_toplevel_list, id, title, class);
        self.sync_window_output_membership(id);
        let _ = self.sync_window_metadata(id);
        if let Some(plan) = placement {
            self.place_floating_x11(id, plan, was_focused_after_add);
        }
        self.finish_x11_registration(id, requested_maximized);
    }

    fn finish_x11_registration(&mut self, id: WindowId, requested_maximized: bool) {
        let _ = self.sync_window_size_hints(id);
        if requested_maximized {
            self.apply_managed_x11_maximize(id, true);
        }
        self.sync_x11_geometries();
        if self.core.is_overview_active() && !self.recent_overview_close_requests.is_empty() {
            let _ = self.maybe_rescue_overview_close_modal_for_child(id);
        }
    }

    pub(super) fn remove_x11_window(&mut self, window: &X11Surface) {
        let x11_id = window.window_id();
        if let Some(wl) = window.wl_surface() {
            self.prune_touch_points_for_surface(&wl.id());
        }
        let prev_or_len = self.override_redirect_windows.len();
        self.override_redirect_windows
            .retain(|w| w.window_id() != x11_id);
        if self.override_redirect_windows.len() != prev_or_len {
            self.bump_structure();
            self.sync_pointer_focus_if_changed(self.elapsed_ms());
            self.needs_redraw = true;
            return;
        }

        if let Some((id, transient_children)) = self.take_x11_window_and_children(x11_id) {
            self.unregister_x11_window(id, true);
            info!(target: super::LOG_TARGET, ?id, x11_id, "unmapped/destroyed X11 window");
            self.dispatch(Action::WindowRemoved { id });
            self.hdr_store.remove_window_state(id);
            for child_id in transient_children {
                self.notify_window_hdr_changed(child_id);
            }
        }
    }

    /// Snapshots direct transient children of the mapped X11 window BEFORE removing `x11_id`
    /// from `x11_to_window` so `transient_parent_window` still resolves `x11_id` -> `id`.
    pub(super) fn take_x11_window_and_children(
        &mut self,
        x11_id: u32,
    ) -> Option<(WindowId, Vec<WindowId>)> {
        let id = *self.x11_to_window.get(&x11_id)?;
        let transient_children = self.transient_children_of(id);
        self.x11_to_window.remove(&x11_id);
        Some((id, transient_children))
    }

    pub(super) fn disconnect_x11_windows(&mut self) {
        if !self.override_redirect_windows.is_empty() {
            self.override_redirect_windows.clear();
            self.bump_structure();
        }
        let x11_ids: Vec<WindowId> = self.x11_to_window.values().copied().collect();
        self.x11_to_window.clear();
        for id in x11_ids {
            self.unregister_x11_window(id, false);
            self.dispatch(Action::WindowRemoved { id });
            self.hdr_store.remove_window_state(id);
        }
    }

    fn unregister_x11_window(&mut self, id: WindowId, prune_touch: bool) {
        let _ = self.clear_stash_resume_failure(id);
        let _ = self.stash.resume_window(id);
        self.recent_overview_close_requests.remove(&id);
        self.modal_windows.remove(&id);
        self.foreign_toplevels
            .remove(&mut self.foreign_toplevel_list, id);
        if let Some(win) = self.windows.remove(&id)
            && let Some(wl) = win.wl_surface()
        {
            if prune_touch {
                self.prune_touch_points_for_surface(&wl.id());
            }
            self.surface_to_window.remove(&wl.id());
        }
    }
}
