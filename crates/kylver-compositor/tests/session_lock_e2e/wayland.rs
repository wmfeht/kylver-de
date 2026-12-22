// SPDX-License-Identifier: MIT

//! Socket-backed clients for the manually driven display and the headless backend.

use std::{
    fs::File,
    io::Write,
    os::{fd::AsFd, unix::net::UnixStream},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use kylver_compositor::{
    HeadlessHandle,
    state::{ClientState, KylverState},
};
use kylver_core::{SessionLockPhase, Size};
use kylver_protocol::wayland::client::{
    kylver_shell_manager_v1::{Edge, KeyboardInteractivity, PanelLayer, PanelRole},
    kylver_shell_panel_v1::KylverShellPanelV1,
};
use smithay::reexports::wayland_server::{Client as ServerClient, Display};
use wayland_client::{
    Connection, EventQueue, QueueHandle,
    protocol::{
        wl_buffer::WlBuffer, wl_registry::WlRegistry, wl_shm, wl_shm_pool::WlShmPool,
        wl_surface::WlSurface,
    },
};
use wayland_protocols::{
    ext::session_lock::v1::client::{
        ext_session_lock_surface_v1::ExtSessionLockSurfaceV1, ext_session_lock_v1::ExtSessionLockV1,
    },
    xdg::shell::client::{xdg_surface::XdgSurface, xdg_toplevel::XdgToplevel},
};

use super::events::{Events, Role};

pub(super) struct Server {
    pub state: KylverState,
    pub display: Display<KylverState>,
    _tmp: Option<tempfile::TempDir>,
}

impl Server {
    pub fn new(name: &str, (width, height): (u32, u32), track_renderer_buffers: bool) -> Self {
        let display = Display::new().expect("create Wayland display");
        let cfg = crate::common::TestConfig::new();
        let (state, _tmp) = cfg
            .with_renderer_buffers(track_renderer_buffers)
            .new_state(
                display.handle(),
                name.to_owned(),
                Size::new(width as i32, height as i32),
            )
            .expect("init KylverState");
        Self {
            state,
            display,
            _tmp,
        }
    }

    pub fn insert_client(&self, role: Role) -> (UnixStream, ServerClient) {
        let (server, socket) = UnixStream::pair().expect("client socket pair");
        let data = match role {
            Role::ShellBar => ClientState::trusted_shell(),
            _ => ClientState::default(),
        };
        let peer = self
            .display
            .handle()
            .insert_client(server, Arc::new(data))
            .expect("insert Wayland client");
        (socket, peer)
    }

    pub fn connect(&mut self, role: Role) -> Client {
        let (socket, _) = self.insert_client(role);
        Client::local(self, socket, role)
    }

    pub fn open_app(&mut self) -> (Client, Window) {
        let mut app = self.connect(Role::App);
        let window = app.open_window();
        app.pump(self);
        (app, window)
    }

    pub fn request_lock(&mut self) -> (Client, ExtSessionLockV1) {
        let mut locker = self.connect(Role::Locker);
        let lock = locker.lock();
        locker.pump(self);
        (locker, lock)
    }

    #[track_caller]
    pub fn assert_phase(&self, phase: SessionLockPhase) {
        assert_eq!(self.state.core.session_lock_phase(), phase);
    }

    #[track_caller]
    pub fn assert_before_surface_commit(&self, phase: SessionLockPhase) {
        self.assert_phase(phase);
        assert!(
            !self.state.is_session_lock_secure(),
            "lock must NOT be secure before lock surface commits"
        );
    }

    pub fn settle_animations(&mut self) {
        for _ in 0..200 {
            self.state.last_tick = self
                .state
                .last_tick
                .checked_sub(Duration::from_millis(16))
                .unwrap_or(self.state.last_tick);
            if !self.state.tick_animations() {
                break;
            }
        }
    }

    pub fn dispatch_disconnect(&mut self) {
        for _ in 0..4 {
            self.display
                .dispatch_clients(&mut self.state)
                .expect("dispatch EOF");
            self.display.flush_clients().expect("flush");
        }
        let _ = self.state.poll_session_lock();
    }
}

pub(super) struct Client {
    pub events: Events,
    pub registry: WlRegistry,
    pub qh: QueueHandle<Events>,
    pub queue: EventQueue<Events>,
    pub conn: Connection,
}

pub(super) struct Window {
    _toplevel: XdgToplevel,
    _xdg: XdgSurface,
    pub surface: WlSurface,
}

pub(super) struct LockSurface {
    _role: ExtSessionLockSurfaceV1,
    pub surface: WlSurface,
}

// Retain the file, pool and buffer for the lifetime of the mapped surface.
pub(super) type SolidBuffer = (File, WlShmPool, WlBuffer);

impl Client {
    fn new(socket: UnixStream, role: Role) -> Self {
        let conn = Connection::from_socket(socket).expect("Wayland connection");
        let queue = conn.new_event_queue();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        Self {
            events: Events::new(role),
            registry,
            qh,
            queue,
            conn,
        }
    }

    pub fn local(server: &mut Server, socket: UnixStream, role: Role) -> Self {
        let mut client = Self::new(socket, role);
        client.pump(server);
        client
    }

    pub fn headless(handle: &HeadlessHandle, role: Role) -> Self {
        let stream = UnixStream::connect(handle.socket_path()).expect("connect headless client");
        let mut client = Self::new(stream, role);
        client.roundtrip("headless registry");
        client
    }

    pub fn roundtrip(&mut self, context: &str) {
        self.queue.roundtrip(&mut self.events).expect(context);
    }

    pub fn pump(&mut self, server: &mut Server) {
        for _ in 0..8 {
            let _ = self.conn.flush();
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

    pub fn create_surface(&self) -> WlSurface {
        self.events
            .compositor
            .as_ref()
            .expect("wl_compositor")
            .create_surface(&self.qh, ())
    }

    pub fn open_window(&self) -> Window {
        let surface = self.create_surface();
        let xdg = self
            .events
            .wm_base
            .as_ref()
            .expect("xdg_wm_base")
            .get_xdg_surface(&surface, &self.qh, ());
        let toplevel = xdg.get_toplevel(&self.qh, ());
        surface.commit();
        Window {
            _toplevel: toplevel,
            _xdg: xdg,
            surface,
        }
    }

    pub fn mount_bar(&mut self, server: &mut Server) -> (WlSurface, KylverShellPanelV1) {
        let surface = self.create_surface();
        let panel = self
            .events
            .shell_manager
            .as_ref()
            .expect("kylver_shell_manager_v1")
            .create_panel(
                &surface,
                None,
                PanelRole::Bar,
                PanelLayer::Bar,
                "bar:kylver-0".to_owned(),
                &self.qh,
                (),
            );
        panel.set_geometry(0, 0, 1280, 32);
        panel.set_exclusive_zone(Edge::Top, 32);
        panel.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
        panel.set_visible(1);
        surface.commit();
        self.pump(server);
        (surface, panel)
    }

    pub fn lock(&self) -> ExtSessionLockV1 {
        self.events
            .lock_manager
            .as_ref()
            .expect("ext_session_lock_manager_v1")
            .lock(&self.qh, ())
    }

    pub fn wait_for_headless_lock(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && !self.events.locked {
            self.roundtrip("lock ack");
            if !self.events.locked {
                thread::sleep(Duration::from_millis(5));
            }
        }
    }

    pub fn present_locked_frame(&mut self, server: &mut Server) {
        assert!(server.state.mark_all_outputs_locked_frame_presented());
        self.pump(server);
    }

    pub fn assign_lock(&self, lock: &ExtSessionLockV1, surface: WlSurface) -> LockSurface {
        let role = lock.get_lock_surface(
            &surface,
            self.events.output.as_ref().expect("wl_output"),
            &self.qh,
            (),
        );
        LockSurface {
            _role: role,
            surface,
        }
    }

    pub fn commit_shm_lock(
        &mut self,
        server: &mut Server,
        lock: &ExtSessionLockV1,
        rgba: [u8; 4],
    ) -> (LockSurface, SolidBuffer) {
        let surface = self.assign_lock(lock, self.create_surface());
        self.pump(server);
        let buffer = self.commit_configured_buffer(&surface, rgba);
        self.pump(server);
        assert!(server.state.is_session_lock_secure());
        (surface, buffer)
    }

    pub fn commit_configured_buffer(&self, lock: &LockSurface, rgba: [u8; 4]) -> SolidBuffer {
        let (_, w, h) = self.events.last_configure.expect("lock configure");
        let buffer = self.attach_solid(&lock.surface, (w, h), rgba);
        lock.surface.commit();
        buffer
    }

    pub fn attach_solid(
        &self,
        surface: &WlSurface,
        (width, height): (u32, u32),
        rgba: [u8; 4],
    ) -> SolidBuffer {
        let shm = self.events.shm.as_ref().expect("wl_shm");
        let stride = width * 4;
        let size = (stride * height) as usize;
        let mut file = tempfile::tempfile().expect("create shm tempfile");
        // wl_shm::Format::Argb8888 in little-endian memory is [B, G, R, A].
        let bgra = [rgba[2], rgba[1], rgba[0], rgba[3]];
        let mut bytes = Vec::with_capacity(size);
        for _ in 0..(width * height) {
            bytes.extend_from_slice(&bgra);
        }
        file.write_all(&bytes).expect("write shm pixels");
        file.flush().expect("flush shm file");
        let pool = shm.create_pool(
            file.as_fd(),
            i32::try_from(size).expect("shm size"),
            &self.qh,
            (),
        );
        let buffer = pool.create_buffer(
            0,
            i32::try_from(width).expect("width"),
            i32::try_from(height).expect("height"),
            i32::try_from(stride).expect("stride"),
            wl_shm::Format::Argb8888,
            &self.qh,
            (),
        );
        surface.attach(Some(&buffer), 0, 0);
        (file, pool, buffer)
    }
}
