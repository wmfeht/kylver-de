// SPDX-License-Identifier: MIT

use super::*;

use std::os::fd::AsFd;

use kylver_core::SessionLockPhase;
use kylver_protocol::wayland::client::kylver_shell_manager_v1::DpmsMode as ClientDpmsMode;
use rustix::fs::{MemfdFlags, memfd_create};
use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_output, wl_shm, wl_shm_pool, wl_surface,
};
use wayland_protocols::ext::session_lock::v1::client::{
    ext_session_lock_manager_v1::ExtSessionLockManagerV1,
    ext_session_lock_surface_v1::{self, ExtSessionLockSurfaceV1},
    ext_session_lock_v1::{self, ExtSessionLockV1},
};

struct VersionedShellClient {
    max_bind_version: u32,
    advertised_version: Option<u32>,
    manager: Option<ClientManager>,
    dpms_events: Vec<(String, bool)>,
    lock_events: Vec<(bool, bool)>,
}

impl VersionedShellClient {
    fn new(max_bind_version: u32) -> Self {
        Self {
            max_bind_version,
            advertised_version: None,
            manager: None,
            dpms_events: Vec::new(),
            lock_events: Vec::new(),
        }
    }
}

delegate_dispatch!(VersionedShellClient: [wl_registry::WlRegistry: ()] => TestDispatch);

impl HandleEvent<wl_registry::WlRegistry> for VersionedShellClient {
    fn handle(
        &mut self,
        event: wl_registry::Event,
        (): &(),
        (registry, qh): (&wl_registry::WlRegistry, &QueueHandle<Self>),
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "kylver_shell_manager_v1"
        {
            self.advertised_version = Some(version);
            self.manager = Some(registry.bind::<ClientManager, _, _>(
                name,
                version.min(self.max_bind_version),
                qh,
                (),
            ));
        }
    }
}

delegate_dispatch!(VersionedShellClient: [ClientManager: ()] => TestDispatch);

impl HandleEvent<ClientManager> for VersionedShellClient {
    fn handle(
        &mut self,
        event: ClientManagerEvent,
        (): &(),
        _: (&ClientManager, &QueueHandle<Self>),
    ) {
        match event {
            ClientManagerEvent::DpmsChanged {
                output_name,
                powered,
            } => {
                self.dpms_events.push((output_name, powered != 0));
            }
            ClientManagerEvent::LockStateChanged { locked, secure } => {
                self.lock_events.push((locked != 0, secure != 0));
            }
            _ => {}
        }
    }
}

#[derive(Default)]
struct LockerClient {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    output: Option<wl_output::WlOutput>,
    lock_mgr: Option<ExtSessionLockManagerV1>,
    locked: bool,
    configured: Option<(u32, u32, u32)>,
}

delegate_dispatch!(LockerClient: [wl_registry::WlRegistry: ()] => TestDispatch);

