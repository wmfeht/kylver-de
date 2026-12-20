// SPDX-License-Identifier: MIT

//! Managed toplevels and X11 visibility, geometry and activation synchronization.

use kylver_core::WindowId;
use smithay::{
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    wayland::shell::xdg::ToplevelSurface, xwayland::X11Surface,
};
use tracing::debug;

use crate::state::KylverState;

/// Unified managed toplevel window backed by either native Wayland (`xdg_toplevel`) or XWayland
/// (`X11Surface`).
#[derive(Debug, Clone)]
pub enum ManagedWindow {
    /// Native Wayland `xdg_toplevel`.
    Wayland(ToplevelSurface),
    /// XWayland-managed `X11Surface` (e.g. Steam, Proton games, legacy X11 apps).
    X11(X11Surface),
}

impl ManagedWindow {
    /// Returns the underlying `wl_surface` when currently associated.
    #[must_use]
    pub fn wl_surface(&self) -> Option<WlSurface> {
        match self {
            Self::Wayland(t) => Some(t.wl_surface().clone()),
            Self::X11(x) => x.wl_surface(),
        }
    }

    /// Returns the native `xdg_toplevel`, if this is a Wayland window.
    #[must_use]
    pub const fn as_wayland(&self) -> Option<&ToplevelSurface> {
        match self {
            Self::Wayland(t) => Some(t),
            Self::X11(_) => None,
        }
    }

    /// Returns the `X11Surface`, if this is an XWayland window.
    #[must_use]
    pub const fn as_x11(&self) -> Option<&X11Surface> {
        match self {
            Self::Wayland(_) => None,
            Self::X11(x) => Some(x),
        }
    }
}

/// Returns `true` when a managed X11/XWayland window should be marked with `_NET_WM_STATE_HIDDEN`
/// (via [`X11Surface::set_suspended`]) so off-workspace X11 clients such as Chromium/CEF
/// (`steamwebhelper`) stop rendering at display cadence while hidden.
///
/// An X11 window is hidden only when all of the following hold:
/// 1. It is not visible on any active workspace (including multi-monitor secondary workspaces and
///    workspace slide transitions),
/// 2. Overview mode is not active (so overview thumbnails render live frames), and
/// 3. It is not actively captured via `ext-image-copy-capture-v1` or native single-window screen
///    recording.
#[must_use]
pub const fn should_hide_x11_window(
    window_visible: bool,
    overview_active: bool,
    actively_captured: bool,
) -> bool {
    !window_visible && !overview_active && !actively_captured
}

/// Returns `Some(desired_hidden)` when `_NET_WM_STATE_HIDDEN` needs to transition from
/// `currently_hidden` to `desired_hidden`, or `None` when the window already matches the desired
/// state (preventing redundant X11 `_NET_WM_STATE` property writes).
#[must_use]
pub const fn x11_hidden_transition(currently_hidden: bool, desired_hidden: bool) -> Option<bool> {
    if currently_hidden == desired_hidden {
        None
    } else {
        Some(desired_hidden)
    }
}

impl KylverState {
    /// Evaluates whether managed X11 window `win_id` should currently carry `_NET_WM_STATE_HIDDEN`
    /// based on workspace visibility, window stash state, overview mode, and active toplevel
    /// capture state.
    #[must_use]
    pub fn should_hide_x11_window(&self, win_id: WindowId) -> bool {
        let window_visible = self.is_window_visible(win_id) && !self.core.is_window_stashed(win_id);
        should_hide_x11_window(
            window_visible,
            self.core.is_overview_active(),
            self.is_window_actively_captured(win_id),
        )
    }

    /// Synchronizes `_NET_WM_STATE_HIDDEN` (`X11Surface::set_suspended`) on every managed X11
    /// window according to workspace visibility, overview mode, and active toplevel capture state.
    ///
    /// Deduplicates against [`X11Surface::is_minimized`] so X11 `_NET_WM_STATE` property updates
    /// are only sent on actual transitions.
    pub fn sync_x11_hidden_states(&self) {
        for (&win_id, managed) in &self.windows {
            let ManagedWindow::X11(x11) = managed else {
                continue;
            };
            let desired_hidden = self.should_hide_x11_window(win_id);
            if let Some(next_hidden) = x11_hidden_transition(x11.is_minimized(), desired_hidden)
                && let Err(err) = x11.set_suspended(next_hidden)
            {
                debug!(target: super::LOG_TARGET,
                    ?win_id,
                    x11_id = x11.window_id(),
                    hidden = next_hidden,
                    error = %err,
                    "failed to update X11 _NET_WM_STATE_HIDDEN state"
                );
            }
        }
    }

    /// Synchronizes every active-workspace X11 window's authoritative `(x, y, w, h)` geometry and
    /// activation state with XWayland so Steam/X11 override-redirect menus spawn at the exact right
    /// screen coordinates, and updates `_NET_WM_STATE_HIDDEN` across all managed X11 windows.
    pub fn sync_x11_geometries(&self) {
        self.sync_x11_geometries_force(false);
    }

    pub(super) fn sync_x11_geometries_force(&self, force_all: bool) {
        let focused = self.core.focused_window();
        let sync = |id, win: &kylver_core::WindowState, x11: &X11Surface| {
            let rect = self.x11_content_geometry(
                id,
                win.desired_pose.rect,
                self.core.output_for_window(id),
            );
            if force_all || x11.geometry() != rect {
                let _ = x11.configure(rect);
            }
            let _ = x11.set_activated(focused == Some(id));
        };
        if force_all {
            for (win_id, win, x11) in self.windows.iter().filter_map(|(&id, managed)| {
                let x11 = managed.as_x11()?;
                Some((id, self.core.window(id)?, x11))
            }) {
                sync(win_id, win, x11);
            }
        } else {
            for win in self.core.windows_back_to_front() {
                let Some(ManagedWindow::X11(x11)) = self.windows.get(&win.id) else {
                    continue;
                };
                sync(win.id, win, x11);
            }
        }
        self.sync_x11_hidden_states();
    }
}
