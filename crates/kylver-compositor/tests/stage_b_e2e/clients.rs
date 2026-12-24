// SPDX-License-Identifier: MIT

//! In-process Wayland server and independently pumped app and trusted shell connections.

use std::{
    fs::File,
    io::Write,
    os::{fd::AsFd, unix::net::UnixStream},
    path::Path,
    sync::Arc,
};

use kylver_compositor::{
    state::{ClientState, KylverState},
    xwayland::ManagedWindow,
};
use kylver_core::{Action, Rect, Size, WindowId};
use kylver_gpu::ClientBufferId;
use smithay::{
    backend::renderer::utils::with_renderer_surface_state,
    reexports::wayland_server::{self, Display, protocol::wl_surface::WlSurface as ServerSurface},
};
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, delegate_dispatch, delegate_noop,
    protocol::{
        wl_buffer::WlBuffer,
        wl_compositor::WlCompositor,
        wl_registry::{self, WlRegistry},
        wl_shm::{self, WlShm},
        wl_shm_pool::WlShmPool,
        wl_surface::WlSurface,
    },
};
use wayland_protocols::{
    wp::linux_dmabuf::zv1::client::{
        zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1, zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
    },
    xdg::{
        dialog::v1::client::{xdg_dialog_v1::XdgDialogV1, xdg_wm_dialog_v1::XdgWmDialogV1},
        shell::client::{
            xdg_surface::{self, XdgSurface},
            xdg_toplevel::XdgToplevel,
            xdg_wm_base::{self, XdgWmBase},
        },
    },
};

use super::{HandleEvent, TestDispatch};

pub(super) struct Server {
    pub state: KylverState,
    display: Display<KylverState>,
    pub size: (u32, u32),
    _tmp: Option<tempfile::TempDir>,
}

impl Server {
    pub fn new(name: &str, size: (u32, u32)) -> Self {
        Self::with_layout(name, size, None, None)
    }

    pub fn with_layout(
        name: &str,
        size: (u32, u32),
        layouts: Option<&Path>,
        active: Option<&str>,
    ) -> Self {
        let display = Display::new().expect("Wayland display");
        let cfg = crate::common::TestConfig::new();
        let cfg = match layouts {
            Some(dir) => cfg.with_layouts_dir(dir.to_path_buf()),
            None => cfg,
        };
        let cfg = match active {
            Some(id) => cfg.with_layout(id),
            None => cfg,
        };
        let (state, _tmp) = cfg
            .with_renderer_buffers(true)
            .new_state(
                display.handle(),
                name.to_owned(),
                Size::new(size.0 as i32, size.1 as i32),
            )
            .expect("init KylverState");
        Self {
            state,
            display,
            size,
            _tmp,
        }
    }

    pub fn app(&mut self) -> Client<App> {
        let client = Client::<App>::connect(self, ClientState::default());
        assert!(client.events.compositor.is_some());
        assert!(client.events.shm.is_some());
        assert!(client.events.wm_base.is_some());
        client
    }

    pub fn settle_springs(&mut self) {
        for _ in 0..240 {
            if !self
                .state
                .reconciler
                .reconcile(&self.state.core, 1.0 / 60.0)
            {
                break;
            }
        }
    }

    pub fn float(&mut self, id: WindowId, rect: Rect) {
        self.state.dispatch(Action::ToggleFloating { id });
        self.state.dispatch(Action::SetFloatingRect { id, rect });
    }

    pub fn surface(&self, id: WindowId) -> ServerSurface {
        self.state
            .windows
            .get(&id)
            .and_then(ManagedWindow::wl_surface)
            .expect("server wl_surface")
    }

    pub fn buffer_id(
        &self,
        surface: &ServerSurface,
        attached: &str,
        tracked: &str,
    ) -> ClientBufferId {
        with_renderer_surface_state(surface, |rs| {
            let buffer = rs.buffer().expect(attached);
            self.state.lookup_client_buffer_id(buffer).expect(tracked)
        })
        .expect("renderer surface state")
    }
}

pub(super) struct Client<D> {
    _server_client: wayland_server::Client,
    pub events: D,
    pub queue: EventQueue<D>,
    conn: Connection,
}

impl<D: Default + Dispatch<WlRegistry, ()> + 'static> Client<D> {
    pub(super) fn connect(server: &mut Server, state: ClientState) -> Self {
        let (server_sock, client_sock) = UnixStream::pair().expect("UnixStream::pair");
        let server_client = server
            .display
            .handle()
            .insert_client(server_sock, Arc::new(state))
            .expect("insert Wayland client");
        let conn = Connection::from_socket(client_sock).expect("client connection");
        let queue = conn.new_event_queue::<D>();
        let _registry = conn.display().get_registry(&queue.handle(), ());
        let mut client = Self {
            _server_client: server_client,
            events: D::default(),
            queue,
            conn,
        };
        client.pump(server);
        client
    }

    pub fn pump(&mut self, server: &mut Server) {
        for _ in 0..8 {
            self.conn.flush().expect("client flush");
            server
                .display
                .dispatch_clients(&mut server.state)
                .expect("server dispatch");
            server.display.flush_clients().expect("server flush");
            let _ = self.queue.dispatch_pending(&mut self.events);
            if let Some(guard) = self.conn.prepare_read() {
                let _ = guard.read();
            }
            let _ = self.queue.dispatch_pending(&mut self.events);
        }
    }
}

#[derive(Default)]
pub(super) struct App {
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    wm_base: Option<XdgWmBase>,
    pub dmabuf: Option<ZwpLinuxDmabufV1>,
    pub wm_dialog: Option<XdgWmDialogV1>,
    configured_count: u32,
}