impl HandleEvent<wl_registry::WlRegistry> for LockerClient {
    fn handle(
        &mut self,
        event: wl_registry::Event,
        (): &(),
        (registry, qh): (&wl_registry::WlRegistry, &QueueHandle<Self>),
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => {
                    self.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "wl_shm" => {
                    self.shm = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wl_output" => {
                    self.output = Some(registry.bind(name, version.min(4), qh, ()));
                }
                "ext_session_lock_manager_v1" => {
                    self.lock_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                }
                _ => {}
            }
        }
    }
}
wayland_client::delegate_noop!(LockerClient: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(LockerClient: ignore wl_surface::WlSurface);
wayland_client::delegate_noop!(LockerClient: ignore wl_shm::WlShm);
wayland_client::delegate_noop!(LockerClient: ignore wl_shm_pool::WlShmPool);
wayland_client::delegate_noop!(LockerClient: ignore wl_buffer::WlBuffer);
wayland_client::delegate_noop!(LockerClient: ignore wl_output::WlOutput);
wayland_client::delegate_noop!(LockerClient: ignore ExtSessionLockManagerV1);
delegate_dispatch!(LockerClient: [ExtSessionLockV1: ()] => TestDispatch);

impl HandleEvent<ExtSessionLockV1> for LockerClient {
    fn handle(
        &mut self,
        event: ext_session_lock_v1::Event,
        (): &(),
        _: (&ExtSessionLockV1, &QueueHandle<Self>),
    ) {
        if matches!(event, ext_session_lock_v1::Event::Locked) {
            self.locked = true;
        }
    }
}
delegate_dispatch!(LockerClient: [ExtSessionLockSurfaceV1: ()] => TestDispatch);

impl HandleEvent<ExtSessionLockSurfaceV1> for LockerClient {
    fn handle(
        &mut self,
        event: ext_session_lock_surface_v1::Event,
        (): &(),
        (surf, _): (&ExtSessionLockSurfaceV1, &QueueHandle<Self>),
    ) {
        if let ext_session_lock_surface_v1::Event::Configure {
            serial,
            width,
            height,
        } = event
        {
            surf.ack_configure(serial);
            self.configured = Some((serial, width, height));
        }
    }
}

struct Endpoint<'a, C> {
    conn: &'a Connection,
    queue: &'a mut wayland_client::EventQueue<C>,
    client: &'a mut C,
}

impl<C: 'static> Endpoint<'_, C> {
    fn dispatch(&mut self, message: &str) {
        if let Some(guard) = self.queue.prepare_read() {
            let _ = guard.read();
        }
        self.queue.dispatch_pending(self.client).expect(message);
    }
}

struct Session<'a> {
    display: &'a mut Display<KylverState>,
    state: &'a mut KylverState,
    v3: Endpoint<'a, VersionedShellClient>,
    v4: Endpoint<'a, VersionedShellClient>,
}

impl Session<'_> {
    fn pump(&mut self, mut locker: Option<&mut Endpoint<'_, LockerClient>>) {
        for _ in 0..4 {
            if let Some(lock) = locker.as_ref() {
                let _ = lock.conn.flush();
            }
            let _ = self.v3.conn.flush();
            let _ = self.v4.conn.flush();
            self.display
                .dispatch_clients(self.state)
                .expect("dispatch server");
            self.display.flush_clients().expect("flush server");
            if let Some(lock) = locker.as_mut() {
                lock.dispatch("dispatch locker");
                self.v3.dispatch("dispatch v3");
                self.v4.dispatch("dispatch v4");
            } else {
                self.v3.dispatch("dispatch v3 client");
                self.v4.dispatch("dispatch v4 client");
            }
        }
    }
}

#[test]
fn manager_v4_set_dpms_request_lock_and_version_gated_broadcasts() {
    let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-shell-v4-test".to_owned(),
        Size::new(640, 480),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    let (v3_srv, v3_cli) = UnixStream::pair().expect("v3 socket pair");
    let _v3_handle = display
        .handle()
        .insert_client(v3_srv, Arc::new(ClientState::trusted_shell()))
        .expect("insert v3 shell");
    let v3_conn = Connection::from_socket(v3_cli).expect("connect v3 shell");
    let mut v3_queue = v3_conn.new_event_queue::<VersionedShellClient>();
    let v3_qh = v3_queue.handle();
    let mut v3_client = VersionedShellClient::new(3);
    let _v3_reg = v3_conn.display().get_registry(&v3_qh, ());

    let (v4_srv, v4_cli) = UnixStream::pair().expect("v4 socket pair");
    let _v4_handle = display
        .handle()
        .insert_client(v4_srv, Arc::new(ClientState::trusted_shell()))
        .expect("insert v4 shell");
    let v4_conn = Connection::from_socket(v4_cli).expect("connect v4 shell");
    let mut v4_queue = v4_conn.new_event_queue::<VersionedShellClient>();
    let v4_qh = v4_queue.handle();
    let mut v4_client = VersionedShellClient::new(4);
    let _v4_reg = v4_conn.display().get_registry(&v4_qh, ());

    let mut session = Session {
        display: &mut display,
        state: &mut state,
        v3: Endpoint {
            conn: &v3_conn,
            queue: &mut v3_queue,
            client: &mut v3_client,
        },
        v4: Endpoint {
            conn: &v4_conn,
            queue: &mut v4_queue,
            client: &mut v4_client,
        },
    };
    session.pump(None);

    assert_eq!(session.v3.client.advertised_version, Some(10));
    assert_eq!(session.v4.client.advertised_version, Some(10));
    let v4_mgr = session.v4.client.manager.clone().expect("v4 manager bound");

    check_dpms_and_request_lock(&mut session, &v4_mgr);
    lock_and_disconnect(&mut session);
}

