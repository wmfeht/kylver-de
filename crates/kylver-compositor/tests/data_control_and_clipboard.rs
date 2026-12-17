// SPDX-License-Identifier: MIT

//! End-to-end integration tests for `ext_data_control_manager_v1`,
//! `zwlr_data_control_manager_v1`, compositor clipboard persistence on client disconnect,
//! strict `x-kde-passwordManagerHint` secret non-persistence, bounded memory caps, and native
//! screenshot-to-clipboard PNG publication without `wl-copy`.

use std::{
    collections::HashMap,
    ffi::CString,
    fs::File,
    io::{Read, Write},
    os::{
        fd::{AsFd, AsRawFd, OwnedFd},
        unix::net::UnixStream,
    },
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use kylver_compositor::{
    BackendKind, CompositorConfig, HeadlessHandle, ShellOwnershipMode,
    data_control::{
        MAX_PERSISTED_CLIPBOARD_BYTES, MAX_PERSISTED_MIME_BYTES, PASSWORD_MANAGER_HINT_MIME,
    },
    spawn_headless,
    state::{ClientState, KylverState},
};
use kylver_core::Size;
use kylver_protocol::{
    ipc::{CaptureAction, CaptureEventPayload, CaptureTarget, ControlRequest, send_request},
    wayland::client::kylver_shell_manager_v1::{self, KylverShellManagerV1},
};
use rustix::fs::MemfdFlags;
use smithay::reexports::{
    rustix::pipe::{PipeFlags, pipe_with},
    wayland_server::{Display, Resource as _},
};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
    backend::{
        Backend, ObjectData, ObjectId as ClientObjectId,
        protocol::{Argument, Message},
    },
    delegate_dispatch, delegate_noop,
    protocol::{
        wl_buffer, wl_compositor, wl_data_device, wl_data_device_manager, wl_data_offer,
        wl_data_source, wl_pointer, wl_registry, wl_seat, wl_shm, wl_shm_pool, wl_surface,
    },
};
use wayland_protocols::{
    ext::data_control::v1::client::{
        ext_data_control_device_v1::{self, ExtDataControlDeviceV1},
        ext_data_control_manager_v1::ExtDataControlManagerV1,
        ext_data_control_offer_v1::{self, ExtDataControlOfferV1},
        ext_data_control_source_v1::{self, ExtDataControlSourceV1},
    },
    xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base},
};

#[path = "data_control_and_clipboard/app.rs"]
mod app;
#[path = "data_control_and_clipboard/ext.rs"]
mod ext;
#[path = "data_control_and_clipboard/in_process.rs"]
mod in_process;
#[path = "data_control_and_clipboard/live.rs"]
mod live;
#[path = "data_control_and_clipboard/wlr.rs"]
mod wlr;

use app::{AppClient, MappedAppWindow, map_app_window};
use ext::ExtDataControlClient;
use in_process::Server;
use live::*;
use wlr::WlrDataControlPeer;

// Forward typed events and server-created offers on the originating queue.
struct TestDispatch;

trait HandleEvent<I: Proxy>: Sized {
    fn handle(&mut self, proxy: &I, event: I::Event, qh: &QueueHandle<Self>);

    // Data devices override this with wayland_client::event_created_child!
    fn event_created_child(_: u16, _: &QueueHandle<Self>) -> Arc<dyn ObjectData> {
        panic!("unexpected child object for {}", I::interface().name);
    }
}

impl<I: Proxy, C: Dispatch<I, ()> + HandleEvent<I>> Dispatch<I, (), C> for TestDispatch {
    fn event(
        client: &mut C,
        proxy: &I,
        event: I::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<C>,
    ) {
        client.handle(proxy, event, qh);
    }

    fn event_created_child(opcode: u16, qh: &QueueHandle<C>) -> Arc<dyn ObjectData> {
        <C as HandleEvent<I>>::event_created_child(opcode, qh)
    }
}

