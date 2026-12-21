// SPDX-License-Identifier: MIT

//! Wayland bindings and event observations, local to each client connection.

use kylver_protocol::wayland::client::{
    kylver_rune_surface_manager_v1::KylverRuneSurfaceManagerV1,
    kylver_rune_surface_v1::{self, KylverRuneSurfaceV1},
    kylver_shell_manager_v1::KylverShellManagerV1,
    kylver_shell_panel_v1::KylverShellPanelV1,
};
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle, delegate_noop,
    protocol::{
        wl_buffer::WlBuffer,
        wl_compositor::WlCompositor,
        wl_keyboard::{self, WlKeyboard},
        wl_output::WlOutput,
        wl_pointer::{self, WlPointer},
        wl_registry::{self, WlRegistry},
        wl_seat::WlSeat,
        wl_shm::WlShm,
        wl_shm_pool::WlShmPool,
        wl_surface::WlSurface,
    },
};
use wayland_protocols::{
    ext::session_lock::v1::client::{
        ext_session_lock_manager_v1::ExtSessionLockManagerV1,
        ext_session_lock_surface_v1::{self, ExtSessionLockSurfaceV1},
        ext_session_lock_v1::{self, ExtSessionLockV1},
    },
    wp::fractional_scale::v1::client::{
        wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
        wp_fractional_scale_v1::{self, WpFractionalScaleV1},
    },
    xdg::shell::client::{
        xdg_surface::{self, XdgSurface},
        xdg_toplevel::XdgToplevel,
        xdg_wm_base::{self, XdgWmBase},
    },
};

#[derive(Clone, Copy, Default)]
pub(super) enum Role {
    #[default]
    App,
    ShellBar,
    Locker,
    Screencopy,
}

#[derive(Default)]
pub(super) struct InputEvents {
    pub keys: usize,
    pub pointer: usize,
}

impl InputEvents {
    pub fn assert_silent(&self, client: &str) {
        assert_eq!(
            self.keys, 0,
            "{client} must receive ZERO key events while locked"
        );
        assert_eq!(
            self.pointer, 0,
            "{client} must receive ZERO pointer events while locked"
        );
    }
}

#[derive(Default)]
pub(super) struct Events {
    pub role: Role,
    pub compositor: Option<WlCompositor>,
    pub shm: Option<WlShm>,
    pub output: Option<WlOutput>,
    pub wm_base: Option<XdgWmBase>,
    pub shell_manager: Option<KylverShellManagerV1>,
    pub lock_manager: Option<ExtSessionLockManagerV1>,
    pub rune_manager: Option<KylverRuneSurfaceManagerV1>,
    pub fractional_scale_manager: Option<WpFractionalScaleManagerV1>,
    pub screencopy_global: Option<(u32, u32)>,
    seat: Option<WlSeat>,
    keyboard: Option<WlKeyboard>,
    pointer: Option<WlPointer>,
    pub input: InputEvents,
    pub configured: bool,
    pub locked: bool,
    pub finished: bool,
    pub last_configure: Option<(u32, u32, u32)>,
    pub last_preferred_scale: Option<u32>,
    pub frame_dones: Vec<(u32, u32)>,
}

impl Events {
    pub fn new(role: Role) -> Self {
        Self {
            role,
            ..Self::default()
        }
    }

    fn bind_global(
        &mut self,
        event: wl_registry::Event,
        registry: &WlRegistry,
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
        use Role::{App, Locker, Screencopy, ShellBar};
        match (self.role, interface.as_str()) {
            (Locker | Screencopy, "wl_output") if self.output.is_none() => {
                self.output = Some(registry.bind(name, version.min(4), qh, ()));
            }
            (Screencopy, "zwlr_screencopy_manager_v1") => {
                self.screencopy_global = Some((name, version));
            }
            (Screencopy, _) => {}
            (_, "wl_compositor") => {
                self.compositor = Some(registry.bind(name, version.min(6), qh, ()));
            }
            (_, "wl_seat") => {
                let seat: WlSeat = registry.bind(name, version.min(7), qh, ());
                self.keyboard = Some(seat.get_keyboard(qh, ()));
                self.pointer = Some(seat.get_pointer(qh, ()));
                self.seat = Some(seat);
            }
            (App | Locker, "wl_shm") => {
                self.shm = Some(registry.bind(name, version.min(1), qh, ()));
            }
            (App, "xdg_wm_base") => {
                self.wm_base = Some(registry.bind(name, version.min(5), qh, ()));
            }
            (ShellBar, "kylver_shell_manager_v1") => {
                self.shell_manager = Some(registry.bind(name, version.min(4), qh, ()));
            }
            (Locker, "ext_session_lock_manager_v1") => {
                self.lock_manager = Some(registry.bind(name, version.min(1), qh, ()));
            }
            (Locker, "kylver_rune_surface_manager_v1") => {
                self.rune_manager = Some(registry.bind(name, version.min(1), qh, ()));
            }
            (Locker, "wp_fractional_scale_manager_v1") => {
                self.fractional_scale_manager = Some(registry.bind(name, version.min(1), qh, ()));
            }
            _ => {}
        }
    }

