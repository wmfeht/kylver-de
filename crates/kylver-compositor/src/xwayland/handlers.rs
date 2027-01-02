// SPDX-License-Identifier: MIT

use super::ManagedWindow;
use crate::{focus::FocusTarget, state::KylverState};
use kylver_core::{Action, ResizeEdges, WindowId};
use smithay::{
    reexports::wayland_server::{Resource, protocol::wl_surface::WlSurface},
    utils::SERIAL_COUNTER,
    wayland::{
        xwayland_keyboard_grab::XWaylandKeyboardGrabHandler,
        xwayland_shell::{XWaylandShellHandler, XWaylandShellState},
    },
    xwayland::{
        X11Surface,
        xwm::{ResizeEdge, XwmId},
    },
};

impl XWaylandShellHandler for KylverState {
    fn xwayland_shell_state(&mut self) -> &mut XWaylandShellState {
        &mut self.xwayland_shell_state
    }

    fn surface_associated(&mut self, _xwm: XwmId, wl_surface: WlSurface, surface: X11Surface) {
        if let Some(&win_id) = self.x11_to_window.get(&surface.window_id()) {
            self.surface_to_window.insert(wl_surface.id(), win_id);
            self.sync_window_output_membership(win_id);
            if !self.core.is_locked() && self.core.focused_window() == Some(win_id) {
                self.focus_associated_x11_surface(surface);
            }
        } else if surface.is_override_redirect() {
            self.bump_structure();
            let bounds = self.x11_surface_logical_rect(&surface);
            self.update_surface_outputs(&wl_surface, bounds);
        }
        self.needs_redraw = true;
    }
}

impl XWaylandKeyboardGrabHandler for KylverState {
    fn keyboard_focus_for_xsurface(&self, surface: &WlSurface) -> Option<Self::KeyboardFocus> {
        if self.core.is_locked() || self.has_exclusive_keyboard_overlay() {
            return None;
        }
        if let Some(&win_id) = self.surface_to_window.get(&surface.id())
            && let Some(ManagedWindow::X11(x11)) = self.windows.get(&win_id)
        {
            return Some(FocusTarget::X11(x11.clone()));
        }
        if let Some(or_win) = self
            .override_redirect_windows
            .iter()
            .rev()
            .find(|w| w.wl_surface().as_ref() == Some(surface))
        {
            return Some(FocusTarget::X11(or_win.clone()));
        }
        Some(FocusTarget::Wayland(surface.clone()))
    }
}

impl KylverState {
    fn focus_associated_x11_surface(&mut self, surface: X11Surface) {
        if let Some(xwm) = self.xwm.as_mut() {
            let _ = xwm.raise_window(&surface);
        }
        if self.has_exclusive_keyboard_overlay() {
            return;
        }
        let keyboard = self.keyboard.clone();
        if keyboard.is_grabbed() {
            keyboard.unset_grab(self);
        }
        // Force a fresh `X11Surface::enter` now that `wl_surface` is bound so both X11
        // `SetInputFocus` / `WM_TAKE_FOCUS` and Wayland `wl_keyboard::enter` are sent.
        let s1 = SERIAL_COUNTER.next_serial();
        keyboard.set_focus(self, None, s1);
        let s2 = SERIAL_COUNTER.next_serial();
        keyboard.set_focus(self, Some(FocusTarget::X11(surface)), s2);
    }

    pub(super) fn set_x11_minimized(&mut self, window: &X11Surface, minimized: bool) {
        if let Some(&id) = self.x11_to_window.get(&window.window_id()) {
            self.dispatch(Action::SetMinimized { id, minimized });
            self.sync_x11_hidden_states();
        }
    }

    pub(super) fn set_x11_maximized(&mut self, window: &X11Surface, maximized: bool) {
        if let Some(&id) = self.x11_to_window.get(&window.window_id()) {
            self.apply_managed_x11_maximize(id, maximized);
        } else {
            // Smithay also uses this state for pre-map toggle/remove requests.
            let _ = window.set_maximized(maximized);
            self.sync_x11_geometries();
        }
    }

    pub(super) fn apply_managed_x11_maximize(&mut self, id: WindowId, maximized: bool) {
        self.request_client_maximized(id, maximized);
        self.reconcile_x11_modes(id);
    }

    pub(super) fn set_x11_fullscreen(&mut self, window: &X11Surface, fullscreen: bool) {
        if let Some(&id) = self.x11_to_window.get(&window.window_id()) {
            self.dispatch(Action::SetFullscreen { id, fullscreen });
            self.reconcile_x11_modes(id);
        } else {
            let _ = window.set_fullscreen(fullscreen);
        }
    }

    fn reconcile_x11_modes(&mut self, id: WindowId) {
        let Some(ManagedWindow::X11(window)) = self.windows.get(&id) else {
            return;
        };
        let Some(win) = self.core.window(id) else {
            return;
        };
        let fullscreen = win.fullscreen;
        let maximized = win.maximized && !fullscreen;
        // Suppressed configures still change EWMH state. Record that change so cancellation
        // compares against the advertised modes and Smithay accepts the next ADD.
        if win.configured_maximized != maximized || win.configured_fullscreen != fullscreen {
            self.core.prepare_placement_configure(id);
        }
        Self::sync_x11_modes(window, fullscreen, maximized);
    }

    pub(crate) fn sync_x11_modes(window: &X11Surface, fullscreen: bool, maximized: bool) {
        if window.is_fullscreen() != fullscreen {
            let _ = window.set_fullscreen(fullscreen);
        }
        if window.is_maximized() != maximized {
            let _ = window.set_maximized(maximized);
        }
    }

    pub(super) fn begin_x11_resize(&mut self, window: &X11Surface, resize_edge: ResizeEdge) {
        if let Some(&id) = self.x11_to_window.get(&window.window_id()) {
            let pointer = (
                self.pointer_location.x as f32,
                self.pointer_location.y as f32,
            );
            let edges = match resize_edge {
                ResizeEdge::Top => ResizeEdges::TOP,
                ResizeEdge::Bottom => ResizeEdges::BOTTOM,
                ResizeEdge::Left => ResizeEdges::LEFT,
                ResizeEdge::Right => ResizeEdges::RIGHT,
                ResizeEdge::TopLeft => ResizeEdges::TOP_LEFT,
                ResizeEdge::TopRight => ResizeEdges::TOP_RIGHT,
                ResizeEdge::BottomLeft => ResizeEdges::BOTTOM_LEFT,
                ResizeEdge::BottomRight => ResizeEdges::BOTTOM_RIGHT,
            };
            self.dispatch(Action::BeginResize {
                window: id,
                pointer,
                edges: Some(edges),
            });
        }
    }

    pub(super) fn begin_x11_move(&mut self, window: &X11Surface) {
        if let Some(&id) = self.x11_to_window.get(&window.window_id()) {
            let pointer = (
                self.pointer_location.x as f32,
                self.pointer_location.y as f32,
            );
            self.dispatch(Action::BeginMove {
                window: id,
                pointer,
            });
        }
    }
}