// Both typed data devices announce offer IDs before advertising their MIME types.
struct Offers<O> {
    mimes: HashMap<ClientObjectId, Vec<String>>,
    current: Option<O>,
    events: usize,
}

impl<O> Default for Offers<O> {
    fn default() -> Self {
        Self {
            mimes: HashMap::new(),
            current: None,
            events: 0,
        }
    }
}

impl<O: Proxy> Offers<O> {
    fn announce(&mut self, offer: &O) {
        self.mimes.insert(offer.id(), Vec::new());
    }

    fn advertise(&mut self, offer: &O, mime: String) {
        self.mimes.entry(offer.id()).or_default().push(mime);
    }

    fn select(&mut self, offer: Option<O>) {
        self.events += 1;
        self.current = offer;
    }

    fn current_mimes(&self) -> Vec<String> {
        self.current
            .as_ref()
            .and_then(|o| self.mimes.get(&o.id()).cloned())
            .unwrap_or_default()
    }
}

fn read_fd_bytes(fd: OwnedFd) -> Vec<u8> {
    let mut out = Vec::new();
    File::from(fd)
        .read_to_end(&mut out)
        .expect("read clipboard pipe");
    out
}

// The queue and its registry must stay alive until the peer disconnects.
struct Peer<C> {
    client: C,
    registry: wl_registry::WlRegistry,
    qh: QueueHandle<C>,
    queue: EventQueue<C>,
    conn: Connection,
}

impl<C: Default + Dispatch<wl_registry::WlRegistry, ()> + 'static> Peer<C> {
    fn new(conn: Connection) -> Self {
        let queue = conn.new_event_queue();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        Self {
            client: C::default(),
            registry,
            qh,
            queue,
            conn,
        }
    }

    fn roundtrip(&mut self, context: &str) {
        self.queue.roundtrip(&mut self.client).expect(context);
    }
}

type Watcher = Peer<ExtDataControlClient>;
type App = Peer<AppClient>;

// ---------------------------------------------------------------------------
// 1. Live offers on BOTH `ext_data_control_manager_v1` and `zwlr_data_control_manager_v1`
// ---------------------------------------------------------------------------

#[test]
fn ext_and_wlr_data_control_receive_live_offers_and_serve_bytes_over_pipes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sock = dir.path().join("kylver-dc-live.sock");
    let handle = spawn_headless(CompositorConfig {
        backend: BackendKind::Headless,
        socket_name: Some(sock.to_string_lossy().into_owned()),
        initial_size: Size::new(1280, 720),
        shell_ownership: ShellOwnershipMode::Disabled,
        ..CompositorConfig::default()
    })
    .expect("spawn headless compositor");

    // 1. Connect normal Wayland app client, map a focused toplevel, and click it for a real serial.
    let owner_conn =
        Connection::from_socket(UnixStream::connect(handle.socket_path()).expect("connect owner"))
            .expect("owner connection");
    let mut owner = App::new(owner_conn);
    owner.roundtrip("owner registry");
    let owner_dd = owner
        .client
        .dd_mgr
        .as_ref()
        .expect("wl_data_device_manager")
        .get_data_device(owner.client.seat.as_ref().expect("wl_seat"), &owner.qh, ());
    owner.client.dd = Some(owner_dd.clone());
    owner.roundtrip("owner dd roundtrip");
    let _owner_win = map_app_window(&mut owner.queue, &mut owner.client);

    let click_serial = click_owner(&handle, &mut owner);
    // 2. Connect BOTH `ext_data_control_v1` and `zwlr_data_control_v1` watchers.
    let ext_conn = Connection::from_socket(
        UnixStream::connect(handle.socket_path()).expect("connect ext watcher"),
    )
    .expect("ext connection");
    let mut ext = Watcher::live(ext_conn, "ext registry", "ext device");
    let mut wlr_watcher =
        WlrDataControlPeer::connect(UnixStream::connect(handle.socket_path()).expect("wlr sock"));

    // 3. Owner sets a live `wl_data_device` selection.
    let live_payload = b"live wayland offer bytes".to_vec();
    owner
        .client
        .payloads
        .insert("text/plain;charset=utf-8".to_owned(), live_payload.clone());
    owner
        .client
        .payloads
        .insert("text/plain".to_owned(), live_payload.clone());
    let source = owner
        .client
        .dd_mgr
        .as_ref()
        .expect("dd_mgr")
        .create_data_source(&owner.qh, ());
    source.offer("text/plain;charset=utf-8".to_owned());
    source.offer("text/plain".to_owned());
    owner_dd.set_selection(Some(&source), click_serial);
    owner.roundtrip("set_selection");

    check_live_offers(&mut owner, &mut ext, &mut wlr_watcher, &live_payload);
    check_reverse_offer(&mut ext, &mut wlr_watcher);
    handle.stop().expect("stop headless compositor");
}

