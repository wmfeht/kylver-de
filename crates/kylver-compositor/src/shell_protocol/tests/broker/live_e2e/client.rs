// SPDX-License-Identifier: MIT

use std::fs;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::sync::Arc;

use kylver_core::WindowId;
use smithay::reexports::wayland_server::Display;
use wayland_client::protocol::{
    wl_buffer::WlBuffer,
    wl_compositor::WlCompositor,
    wl_keyboard::{self, WlKeyboard},
    wl_pointer::{self, WlPointer},
    wl_registry::{self, WlRegistry},
    wl_seat::{self, WlSeat},
    wl_shm::WlShm,
    wl_shm_pool::WlShmPool,
    wl_surface::WlSurface as ClientSurface,
};
use wayland_client::{
    Connection, EventQueue, QueueHandle, WEnum, delegate_dispatch, delegate_noop,
};
use wayland_protocols::xdg::shell::client::{
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::{self, XdgToplevel},
    xdg_wm_base::{self, XdgWmBase},
};

use crate::shell_protocol::test_client::{HandleEvent, TestDispatch};
use crate::state::{ClientState, KylverState};

pub(super) const DEMO_APP_ID: &str = "org.kylver.live.demo";

#[derive(Default)]
pub(super) struct E2eApp {
    pub(super) compositor: Option<WlCompositor>,
    pub(super) shm: Option<WlShm>,
    pub(super) wm_base: Option<XdgWmBase>,
    pub(super) seat: Option<WlSeat>,
    pub(super) keyboard: Option<WlKeyboard>,
    pub(super) pointer: Option<WlPointer>,
    pub(super) keys: Vec<(u32, u32)>,
    pub(super) pointer_buttons: Vec<(u32, u32)>,
}

delegate_dispatch!(E2eApp: [WlRegistry: ()] => TestDispatch);
delegate_dispatch!(E2eApp: [XdgWmBase: ()] => TestDispatch);
delegate_dispatch!(E2eApp: [XdgSurface: ()] => TestDispatch);
delegate_dispatch!(E2eApp: [XdgToplevel: ()] => TestDispatch);
delegate_dispatch!(E2eApp: [WlSeat: ()] => TestDispatch);
delegate_dispatch!(E2eApp: [WlKeyboard: ()] => TestDispatch);
delegate_dispatch!(E2eApp: [WlPointer: ()] => TestDispatch);
delegate_noop!(E2eApp: ignore WlCompositor);
delegate_noop!(E2eApp: ignore WlShm);
delegate_noop!(E2eApp: ignore WlShmPool);
delegate_noop!(E2eApp: ignore WlBuffer);
delegate_noop!(E2eApp: ignore ClientSurface);

macro_rules! delegate_simple_event {
    ($ty:ty, $pat:pat => |$target:ident| $body:expr) => {
        impl HandleEvent<$ty> for E2eApp {
            fn handle(
                &mut self,
                event: <$ty as wayland_client::Proxy>::Event,
                (): &(),
                ($target, _): (&$ty, &QueueHandle<Self>),
            ) {
                if let $pat = event {
                    $body;
                }
            }
        }
    };
}

macro_rules! delegate_input_event {
    ($ty:ty, $field:ident, $pat:pat => ($code:expr, $state:expr)) => {
        impl HandleEvent<$ty> for E2eApp {
            fn handle(
                &mut self,
                event: <$ty as wayland_client::Proxy>::Event,
                (): &(),
                _: (&$ty, &QueueHandle<Self>),
            ) {
                if let $pat = event
                    && let WEnum::Value(value) = $state
                {
                    self.$field.push(($code, u32::from(value)));
                }
            }
        }
    };
}

delegate_simple_event!(XdgWmBase, xdg_wm_base::Event::Ping { serial } => |wm| wm.pong(serial));
delegate_simple_event!(XdgSurface, xdg_surface::Event::Configure { serial } => |surf| surf.ack_configure(serial));
delegate_input_event!(WlKeyboard, keys, wl_keyboard::Event::Key { key, state, .. } => (key, state));
delegate_input_event!(WlPointer, pointer_buttons, wl_pointer::Event::Button { button, state, .. } => (button, state));

impl HandleEvent<WlRegistry> for E2eApp {
    fn handle(
        &mut self,
        event: wl_registry::Event,
        (): &(),
        (registry, qh): (&WlRegistry, &QueueHandle<Self>),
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
            "wl_compositor" => self.compositor = Some(registry.bind(name, version.min(6), qh, ())),
            "wl_shm" => self.shm = Some(registry.bind(name, version.min(1), qh, ())),
            "xdg_wm_base" => self.wm_base = Some(registry.bind(name, version.min(6), qh, ())),
            "wl_seat" => self.seat = Some(registry.bind(name, version.min(8), qh, ())),
            _ => {}
        }
    }
}