delegate_dispatch!(App: [WlRegistry: ()] => TestDispatch);
delegate_dispatch!(App: [XdgWmBase: ()] => TestDispatch);
delegate_dispatch!(App: [XdgSurface: ()] => TestDispatch);
delegate_noop!(App: ignore WlCompositor);
delegate_noop!(App: ignore WlShm);
delegate_noop!(App: ignore WlShmPool);
delegate_noop!(App: ignore WlBuffer);
delegate_noop!(App: ignore WlSurface);
delegate_noop!(App: ignore XdgToplevel);
delegate_noop!(App: ignore XdgWmDialogV1);
delegate_noop!(App: ignore XdgDialogV1);
delegate_noop!(App: ignore ZwpLinuxDmabufV1);
delegate_noop!(App: ignore ZwpLinuxBufferParamsV1);

impl HandleEvent<WlRegistry> for App {
    fn handle(&mut self, registry: &WlRegistry, event: wl_registry::Event, qh: &QueueHandle<Self>) {
        let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        else {
            return;
        };
        match interface.as_str() {
            "wl_compositor" if self.compositor.is_none() => {
                self.compositor = Some(registry.bind(name, version.min(5), qh, ()));
            }
            "wl_shm" if self.shm.is_none() => {
                self.shm = Some(registry.bind(name, version.min(1), qh, ()));
            }
            "xdg_wm_base" if self.wm_base.is_none() => {
                self.wm_base = Some(registry.bind(name, version.min(5), qh, ()));
            }
            "zwp_linux_dmabuf_v1" if self.dmabuf.is_none() => {
                self.dmabuf = Some(registry.bind(name, version.min(4), qh, ()));
            }
            "xdg_wm_dialog_v1" if self.wm_dialog.is_none() => {
                self.wm_dialog = Some(registry.bind(name, version.min(1), qh, ()));
            }
            _ => {}
        }
    }
}

impl HandleEvent<XdgWmBase> for App {
    fn handle(&mut self, wm: &XdgWmBase, event: xdg_wm_base::Event, _: &QueueHandle<Self>) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm.pong(serial);
        }
    }
}

impl HandleEvent<XdgSurface> for App {
    fn handle(&mut self, xdg: &XdgSurface, event: xdg_surface::Event, _: &QueueHandle<Self>) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg.ack_configure(serial);
            self.configured_count += 1;
        }
    }
}

pub(super) struct Window {
    pub surface: WlSurface,
    _xdg_surface: XdgSurface,
    pub toplevel: XdgToplevel,
}

pub(super) struct SolidShmBuffer {
    _file: File,
    _pool: WlShmPool,
    pub buffer: WlBuffer,
    size: (i32, i32),
}

impl SolidShmBuffer {
    // Pump separately: a client may destroy the buffer immediately after commit.
    pub fn commit_to(&self, window: &Window) {
        window.surface.attach(Some(&self.buffer), 0, 0);
        window.surface.damage_buffer(0, 0, self.size.0, self.size.1);
        window.surface.commit();
    }
}

pub(super) struct Dialog {
    pub window: Window,
    _role: XdgDialogV1,
}

impl Client<App> {
    pub fn window(&mut self, server: &mut Server, title: &str) -> Window {
        let qh = self.queue.handle();
        let comp = self.events.compositor.as_ref().expect("wl_compositor");
        let wm = self.events.wm_base.as_ref().expect("xdg_wm_base");
        let surface = comp.create_surface(&qh, ());
        let xdg_surface = wm.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg_surface.get_toplevel(&qh, ());
        toplevel.set_title(title.to_owned());
        surface.commit();
        self.pump(server);
        Window {
            surface,
            _xdg_surface: xdg_surface,
            toplevel,
        }
    }

    pub fn child_dialog(
        &mut self,
        server: &mut Server,
        title: &str,
        parent: &XdgToplevel,
    ) -> Dialog {
        let qh = self.queue.handle();
        let comp = self.events.compositor.as_ref().expect("wl_compositor");
        let wm = self.events.wm_base.as_ref().expect("xdg_wm_base");
        let wm_dialog = self
            .events
            .wm_dialog
            .as_ref()
            .expect("client must bind xdg_wm_dialog_v1");
        let surface = comp.create_surface(&qh, ());
        let xdg_surface = wm.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg_surface.get_toplevel(&qh, ());
        toplevel.set_title(title.to_owned());
        toplevel.set_parent(Some(parent));
        let role = wm_dialog.get_xdg_dialog(&toplevel, &qh, ());
        surface.commit();
        self.pump(server);
        Dialog {
            window: Window {
                surface,
                _xdg_surface: xdg_surface,
                toplevel,
            },
            _role: role,
        }
    }

    pub fn solid_buffer(&self, size: (i32, i32), [r, g, b, a]: [u8; 4]) -> SolidShmBuffer {
        let shm = self.events.shm.as_ref().expect("wl_shm");
        let qh = self.queue.handle();
        let (width, height) = size;
        let stride = width * 4;
        let total = (stride * height) as usize;
        // Little-endian ARGB8888 stores bytes in [B, G, R, A] order.
        let mut pixels = vec![0_u8; total];
        pixels.as_chunks_mut::<4>().0.fill([b, g, r, a]);
        let mut file = tempfile::tempfile().expect("shm tempfile");
        file.write_all(&pixels).expect("write shm pixels");
        file.flush().expect("flush shm file");
        let pool = shm.create_pool(file.as_fd(), total as i32, &qh, ());
        let buffer =
            pool.create_buffer(0, width, height, stride, wl_shm::Format::Argb8888, &qh, ());
        SolidShmBuffer {
            _file: file,
            _pool: pool,
            buffer,
            size,
        }
    }
}