// ---------------------------------------------------------------------------
// 2. Client-disconnect persistence + explicit clear non-resurrection
// ---------------------------------------------------------------------------

#[test]
fn clipboard_persists_across_owner_disconnect_and_respects_explicit_clear() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sock = dir.path().join("kylver-dc-persist.sock");
    let handle = spawn_headless(CompositorConfig {
        backend: BackendKind::Headless,
        socket_name: Some(sock.to_string_lossy().into_owned()),
        initial_size: Size::new(1280, 720),
        shell_ownership: ShellOwnershipMode::Disabled,
        ..CompositorConfig::default()
    })
    .expect("spawn headless compositor");

    // Watcher stays connected across Client A's disconnect so we observe the promotion directly.
    let watch_conn = Connection::from_socket(
        UnixStream::connect(handle.socket_path()).expect("connect watcher"),
    )
    .expect("watcher conn");
    let mut watcher = Watcher::live(watch_conn, "watcher registry", "watcher device");
    publish_then_disconnect(&handle, &mut watcher);
    check_promotion(&mut watcher);
    // Client B (brand-new normal Wayland app with focused toplevel + `wl_data_device`) pastes!
    let b_conn = Connection::from_socket(
        UnixStream::connect(handle.socket_path()).expect("connect client B"),
    )
    .expect("client B conn");
    let mut app = App::new(b_conn);
    let _b_win = app.map("B registry", "B dd");

    let b_deadline = Instant::now() + Duration::from_secs(2);
    while app.client.offers.current.is_none() && Instant::now() < b_deadline {
        app.roundtrip("B wait selection");
    }
    let b_offer = app
        .client
        .offers
        .current
        .clone()
        .expect("Client B must receive persisted wl_data_device selection");
    let (r_fd, w_fd) = pipe_with(PipeFlags::CLOEXEC).expect("paste pipe");
    b_offer.receive("text/plain;charset=utf-8".to_owned(), w_fd.as_fd());
    drop(w_fd);
    app.roundtrip("B receive roundtrip");
    assert_eq!(
        read_fd_bytes(r_fd),
        b"hello persisted",
        "Client B must paste exact persisted bytes after Client A disconnected"
    );

    clear_then_disconnect(&handle);
    let clear_deadline = Instant::now() + Duration::from_secs(2);
    while watcher.client.offers.current.is_some() && Instant::now() < clear_deadline {
        watcher.roundtrip("wait clear");
    }
    assert!(
        watcher.client.offers.current.is_none(),
        "explicit set_selection(None) must keep clipboard empty after owner exits"
    );

    handle.stop().expect("stop headless compositor");
}

// ---------------------------------------------------------------------------
// 3. Strict secret non-persistence (`x-kde-passwordManagerHint`)
// ---------------------------------------------------------------------------

