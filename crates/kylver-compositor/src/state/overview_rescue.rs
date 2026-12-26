// SPDX-License-Identifier: MIT

//! Close-triggered `"Save changes?"` modal rescue out of overview/Stash and graceful window
//! close dispatch on [`KylverState`].

use std::time::Instant;

use kylver_core::{Action, CloseOverviewMode, WindowId, WorkspaceKey};
use smithay::{reexports::wayland_server::Resource, utils::SERIAL_COUNTER};
use tracing::info;

use crate::xwayland::ManagedWindow;

use super::{KylverState, OVERVIEW_CLOSE_RESCUE_WINDOW};

impl KylverState {
    /// Records a close request sent while overview is active for `"Save changes?"` modal rescue.
    pub(super) fn record_overview_close_request(&mut self, id: WindowId, now: Instant) {
        self.recent_overview_close_requests
            .retain(|_, &mut at| now.saturating_duration_since(at) <= OVERVIEW_CLOSE_RESCUE_WINDOW);
        if self.core.is_overview_active() {
            self.recent_overview_close_requests.insert(id, now);
        }
    }

    fn has_fresh_overview_close_request(&mut self, id: WindowId, now: Instant) -> bool {
        self.recent_overview_close_requests
            .retain(|_, &mut at| now.saturating_duration_since(at) <= OVERVIEW_CLOSE_RESCUE_WINDOW);
        self.recent_overview_close_requests.contains_key(&id)
    }

    fn exit_overview_if_active(&mut self) {
        if self.core.is_overview_active() {
            self.dispatch(Action::CloseOverview {
                mode: CloseOverviewMode::Cancel,
            });
        }
    }

