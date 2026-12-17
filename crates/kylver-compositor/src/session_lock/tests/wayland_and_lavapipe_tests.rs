// SPDX-License-Identifier: MIT

use super::super::test_client::TestClient;
use super::*;
use crate::state::ClientState;
use smithay::reexports::wayland_server::Display;
use std::{
    fs::File,
    io::Write,
    os::{fd::AsFd, unix::net::UnixStream},
    sync::Arc,
};
use wayland_client::{
    Connection, EventQueue, QueueHandle,
    protocol::{
        wl_buffer::WlBuffer,
        wl_registry::WlRegistry,
        wl_shm::{Format as ShmFormat, WlShm},
        wl_shm_pool::WlShmPool,
        wl_surface::WlSurface as ClientSurface,
    },
};
use wayland_protocols::ext::session_lock::v1::client::{
    ext_session_lock_surface_v1::ExtSessionLockSurfaceV1, ext_session_lock_v1::ExtSessionLockV1,
};

struct Server {
    display: Display<KylverState>,
    state: KylverState,
}

impl Server {
    fn new(name: &str, size: kylver_core::Size, track_renderer_buffers: bool) -> Self {
        let display = Display::new().expect("Wayland display");
        let state = KylverState::new(
            display.handle(),
            name.to_owned(),
            size,
            track_renderer_buffers,
            None,
            None,
            None,
        )
        .expect("KylverState");
        Self { display, state }
    }

    fn connect(&mut self, locker: bool) -> Peer {
        let (srv, cli) = UnixStream::pair().expect("socket pair");
        self.display
            .handle()
            .insert_client(srv, Arc::new(ClientState::default()))
            .expect("insert client");
        let conn = Connection::from_socket(cli).expect("client connection");
        let queue = conn.new_event_queue::<TestClient>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let mut peer = Peer {
            queue,
            conn,
            qh,
            registry,
            events: TestClient {
                locker,
                ..Default::default()
            },
        };
        peer.pump(self);
        peer
    }

    fn locker(&mut self) -> Peer {
        self.connect(true)
    }

    fn app(&mut self) -> Peer {
        self.connect(false)
    }
}

struct Peer {
    queue: EventQueue<TestClient>,
    conn: Connection,
    qh: QueueHandle<TestClient>,
    registry: WlRegistry,
    events: TestClient,
}

impl Peer {
    fn pump(&mut self, server: &mut Server) {
        let Server { display, state } = server;
        let Self {
            conn,
            queue,
            events: client,
            ..
        } = self;
        for _ in 0..8 {
            let _ = conn.flush();
            display.dispatch_clients(state).expect("dispatch clients");
            display.flush_clients().expect("flush clients");
            if let Some(guard) = conn.prepare_read() {
                let _ = guard.read();
            }
            queue.dispatch_pending(client).expect("dispatch pending");
        }
    }

    fn lock(&self) -> ExtSessionLockV1 {
        self.events
            .lock_manager
            .as_ref()
            .expect("lock manager")
            .lock(&self.qh, ())
    }

    fn request_lock(&mut self, server: &mut Server) -> ExtSessionLockV1 {
        let lock = self.lock();
        self.pump(server);
        lock
    }

    fn present(&mut self, server: &mut Server) {
        assert!(server.state.mark_all_outputs_locked_frame_presented());
        self.pump(server);
    }

    fn unlock(&mut self, server: &mut Server, lock: &ExtSessionLockV1) {
        lock.unlock_and_destroy();
        self.pump(server);
    }

    fn toplevel(
        &mut self,
        server: &mut Server,
        comp: &wayland_client::protocol::wl_compositor::WlCompositor,
        wm: &wayland_protocols::xdg::shell::client::xdg_wm_base::XdgWmBase,
    ) -> ClientSurface {
        let surface = comp.create_surface(&self.qh, ());
        let xdg = wm.get_xdg_surface(&surface, &self.qh, ());
        let _top = xdg.get_toplevel(&self.qh, ());
        surface.commit();
        self.pump(server);
        surface
    }

