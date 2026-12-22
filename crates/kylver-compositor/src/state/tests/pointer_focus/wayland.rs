// SPDX-License-Identifier: MIT

//! Socket-backed Wayland fixtures shared by the input scenarios.

use super::*;
use rustix::fs::{MemfdFlags, memfd_create};
use smithay::reexports::wayland_server::Client;
use std::{ffi::CStr, os::fd::AsFd};
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle,
    protocol::{
        wl_buffer::WlBuffer,
        wl_compositor::WlCompositor,
        wl_registry::{self, WlRegistry},
        wl_seat::WlSeat,
        wl_shm::{Format, WlShm},
        wl_shm_pool::WlShmPool,
        wl_surface::WlSurface,
    },
};
use wayland_protocols::xdg::shell::client::{
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::XdgToplevel,
    xdg_wm_base::{self, XdgWmBase},
};

// All input fixtures dispatch unit data. Adapt the fixed Wayland callback to
// each handler's inputs, including protocol objects created by server events.
macro_rules! dispatch_event {
    ($client:ty, $proxy:ty, |$state:tt, $object:tt, $event:tt, $queue:tt| $call:expr
        $(, [$($opcode:path => $child:ty),+ $(,)?])?
    ) => {
        impl wayland_client::Dispatch<$proxy, ()> for $client {
            fn event(
                $state: &mut Self,
                $object: &$proxy,
                $event: <$proxy as wayland_client::Proxy>::Event,
                _: &(),
                _: &wayland_client::Connection,
                $queue: &wayland_client::QueueHandle<Self>,
            ) {
                $call
            }
            $(wayland_client::event_created_child!($client, $proxy, [
                $($opcode => ($child, ())),+
            ]);)?
        }
    };
}
pub(in crate::state::tests) use dispatch_event;

pub(in crate::state::tests) fn ack_configure(surface: &XdgSurface, event: xdg_surface::Event) {
    if let xdg_surface::Event::Configure { serial } = event {
        surface.ack_configure(serial);
    }
}

pub(in crate::state::tests) fn pong(wm: &XdgWmBase, event: xdg_wm_base::Event) {
    if let xdg_wm_base::Event::Ping { serial } = event {
        wm.pong(serial);
    }
}

pub(in crate::state::tests) struct TestClient<C> {
    pub data: C,
    pub server: Client,
    conn: Connection,
    queue: EventQueue<C>,
}

impl<C: Dispatch<WlRegistry, ()> + 'static> TestClient<C> {
    pub fn new(display: &Display<KylverState>, data: C) -> Self {
        let (socket, peer) = UnixStream::pair().expect("socket pair");
        socket.set_nonblocking(true).expect("nonblocking server");
        peer.set_nonblocking(true).expect("nonblocking client");
        let server = display
            .handle()
            .insert_client(socket, Arc::new(ClientState::default()))
            .expect("insert client");
        let conn = Connection::from_socket(peer).expect("connect client");
        let queue = conn.new_event_queue();
        let _registry = conn.display().get_registry(&queue.handle(), ());
        Self {
            data,
            server,
            conn,
            queue,
        }
    }

    pub fn handle(&self) -> QueueHandle<C> {
        self.queue.handle()
    }

    pub fn pump(
        &mut self,
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        rounds: usize,
    ) {
        for _ in 0..rounds {
            Self::dispatch(display, state, &mut [self]);
        }
    }

    pub fn pump_pair(
        &mut self,
        other: &mut Self,
        display: &mut Display<KylverState>,
        state: &mut KylverState,
    ) {
        for _ in 0..4 {
            Self::dispatch(display, state, &mut [self, other]);
        }
    }

    fn dispatch(
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        clients: &mut [&mut Self],
    ) {
        // Flush both clients before the compositor sees either one's requests.
        for client in clients.iter() {
            client.conn.flush().expect("flush client");
        }
        display.dispatch_clients(state).expect("dispatch server");
        display.flush_clients().expect("flush server");
        for client in clients.iter_mut() {
            if let Some(guard) = client.queue.prepare_read() {
                // A round with no incoming events can return WouldBlock.
                let _ = guard.read();
            }
            client
                .queue
                .dispatch_pending(&mut client.data)
                .expect("dispatch client");
        }
    }
}