    fn key(&mut self, event: wl_keyboard::Event) {
        if matches!(event, wl_keyboard::Event::Key { .. }) {
            self.input.keys += 1;
        }
    }

    fn pointer(&mut self, event: wl_pointer::Event) {
        if matches!(
            event,
            wl_pointer::Event::Motion { .. } | wl_pointer::Event::Button { .. }
        ) {
            self.input.pointer += 1;
        }
    }

    fn ping(&mut self, event: xdg_wm_base::Event, wm: &XdgWmBase) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm.pong(serial);
        }
    }

    fn configure_app(&mut self, event: xdg_surface::Event, surface: &XdgSurface) {
        if let xdg_surface::Event::Configure { serial } = event {
            surface.ack_configure(serial);
            self.configured = true;
        }
    }

    fn lock_event(&mut self, event: ext_session_lock_v1::Event) {
        match event {
            ext_session_lock_v1::Event::Locked => self.locked = true,
            ext_session_lock_v1::Event::Finished => self.finished = true,
            _ => {}
        }
    }

    fn configure_lock(
        &mut self,
        event: ext_session_lock_surface_v1::Event,
        surface: &ExtSessionLockSurfaceV1,
    ) {
        if let ext_session_lock_surface_v1::Event::Configure {
            serial,
            width,
            height,
        } = event
        {
            surface.ack_configure(serial);
            self.last_configure = Some((serial, width, height));
        }
    }

    fn preferred_scale(&mut self, event: wp_fractional_scale_v1::Event) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            self.last_preferred_scale = Some(scale);
        }
    }

    fn frame_done(&mut self, event: kylver_rune_surface_v1::Event) {
        if let kylver_rune_surface_v1::Event::FrameDone {
            slot_idx,
            frame_seq,
        } = event
        {
            self.frame_dones.push((slot_idx, frame_seq));
        }
    }
}

// Adapt Wayland's fixed Dispatch signature to the inputs of each handler.
macro_rules! dispatch {
    ($proxy:ty => $handler:ident $(, $arg:ident)*) => {
        impl Dispatch<$proxy, ()> for Events {
            fn event(
                state: &mut Self,
                _proxy: &$proxy,
                event: <$proxy as Proxy>::Event,
                _: &(),
                _: &Connection,
                _queue: &QueueHandle<Self>,
            ) {
                state.$handler(event $(, dispatch!(@arg $arg _proxy _queue))*);
            }
        }
    };
    (@arg proxy $p:ident $q:ident) => { $p };
    (@arg queue $p:ident $q:ident) => { $q };
}

dispatch!(WlRegistry => bind_global, proxy, queue);
dispatch!(WlKeyboard => key);
dispatch!(WlPointer => pointer);
dispatch!(XdgWmBase => ping, proxy);
dispatch!(XdgSurface => configure_app, proxy);
dispatch!(ExtSessionLockV1 => lock_event);
dispatch!(ExtSessionLockSurfaceV1 => configure_lock, proxy);
dispatch!(WpFractionalScaleV1 => preferred_scale);
dispatch!(KylverRuneSurfaceV1 => frame_done);

delegate_noop!(Events: ignore WlCompositor);
delegate_noop!(Events: ignore WlSurface);
delegate_noop!(Events: ignore WlShm);
delegate_noop!(Events: ignore WlShmPool);
delegate_noop!(Events: ignore WlBuffer);
delegate_noop!(Events: ignore WlSeat);
delegate_noop!(Events: ignore WlOutput);
delegate_noop!(Events: ignore XdgToplevel);
delegate_noop!(Events: ignore KylverShellManagerV1);
delegate_noop!(Events: ignore KylverShellPanelV1);
delegate_noop!(Events: ignore ExtSessionLockManagerV1);
delegate_noop!(Events: ignore KylverRuneSurfaceManagerV1);
delegate_noop!(Events: ignore WpFractionalScaleManagerV1);