fn check_dpms_and_request_lock(session: &mut Session<'_>, v4_mgr: &ClientManager) {
    // 1. v4 set_dpms(Off, "DP-1") -> dispatches Action::SetDpms(Off), emits dpms_changed ONLY to v4.
    assert!(session.state.core.is_dpms_on());
    v4_mgr.set_dpms(ClientDpmsMode::Off, "DP-1".to_owned());
    session.pump(None);
    assert!(!session.state.core.is_dpms_on());
    assert_eq!(
        session.state.take_pending_dpms_apply(),
        Some((false, Some("DP-1".to_owned())))
    );
    assert_eq!(
        session.v4.client.dpms_events,
        vec![("DP-1".to_owned(), false)]
    );
    assert!(
        session.v3.client.dpms_events.is_empty(),
        "v3 managers MUST NOT receive v4 dpms_changed events"
    );

    // 2. v4 set_dpms(Toggle, "") -> flips DPMS back on for all enabled outputs (`kylver-0`).
    v4_mgr.set_dpms(ClientDpmsMode::Toggle, String::new());
    session.pump(None);
    assert!(session.state.core.is_dpms_on());
    assert_eq!(session.state.take_pending_dpms_apply(), Some((true, None)));
    assert_eq!(
        session.v4.client.dpms_events,
        vec![("DP-1".to_owned(), false), ("kylver-0".to_owned(), true)]
    );
    assert!(session.v3.client.dpms_events.is_empty());

    // 3. v4 request_lock() -> enters Locking and broadcasts lock_state_changed(true, false) ONLY to v4.
    v4_mgr.request_lock();
    session.pump(None);
    assert_eq!(
        session.state.core.session_lock_phase(),
        SessionLockPhase::Locking
    );
    assert_eq!(session.v4.client.lock_events, vec![(true, false)]);
    assert!(
        session.v3.client.lock_events.is_empty(),
        "v3 managers MUST NOT receive v4 lock_state_changed events"
    );
}

