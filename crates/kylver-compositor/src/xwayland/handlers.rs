//! Surface association, keyboard focus and interactive X11 window requests.

use super::{ManagedWindow, should_auto_float_x11};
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
            let bounds = self.x11_surface_logical_rect(&surface);
            self.update_surface_outputs(&wl_surface, bounds);
        }
        self.needs_redraw = true;
    }
}

impl XWaylandKeyboardGrabHandler for KylverState {
    fn keyboard_focus_for_xsurface(&self, surface: &WlSurface) -> Option<Self::KeyboardFocus> {
        if self.core.is_locked() {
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
        if self.shell.exclusive_keyboard_surface().is_some() {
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

    pub(super) fn set_x11_maximized(&mut self, window: &X11Surface, maximized: bool) {
        if let Some(&id) = self.x11_to_window.get(&window.window_id()) {
            self.apply_mapped_x11_maximize(window, id, maximized);
            return;
        }
        self.apply_unmapped_x11_maximize(window, maximized);
    }

    fn apply_mapped_x11_maximize(&mut self, window: &X11Surface, id: WindowId, maximized: bool) {
        if maximized && !self.honors_client_maximize(id) {
            self.confirm_x11_maximize_state(window, id);
            return;
        }
        self.dispatch(Action::SetMaximized { id, maximized });
    }

    /// Replies to a declined maximize with the compositor's current maximized bit so a
    /// user-maximized tiled window stays maximized and a tiled window is not marked maximized.
    fn confirm_x11_maximize_state(&self, window: &X11Surface, id: WindowId) {
        let keep_maximized = self
            .core
            .window(id)
            .is_some_and(|win| win.maximized && !win.fullscreen);
        let _ = window.set_maximized(keep_maximized);
    }

    fn apply_unmapped_x11_maximize(&mut self, window: &X11Surface, maximized: bool) {
        let grant = maximized && self.unmapped_x11_maximize_granted(window);
        let _ = window.set_maximized(grant);
        self.sync_x11_geometries();
    }

    fn unmapped_x11_maximize_granted(&self, window: &X11Surface) -> bool {
        if should_auto_float_x11(window) {
            return true;
        }
        let workspace = self
            .x11_transient_parent_workspace(window)
            .unwrap_or_else(|| self.core.active_workspace());
        self.core.is_workspace_floating_layout(workspace)
    }

    fn x11_transient_parent_workspace(&self, window: &X11Surface) -> Option<u32> {
        let parent_x11_id = window.is_transient_for()?;
        let id = self.x11_to_window.get(&parent_x11_id).copied()?;
        self.core.window(id).map(|win| win.workspace)
    }

    pub(super) fn set_x11_fullscreen(&mut self, window: &X11Surface, fullscreen: bool) {
        let _ = window.set_fullscreen(fullscreen);
        if let Some(&id) = self.x11_to_window.get(&window.window_id()) {
            self.dispatch(Action::SetFullscreen { id, fullscreen });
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
