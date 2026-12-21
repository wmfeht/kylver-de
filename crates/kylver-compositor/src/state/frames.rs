// SPDX-License-Identifier: MIT

//! Window visibility, active toplevel capture pacing, redraw flags, and `wl_surface.frame`
//! callback querying and emission on [`KylverState`].

use kylver_core::{StashSuspendState, WindowId};
use smithay::{
    desktop::PopupManager,
    input::pointer::CursorImageStatus,
    reexports::wayland_server::{Resource, protocol::wl_surface::WlSurface},
    wayland::compositor::{SurfaceAttributes, TraversalAction, with_surface_tree_downward},
};

use crate::xwayland::ManagedWindow;

use super::KylverState;

fn surface_tree_has_frame_callbacks(surface: &WlSurface) -> bool {
    let found = std::cell::Cell::new(false);
    with_surface_tree_downward(
        surface,
        (),
        |_, _, &()| {
            if found.get() {
                TraversalAction::Break
            } else {
                TraversalAction::DoChildren(())
            }
        },
        |_surf, states, &()| {
            if !found.get()
                && !states
                    .cached_state
                    .get::<SurfaceAttributes>()
                    .current()
                    .frame_callbacks
                    .is_empty()
            {
                found.set(true);
            }
        },
        |_, _, &()| !found.get(),
    );
    found.get()
}

fn send_frames_surface_tree(surface: &WlSurface, time: u32) {
    with_surface_tree_downward(
        surface,
        (),
        |_, _, &()| TraversalAction::DoChildren(()),
        |_surf, states, &()| {
            for callback in states
                .cached_state
                .get::<SurfaceAttributes>()
                .current()
                .frame_callbacks
                .drain(..)
            {
                callback.done(time);
            }
        },
        |_, _, &()| true,
    );
}

fn window_tree_has_frame_callbacks(window: &ManagedWindow) -> bool {
    let Some(wl) = window.wl_surface() else {
        return false;
    };
    if surface_tree_has_frame_callbacks(&wl) {
        return true;
    }
    if window.as_wayland().is_none() {
        return false;
    }
    PopupManager::popups_for_surface(&wl)
        .any(|(popup, _)| surface_tree_has_frame_callbacks(popup.wl_surface()))
}

fn send_window_tree_frame_callbacks(window: &ManagedWindow, time_ms: u32) {
    let Some(wl) = window.wl_surface() else {
        return;
    };
    send_frames_surface_tree(&wl, time_ms);
    if window.as_wayland().is_none() {
        return;
    }
    for (popup, _) in PopupManager::popups_for_surface(&wl) {
        send_frames_surface_tree(popup.wl_surface(), time_ms);
    }
}

impl KylverState {
    /// Returns elapsed compositor uptime in milliseconds (clamped to `u32::MAX` for Wayland
    /// input timestamps).
    #[must_use]
    pub fn elapsed_ms(&self) -> u32 {
        u32::try_from(self.start_time.elapsed().as_millis()).unwrap_or(u32::MAX)
    }

    /// Consumes the pending redraw flag set by Wayland surface commits or reducer actions.
    #[must_use]
    pub fn take_needs_redraw(&mut self) -> bool {
        std::mem::replace(&mut self.needs_redraw, false)
    }

    /// Returns `true` if an inactive-workspace surface has a pending explicit-sync commit waiting
    /// to be signaled.
    #[must_use]
    pub const fn has_inactive_sync_commit(&self) -> bool {
        self.inactive_sync_commit
    }

    /// Consumes the pending inactive-workspace explicit-sync commit flag.
    #[must_use]
    pub fn take_inactive_sync_commit(&mut self) -> bool {
        std::mem::replace(&mut self.inactive_sync_commit, false)
    }

    /// Returns `true` if `win_id` is currently visible on any enabled output (on an active
    /// workspace, in overview mode, or during a workspace slide transition).
    #[must_use]
    pub fn is_window_visible(&self, win_id: WindowId) -> bool {
        if self.core.is_overview_active() || self.reconciler.is_workspace_sliding() {
            return true;
        }
        self.core
            .window(win_id)
            .is_some_and(|w| self.core.is_workspace_key_visible(w.workspace_key()))
    }

    /// Returns `true` if at least one window is currently targeted by an active toplevel capture
    /// session (`ext-image-copy-capture-v1` content session or native single-window screen
    /// recording) while the session is unlocked.
    #[must_use]
    pub fn has_active_toplevel_captures(&self) -> bool {
        !self.core.is_locked()
            && (self.image_capture.has_active_toplevel_captures()
                || self.capture.active_recording_window().is_some())
    }

    /// Returns `true` if `win_id` is currently targeted by an active toplevel capture session
    /// (`ext-image-copy-capture-v1` content session or native single-window screen recording)
    /// while the session is unlocked.
    #[must_use]
    pub fn is_window_actively_captured(&self, win_id: WindowId) -> bool {
        !self.core.is_locked()
            && (self.image_capture.is_window_actively_captured(win_id)
                || self.capture.active_recording_window() == Some(win_id))
    }

    /// Returns `true` if `win_id` should receive `wl_surface.frame` callbacks at full active
    /// display cadence rather than the throttled `INACTIVE_WORKSPACE_FRAME_CALLBACK_INTERVAL`.
    ///
    /// True whenever `win_id` is visible on an active output OR is actively being captured as a
    /// toplevel screencast / single-window recording while unlocked.
    #[must_use]
    pub fn should_pace_window_actively(&self, win_id: WindowId) -> bool {
        self.is_window_visible(win_id) || self.is_window_actively_captured(win_id)
    }

