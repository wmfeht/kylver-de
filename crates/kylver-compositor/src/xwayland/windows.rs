// SPDX-License-Identifier: MIT

use kylver_core::WindowId;
use smithay::{
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    wayland::shell::xdg::ToplevelSurface, xwayland::X11Surface,
};
use tracing::debug;

use crate::state::KylverState;

#[derive(Debug, Clone)]
pub enum ManagedWindow {
    Wayland(ToplevelSurface),
    X11(X11Surface),
}

impl ManagedWindow {
    #[must_use]
    pub fn wl_surface(&self) -> Option<WlSurface> {
        match self {
            Self::Wayland(t) => Some(t.wl_surface().clone()),
            Self::X11(x) => x.wl_surface(),
        }
    }

    #[must_use]
    pub const fn as_wayland(&self) -> Option<&ToplevelSurface> {
        match self {
            Self::Wayland(t) => Some(t),
            Self::X11(_) => None,
        }
    }

    #[must_use]
    pub const fn as_x11(&self) -> Option<&X11Surface> {
        match self {
            Self::Wayland(_) => None,
            Self::X11(x) => Some(x),
        }
    }
}

#[must_use]
pub const fn should_hide_x11_window(
    window_visible: bool,
    overview_active: bool,
    actively_captured: bool,
) -> bool {
    !window_visible && !overview_active && !actively_captured
}

#[must_use]
pub const fn x11_hidden_transition(currently_hidden: bool, desired_hidden: bool) -> Option<bool> {
    if currently_hidden == desired_hidden {
        None
    } else {
        Some(desired_hidden)
    }
}

impl KylverState {
    #[must_use]
    pub fn should_hide_x11_window(&self, win_id: WindowId) -> bool {
        if self.core.window(win_id).is_some_and(|w| w.minimized) {
            return true;
        }
        let window_visible = self.is_window_visible(win_id) && !self.core.is_window_stashed(win_id);
        should_hide_x11_window(
            window_visible,
            self.core.is_overview_active(),
            self.is_window_actively_captured(win_id),
        )
    }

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
