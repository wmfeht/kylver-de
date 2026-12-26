// SPDX-License-Identifier: MIT

use super::{
    ManagedWindow, XWaylandOutputSpace,
    output_space::{rounded_rect, unscaled_rect},
};
use crate::state::KylverState;
use kylver_core::{OutputId, Rect, WindowId};
use smithay::{
    reexports::wayland_server::{Client, Resource, protocol::wl_surface::WlSurface},
    utils::{Logical, Rectangle},
    xwayland::{X11Surface, XWaylandClientData},
};

impl KylverState {
    #[must_use]
    pub const fn xwayland_uses_per_output_native_space(&self) -> bool {
        self.xwayland_scale_mode.uses_per_output_native_space()
    }

    #[must_use]
    pub fn is_xwayland_client(&self, client: &Client) -> bool {
        client.get_data::<XWaylandClientData>().is_some()
            || self.xwayland_client.as_ref().is_some_and(|xw| xw == client)
    }

    #[must_use]
    pub const fn xwayland_output_space(&self) -> &XWaylandOutputSpace {
        &self.xwayland_output_space
    }

    #[must_use]
    pub fn xwayland_scale_for_output(&self, output_id: OutputId) -> (f64, f64) {
        if !self.xwayland_uses_per_output_native_space() {
            return (1.0, 1.0);
        }
        self.xwayland_output_space
            .entry_for_output(output_id)
            .or_else(|| self.xwayland_output_space.entries().first())
            .map_or((1.0, 1.0), |e| (e.scale_x, e.scale_y))
    }

    #[must_use]
    pub fn xwayland_scale_for_window(&self, win_id: WindowId) -> (f64, f64) {
        if !self.xwayland_uses_per_output_native_space() {
            return (1.0, 1.0);
        }
        let oid = self
            .core
            .output_for_window(win_id)
            .or_else(|| self.primary_output().map(|o| o.id));
        oid.map_or((1.0, 1.0), |id| self.xwayland_scale_for_output(id))
    }

    #[must_use]
    pub fn xwayland_scale_for_x11_surface(&self, surface: &X11Surface) -> (f64, f64) {
        if !self.xwayland_uses_per_output_native_space() {
            return (1.0, 1.0);
        }
        if let Some(&win_id) = self.x11_to_window.get(&surface.window_id()) {
            return self.xwayland_scale_for_window(win_id);
        }
        self.xwayland_output_space
            .entry_for_x11_rect(surface.geometry())
            .or_else(|| {
                self.primary_output()
                    .and_then(|o| self.xwayland_output_space.entry_for_output(o.id))
            })
            .or_else(|| self.xwayland_output_space.entries().first())
            .map_or((1.0, 1.0), |e| (e.scale_x, e.scale_y))
    }

    fn is_x11_surface(&self, win_id: WindowId, surface: &WlSurface) -> bool {
        matches!(self.windows.get(&win_id), Some(ManagedWindow::X11(_)))
            || surface
                .client()
                .as_ref()
                .is_some_and(|c| self.is_xwayland_client(c))
    }

    #[must_use]
    pub fn xwayland_surface_scale(&self, surface: &WlSurface) -> Option<(f64, f64)> {
        if !self.xwayland_uses_per_output_native_space() {
            return None;
        }
        if let Some(&win_id) = self.surface_to_window.get(&surface.id())
            && self.is_x11_surface(win_id, surface)
        {
            return Some(self.xwayland_scale_for_window(win_id));
        }
        if let Some(or_win) = self
            .override_redirect_windows
            .iter()
            .rev()
            .find(|w| w.wl_surface().as_ref() == Some(surface))
        {
            return Some(self.xwayland_scale_for_x11_surface(or_win));
        }
        None
    }

    #[must_use]
    pub fn xwayland_pointer_scale_for_x11(&self, surface: &X11Surface) -> Option<(f64, f64)> {
        if !self.xwayland_uses_per_output_native_space() {
            return None;
        }
        Some(self.xwayland_scale_for_x11_surface(surface))
    }

    #[must_use]
    pub fn logical_rect_to_x11(
        &self,
        rect: Rect,
        preferred_output: Option<OutputId>,
    ) -> Rectangle<i32, Logical> {
        if self.xwayland_uses_per_output_native_space() {
            self.xwayland_output_space
                .logical_rect_to_x11(rect, preferred_output)
        } else {
            rounded_rect(rect)
        }
    }

    #[must_use]
    pub fn x11_rect_to_logical(
        &self,
        rect: Rectangle<i32, Logical>,
        preferred_output: Option<OutputId>,
    ) -> Rect {
        if !self.xwayland_uses_per_output_native_space() {
            return unscaled_rect(rect);
        }
        self.xwayland_output_space
            .x11_rect_to_logical(rect, preferred_output)
    }

    #[must_use]
    pub fn x11_surface_logical_rect(&self, surface: &X11Surface) -> Rect {
        if !self.xwayland_uses_per_output_native_space() {
            return unscaled_rect(surface.geometry());
        }
        let preferred_output = self
            .x11_to_window
            .get(&surface.window_id())
            .and_then(|&win_id| self.core.output_for_window(win_id));
        self.x11_rect_to_logical(surface.geometry(), preferred_output)
    }
}