impl HandleEvent<XdgToplevel> for E2eApp {
    fn handle(
        &mut self,
        _event: xdg_toplevel::Event,
        (): &(),
        _: (&XdgToplevel, &QueueHandle<Self>),
    ) {
    }
}

impl HandleEvent<WlSeat> for E2eApp {
    fn handle(
        &mut self,
        event: wl_seat::Event,
        (): &(),
        (seat, qh): (&WlSeat, &QueueHandle<Self>),
    ) {
        let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        else {
            return;
        };
        if caps.contains(wl_seat::Capability::Keyboard) && self.keyboard.is_none() {
            self.keyboard = Some(seat.get_keyboard(qh, ()));
        }
        if caps.contains(wl_seat::Capability::Pointer) && self.pointer.is_none() {
            self.pointer = Some(seat.get_pointer(qh, ()));
        }
    }
}

pub(super) struct MappedClient {
    pub(super) id: WindowId,
    _surface: ClientSurface,
    _xdg_surface: XdgSurface,
    _toplevel: XdgToplevel,
    _buffer: WlBuffer,
    _pool: WlShmPool,
    _file: fs::File,
}

pub(super) struct AppConnection {
    conn: Connection,
    eq: EventQueue<E2eApp>,
    pub(super) app: E2eApp,
}

impl AppConnection {
    pub(super) fn connect(display: &Display<KylverState>) -> Self {
        let (srv, cli) = UnixStream::pair().expect("wayland pair");
        cli.set_nonblocking(true).expect("nonblocking client");
        display
            .handle()
            .insert_client(srv, Arc::new(ClientState::default()))
            .expect("insert client");
        let conn = Connection::from_socket(cli).expect("client connection");
        let eq = conn.new_event_queue::<E2eApp>();
        let _reg = conn.display().get_registry(&eq.handle(), ());
        Self {
            conn,
            eq,
            app: E2eApp::default(),
        }
    }

    pub(super) fn pump(&mut self, display: &mut Display<KylverState>, state: &mut KylverState) {
        let _ = self.conn.flush();
        display.dispatch_clients(state).expect("dispatch clients");
        display.flush_clients().expect("flush clients");
        let _ = self.eq.dispatch_pending(&mut self.app);
        if let Some(guard) = self.conn.prepare_read() {
            let _ = guard.read();
        }
        let _ = self.eq.dispatch_pending(&mut self.app);
    }

    pub(super) fn map_window(
        &mut self,
        (display, state): (&mut Display<KylverState>, &mut KylverState),
        app_id: &str,
        size: (i32, i32),
    ) -> MappedClient {
        for _ in 0..4 {
            self.pump(display, state);
        }
        let qh = self.eq.handle();
        let comp = self.app.compositor.as_ref().expect("compositor").clone();
        let wm = self.app.wm_base.as_ref().expect("wm_base").clone();
        let surface = comp.create_surface(&qh, ());
        let xdg_surface = wm.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg_surface.get_toplevel(&qh, ());
        toplevel.set_app_id(app_id.to_owned());
        toplevel.set_title(format!("title-{app_id}"));
        surface.commit();
        for _ in 0..4 {
            self.pump(display, state);
        }
        let (buffer, pool, file) = attach_shm(&self.app, &qh, &surface, size);
        for _ in 0..6 {
            self.pump(display, state);
        }
        let id = state
            .core
            .window_order()
            .iter()
            .rev()
            .copied()
            .find(|wid| {
                state
                    .windows
                    .get(wid)
                    .map(crate::state::managed_window_metadata)
                    .is_some_and(|(a, _)| a == app_id)
            })
            .expect("mapped window id");
        state.focus_window(id);
        for _ in 0..4 {
            self.pump(display, state);
        }
        MappedClient {
            id,
            _surface: surface,
            _xdg_surface: xdg_surface,
            _toplevel: toplevel,
            _buffer: buffer,
            _pool: pool,
            _file: file,
        }
    }
}

fn attach_shm(
    app: &E2eApp,
    qh: &QueueHandle<E2eApp>,
    surface: &ClientSurface,
    (width, height): (i32, i32),
) -> (WlBuffer, WlShmPool, fs::File) {
    let shm = app.shm.as_ref().expect("shm");
    let size = (width * height * 4) as usize;
    let file = tempfile::tempfile().expect("shm file");
    file.set_len(size as u64).expect("set_len");
    let pool = shm.create_pool(file.as_fd(), size as i32, qh, ());
    let buffer = pool.create_buffer(
        0,
        width,
        height,
        width * 4,
        wayland_client::protocol::wl_shm::Format::Argb8888,
        qh,
        (),
    );
    surface.attach(Some(&buffer), 0, 0);
    surface.damage_buffer(0, 0, width, height);
    surface.commit();
    (buffer, pool, file)
}