    fn background_app(server: &mut Server) -> Self {
        let mut app = server.app();
        let comp = app.events.compositor.clone().expect("app wl_compositor");
        let wm = app.events.wm_base.clone().expect("app xdg_wm_base");
        app.toplevel(server, &comp, &wm);
        app
    }
}

struct ShmSurface {
    role: ExtSessionLockSurfaceV1,
    surface: ClientSurface,
    _file: File,
    _pool: WlShmPool,
    _buffer: WlBuffer,
}

struct LockerGlobals {
    comp: wayland_client::protocol::wl_compositor::WlCompositor,
    shm: WlShm,
    output: wayland_client::protocol::wl_output::WlOutput,
}

impl LockerGlobals {
    fn new(client: &Peer) -> Self {
        Self {
            comp: client
                .events
                .compositor
                .clone()
                .expect("locker wl_compositor"),
            shm: client.events.shm.clone().expect("locker wl_shm"),
            output: client.events.output.clone().expect("locker wl_output"),
        }
    }

    fn configure(
        &self,
        server: &mut Server,
        client: &mut Peer,
        lock: &ExtSessionLockV1,
    ) -> ConfiguredSurface {
        let surface = self.comp.create_surface(&client.qh, ());
        let role = lock.get_lock_surface(&surface, &self.output, &client.qh, ());
        client.pump(server);
        let &(serial, w, h) = client
            .events
            .configures
            .last()
            .expect("lock surface must receive configure");
        ConfiguredSurface {
            surface,
            role,
            serial,
            size: (w, h),
            shm: self.shm.clone(),
        }
    }
}

struct ConfiguredSurface {
    surface: ClientSurface,
    role: ExtSessionLockSurfaceV1,
    serial: u32,
    size: (u32, u32),
    shm: WlShm,
}

impl ConfiguredSurface {
    fn commit(self, server: &mut Server, client: &mut Peer, rgba: [u8; 4]) -> ShmSurface {
        let Self {
            surface,
            role,
            serial,
            size,
            shm,
        } = self;
        let (file, pool, buffer) = create_solid_shm_buffer(&shm, &client.qh, size, rgba);
        role.ack_configure(serial);
        surface.attach(Some(&buffer), 0, 0);
        surface.commit();
        client.pump(server);
        ShmSurface {
            role,
            surface,
            _file: file,
            _pool: pool,
            _buffer: buffer,
        }
    }
}

fn create_solid_shm_buffer(
    shm: &WlShm,
    qh: &QueueHandle<TestClient>,
    (width, height): (u32, u32),
    rgba: [u8; 4],
) -> (File, WlShmPool, WlBuffer) {
    let stride = width * 4;
    let byte_len = (stride * height) as usize;
    let mut pixels = vec![0_u8; byte_len];
    // wl_shm::Format::Argb8888 little-endian byte order is [B, G, R, A].
    for px in pixels.as_chunks_mut::<4>().0 {
        px[0] = rgba[2];
        px[1] = rgba[1];
        px[2] = rgba[0];
        px[3] = rgba[3];
    }
    let mut file = tempfile::tempfile().expect("create shm tempfile");
    file.write_all(&pixels).expect("write shm pixels");
    file.flush().expect("flush shm file");
    let pool = shm.create_pool(file.as_fd(), byte_len as i32, qh, ());
    let buffer = pool.create_buffer(
        0,
        width as i32,
        height as i32,
        stride as i32,
        ShmFormat::Argb8888,
        qh,
        (),
    );
    (file, pool, buffer)
}

mod admin;
mod deferred;
mod ownership;