fn lock_and_disconnect(session: &mut Session<'_>) {
    // 4. Locker locks and commits a valid shm lock surface -> broadcasts (true, true);
    //    unlock_and_destroy -> broadcasts (false, false).
    let (lock_srv, lock_cli) = UnixStream::pair().expect("locker socket pair");
    let _lock_handle = session
        .display
        .handle()
        .insert_client(lock_srv, Arc::new(ClientState::default()))
        .expect("insert locker");
    let lock_conn = Connection::from_socket(lock_cli).expect("connect locker");
    let mut lock_queue = lock_conn.new_event_queue::<LockerClient>();
    let lock_qh = lock_queue.handle();
    let mut locker = LockerClient::default();
    let _lock_reg = lock_conn.display().get_registry(&lock_qh, ());

    let mut lock_io = Endpoint {
        conn: &lock_conn,
        queue: &mut lock_queue,
        client: &mut locker,
    };
    session.pump(Some(&mut lock_io));

    let lock_mgr = lock_io.client.lock_mgr.clone().expect("lock manager");
    let compositor = lock_io.client.compositor.clone().expect("compositor");
    let shm = lock_io.client.shm.clone().expect("shm");
    let output = lock_io.client.output.clone().expect("output");

    let lock = lock_mgr.lock(&lock_qh, ());
    let lock_wl_surf = compositor.create_surface(&lock_qh, ());
    let _lock_surf = lock.get_lock_surface(&lock_wl_surf, &output, &lock_qh, ());
    session.pump(Some(&mut lock_io));
    assert!(!lock_io.client.locked);
    assert!(session.state.mark_all_outputs_locked_frame_presented());
    session.pump(Some(&mut lock_io));
    assert!(lock_io.client.locked);
    let (_, w, h) = lock_io.client.configured.expect("lock surface configure");

    let (_file, _pool, buf) = lock_buffer(&shm, &lock_qh, w, h);
    lock_wl_surf.attach(Some(&buf), 0, 0);
    lock_wl_surf.commit();
    session.pump(Some(&mut lock_io));

    check_secure(session);
    lock.unlock_and_destroy();
    session.pump(Some(&mut lock_io));

    check_unlocked(session);
    // 5. Crash path: lock + commit -> drop locker connection -> poll_session_lock emits (true, false).
    let lock2 = lock_mgr.lock(&lock_qh, ());
    let lock2_surf_wl = compositor.create_surface(&lock_qh, ());
    let _lock2_surf = lock2.get_lock_surface(&lock2_surf_wl, &output, &lock_qh, ());
    session.pump(Some(&mut lock_io));
    assert!(session.state.mark_all_outputs_locked_frame_presented());
    lock2_surf_wl.attach(Some(&buf), 0, 0);
    lock2_surf_wl.commit();
    session.pump(Some(&mut lock_io));
    assert!(session.state.is_session_lock_secure());

    drop(lock_queue);
    drop(lock_conn);

    check_crashed(session);
}

fn lock_buffer(
    shm: &wl_shm::WlShm,
    lock_qh: &QueueHandle<LockerClient>,
    w: u32,
    h: u32,
) -> (std::fs::File, wl_shm_pool::WlShmPool, wl_buffer::WlBuffer) {
    let stride = (w * 4) as i32;
    let byte_len = (w * h * 4) as usize;
    let fd = memfd_create(c"kylver-lock-v4-test", MemfdFlags::CLOEXEC).expect("memfd");
    let file = std::fs::File::from(fd);
    file.set_len(byte_len as u64).expect("set_len");
    let pool = shm.create_pool(file.as_fd(), byte_len as i32, lock_qh, ());
    let buf = pool.create_buffer(
        0,
        w as i32,
        h as i32,
        stride,
        wl_shm::Format::Argb8888,
        lock_qh,
        (),
    );

    (file, pool, buf)
}

fn check_secure(session: &Session<'_>) {
    assert!(session.state.is_session_lock_secure());
    assert_eq!(
        session.v4.client.lock_events,
        vec![(true, false), (true, true)]
    );
    assert!(session.v3.client.lock_events.is_empty());
}

fn check_unlocked(session: &Session<'_>) {
    assert!(!session.state.core.is_locked());
    assert_eq!(
        session.v4.client.lock_events,
        vec![(true, false), (true, true), (false, false)]
    );
    assert!(session.v3.client.lock_events.is_empty());
}

fn check_crashed(session: &mut Session<'_>) {
    session.pump(None);
    let _ = session.state.poll_session_lock();
    session.pump(None);
    assert_eq!(
        session.state.core.session_lock_phase(),
        SessionLockPhase::LockedCrashed
    );
    assert_eq!(
        session.v4.client.lock_events,
        vec![
            (true, false),
            (true, true),
            (false, false),
            (true, false),
            (true, true),
            (true, false),
        ]
    );
    assert!(session.v3.client.lock_events.is_empty());
}