    pub(crate) fn lock_owned_cursor_surface(&self) -> Option<&WlSurface> {
        let CursorImageStatus::Surface(ref cursor_surface) = self.cursor_status else {
            return None;
        };
        let lock_client = self.session_lock.active_client_id()?;
        let is_lock_client = cursor_surface
            .client()
            .is_some_and(|c| c.id() == lock_client);
        is_lock_client.then_some(cursor_surface)
    }

    fn has_locked_pending_frame_callbacks(&self) -> bool {
        let lock_surface_pending = self
            .session_lock
            .live_surfaces()
            .any(|entry| surface_tree_has_frame_callbacks(entry.lock_surface.wl_surface()));
        if lock_surface_pending {
            return true;
        }
        self.lock_owned_cursor_surface()
            .is_some_and(surface_tree_has_frame_callbacks)
    }

    fn has_unlocked_auxiliary_frame_callbacks(&self) -> bool {
        let or_pending = self
            .override_redirect_windows
            .iter()
            .filter_map(smithay::xwayland::X11Surface::wl_surface)
            .any(|wl| surface_tree_has_frame_callbacks(&wl));
        if or_pending {
            return true;
        }
        if let CursorImageStatus::Surface(ref cursor_surface) = self.cursor_status
            && surface_tree_has_frame_callbacks(cursor_surface)
        {
            return true;
        }
        self.dnd_icon
            .as_ref()
            .is_some_and(|icon| surface_tree_has_frame_callbacks(&icon.surface))
    }

    /// Returns `true` if any **visible** or **actively captured** mapped window, popup,
    /// override-redirect surface, cursor, or DnD icon (or live lock surface while locked)
    /// currently has pending `wl_surface.frame` callbacks waiting to be signaled.
    #[must_use]
    pub fn has_visible_pending_frame_callbacks(&self) -> bool {
        if self.core.is_locked() {
            return self.has_locked_pending_frame_callbacks();
        }
        let window_pending = self.windows.iter().any(|(&win_id, window)| {
            self.should_pace_window_actively(win_id) && window_tree_has_frame_callbacks(window)
        });
        window_pending || self.has_unlocked_auxiliary_frame_callbacks()
    }

    /// Returns `true` if any uncaptured **inactive-workspace** window or popup currently has
    /// pending `wl_surface.frame` callbacks waiting to be signaled at the throttled cadence.
    #[must_use]
    pub fn has_inactive_pending_frame_callbacks(&self) -> bool {
        self.windows.iter().any(|(&win_id, window)| {
            !self.should_pace_window_actively(win_id) && window_tree_has_frame_callbacks(window)
        })
    }

    /// Returns `true` if any mapped window, popup, override-redirect surface, cursor, or DnD icon
    /// currently has pending `wl_surface.frame` callbacks waiting to be signaled.
    #[must_use]
    pub fn has_pending_frame_callbacks(&self) -> bool {
        self.has_visible_pending_frame_callbacks() || self.has_inactive_pending_frame_callbacks()
    }

    fn send_locked_frame_callbacks(&self, time_ms: u32) {
        for entry in self.session_lock.live_surfaces() {
            send_frames_surface_tree(entry.lock_surface.wl_surface(), time_ms);
        }
        if let Some(cursor_surface) = self.lock_owned_cursor_surface() {
            send_frames_surface_tree(cursor_surface, time_ms);
        }
    }

    /// Sends Wayland frame-done callbacks to every **visible** or **actively captured** mapped
    /// toplevel, X11 surface, override-redirect window, active popup surface tree, cursor, and DnD
    /// icon (or exclusively live lock surfaces while locked).
    pub fn send_visible_frame_callbacks(&self) {
        let time_ms = self.elapsed_ms();
        if self.core.is_locked() {
            self.send_locked_frame_callbacks(time_ms);
            return;
        }
        for (&win_id, window) in &self.windows {
            if self.should_pace_window_actively(win_id) {
                send_window_tree_frame_callbacks(window, time_ms);
            }
        }
        for wl in self
            .override_redirect_windows
            .iter()
            .filter_map(smithay::xwayland::X11Surface::wl_surface)
        {
            send_frames_surface_tree(&wl, time_ms);
        }
        if let CursorImageStatus::Surface(ref cursor_surface) = self.cursor_status {
            send_frames_surface_tree(cursor_surface, time_ms);
        }
        if let Some(ref dnd_icon) = self.dnd_icon {
            send_frames_surface_tree(&dnd_icon.surface, time_ms);
        }
    }

    fn is_stashed_suspended_window(&self, win_id: WindowId) -> bool {
        let Some(win) = self.core.window(win_id) else {
            return false;
        };
        if !win.stashed {
            return false;
        }
        matches!(
            win.stash_suspend_state,
            StashSuspendState::WaylandSuspended | StashSuspendState::ProcessFrozen
        )
    }

    /// Sends Wayland frame-done callbacks to uncaptured **inactive-workspace** windows and their
    /// popups (called at `INACTIVE_WORKSPACE_FRAME_CALLBACK_INTERVAL` so hidden apps do not
    /// render at display refresh rate while still avoiding swapchain stalls).
    pub fn send_inactive_frame_callbacks(&self) {
        let time_ms = self.elapsed_ms();
        for (&win_id, window) in &self.windows {
            if self.should_pace_window_actively(win_id) || self.is_stashed_suspended_window(win_id)
            {
                continue;
            }
            send_window_tree_frame_callbacks(window, time_ms);
        }
    }

    /// Sends Wayland frame-done callbacks to every mapped toplevel, X11 surface, override-redirect
    /// window, and active popup surface tree.
    pub fn send_frame_callbacks(&self) {
        self.send_visible_frame_callbacks();
        self.send_inactive_frame_callbacks();
    }
}