#[test]
fn competing_client_pipelined_unlock_and_get_lock_surface_cannot_bypass_lock() {
    let mut server = Server::new("test-lock-adv", kylver_core::Size::new(1280, 720), false);
    let _app = Peer::background_app(&mut server);
    let (mut owner, lock, client_id) = ownership::lock_with_custom_cursor(&mut server);
    let globals = LockerGlobals::new(&owner);
    let first = globals.configure(&mut server, &mut owner, &lock).commit(
        &mut server,
        &mut owner,
        [15, 25, 35, 255],
    );
    assert!(
        server.state.is_session_lock_secure(),
        "locker 1 must hold a secure lock before adversarial attacks"
    );
    let _competitor = ownership::competing_unlock(&mut server, &client_id);
    let _other = ownership::competing_surface(&mut server, client_id);
    // 4. Locker 1 destroys its lock surface and recreates a new one on the SAME output:
    //    dead surfaces must be pruned cleanly without false DuplicateOutput errors.
    first.role.destroy();
    first.surface.destroy();
    owner.pump(&mut server);
    assert!(
        !server.state.is_session_lock_secure(),
        "destroying active lock surface must drop lock security back to solid black"
    );
    let _second = globals.configure(&mut server, &mut owner, &lock).commit(
        &mut server,
        &mut owner,
        [40, 50, 60, 255],
    );
    assert!(
        server.state.is_session_lock_secure(),
        "recreated lock surface on pruned output must restore secure lock"
    );

    // 5. Legitimate unlock from Locker 1 still succeeds cleanly.
    owner.unlock(&mut server, &lock);
    assert_eq!(
        server.state.core.session_lock_phase(),
        SessionLockPhase::Unlocked
    );
}

#[test]
fn admin_unlock_from_logind_sends_finished_clears_lock_and_restores_focus() {
    let mut server = Server::new(
        "test-logind-admin-unlock",
        kylver_core::Size::new(640, 480),
        false,
    );
    // Unlocked session: admin unlock is an idempotent no-op.
    assert!(!server.state.admin_unlock_from_logind());
    assert_eq!(
        server.state.core.session_lock_phase(),
        SessionLockPhase::Unlocked
    );

    // Connect a background app client so focus restoration can be verified.
    let _app = Peer::background_app(&mut server);
    assert!(matches!(
        server.state.keyboard.current_focus(),
        Some(FocusTarget::Wayland(_))
    ));
    let mut locker = server.locker();
    let globals = LockerGlobals::new(&locker);
    let lock = locker.request_lock(&mut server);
    assert_eq!(locker.events.locked_events, 0);
    locker.present(&mut server);
    assert_eq!(locker.events.locked_events, 1);
    assert_eq!(locker.events.finished_events, 0);
    let surface = globals.configure(&mut server, &mut locker, &lock).commit(
        &mut server,
        &mut locker,
        [10, 20, 30, 255],
    );
    assert!(server.state.is_session_lock_secure());
    assert!(matches!(
        server.state.keyboard.current_focus(),
        Some(FocusTarget::LockSurface(_))
    ));
    admin::unlock_confirmed(&mut server, &mut locker);
    // Locker destroying its finished lock object must succeed cleanly without protocol
    // errors or transitioning into LockedCrashed.
    surface.role.destroy();
    lock.destroy();
    locker.pump(&mut server);
    assert!(
        locker.conn.protocol_error().is_none(),
        "destroying a finished ExtSessionLockV1 after admin unlock must not post InvalidDestroy"
    );
    assert_eq!(
        server.state.core.session_lock_phase(),
        SessionLockPhase::Unlocked
    );
    admin::unlock_pending(&mut server.state);
    admin::unlock_crashed(&mut server);
}

#[test]
fn locked_event_waits_for_all_active_outputs_and_handles_removal_dpms_and_early_teardown() {
    let mut server = Server::new(
        "test-lock-deferred",
        kylver_core::Size::new(1280, 720),
        false,
    );
    let (out1, out2) = deferred::setup_outputs(&mut server.state);
    let mut l1 = server.locker();
    let _competing = deferred::both_outputs(&mut server, &mut l1, out1, out2);
    deferred::power_cycle(&mut server, &mut l1, out1, out2);
    deferred::reenable_output(&mut server, &mut l1, out1, out2);
    deferred::remove_output(&mut server, &mut l1, out1, out2);
    deferred::inactive(&mut server, &mut l1, out1);
    deferred::early_destroy(&mut server, &mut l1, out1);
    let _invalid = deferred::early_unlock(&mut server, out1);
    deferred::no_outputs(&mut server, &mut l1, out1);
}

mod isolation;
mod pixels;
mod screencopy;

