// SPDX-License-Identifier: MIT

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

fn layer_tree_has_frame_callbacks(surface: &WlSurface) -> bool {
    if surface_tree_has_frame_callbacks(surface) {
        return true;
    }
    PopupManager::popups_for_surface(surface)
        .any(|(popup, _)| surface_tree_has_frame_callbacks(popup.wl_surface()))
}

fn send_layer_tree_frame_callbacks(surface: &WlSurface, time_ms: u32) {
    send_frames_surface_tree(surface, time_ms);
    for (popup, _) in PopupManager::popups_for_surface(surface) {
        send_frames_surface_tree(popup.wl_surface(), time_ms);
    }
}

impl KylverState {
    #[must_use]
    pub fn elapsed_ms(&self) -> u32 {
        u32::try_from(self.start_time.elapsed().as_millis()).unwrap_or(u32::MAX)
    }

    #[must_use]
    pub fn take_needs_redraw(&mut self) -> bool {
        std::mem::replace(&mut self.needs_redraw, false)
    }

    #[must_use]
    pub const fn has_inactive_sync_commit(&self) -> bool {
        self.inactive_sync_commit
    }

    #[must_use]
    pub fn take_inactive_sync_commit(&mut self) -> bool {
        std::mem::replace(&mut self.inactive_sync_commit, false)
    }

    #[must_use]
    pub fn is_window_visible(&self, win_id: WindowId) -> bool {
        self.core.is_overview_active()
            || self.core.window(win_id).is_some_and(|w| {
                !w.is_hidden()
                    && (self.reconciler.is_workspace_sliding()
                        || self.core.is_workspace_key_visible(w.workspace_key()))
            })
    }

    #[must_use]
    pub fn has_active_toplevel_captures(&self) -> bool {
        !self.core.is_locked()
            && (self.image_capture.has_active_toplevel_captures()
                || self.capture.active_recording_window().is_some())
    }

    #[must_use]
    pub fn is_window_actively_captured(&self, win_id: WindowId) -> bool {
        !self.core.is_locked()
            && (self.image_capture.is_window_actively_captured(win_id)
                || self.capture.active_recording_window() == Some(win_id))
    }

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
        let layer_pending = self.layer_shell.all_mapped_records().any(|record| {
            record.is_visible(self.core.has_fullscreen_on_output(record.output_id))
                && layer_tree_has_frame_callbacks(&record.wl_surface)
        });
        if layer_pending {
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

    #[must_use]
    pub fn has_inactive_pending_frame_callbacks(&self) -> bool {
        self.windows.iter().any(|(&win_id, window)| {
            !self.should_pace_window_actively(win_id) && window_tree_has_frame_callbacks(window)
        })
    }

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
        for record in self.layer_shell.all_mapped_records() {
            if record.is_visible(self.core.has_fullscreen_on_output(record.output_id)) {
                send_layer_tree_frame_callbacks(&record.wl_surface, time_ms);
            }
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

    pub fn send_frame_callbacks(&self) {
        self.send_visible_frame_callbacks();
        self.send_inactive_frame_callbacks();
    }
}