    fn with_suppressed_focus_effects<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        let prev = std::mem::replace(&mut self.suppress_focus_effects, true);
        let out = f(self);
        self.suppress_focus_effects = prev;
        out
    }

    fn restore_suppressed_focus(&mut self, id: WindowId) {
        self.sync_window_configure_from_core(id);
        self.sync_keyboard_focus_to_focused_window(SERIAL_COUNTER.next_serial());
    }

    fn prepare_rescue_target(&mut self, parent_id: WindowId) -> Option<WorkspaceKey> {
        let parent_win = self.core.window(parent_id).cloned()?;
        if parent_win.stashed {
            self.exit_overview_if_active();
            let dest_key = self.core.focused_workspace_key();
            self.dispatch(Action::UnstashWindow {
                id: parent_id,
                target_workspace: dest_key.index,
            });
            return self.core.window(parent_id).map(|w| w.workspace_key());
        }
        let parent_key = parent_win.workspace_key();
        self.exit_overview_if_active();
        if parent_key.output != self.core.focused_output() {
            self.dispatch(Action::FocusOutput {
                id: parent_key.output,
            });
        }
        if self.core.active_workspace() != parent_key.index {
            self.dispatch(Action::SwitchWorkspace(parent_key.index));
        }
        self.core.window(parent_id).map(|w| w.workspace_key())
    }

    fn finalize_rescued_modal_focus(&mut self, parent_id: WindowId, child_id: WindowId) {
        let target_id = if self.core.is_window_visible(child_id) {
            Some(child_id)
        } else if self.core.is_window_visible(parent_id) {
            Some(parent_id)
        } else {
            self.core
                .focused_window()
                .filter(|&id| self.core.is_window_visible(id))
        };
        let Some(target_id) = target_id else {
            return;
        };
        if self.core.focused_window() != Some(target_id) {
            self.dispatch(Action::FocusWindow { id: target_id });
        } else {
            self.restore_suppressed_focus(target_id);
        }
    }

    /// Rescues a close-triggered `"Save changes?"` modal dialog (or activation) so a stashed or
    /// off-workspace window prompting the user is never stranded behind overview or hidden in
    /// Stash: unstashes the parent (if stashed), exits overview directly onto that
    /// workspace/monitor, and focuses the modal dialog.
    fn rescue_overview_close_modal(
        &mut self,
        parent_id: WindowId,
        modal_child_id: Option<WindowId>,
    ) {
        self.recent_overview_close_requests.remove(&parent_id);
        let target_key = match modal_child_id {
            Some(child_id) => self.with_suppressed_focus_effects(|state| {
                let target_key = state.prepare_rescue_target(parent_id)?;
                state.route_window_to_workspace_key(child_id, target_key);
                Some(target_key)
            }),
            None => self.prepare_rescue_target(parent_id),
        };
        let Some(target_key) = target_key else {
            return;
        };
        match modal_child_id {
            Some(child_id) => self.finalize_rescued_modal_focus(parent_id, child_id),
            None => self.dispatch(Action::FocusWindow { id: parent_id }),
        }

        info!(
            parent_id = parent_id.0,
            modal_child_id = ?modal_child_id.map(|w| w.0),
            target_output = target_key.output.0,
            target_workspace = target_key.index,
            "rescued close-triggered modal dialog out of overview/stash"
        );
    }

    /// Resolves the immediate transient/modal parent window for either a Wayland `xdg_toplevel`
    /// (`xdg_toplevel::set_parent`) or an XWayland `X11Surface` (`WM_TRANSIENT_FOR`), breaking any
    /// directed cycle deterministically through the shared DAG resolver.
    #[must_use]
    pub(crate) fn transient_parent_window(&self, window_id: WindowId) -> Option<WindowId> {
        super::modals::resolve_acyclic_modal_parent(window_id, |id| {
            match self.windows.get(&id)? {
                ManagedWindow::Wayland(toplevel) => {
                    let parent_surface = toplevel.parent()?;
                    let parent_id = *self.surface_to_window.get(&parent_surface.id())?;
                    (parent_id != id && self.core.window(parent_id).is_some()).then_some(parent_id)
                }
                ManagedWindow::X11(x11) => {
                    let parent_x11_id = x11.is_transient_for()?;
                    let parent_id = *self.x11_to_window.get(&parent_x11_id)?;
                    (parent_id != id && self.core.window(parent_id).is_some()).then_some(parent_id)
                }
            }
        })
    }

    pub(crate) fn maybe_rescue_overview_close_modal_for_child(
        &mut self,
        child_id: WindowId,
    ) -> bool {
        if !self.core.is_overview_active() || self.core.is_locked() {
            return false;
        }
        let Some(parent_id) = self.transient_parent_window(child_id) else {
            return false;
        };
        if !self.has_fresh_overview_close_request(parent_id, Instant::now()) {
            return false;
        }
        self.rescue_overview_close_modal(parent_id, Some(child_id));
        true
    }

    pub(super) fn maybe_rescue_overview_close_activation(&mut self, target_id: WindowId) -> bool {
        if !self.core.is_overview_active() || self.core.is_locked() {
            return false;
        }
        let now = Instant::now();
        if self.has_fresh_overview_close_request(target_id, now) {
            self.rescue_overview_close_modal(target_id, None);
            return true;
        }
        if let Some(parent_id) = self.transient_parent_window(target_id)
            && self.has_fresh_overview_close_request(parent_id, now)
        {
            self.rescue_overview_close_modal(parent_id, Some(target_id));
            return true;
        }
        false
    }

    /// Sends a graceful close request to window `id`. Returns `true` if the window exists.
    pub fn close_window(&mut self, id: WindowId) -> bool {
        if !self.windows.contains_key(&id) {
            return false;
        }
        self.record_overview_close_request(id, Instant::now());
        self.wake_stashed_toplevel_before_close(id);
        let Some(window) = self.windows.get(&id) else {
            return false;
        };
        match window {
            ManagedWindow::Wayland(toplevel) => toplevel.send_close(),
            ManagedWindow::X11(x11) => {
                let _ = x11.close();
            }
        }
        true
    }
}