fn recover(server: &mut Server) -> Peer {
    let mut client = server.locker();
    let lock = client.request_lock(server);
    assert_eq!(client.events.locked_events, 0);
    client.present(server);
    assert_eq!(client.events.locked_events, 1);
    assert_eq!(
        server.state.core.session_lock_phase(),
        SessionLockPhase::Locked
    );
    client.unlock(server, &lock);
    client
}

#[test]
fn session_lock_lavapipe_censoring_shm_and_rune_surfaces_and_direct_scanout() {
    let Ok(ctx) = kylver_gpu::VulkanHostContext::new_headless_fallback() else {
        eprintln!("skipping Lavapipe pixel test: no headless Vulkan adapter available");
        return;
    };
    let mut frames = pixels::Frames::new(ctx);
    let mut server = Server::new(
        "kylver-lock-pixel-test",
        kylver_core::Size::new(256, 192),
        true,
    );
    let mut app = server.app();
    let _red = pixels::red_desktop(&mut server, &mut app);
    frames.assert_frame(&mut server.state, pixels::Frame::Desktop);
    let mut locker = server.locker();
    let lock = pixels::lock_before_commit(&mut server, &mut locker);
    frames.assert_scanout_fallback(&server.state);
    frames.assert_frame(&mut server.state, pixels::Frame::Blank);
    let green = pixels::green_lock(&mut server, &mut locker, &lock);
    frames.assert_frame(&mut server.state, pixels::Frame::Shm);
    green.role.destroy();
    locker.unlock(&mut server, &lock);
    app.pump(&mut server);
    pixels::assert_focus_restored(&server.state);
    frames.assert_frame(&mut server.state, pixels::Frame::Restored);
    frames.rune_cycle(&mut server);
    frames.assert_frame(&mut server.state, pixels::Frame::Crashed);
    let _recovery = recover(&mut server);
    assert_eq!(
        server.state.core.session_lock_phase(),
        SessionLockPhase::Unlocked
    );
}

#[test]
fn session_lock_input_isolation_competing_client_crash_recovery_and_screencopy_lockdown() {
    let mut server = Server::new(
        "kylver-lock-security-test",
        kylver_core::Size::new(640, 480),
        false,
    );
    server.state.headless_mode = true;
    let mut app = server.app();
    let (_desktop, output) = isolation::desktop(&mut server, &mut app);
    let _tmp = screencopy::start_recording(&mut server.state);
    let capture = screencopy::Capture::bind(&app, output);
    let pending = capture.pre_lock(&mut server, &mut app);
    let mut l1 = server.locker();
    let lock = l1.request_lock(&mut server);
    assert_eq!(l1.events.locked_events, 0);
    l1.present(&mut server);
    app.pump(&mut server);
    assert_eq!(l1.events.locked_events, 1);
    assert_eq!(
        server.state.core.session_lock_phase(),
        SessionLockPhase::Locked
    );
    screencopy::assert_stopped(&server.state, &pending, &app);
    let _locked = capture.locked(&mut server, &mut app);
    let _competing = isolation::competing_client(&mut server);
    let surface = LockerGlobals::new(&l1)
        .configure(&mut server, &mut l1, &lock)
        .commit(&mut server, &mut l1, [10, 20, 30, 255]);
    isolation::route_input(&mut server, &mut l1, &mut app);
    isolation::shortcuts(&mut server.state);
    drop(surface.role);
    drop(lock);
    drop(surface.surface);
    drop(l1.queue);
    drop(l1.conn);
    server
        .display
        .dispatch_clients(&mut server.state)
        .expect("dispatch crash");
    isolation::assert_crashed(&mut server.state);
    let _crashed = capture.crashed(&mut server, &mut app);
    let _recovery = recover(&mut server);
    app.pump(&mut server);
    assert_eq!(
        server.state.core.session_lock_phase(),
        SessionLockPhase::Unlocked
    );
    assert!(
        matches!(
            server.state.keyboard.current_focus(),
            Some(FocusTarget::Wayland(_))
        ),
        "unlock after crash recovery must cleanly restore desktop focus"
    );
}
