// SPDX-License-Identifier: MIT

//! XWayland (`X11`) window manager, override-redirect popup support, and bidirectional
//! Wayland ↔ X11 clipboard bridge for Steam, Proton/DXVK games, and legacy X11 apps.
//! The public API and Smithay XWM callbacks adapt protocol arguments to the
//! geometry, window lifecycle, input and selection policies below.

use std::os::fd::OwnedFd;

use kylver_core::OutputId;
use smithay::{
    utils::{Logical, Rectangle},
    wayland::selection::SelectionTarget,
    xwayland::{
        X11Surface, X11Wm, XwmHandler,
        xwm::{Reorder, ResizeEdge, WmWindowProperty, XwmId},
    },
};
use tracing::{debug, warn};

use crate::state::KylverState;

mod configure;
mod coordinates;
mod cursor;
mod handlers;
mod host;
mod lifecycle;
mod output_space;
mod placement;
mod scale;
mod selection;
mod supervisor;
mod windows;
mod xrdb;

pub use cursor::{
    MAX_CURSOR_THEME_BYTES, is_valid_cursor_theme, sanitize_cursor_theme,
    sync_cursor_activation_environment,
};
pub use host::XWaylandHost;
pub use output_space::{XWaylandOutputEntry, XWaylandOutputSpace, XWaylandOutputSpec};
pub use placement::should_auto_float_x11;
pub use scale::{
    XSETTINGS_UNSCALED_DPI, XWaylandScaleMode, compute_xwayland_scale, xft_dpi_for_scale,
};
pub use selection::XWaylandSelectionBridge;
pub use supervisor::{
    XWaylandRestartDecision, XWaylandRestartPolicy, XWaylandSupervisor, XWaylandSupervisorStatus,
};
pub use windows::{ManagedWindow, should_hide_x11_window, x11_hidden_transition};

// Keep existing tracing filters working across the XWayland submodules.
const LOG_TARGET: &str = module_path!();

impl XWaylandOutputSpace {
    /// Converts an X11 physical pixel `(width, height)` size on `preferred_output` into rounded
    /// logical dimensions (preserving `0` for unconstrained hints when `preserve_zero` is `true`).
    #[must_use]
    pub fn x11_size_to_logical(
        &self,
        width: i32,
        height: i32,
        preferred_output: Option<OutputId>,
        preserve_zero: bool,
    ) -> (i32, i32) {
        self.logical_size((width, height), preferred_output, preserve_zero)
    }
}

impl XwmHandler for KylverState {
    fn xwm_state(&mut self, _xwm: XwmId) -> &mut X11Wm {
        self.xwm
            .as_mut()
            .expect("X11Wm active during XwmHandler callback")
    }

    fn new_window(&mut self, _xwm: XwmId, window: X11Surface) {
        debug!(x11_id = window.window_id(), "new X11 window created");
    }

    fn new_override_redirect_window(&mut self, _xwm: XwmId, window: X11Surface) {
        debug!(
            x11_id = window.window_id(),
            "new X11 override-redirect window created"
        );
    }