#[test]
fn secret_password_manager_hint_is_never_persisted_and_watchers_receive_hint() {
    let mut server = Server::new("wayland-dc-secret");
    let mut ext = server.watcher("ext pair", "insert ext watcher", "ext conn");
    let mut wlr = server.wlr_watcher();
    // Seed a non-secret selection first so we prove secret selection scrubs prior cached bytes too.
    assert!(server.state.publish_compositor_clipboard(vec![(
        "text/plain".to_owned(),
        b"prior public text".to_vec(),
    )]));
    assert!(server.state.clipboard_persistence.cached_bytes() > 0);

    server.publish_secret(&mut ext, &mut wlr);
    server.check_secret_disconnect(&mut ext, &mut wlr);
}

// ---------------------------------------------------------------------------
// 4. Bounded memory cap (> 8 MiB single MIME & > 16 MiB total)
// ---------------------------------------------------------------------------

#[test]
fn bounded_memory_cap_rejects_oversized_mime_and_caps_total_bytes_without_stall() {
    let mut server = Server::new("wayland-dc-cap");
    let mut watcher = server.watcher("watcher pair", "insert watcher", "watcher conn");
    // Case A: Single MIME payload exceeding `MAX_PERSISTED_MIME_BYTES` (8 MiB + 64 KiB).
    server.publish_oversized(&mut watcher);
    server.check_oversized_disconnect(&mut watcher);
    // Case B: Three 6 MiB MIMEs (18 MiB total > 16 MiB `MAX_PERSISTED_CLIPBOARD_BYTES`).
    // Each MIME is individually <= 8 MiB, so the store must keep at most 12 MiB (2 MIMEs)
    // and strictly never exceed `MAX_PERSISTED_CLIPBOARD_BYTES`.
    server.check_total_cap();
    server.check_responsive();
}

// ---------------------------------------------------------------------------
// 5. Native screenshot-to-clipboard (`image/png`) without `wl-copy`
// ---------------------------------------------------------------------------

#[test]
fn native_screenshot_to_clipboard_publishes_valid_png_to_ext_and_wl_data_device_without_wl_copy() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sock = dir.path().join("kylver-dc-shot.sock");
    let control_sock = dir.path().join("kylver-dc-shot-ctl.sock");
    let shot_path = dir.path().join("native-clip-shot.png");

    let handle = spawn_headless(CompositorConfig {
        backend: BackendKind::Headless,
        socket_name: Some(sock.to_string_lossy().into_owned()),
        initial_size: Size::new(1280, 720),
        control_socket: Some(control_sock.clone()),
        shell_ownership: ShellOwnershipMode::Disabled,
        ..CompositorConfig::default()
    })
    .expect("spawn headless compositor");

    // 1. Connect trusted shell watcher (`kylver_shell_manager_v1` + `ext_data_control_v1`).
    let shell_stream = handle
        .connect_trusted_shell()
        .expect("connect trusted shell");
    let shell_conn = Connection::from_socket(shell_stream).expect("shell conn");
    let mut watcher = Watcher::live(shell_conn, "shell registry", "shell dc device");
    // 2. Connect a focused normal Wayland application client (`wl_data_device`) so we also
    //    verify native screenshot clipboard publication reaches regular paste targets directly.
    let app_conn =
        Connection::from_socket(UnixStream::connect(handle.socket_path()).expect("connect app"))
            .expect("app conn");
    let mut app = App::new(app_conn);
    let _app_win = app.map("app registry", "app dd");
    capture(&control_sock, &shot_path);
    wait_for_capture(&mut watcher, &mut app);
    let ext_png = read_ext_png(&mut watcher);
    let app_png = read_app_png(&mut app);
    let disk_png = std::fs::read(&shot_path).expect("read saved PNG on disk");
    assert_eq!(
        ext_png, disk_png,
        "ext_data_control PNG must match disk PNG"
    );
    assert_eq!(app_png, disk_png, "wl_data_device PNG must match disk PNG");

    let decoded = image::load_from_memory_with_format(&ext_png, image::ImageFormat::Png)
        .expect("clipboard bytes must decode as a valid PNG image");
    assert_eq!((decoded.width(), decoded.height()), (80, 60));

    handle.stop().expect("stop headless compositor");
}
