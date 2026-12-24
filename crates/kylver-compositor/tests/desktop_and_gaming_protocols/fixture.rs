// SPDX-License-Identifier: MIT

//! In-process Wayland transport and the client-side lifetime of a toplevel.

use std::{
    fs::File,
    io::Write,
    os::{fd::AsFd, unix::net::UnixStream},
    sync::Arc,
};

use kylver_compositor::{
    ssd_input::desired_window_content_insets,
    state::{ClientState, KylverState},
};
use kylver_core::{Action, Rect, ResizeEdges, Size, WindowId};
use kylver_ssd::{SsdInsets, SsdNegotiationPolicy};
use rustix::fs::MemfdFlags;
use smithay::reexports::wayland_server::{Display, protocol::wl_surface::WlSurface};
use wayland_client::{
    Connection, EventQueue, Proxy,
    protocol::{wl_buffer, wl_registry, wl_shm, wl_shm_pool, wl_surface},
};
use wayland_protocols::xdg::{
    dialog::v1::client::xdg_dialog_v1::XdgDialogV1,
    shell::client::{xdg_surface, xdg_toplevel},
};

use super::DesktopClient;

pub(super) struct Toplevel {
    pub role: xdg_toplevel::XdgToplevel,
    pub xdg: xdg_surface::XdgSurface,
    pub surface: wl_surface::WlSurface,
}

impl Toplevel {
    pub fn destroy(&self) {
        self.role.destroy();
        self.xdg.destroy();
        self.surface.destroy();
    }
}

pub(super) struct App {
    pub client: DesktopClient,
    pub queue: EventQueue<DesktopClient>,
    pub conn: Connection,
    _registry: wl_registry::WlRegistry,
    // Keep every committed buffer's storage alive, including across unmap and remap.
    buffers: Vec<(File, wl_shm_pool::WlShmPool, wl_buffer::WlBuffer)>,
}

impl App {
    pub fn inproc(display: &Display<KylverState>) -> Self {
        let (srv, cli) = UnixStream::pair().expect("socketpair");
        display
            .handle()
            .insert_client(srv, Arc::new(ClientState::default()))
            .expect("insert client");
        Self::new(Connection::from_socket(cli).expect("client conn"))
    }

    pub fn new(conn: Connection) -> Self {
        let queue = conn.new_event_queue::<DesktopClient>();
        let registry = conn.display().get_registry(&queue.handle(), ());
        Self {
            client: DesktopClient::default(),
            queue,
            conn,
            _registry: registry,
            buffers: Vec::new(),
        }
    }

    fn dispatch_pending(&mut self) {
        if let Some(guard) = self.queue.prepare_read() {
            let _ = guard.read();
        }
        self.queue
            .dispatch_pending(&mut self.client)
            .expect("dispatch pending");
    }

    pub fn toplevel(&self) -> Toplevel {
        let qh = self.queue.handle();
        let comp = self.client.compositor.as_ref().expect("wl_compositor");
        let wm = self.client.wm_base.as_ref().expect("xdg_wm_base");
        let surface = comp.create_surface(&qh, ());
        let xdg = wm.get_xdg_surface(&surface, &qh, ());
        let role = xdg.get_toplevel(&qh, ());
        Toplevel { role, xdg, surface }
    }

    pub fn titled(&self, title: &str) -> Toplevel {
        let window = self.toplevel();
        window.role.set_title(title.to_owned());
        window
    }

    pub fn dialog(&self, window: &Toplevel) -> XdgDialogV1 {
        self.client
            .wm_dialog
            .as_ref()
            .expect("xdg_wm_dialog_v1 bound")
            .get_xdg_dialog(&window.role, &self.queue.handle(), ())
    }

    pub fn clear_configures(&mut self, window: &Toplevel) {
        self.client.states_by_toplevel.remove(&window.role.id());
        self.client
            .configure_sizes_by_toplevel
            .entry(window.role.id())
            .or_default()
            .clear();
    }

    pub fn configures(&self, window: &Toplevel) -> Option<&[(i32, i32)]> {
        self.client
            .configure_sizes_by_toplevel
            .get(&window.role.id())
            .map(Vec::as_slice)
    }

    pub fn last_configure(&self, window: &Toplevel) -> Option<(i32, i32)> {
        self.configures(window)?.last().copied()
    }

    pub fn states(&self, window: &Toplevel) -> &[u32] {
        self.client
            .states_by_toplevel
            .get(&window.role.id())
            .expect("expected a configure for this toplevel")
    }

    pub fn resume_acks(&mut self, window: &Toplevel) {
        if let Some(serial) = self.client.deferred_serials.remove(&window.xdg.id()) {
            window.xdg.ack_configure(serial);
        }
        self.client.defer_ack = false;
    }