pub(in crate::state::tests) struct TestWindow {
    pub surface: WlSurface,
    pub xdg: XdgSurface,
    top: XdgToplevel,
}

impl TestWindow {
    pub fn new<C>(compositor: &WlCompositor, wm: &XdgWmBase, qh: &QueueHandle<C>) -> Self
    where
        C: Dispatch<WlSurface, ()> + Dispatch<XdgSurface, ()> + Dispatch<XdgToplevel, ()> + 'static,
    {
        let surface = compositor.create_surface(qh, ());
        let xdg = wm.get_xdg_surface(&surface, qh, ());
        let top = xdg.get_toplevel(qh, ());
        Self { surface, xdg, top }
    }

    pub fn attach(&self, buffer: &WlBuffer) {
        self.surface.attach(Some(buffer), 0, 0);
        self.surface.commit();
    }

    pub fn destroy(self) {
        self.top.destroy();
        self.xdg.destroy();
        self.surface.destroy();
    }
}

// Clients mapping shared-memory buffers use the same registry versions.
#[derive(Default)]
pub(in crate::state::tests) struct ShmGlobals {
    pub compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    wm_base: Option<XdgWmBase>,
    seat: Option<WlSeat>,
}

impl ShmGlobals {
    pub fn bind<C>(
        &mut self,
        registry: &WlRegistry,
        event: &wl_registry::Event,
        qh: &QueueHandle<C>,
    ) where
        C: Dispatch<WlCompositor, ()>
            + Dispatch<WlShm, ()>
            + Dispatch<XdgWmBase, ()>
            + Dispatch<WlSeat, ()>
            + 'static,
    {
        let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        else {
            return;
        };
        let (name, version) = (*name, *version);
        match interface.as_str() {
            "wl_compositor" => self.compositor = Some(registry.bind(name, version.min(5), qh, ())),
            "wl_shm" => self.shm = Some(registry.bind(name, version.min(1), qh, ())),
            "xdg_wm_base" => self.wm_base = Some(registry.bind(name, version.min(3), qh, ())),
            "wl_seat" => self.seat = Some(registry.bind(name, version.min(9), qh, ())),
            _ => {}
        }
    }

    pub fn seat(&self) -> &WlSeat {
        self.seat.as_ref().expect("wl_seat")
    }

    pub fn wm_base(&self) -> &XdgWmBase {
        self.wm_base.as_ref().expect("xdg_wm_base")
    }

    pub fn window<C>(&self, qh: &QueueHandle<C>) -> TestWindow
    where
        C: Dispatch<WlSurface, ()> + Dispatch<XdgSurface, ()> + Dispatch<XdgToplevel, ()> + 'static,
    {
        TestWindow::new(
            self.compositor.as_ref().expect("wl_compositor"),
            self.wm_base.as_ref().expect("xdg_wm_base"),
            qh,
        )
    }

    pub fn buffer<C>(
        &self,
        qh: &QueueHandle<C>,
        name: &CStr,
        (width, height): (i32, i32),
    ) -> (WlShmPool, WlBuffer)
    where
        C: Dispatch<WlShmPool, ()> + Dispatch<WlBuffer, ()> + 'static,
    {
        let file = std::fs::File::from(memfd_create(name, MemfdFlags::CLOEXEC).expect("memfd"));
        let len = width * height * 4;
        file.set_len(len.try_into().expect("buffer size"))
            .expect("set_len");
        let shm = self.shm.as_ref().expect("wl_shm");
        let pool = shm.create_pool(file.as_fd(), len, qh, ());
        let buffer = pool.create_buffer(0, width, height, width * 4, Format::Argb8888, qh, ());
        (pool, buffer)
    }
}

pub(in crate::state::tests) fn settle(state: &mut KylverState) {
    for _ in 0..180 {
        if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
            break;
        }
    }
}