    fn map_window_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Err(err) = window.set_mapped(true) {
            warn!(
                x11_id = window.window_id(),
                error = %err,
                "failed to map X11 window"
            );
            return;
        }
        self.register_managed_x11_window(window);
    }

    fn mapped_override_redirect_window(&mut self, _xwm: XwmId, window: X11Surface) {
        self.map_x11_popup(window);
    }

    fn unmapped_window(&mut self, _xwm: XwmId, window: X11Surface) {
        if !window.is_override_redirect() {
            let _ = window.set_mapped(false);
        }
        self.remove_x11_window(&window);
    }

    fn destroyed_window(&mut self, _xwm: XwmId, window: X11Surface) {
        self.remove_x11_window(&window);
    }

    fn configure_request(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        x: Option<i32>,
        y: Option<i32>,
        w: Option<u32>,
        h: Option<u32>,
        _reorder: Option<Reorder>,
    ) {
        self.configure_x11_window(&window, (x, y), (w, h));
    }

    fn configure_notify(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        geometry: Rectangle<i32, Logical>,
        _above: Option<u32>,
    ) {
        if window.is_override_redirect() {
            self.update_popup_outputs(&window, geometry);
        }
        self.needs_redraw = true;
    }

    fn property_notify(&mut self, _xwm: XwmId, window: X11Surface, property: WmWindowProperty) {
        if matches!(property, WmWindowProperty::Title | WmWindowProperty::Class)
            && let Some(&win_id) = self.x11_to_window.get(&window.window_id())
        {
            let _ = self.sync_window_metadata(win_id);
        } else if matches!(property, WmWindowProperty::NormalHints)
            && let Some(&win_id) = self.x11_to_window.get(&window.window_id())
        {
            let _ = self.sync_window_size_hints(win_id);
        } else if matches!(property, WmWindowProperty::TransientFor)
            && let Some(&win_id) = self.x11_to_window.get(&window.window_id())
        {
            self.notify_window_hdr_changed(win_id);
        }
    }

    fn maximize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        self.set_x11_maximized(&window, true);
    }

    fn unmaximize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        self.set_x11_maximized(&window, false);
    }

    fn fullscreen_request(&mut self, _xwm: XwmId, window: X11Surface) {
        self.set_x11_fullscreen(&window, true);
    }

    fn unfullscreen_request(&mut self, _xwm: XwmId, window: X11Surface) {
        self.set_x11_fullscreen(&window, false);
    }

    fn resize_request(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        _button: u32,
        resize_edge: ResizeEdge,
    ) {
        self.begin_x11_resize(&window, resize_edge);
    }

    fn move_request(&mut self, _xwm: XwmId, window: X11Surface, _button: u32) {
        self.begin_x11_move(&window);
    }

    fn allow_selection_access(&mut self, _xwm: XwmId, _selection: SelectionTarget) -> bool {
        self.is_keyboard_focused_on_xwayland()
    }

    fn send_selection(
        &mut self,
        _xwm: XwmId,
        selection: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
    ) {
        self.send_x11_selection(selection, mime_type, fd);
    }

    fn new_selection(&mut self, xwm: XwmId, selection: SelectionTarget, mime_types: Vec<String>) {
        self.accept_x11_selection(xwm, selection, mime_types);
    }

    fn cleared_selection(&mut self, xwm: XwmId, selection: SelectionTarget) {
        self.clear_x11_selection(xwm, selection);
    }

    fn disconnected(&mut self, xwm: XwmId) {
        warn!("X11Wm disconnected from XWayland");
        self.disconnect_x11_selections(xwm);
        self.request_xwayland_restart();
        self.disconnect_x11_windows();
    }
}

#[cfg(test)]
mod tests {
    use wayland_client::{
        Connection, Dispatch, QueueHandle,
        protocol::{
            wl_compositor::WlCompositor,
            wl_registry::{self, WlRegistry},
            wl_seat::WlSeat,
            wl_surface::WlSurface,
        },
    };
    use wayland_protocols::ext::data_control::v1::client::{
        ext_data_control_device_v1::{self, ExtDataControlDeviceV1},
        ext_data_control_manager_v1::ExtDataControlManagerV1,
        ext_data_control_offer_v1::ExtDataControlOfferV1,
        ext_data_control_source_v1::ExtDataControlSourceV1,
    };

    mod focus;
    mod output_space;
    mod scale;
    mod selection;
    mod supervisor;
    mod visibility;

    /// Client-side protocol bindings for both native and simulated XWayland clients.
    #[derive(Default)]
    struct TestApp {
        compositor: Option<WlCompositor>,
        seat: Option<WlSeat>,
        dc_mgr: Option<ExtDataControlManagerV1>,
        dc_dev: Option<ExtDataControlDeviceV1>,
    }

    impl Dispatch<WlRegistry, ()> for TestApp {
        fn event(
            state: &mut Self,
            reg: &WlRegistry,
            event: wl_registry::Event,
            (): &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = event
            else {
                return;
            };
            match interface.as_str() {
                "wl_compositor" => state.compositor = Some(reg.bind(name, version.min(6), qh, ())),
                "wl_seat" => state.seat = Some(reg.bind(name, version.min(9), qh, ())),
                "ext_data_control_manager_v1" => {
                    state.dc_mgr = Some(reg.bind(name, version.min(1), qh, ()));
                }
                _ => {}
            }
        }
    }

    wayland_client::delegate_noop!(TestApp: ignore WlCompositor);
    wayland_client::delegate_noop!(TestApp: ignore WlSurface);
    wayland_client::delegate_noop!(TestApp: ignore WlSeat);
    wayland_client::delegate_noop!(TestApp: ignore ExtDataControlManagerV1);
    wayland_client::delegate_noop!(TestApp: ignore ExtDataControlOfferV1);
    wayland_client::delegate_noop!(TestApp: ignore ExtDataControlSourceV1);

    impl Dispatch<ExtDataControlDeviceV1, ()> for TestApp {
        fn event(
            _: &mut Self,
            _: &ExtDataControlDeviceV1,
            _: ext_data_control_device_v1::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
        wayland_client::event_created_child!(TestApp, ExtDataControlDeviceV1, [
            ext_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ExtDataControlOfferV1, ()),
        ]);
    }
}