    /// Queue a buffer commit without pumping, so callers can batch protocol requests.
    pub fn attach_solid_shm(
        &mut self,
        surface: &wl_surface::WlSurface,
        (width, height): (i32, i32),
    ) -> wl_buffer::WlBuffer {
        let qh = &self.queue.handle();
        let shm = self.client.shm.as_ref().expect("wl_shm");
        let fd =
            rustix::fs::memfd_create("kylver-desktop-shm", MemfdFlags::CLOEXEC).expect("memfd");
        let mut file = File::from(fd);
        let stride = width * 4;
        let byte_len = usize::try_from(stride * height).expect("positive buffer bytes");
        file.write_all(&vec![0xff_u8; byte_len]).expect("write shm");
        let pool = shm.create_pool(file.as_fd(), stride * height, qh, ());
        let buffer = pool.create_buffer(0, width, height, stride, wl_shm::Format::Argb8888, qh, ());
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, width, height);
        surface.commit();
        self.buffers.push((file, pool, buffer.clone()));
        buffer
    }
}

pub(super) fn pump_clients(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    clients: &mut [&mut App],
) {
    for _ in 0..4 {
        for app in clients.iter() {
            let _ = app.conn.flush();
        }
        display.dispatch_clients(state).expect("dispatch");
        display.flush_clients().expect("flush");
        for app in clients.iter_mut() {
            app.dispatch_pending();
        }
    }
}

pub(super) struct Desktop {
    pub app: App,
    pub state: KylverState,
    display: Display<KylverState>,
    _tmp: Option<tempfile::TempDir>,
}

impl Desktop {
    pub fn start(
        name: &str,
        size: Size,
        track_renderer_buffers: bool,
        layout: Option<&str>,
    ) -> (Display<KylverState>, KylverState, Option<tempfile::TempDir>) {
        let display = Display::new().expect("display");
        let cfg = crate::common::TestConfig::new();
        let cfg = match layout {
            Some(id) => cfg.with_layout(id),
            None => cfg,
        };
        // Keep workspace layout changes local to this desktop. Parallel scenarios
        // otherwise restore one another's layouts.toml from the shared test HOME.
        let (mut state, _tmp) = cfg
            .with_renderer_buffers(track_renderer_buffers)
            .new_state(display.handle(), name.to_owned(), size)
            .expect("KylverState");
        state.headless_mode = true;
        (display, state, _tmp)
    }

    pub fn connect(
        display: Display<KylverState>,
        state: KylverState,
        _tmp: Option<tempfile::TempDir>,
    ) -> Self {
        let app = App::inproc(&display);
        let mut desktop = Self {
            app,
            state,
            display,
            _tmp,
        };
        desktop.pump();
        desktop
    }

    pub fn new(size: Size) -> Self {
        let (display, state, _tmp) = Self::start("wayland-desktop-gaming", size, false, None);
        Self::connect(display, state, _tmp)
    }

    pub fn with_layout(layout: &str) -> Self {
        let mut desktop = Self::new(Size::new(1600, 900));
        desktop
            .state
            .dispatch(Action::SetWorkspaceLayout(layout.to_owned()));
        desktop
    }

    pub fn pump(&mut self) {
        pump_clients(&mut self.display, &mut self.state, &mut [&mut self.app]);
    }

    /// Commit and dispatch all pending requests, including any queued on other surfaces.
    pub fn commit(&mut self, window: &Toplevel) {
        window.surface.commit();
        self.pump();
    }

    /// Attach a solid buffer, commit and pump both sides of the connection.
    pub fn attach(&mut self, window: &Toplevel, size: (i32, i32)) {
        self.app.attach_solid_shm(&window.surface, size);
        self.pump();
    }

    pub fn map(&mut self, window: &Toplevel, size: (i32, i32)) {
        self.commit(window);
        self.attach(window, size);
    }

    pub fn unmap(&mut self, window: &Toplevel) {
        window.surface.attach(None, 0, 0);
        self.commit(window);
    }

    pub fn server_surface(&self, id: WindowId) -> WlSurface {
        self.state
            .windows
            .get(&id)
            .and_then(|w| w.wl_surface())
            .unwrap_or_else(|| panic!("expected server wl_surface for {id:?}"))
    }

    pub fn insets(&self, id: WindowId) -> SsdInsets {
        desired_window_content_insets(&self.state, id, SsdNegotiationPolicy::default())
    }

    #[track_caller]
    pub fn frame(&self, id: WindowId) -> Rect {
        self.state
            .core
            .window(id)
            .unwrap_or_else(|| panic!("expected frame for {id:?}"))
            .desired_pose
            .rect
    }

    pub fn drag_bottom_right(&mut self, window: WindowId, rect: Rect, (dx, dy): (f32, f32)) {
        let x = rect.x + rect.width;
        let y = rect.y + rect.height;
        self.state.dispatch(Action::BeginResize {
            window,
            pointer: (x, y),
            edges: Some(ResizeEdges::BOTTOM_RIGHT),
        });
        self.state.dispatch(Action::UpdateGrab {
            pointer: (x + dx, y + dy),
        });
        self.pump();
    }

    pub fn find_window_by_title(&self, title: &str) -> WindowId {
        self.state
            .core
            .window_order()
            .iter()
            .copied()
            .find(|&id| self.state.core.window(id).is_some_and(|w| w.title == title))
            .unwrap_or_else(|| panic!("expected window with title {title:?}"))
    }

    pub fn settle(&mut self) {
        for _ in 0..180 {
            if !self
                .state
                .reconciler
                .reconcile(&self.state.core, 1.0 / 60.0)
            {
                break;
            }
        }
    }
}
