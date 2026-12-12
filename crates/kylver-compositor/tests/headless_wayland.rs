//! Headless end-to-end Wayland integration tests against the real Smithay compositor.

use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{Read, Write},
    os::fd::AsFd,
    os::unix::net::UnixStream,
    path::Path,
    time::{Duration, Instant},
};

use kylver_compositor::{
    BackendKind, CompositorConfig, HeadlessHandle, HeadlessWindowPose, spawn_headless,
};
use kylver_core::{DEFAULT_OVERVIEW_LABEL_GAP, KeyChord, Size, WindowId};
use kylver_ssd::{DEFAULT_LABEL_HEIGHT, SsdEngine};
use kylver_tokens::SemanticTokens;
use rustix::fs::MemfdFlags;
use tempfile::TempDir;
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum,
    protocol::{
        wl_buffer, wl_compositor, wl_data_device, wl_data_device_manager, wl_data_offer,
        wl_data_source, wl_keyboard, wl_output, wl_pointer, wl_registry, wl_seat, wl_shm,
        wl_shm_pool, wl_surface,
    },
};
use wayland_protocols::{
    wp::pointer_constraints::zv1::client::{zwp_locked_pointer_v1, zwp_pointer_constraints_v1},
    xdg::{
        decoration::zv1::client::{zxdg_decoration_manager_v1, zxdg_toplevel_decoration_v1},
        shell::client::{xdg_popup, xdg_positioner, xdg_surface, xdg_toplevel, xdg_wm_base},
    },
};

struct TestHarness {
    _tmp: TempDir,
    handle: HeadlessHandle,
}

impl TestHarness {
    fn start(size: Size) -> Self {
        Self::start_with_layout(size, None)
    }

    fn start_with_layout(size: Size, active_layout: Option<&str>) -> Self {
        let tmp = TempDir::new().expect("create temp dir for headless Wayland socket");
        let sock = tmp.path().join("kylver-test.sock");
        let layouts_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
        let workflows_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../workflows");
        let config = CompositorConfig {
            backend: BackendKind::Headless,
            socket_name: Some(sock.to_string_lossy().into_owned()),
            initial_size: size,
            layouts_dir: Some(layouts_dir),
            workflows_dir: Some(workflows_dir),
            active_layout: active_layout.map(ToOwned::to_owned),
            user_theme_path: Some(tmp.path().join("theme.toml")),
            ..CompositorConfig::default()
        };
        let handle = spawn_headless(config).expect("spawn headless compositor");
        Self { _tmp: tmp, handle }
    }

    fn connect(&self) -> (Connection, EventQueue<TestClient>, TestClient) {
        let stream =
            UnixStream::connect(self.handle.socket_path()).expect("connect to headless socket");
        let conn = Connection::from_socket(stream).expect("create Wayland connection");
        let event_queue = conn.new_event_queue::<TestClient>();
        let qh = event_queue.handle();
        let display = conn.display();
        let _registry = display.get_registry(&qh, ());
        let mut state = TestClient::default();
        let mut queue = event_queue;
        queue
            .roundtrip(&mut state)
            .expect("initial registry roundtrip");
        (conn, queue, state)
    }
}

#[derive(Debug, Default, Clone)]
struct WindowEvents {
    last_size: Option<(i32, i32)>,
    size_changes: usize,
    activated: bool,
    fullscreen: bool,
    closed: bool,
    decoration_mode: Option<zxdg_toplevel_decoration_v1::Mode>,
    configured_count: usize,
}

#[derive(Debug, Default, Clone)]
struct PopupEvents {
    last_geometry: Option<(i32, i32, i32, i32)>,
    repositioned_tokens: Vec<u32>,
    dismissed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RecordedKey {
    key: u32,
    pressed: bool,
    focus_surface: Option<u32>,
}

#[derive(Default)]
struct TestClient {
    globals: HashSet<String>,
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    decoration_manager: Option<zxdg_decoration_manager_v1::ZxdgDecorationManagerV1>,
    seat: Option<wl_seat::WlSeat>,
    data_device_manager: Option<wl_data_device_manager::WlDataDeviceManager>,
    pointer: Option<wl_pointer::WlPointer>,
    data_device: Option<wl_data_device::WlDataDevice>,
    last_button_press_serial: Option<u32>,
    dnd_offers: Vec<String>,
    active_offer: Option<wl_data_offer::WlDataOffer>,
    dnd_entered: bool,
    dnd_motion_count: usize,
    dnd_dropped: bool,
    dnd_payload_to_send: Option<String>,
    dnd_drop_performed: bool,
    dnd_finished: bool,
    dnd_cancelled: bool,
    windows: HashMap<u32, WindowEvents>,
    popups: HashMap<u32, PopupEvents>,
    pending_serials: HashMap<u32, u32>,
    key_events: Vec<RecordedKey>,
    keyboard_focus: Option<u32>,
    keyboard_entered_keys: Vec<Vec<u32>>,
    pointer_constraints: Option<zwp_pointer_constraints_v1::ZwpPointerConstraintsV1>,
    pointer_lock_active: bool,
    pointer_lock_unlocks: u32,
}

struct ManagedTestWindow {
    tag: u32,
    surface: wl_surface::WlSurface,
    xdg_surface: xdg_surface::XdgSurface,
    toplevel: xdg_toplevel::XdgToplevel,
    decoration: zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1,
    _pool: wl_shm_pool::WlShmPool,
    buffer: wl_buffer::WlBuffer,
    _memfd: File,
}

impl ManagedTestWindow {
    fn create(tag: u32, state: &mut TestClient, qh: &QueueHandle<TestClient>) -> Self {
        let compositor = state.compositor.as_ref().expect("wl_compositor bound");
        let shm = state.shm.as_ref().expect("wl_shm bound");
        let wm_base = state.wm_base.as_ref().expect("xdg_wm_base bound");
        let deco_mgr = state
            .decoration_manager
            .as_ref()
            .expect("zxdg_decoration_manager_v1 bound");

        let surface = compositor.create_surface(qh, ());
        let xdg_surface = wm_base.get_xdg_surface(&surface, qh, tag);
        let toplevel = xdg_surface.get_toplevel(qh, tag);
        let decoration = deco_mgr.get_toplevel_decoration(&toplevel, qh, tag);
        decoration.set_mode(zxdg_toplevel_decoration_v1::Mode::ServerSide);

        // Allocate a real 4x4 ARGB8888 wl_shm buffer via safe memfd_create.
        let fd =
            rustix::fs::memfd_create("kylver-test-buf", MemfdFlags::CLOEXEC).expect("create memfd");
        let mut memfd = File::from(fd);
        let stride = 4 * 4;
        let bytes = vec![0xff_u8; (stride * 4) as usize];
        memfd.write_all(&bytes).expect("write shm pixels");

        let pool = shm.create_pool(memfd.as_fd(), stride * 4, qh, ());
        let buffer = pool.create_buffer(0, 4, 4, stride, wl_shm::Format::Argb8888, qh, ());

        state.windows.insert(tag, WindowEvents::default());
        surface.commit();

        Self {
            tag,
            surface,
            xdg_surface,
            toplevel,
            decoration,
            _pool: pool,
            buffer,
            _memfd: memfd,
        }
    }

    fn ack_and_attach(&self, state: &mut TestClient) {
        if let Some(serial) = state.pending_serials.remove(&self.tag) {
            self.xdg_surface.ack_configure(serial);
            self.surface.attach(Some(&self.buffer), 0, 0);
            self.surface.commit();
        }
    }

    fn destroy(self) {
        self.decoration.destroy();
        self.toplevel.destroy();
        self.xdg_surface.destroy();
        self.buffer.destroy();
        self.surface.destroy();
    }
}

fn pump_until(
    queue: &mut EventQueue<TestClient>,
    state: &mut TestClient,
    timeout: Duration,
    mut predicate: impl FnMut(&TestClient) -> bool,
) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        queue.roundtrip(state).expect("Wayland roundtrip");
        if predicate(state) {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("timed out waiting for expected Wayland compositor state");
}

impl Dispatch<wl_registry::WlRegistry, ()> for TestClient {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            state.globals.insert(interface.clone());
            match interface.as_str() {
                "wl_compositor" => {
                    state.compositor = Some(registry.bind::<wl_compositor::WlCompositor, _, _>(
                        name,
                        version.min(6),
                        qh,
                        (),
                    ));
                }
                "wl_shm" => {
                    state.shm =
                        Some(registry.bind::<wl_shm::WlShm, _, _>(name, version.min(1), qh, ()));
                }
                "xdg_wm_base" => {
                    state.wm_base = Some(registry.bind::<xdg_wm_base::XdgWmBase, _, _>(
                        name,
                        version.min(5),
                        qh,
                        (),
                    ));
                }
                "zxdg_decoration_manager_v1" => {
                    state.decoration_manager = Some(
                        registry.bind::<zxdg_decoration_manager_v1::ZxdgDecorationManagerV1, _, _>(
                            name,
                            version.min(1),
                            qh,
                            (),
                        ),
                    );
                }
                "wl_seat" => {
                    state.seat =
                        Some(registry.bind::<wl_seat::WlSeat, _, _>(name, version.min(7), qh, ()));
                }
                "wl_data_device_manager" => {
                    state.data_device_manager = Some(
                        registry.bind::<wl_data_device_manager::WlDataDeviceManager, _, _>(
                            name,
                            version.min(3),
                            qh,
                            (),
                        ),
                    );
                }
                "wl_output" => {
                    let _ =
                        registry.bind::<wl_output::WlOutput, _, _>(name, version.min(4), qh, ());
                }
                "zwp_pointer_constraints_v1" => {
                    state.pointer_constraints = Some(
                        registry.bind::<zwp_pointer_constraints_v1::ZwpPointerConstraintsV1, _, _>(
                            name,
                            1,
                            qh,
                            (),
                        ),
                    );
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for TestClient {
    fn event(
        _: &mut Self,
        wm_base: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm_base.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, u32> for TestClient {
    fn event(
        state: &mut Self,
        _: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        &tag: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            state.pending_serials.insert(tag, serial);
            if let Some(entry) = state.windows.get_mut(&tag) {
                entry.configured_count += 1;
            }
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, u32> for TestClient {
    fn event(
        state: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        &tag: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            xdg_toplevel::Event::Configure {
                width,
                height,
                states,
            } => {
                if let Some(entry) = state.windows.get_mut(&tag) {
                    if entry.last_size != Some((width, height)) {
                        entry.size_changes += 1;
                    }
                    entry.last_size = Some((width, height));
                    entry.activated = states.as_chunks::<4>().0.iter().any(|&chunk| {
                        u32::from_ne_bytes(chunk) == xdg_toplevel::State::Activated as u32
                    });
                    entry.fullscreen = states.as_chunks::<4>().0.iter().any(|&chunk| {
                        u32::from_ne_bytes(chunk) == xdg_toplevel::State::Fullscreen as u32
                    });
                }
            }
            xdg_toplevel::Event::Close => {
                if let Some(entry) = state.windows.get_mut(&tag) {
                    entry.closed = true;
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1, u32> for TestClient {
    fn event(
        state: &mut Self,
        _: &zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1,
        event: zxdg_toplevel_decoration_v1::Event,
        &tag: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zxdg_toplevel_decoration_v1::Event::Configure { mode } = event
            && let Ok(mode) = mode.into_result()
            && let Some(entry) = state.windows.get_mut(&tag)
        {
            entry.decoration_mode = Some(mode);
        }
    }
}

wayland_client::delegate_noop!(TestClient: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(TestClient: ignore wl_surface::WlSurface);
wayland_client::delegate_noop!(TestClient: ignore wl_shm::WlShm);
wayland_client::delegate_noop!(TestClient: ignore wl_shm_pool::WlShmPool);
wayland_client::delegate_noop!(TestClient: ignore wl_buffer::WlBuffer);
wayland_client::delegate_noop!(TestClient: ignore wl_seat::WlSeat);
wayland_client::delegate_noop!(TestClient: ignore wl_output::WlOutput);
wayland_client::delegate_noop!(TestClient: ignore wl_data_device_manager::WlDataDeviceManager);
wayland_client::delegate_noop!(TestClient: ignore zxdg_decoration_manager_v1::ZxdgDecorationManagerV1);
wayland_client::delegate_noop!(TestClient: zwp_pointer_constraints_v1::ZwpPointerConstraintsV1);

impl Dispatch<wl_pointer::WlPointer, ()> for TestClient {
    fn event(
        state: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_pointer::Event::Button {
            serial,
            state: WEnum::Value(wl_pointer::ButtonState::Pressed),
            ..
        } = event
        {
            state.last_button_press_serial = Some(serial);
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for TestClient {
    fn event(
        state: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Enter { surface, keys, .. } => {
                state.keyboard_focus = Some(surface.id().protocol_id());
                state.keyboard_entered_keys.push(decode_wl_key_array(&keys));
            }
            wl_keyboard::Event::Leave { .. } => {
                state.keyboard_focus = None;
            }
            wl_keyboard::Event::Key {
                key,
                state: key_state,
                ..
            } => {
                let pressed = matches!(key_state, WEnum::Value(wl_keyboard::KeyState::Pressed));
                state.key_events.push(RecordedKey {
                    key,
                    pressed,
                    focus_surface: state.keyboard_focus,
                });
            }
            _ => {}
        }
    }
}

impl Dispatch<zwp_locked_pointer_v1::ZwpLockedPointerV1, ()> for TestClient {
    fn event(
        state: &mut Self,
        _: &zwp_locked_pointer_v1::ZwpLockedPointerV1,
        event: zwp_locked_pointer_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_locked_pointer_v1::Event::Locked => {
                state.pointer_lock_active = true;
            }
            zwp_locked_pointer_v1::Event::Unlocked => {
                state.pointer_lock_active = false;
                state.pointer_lock_unlocks = state.pointer_lock_unlocks.saturating_add(1);
            }
            _ => {}
        }
    }
}

fn decode_wl_key_array(bytes: &[u8]) -> Vec<u32> {
    bytes
        .chunks_exact(4)
        .map(|chunk| {
            let raw: [u8; 4] = chunk
                .try_into()
                .expect("chunks_exact(4) yields 4-byte keycodes");
            u32::from_ne_bytes(raw)
        })
        .collect()
}

fn key_press_release_counts(events: &[RecordedKey], key: u32) -> (usize, usize) {
    let presses = events
        .iter()
        .filter(|ev| ev.key == key && ev.pressed)
        .count();
    let releases = events
        .iter()
        .filter(|ev| ev.key == key && !ev.pressed)
        .count();
    (presses, releases)
}

impl Dispatch<wl_data_device::WlDataDevice, ()> for TestClient {
    fn event(
        state: &mut Self,
        _: &wl_data_device::WlDataDevice,
        event: wl_data_device::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_device::Event::DataOffer { id } => {
                state.active_offer = Some(id);
            }
            wl_data_device::Event::Enter { serial, id, .. } => {
                state.dnd_entered = true;
                if let Some(offer) = id {
                    offer.accept(serial, Some("text/uri-list".to_owned()));
                    offer.set_actions(
                        wl_data_device_manager::DndAction::Copy
                            | wl_data_device_manager::DndAction::Move,
                        wl_data_device_manager::DndAction::Copy,
                    );
                    state.active_offer = Some(offer);
                }
            }
            wl_data_device::Event::Motion { .. } => {
                state.dnd_motion_count += 1;
            }
            wl_data_device::Event::Drop => {
                state.dnd_dropped = true;
            }
            _ => {}
        }
    }

    wayland_client::event_created_child!(TestClient, wl_data_device::WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (wl_data_offer::WlDataOffer, ()),
    ]);
}

impl Dispatch<wl_data_offer::WlDataOffer, ()> for TestClient {
    fn event(
        state: &mut Self,
        _: &wl_data_offer::WlDataOffer,
        event: wl_data_offer::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_offer::Event::Offer { mime_type } = event {
            state.dnd_offers.push(mime_type);
        }
    }
}

impl Dispatch<wl_data_source::WlDataSource, ()> for TestClient {
    fn event(
        state: &mut Self,
        _: &wl_data_source::WlDataSource,
        event: wl_data_source::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_source::Event::Send { fd, .. } => {
                if let Some(ref payload) = state.dnd_payload_to_send {
                    let mut file = File::from(fd);
                    let _ = file.write_all(payload.as_bytes());
                }
            }
            wl_data_source::Event::DndDropPerformed => {
                state.dnd_drop_performed = true;
            }
            wl_data_source::Event::DndFinished => {
                state.dnd_finished = true;
            }
            wl_data_source::Event::Cancelled => {
                state.dnd_cancelled = true;
            }
            _ => {}
        }
    }
}

#[test]
fn advertises_core_protocols_and_prunes_wlr_layer_shell() {
    let harness = TestHarness::start(Size::new(1280, 720));
    let (_conn, _queue, state) = harness.connect();

    for required in [
        "wl_compositor",
        "wl_shm",
        "xdg_wm_base",
        "zxdg_decoration_manager_v1",
        "wl_seat",
        "wl_output",
        "wl_data_device_manager",
        "zwp_relative_pointer_manager_v1",
        "zwp_pointer_constraints_v1",
    ] {
        assert!(
            state.globals.contains(required),
            "expected Wayland global `{required}` to be advertised; got {:?}",
            state.globals
        );
    }

    assert!(
        !state.globals.contains("zwlr_layer_shell_v1"),
        "wlr-layer-shell must stay pruned from kylver-de"
    );
    assert!(
        !state.globals.contains("xwayland_shell_v1"),
        "xwayland_shell_v1 must stay hidden from non-XWayland Wayland clients"
    );

    harness.handle.stop().expect("clean headless shutdown");
}

#[test]
fn tiles_two_real_xdg_toplevels_and_negotiates_ssd() {
    let harness = TestHarness::start(Size::new(1000, 600));
    let (_conn, mut queue, mut state) = harness.connect();
    let qh = queue.handle();

    // Window 1 opens -> full usable area (976x576), Activated, ServerSide decoration.
    let w1 = ManagedTestWindow::create(1, &mut state, &qh);
    pump_until(&mut queue, &mut state, Duration::from_secs(2), |s| {
        s.windows.get(&1).is_some_and(|w| {
            w.last_size == Some((976, 576))
                && w.activated
                && w.decoration_mode == Some(zxdg_toplevel_decoration_v1::Mode::ServerSide)
        })
    });
    w1.ack_and_attach(&mut state);
    queue
        .roundtrip(&mut state)
        .expect("roundtrip after w1 attach");

    // Window 2 opens -> Luau `kylver.master` split at default 0.55 ratio (531 + 435);
    // w2 focused, w1 deactivated.
    let w2 = ManagedTestWindow::create(2, &mut state, &qh);
    pump_until(&mut queue, &mut state, Duration::from_secs(2), |s| {
        let ok1 = s
            .windows
            .get(&1)
            .is_some_and(|w| w.last_size == Some((531, 576)) && !w.activated);
        let ok2 = s
            .windows
            .get(&2)
            .is_some_and(|w| w.last_size == Some((435, 576)) && w.activated);
        ok1 && ok2
    });
    w1.ack_and_attach(&mut state);
    w2.ack_and_attach(&mut state);
    queue
        .roundtrip(&mut state)
        .expect("roundtrip after w2 attach");

    // Window 2 closes -> Window 1 re-expands to 976x576 and regains Activated focus.
    w2.destroy();
    pump_until(&mut queue, &mut state, Duration::from_secs(2), |s| {
        s.windows
            .get(&1)
            .is_some_and(|w| w.last_size == Some((976, 576)) && w.activated)
    });

    w1.destroy();
    let _ = w1_cleanup_noop(&mut queue, &mut state);
    harness.handle.stop().expect("clean headless shutdown");
}

#[test]
fn luau_keybinds_resize_and_close_real_wayland_clients() {
    let harness = TestHarness::start(Size::new(1000, 600));
    let (_conn, mut queue, mut state) = harness.connect();
    let qh = queue.handle();

    let w1 = ManagedTestWindow::create(1, &mut state, &qh);
    let w2 = ManagedTestWindow::create(2, &mut state, &qh);
    pump_until(&mut queue, &mut state, Duration::from_secs(2), |s| {
        s.windows
            .get(&1)
            .is_some_and(|w| w.last_size == Some((531, 576)))
            && s.windows
                .get(&2)
                .is_some_and(|w| w.last_size == Some((435, 576)) && w.activated)
    });

    // Mod+Right via bundled `workflows/keybinds/keybinds.luau` -> ResizeFocused(+64, 0) ->
    // re-runs `layouts/master/layout.luau` -> sends updated configure (+64 on master, -64 on stack).
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+Right").expect("parse Mod+Right"))
        .expect("send Mod+Right");
    pump_until(&mut queue, &mut state, Duration::from_secs(2), |s| {
        s.windows
            .get(&1)
            .is_some_and(|w| w.last_size == Some((595, 576)))
            && s.windows
                .get(&2)
                .is_some_and(|w| w.last_size == Some((371, 576)))
    });

    // Mod+W via bundled `workflows/keybinds/keybinds.luau` -> CloseFocused ->
    // sends real `xdg_toplevel::Close` to focused Window 2.
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+W").expect("parse Mod+W"))
        .expect("send Mod+W");
    pump_until(&mut queue, &mut state, Duration::from_secs(2), |s| {
        s.windows.get(&2).is_some_and(|w| w.closed)
    });

    w2.destroy();
    w1.destroy();
    let _ = w1_cleanup_noop(&mut queue, &mut state);
    harness.handle.stop().expect("clean headless shutdown");
}

#[test]
fn chromium_protocols_xdg_popup_unconstraining_reposition_and_fullscreen() {
    let harness = TestHarness::start(Size::new(1280, 720));
    let (_conn, mut queue, mut state) = harness.connect();
    let qh = queue.handle();

    // Verify all Chromium Ozone/Wayland globals are advertised.
    for required in [
        "wp_viewporter",
        "wp_single_pixel_buffer_manager_v1",
        "wp_fractional_scale_manager_v1",
        "xdg_activation_v1",
        "zwp_primary_selection_device_manager_v1",
        "wp_cursor_shape_manager_v1",
        "wl_data_device_manager",
    ] {
        assert!(
            state.globals.contains(required),
            "expected Chromium-required Wayland global `{required}`, got: {:?}",
            state.globals
        );
    }

    let w1 = ManagedTestWindow::create(1, &mut state, &qh);
    pump_until(&mut queue, &mut state, Duration::from_secs(2), |s| {
        s.windows
            .get(&1)
            .is_some_and(|w| w.last_size == Some((1256, 696)) && w.activated)
    });
    w1.ack_and_attach(&mut state);
    queue.roundtrip(&mut state).expect("commit w1");

    // Create an xdg_popup positioned near the far right/bottom edge so unconstraining must slide
    // or flip it inside the 1280x720 output.
    let compositor = state.compositor.as_ref().expect("wl_compositor").clone();
    let wm_base = state.wm_base.as_ref().expect("xdg_wm_base").clone();
    let popup_wl = compositor.create_surface(&qh, ());
    let popup_xdg = wm_base.get_xdg_surface(&popup_wl, &qh, 100);
    let pos = wm_base.create_positioner(&qh, ());
    pos.set_size(240, 180);
    pos.set_anchor_rect(1200, 620, 10, 10);
    pos.set_anchor(xdg_positioner::Anchor::BottomRight);
    pos.set_gravity(xdg_positioner::Gravity::BottomRight);
    pos.set_constraint_adjustment(
        xdg_positioner::ConstraintAdjustment::FlipX
            | xdg_positioner::ConstraintAdjustment::FlipY
            | xdg_positioner::ConstraintAdjustment::SlideX
            | xdg_positioner::ConstraintAdjustment::SlideY,
    );
    let popup = popup_xdg.get_popup(Some(&w1.xdg_surface), &pos, &qh, 100);
    popup_wl.commit();

    pump_until(&mut queue, &mut state, Duration::from_secs(2), |s| {
        s.popups.get(&100).and_then(|p| p.last_geometry).is_some()
    });
    let (px, py, pw, ph) = state.popups[&100]
        .last_geometry
        .expect("popup configured geometry");
    assert_eq!((pw, ph), (240, 180));
    // Window sits at (12, 12); popup right edge (12 + px + 240) must not overflow 1280, and
    // bottom edge (12 + py + 180) must not overflow 720.
    assert!(
        12 + px + pw <= 1280,
        "popup x={px} w={pw} overflowed output width"
    );
    assert!(
        12 + py + ph <= 720,
        "popup y={py} h={ph} overflowed output height"
    );

    // Reposition request must send `repositioned(token)` + updated `configure`.
    let pos2 = wm_base.create_positioner(&qh, ());
    pos2.set_size(200, 140);
    pos2.set_anchor_rect(40, 40, 10, 10);
    pos2.set_anchor(xdg_positioner::Anchor::BottomLeft);
    pos2.set_gravity(xdg_positioner::Gravity::BottomRight);
    popup.reposition(&pos2, 42);
    pump_until(&mut queue, &mut state, Duration::from_secs(2), |s| {
        s.popups.get(&100).is_some_and(|p| {
            p.repositioned_tokens.contains(&42) && p.last_geometry == Some((40, 50, 200, 140))
        })
    });

    popup.destroy();
    popup_xdg.destroy();
    popup_wl.destroy();
    pos.destroy();
    pos2.destroy();

    // Fullscreen request must configure full output dimensions (1280x720) with Fullscreen state.
    w1.toplevel.set_fullscreen(None);
    pump_until(&mut queue, &mut state, Duration::from_secs(2), |s| {
        s.windows
            .get(&1)
            .is_some_and(|w| w.fullscreen && w.last_size == Some((1280, 720)))
    });
    w1.toplevel.unset_fullscreen();
    pump_until(&mut queue, &mut state, Duration::from_secs(2), |s| {
        s.windows
            .get(&1)
            .is_some_and(|w| !w.fullscreen && w.last_size == Some((1256, 696)))
    });

    w1.destroy();
    let _ = w1_cleanup_noop(&mut queue, &mut state);
    harness.handle.stop().expect("clean headless shutdown");
}

#[test]
fn drag_and_drop_transfers_file_uri_between_two_clients() {
    let harness = TestHarness::start(Size::new(1000, 600));
    let (_conn_a, mut queue_a, mut state_a) = harness.connect();
    let qh_a = queue_a.handle();
    let (_conn_b, mut queue_b, mut state_b) = harness.connect();
    let qh_b = queue_b.handle();

    // Bind wl_pointer and wl_data_device on both clients.
    state_a.pointer = Some(
        state_a
            .seat
            .as_ref()
            .expect("seat A")
            .get_pointer(&qh_a, ()),
    );
    state_a.data_device = Some(
        state_a
            .data_device_manager
            .as_ref()
            .expect("ddm A")
            .get_data_device(state_a.seat.as_ref().expect("seat A"), &qh_a, ()),
    );
    state_b.pointer = Some(
        state_b
            .seat
            .as_ref()
            .expect("seat B")
            .get_pointer(&qh_b, ()),
    );
    state_b.data_device = Some(
        state_b
            .data_device_manager
            .as_ref()
            .expect("ddm B")
            .get_data_device(state_b.seat.as_ref().expect("seat B"), &qh_b, ()),
    );

    // Map Window A (left master: x=12..543) and Window B (right stack: x=553..988).
    let win_a = ManagedTestWindow::create(1, &mut state_a, &qh_a);
    pump_until(&mut queue_a, &mut state_a, Duration::from_secs(2), |s| {
        s.windows.get(&1).is_some_and(|w| w.last_size.is_some())
    });
    win_a.ack_and_attach(&mut state_a);
    queue_a.roundtrip(&mut state_a).expect("roundtrip A");

    let win_b = ManagedTestWindow::create(2, &mut state_b, &qh_b);
    pump_until(&mut queue_b, &mut state_b, Duration::from_secs(2), |s| {
        s.windows.get(&2).is_some_and(|w| w.last_size.is_some())
    });
    win_b.ack_and_attach(&mut state_b);
    queue_b.roundtrip(&mut state_b).expect("roundtrip B");
    queue_a.roundtrip(&mut state_a).expect("roundtrip A split");

    // Press left mouse button over Window A to establish an implicit pointer grab serial.
    harness
        .handle
        .send_pointer_motion(200.0, 300.0)
        .expect("move pointer over A");
    harness
        .handle
        .send_pointer_button(0x110, true)
        .expect("press left button on A");
    pump_until(&mut queue_a, &mut state_a, Duration::from_secs(2), |s| {
        s.last_button_press_serial.is_some()
    });
    let press_serial = state_a.last_button_press_serial.expect("press serial");

    // Client A starts a file URI drag with a preview icon surface.
    let expected_uri = "file:///home/user/report.pdf\r\n";
    state_a.dnd_payload_to_send = Some(expected_uri.to_owned());
    let source = state_a
        .data_device_manager
        .as_ref()
        .expect("ddm A")
        .create_data_source(&qh_a, ());
    source.offer("text/uri-list".to_owned());
    source.set_actions(
        wl_data_device_manager::DndAction::Copy | wl_data_device_manager::DndAction::Move,
    );
    let drag_icon = state_a
        .compositor
        .as_ref()
        .expect("compositor A")
        .create_surface(&qh_a, ());
    drag_icon.commit();
    state_a.data_device.as_ref().expect("dd A").start_drag(
        Some(&source),
        &win_a.surface,
        Some(&drag_icon),
        press_serial,
    );
    queue_a
        .roundtrip(&mut state_a)
        .expect("start_drag roundtrip");

    // Drag pointer across onto Window B and move slightly inside it.
    harness
        .handle
        .send_pointer_motion(760.0, 300.0)
        .expect("drag over B");
    harness
        .handle
        .send_pointer_motion(775.0, 310.0)
        .expect("drag motion inside B");
    pump_until(&mut queue_b, &mut state_b, Duration::from_secs(2), |s| {
        s.dnd_entered
            && s.dnd_motion_count >= 1
            && s.dnd_offers.iter().any(|m| m == "text/uri-list")
    });
    // Flush B's accept + set_actions to the compositor before dropping.
    queue_b.roundtrip(&mut state_b).expect("roundtrip B accept");

    // Release button over Window B to perform the drop.
    harness
        .handle
        .send_pointer_button(0x110, false)
        .expect("release button over B");
    pump_until(&mut queue_b, &mut state_b, Duration::from_secs(2), |s| {
        s.dnd_dropped
    });

    // Client B receives the file URI payload over a Unix pipe and marks the drop finished.
    let (read_fd, write_fd) = rustix::pipe::pipe().expect("create DnD pipe");
    let offer = state_b
        .active_offer
        .clone()
        .expect("active data offer on B");
    offer.receive("text/uri-list".to_owned(), write_fd.as_fd());
    drop(write_fd);
    queue_b.roundtrip(&mut state_b).expect("flush receive on B");

    // Pump Client A so it handles `wl_data_source::send` and writes the URI to the pipe.
    pump_until(&mut queue_a, &mut state_a, Duration::from_secs(2), |s| {
        s.dnd_drop_performed
    });

    let mut received = String::new();
    File::from(read_fd)
        .read_to_string(&mut received)
        .expect("read file URI from DnD pipe");
    assert_eq!(received, expected_uri);

    offer.finish();
    queue_b.roundtrip(&mut state_b).expect("flush finish on B");
    pump_until(&mut queue_a, &mut state_a, Duration::from_secs(2), |s| {
        s.dnd_finished
    });
    assert!(!state_a.dnd_cancelled);

    drag_icon.destroy();
    source.destroy();
    win_b.destroy();
    win_a.destroy();
    let _ = w1_cleanup_noop(&mut queue_a, &mut state_a);
    let _ = w1_cleanup_noop(&mut queue_b, &mut state_b);
    harness.handle.stop().expect("clean headless shutdown");
}

#[test]
fn layout_focus_policy_hover_for_tiling_and_click_for_floating() {
    // 1. Tiling layout (`kylver.master`, focus_policy = "hover"): mouseover focuses without click.
    {
        let harness = TestHarness::start_with_layout(Size::new(1000, 600), Some("kylver.master"));
        let (_conn, mut queue, mut state) = harness.connect();
        let qh = queue.handle();

        let w1 = ManagedTestWindow::create(1, &mut state, &qh);
        pump_until(&mut queue, &mut state, Duration::from_secs(2), |s| {
            s.windows.get(&1).is_some_and(|w| w.last_size.is_some())
        });
        w1.ack_and_attach(&mut state);
        queue.roundtrip(&mut state).expect("roundtrip w1");

        let w2 = ManagedTestWindow::create(2, &mut state, &qh);
        pump_until(&mut queue, &mut state, Duration::from_secs(2), |s| {
            s.windows.get(&2).is_some_and(|w| w.last_size.is_some())
        });
        w2.ack_and_attach(&mut state);
        queue.roundtrip(&mut state).expect("roundtrip w2");
        pump_until(&mut queue, &mut state, Duration::from_secs(2), |s| {
            s.windows.get(&2).is_some_and(|w| w.activated)
        });
        // Wait briefly for the tiling split spring animation to settle so w1 occupies the left
        // half and w2 occupies the right half cleanly before probing hover coordinates.
        std::thread::sleep(Duration::from_millis(250));
        queue
            .roundtrip(&mut state)
            .expect("roundtrip tiling settle");

        // Move pointer over Window 1 (left master pane) without clicking -> Window 1 activates.
        harness
            .handle
            .send_pointer_motion(200.0, 300.0)
            .expect("hover w1");
        pump_until(&mut queue, &mut state, Duration::from_secs(2), |s| {
            s.windows.get(&1).is_some_and(|w| w.activated)
                && s.windows.get(&2).is_some_and(|w| !w.activated)
        });

        // Move pointer over Window 2 (right stack pane) without clicking -> Window 2 activates.
        harness
            .handle
            .send_pointer_motion(800.0, 300.0)
            .expect("hover w2");
        pump_until(&mut queue, &mut state, Duration::from_secs(2), |s| {
            s.windows.get(&2).is_some_and(|w| w.activated)
                && s.windows.get(&1).is_some_and(|w| !w.activated)
        });

        w2.destroy();
        w1.destroy();
        let _ = w1_cleanup_noop(&mut queue, &mut state);
        harness.handle.stop().expect("clean tiling shutdown");
    }

    // 2. Floating layout (`kylver.floating`, focus_policy = "click"): mouseover does NOT steal
    //    focus; clicking activates the window.
    {
        let harness = TestHarness::start_with_layout(Size::new(1000, 600), Some("kylver.floating"));
        let (_conn, mut queue, mut state) = harness.connect();
        let qh = queue.handle();

        let w1 = ManagedTestWindow::create(1, &mut state, &qh);
        pump_until(&mut queue, &mut state, Duration::from_secs(2), |s| {
            s.windows.get(&1).is_some_and(|w| w.last_size.is_some())
        });
        w1.ack_and_attach(&mut state);
        queue.roundtrip(&mut state).expect("roundtrip float w1");

        let w2 = ManagedTestWindow::create(2, &mut state, &qh);
        pump_until(&mut queue, &mut state, Duration::from_secs(2), |s| {
            s.windows.get(&2).is_some_and(|w| w.last_size.is_some())
        });
        w2.ack_and_attach(&mut state);
        queue.roundtrip(&mut state).expect("roundtrip w2");
        pump_until(&mut queue, &mut state, Duration::from_secs(2), |s| {
            s.windows.get(&2).is_some_and(|w| w.activated)
        });

        // Wait briefly for the floating cascade spring animation to settle so w1's top-left
        // corner `(150..186, 100..136)` is cleanly exposed beside w2 `(186.., 136..)`.
        std::thread::sleep(Duration::from_millis(250));
        queue.roundtrip(&mut state).expect("roundtrip settle");

        let w1_x = 158.0;
        let w1_y = 108.0;
        harness
            .handle
            .send_pointer_motion(w1_x, w1_y)
            .expect("hover float w1");
        std::thread::sleep(Duration::from_millis(80));
        queue.roundtrip(&mut state).expect("roundtrip after hover");
        assert!(
            state.windows[&2].activated && !state.windows[&1].activated,
            "floating layout must NOT focus on hover"
        );

        // Clicking exposed w1 MUST activate w1.
        harness
            .handle
            .send_pointer_button(0x110, true)
            .expect("click float w1");
        harness
            .handle
            .send_pointer_button(0x110, false)
            .expect("release float w1");
        pump_until(&mut queue, &mut state, Duration::from_secs(2), |s| {
            s.windows.get(&1).is_some_and(|w| w.activated)
                && s.windows.get(&2).is_some_and(|w| !w.activated)
        });

        w2.destroy();
        w1.destroy();
        let _ = w1_cleanup_noop(&mut queue, &mut state);
        harness.handle.stop().expect("clean floating shutdown");
    }
}

fn wait_for_poses(
    handle: &HeadlessHandle,
    queue: &mut EventQueue<TestClient>,
    state: &mut TestClient,
    timeout: Duration,
    mut pred: impl FnMut(&[HeadlessWindowPose]) -> bool,
) -> Vec<HeadlessWindowPose> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        queue.roundtrip(state).expect("Wayland roundtrip");
        let poses = handle.window_poses().expect("query window poses");
        if pred(&poses) {
            return poses;
        }
        std::thread::sleep(Duration::from_millis(8));
    }
    panic!("timed out waiting for expected compositor window poses");
}

fn visual_rect_of(pose: &kylver_core::WindowPose) -> (f64, f64, f64, f64) {
    let vis_w = f64::from((pose.rect.width * pose.scale).max(1.0));
    let vis_h = f64::from((pose.rect.height * pose.scale).max(1.0));
    let vis_x =
        f64::from(pose.rect.x) + (f64::from(pose.rect.width) - vis_w) * f64::from(pose.anchor.x);
    let vis_y =
        f64::from(pose.rect.y) + (f64::from(pose.rect.height) - vis_h) * f64::from(pose.anchor.y);
    (vis_x, vis_y, vis_w, vis_h)
}

#[test]
fn scroll_layout_niri_parity_zero_reflow_tabs_and_hover_guard() {
    let harness = TestHarness::start_with_layout(Size::new(1200, 720), Some("kylver.scroll"));
    let (_conn, mut queue, mut state) = harness.connect();
    let qh = queue.handle();

    // 1. Open Window 1 -> verify initial size in `kylver.scroll`.
    let w1 = ManagedTestWindow::create(1, &mut state, &qh);
    w1.toplevel.set_title("Editor".to_owned());
    w1.toplevel.set_app_id("dev.editor".to_owned());
    w1.surface.commit();
    pump_until(&mut queue, &mut state, Duration::from_secs(2), |s| {
        s.windows
            .get(&1)
            .is_some_and(|w| w.last_size.is_some() && w.activated)
    });
    w1.ack_and_attach(&mut state);
    queue.roundtrip(&mut state).expect("roundtrip w1");
    let w1_initial_size = state.windows[&1].last_size.expect("w1 initial size");
    let w1_size_changes_before = state.windows[&1].size_changes;

    // 2. Open Window 2 to the right of Window 1 -> Window 1 MUST NOT receive any size reflow!
    let w2 = ManagedTestWindow::create(2, &mut state, &qh);
    w2.toplevel.set_title("Terminal".to_owned());
    w2.toplevel.set_app_id("com.terminal".to_owned());
    w2.surface.commit();
    pump_until(&mut queue, &mut state, Duration::from_secs(2), |s| {
        s.windows
            .get(&2)
            .is_some_and(|w| w.last_size.is_some() && w.activated)
            && s.windows.get(&1).is_some_and(|w| !w.activated)
    });
    w2.ack_and_attach(&mut state);
    w1.ack_and_attach(&mut state);
    queue.roundtrip(&mut state).expect("roundtrip w2");
    assert_eq!(
        state.windows[&1].last_size,
        Some(w1_initial_size),
        "opening Window 2 in kylver.scroll must not resize Window 1"
    );
    assert_eq!(
        state.windows[&1].size_changes, w1_size_changes_before,
        "Window 1 must receive zero size reflow configures when Window 2 opens"
    );

    // 3. Open Window 3 to the right of Window 2.
    let w3 = ManagedTestWindow::create(3, &mut state, &qh);
    w3.toplevel.set_title("Browser".to_owned());
    w3.toplevel.set_app_id("org.browser".to_owned());
    w3.surface.commit();
    pump_until(&mut queue, &mut state, Duration::from_secs(2), |s| {
        s.windows
            .get(&3)
            .is_some_and(|w| w.last_size.is_some() && w.activated)
    });
    w3.ack_and_attach(&mut state);
    queue.roundtrip(&mut state).expect("roundtrip w3");

    // 4. Consume Window 3 into Window 2's column (`Mod+BracketLeft`) and toggle tabbed display
    //    (`Mod+T`): Window 3 stays active & visible with a 2-tab strip, Window 2 becomes hidden.
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+BracketLeft").expect("parse Mod+BracketLeft"))
        .expect("send Mod+BracketLeft");
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+T").expect("parse Mod+T"))
        .expect("send Mod+T");

    let _ = wait_for_poses(
        &harness.handle,
        &mut queue,
        &mut state,
        Duration::from_secs(2),
        |ps| {
            let p2 = ps.iter().find(|p| p.id == WindowId(2));
            let p3 = ps.iter().find(|p| p.id == WindowId(3));
            matches!(
                (p2, p3),
                (Some(p2), Some(p3))
                    if p2.desired.hidden
                        && p2.visual.hidden
                        && !p3.desired.hidden
                        && p3.desired.tab_strip.as_ref().is_some_and(|ts| ts.tabs.len() == 2)
            )
        },
    );
    // Allow spring positions to settle cleanly.
    std::thread::sleep(Duration::from_millis(250));
    queue.roundtrip(&mut state).expect("settle tabbed column");
    let poses = harness.handle.window_poses().expect("settled tabbed poses");
    let p3 = poses.iter().find(|p| p.id == WindowId(3)).expect("w3 pose");
    let (p3_x, p3_y, p3_w, p3_h) = visual_rect_of(&p3.visual);

    // 5. Verify `surface_under_pointer` skips the hidden inactive tab (w2) and hits active tab w3.
    harness
        .handle
        .send_pointer_motion(p3_x + p3_w * 0.5, p3_y + p3_h * 0.5)
        .expect("move pointer over tabbed column");
    queue
        .roundtrip(&mut state)
        .expect("roundtrip pointer over tab");
    assert_eq!(
        harness
            .handle
            .pointer_target_window()
            .expect("query pointer target"),
        Some(WindowId(3)),
        "surface_under_pointer must skip hidden inactive tab w2 and hit active tab w3"
    );

    // 6. Click Window 2's tab indicator segment -> switches active tab back to Window 2!
    let tab_spec = p3
        .desired
        .tab_strip
        .as_ref()
        .expect("active tab must expose tab_strip");
    let ssd = SsdEngine::default();
    let compiled_tab = ssd
        .compile_tab_indicator(
            tab_spec,
            p3_w.round().max(1.0) as u32,
            p3_h.round().max(1.0) as u32,
            &SemanticTokens::dark_default(),
            0,
        )
        .expect("compile tab indicator for hit-test");
    let w2_seg = compiled_tab
        .segments
        .iter()
        .find(|(id, _)| *id == WindowId(2))
        .expect("w2 tab segment")
        .1;
    let click_x = p3_x + f64::from(w2_seg.x + w2_seg.width * 0.5);
    let click_y = p3_y + f64::from(w2_seg.y + w2_seg.height * 0.5);
    harness
        .handle
        .send_pointer_motion(click_x, click_y)
        .expect("move pointer to w2 tab segment");
    harness
        .handle
        .send_pointer_button(0x110, true)
        .expect("click w2 tab segment");
    harness
        .handle
        .send_pointer_button(0x110, false)
        .expect("release w2 tab segment");

    pump_until(&mut queue, &mut state, Duration::from_secs(2), |s| {
        s.windows.get(&2).is_some_and(|w| w.activated)
            && s.windows.get(&3).is_some_and(|w| !w.activated)
    });
    let switched_poses = wait_for_poses(
        &harness.handle,
        &mut queue,
        &mut state,
        Duration::from_secs(2),
        |ps| {
            let p2 = ps.iter().find(|p| p.id == WindowId(2));
            let p3 = ps.iter().find(|p| p.id == WindowId(3));
            matches!(
                (p2, p3),
                (Some(p2), Some(p3)) if !p2.desired.hidden && p3.desired.hidden
            )
        },
    );
    assert!(
        switched_poses
            .iter()
            .find(|p| p.id == WindowId(2))
            .is_some_and(|p| !p.desired.hidden)
    );

    // 7. Verify `hover_focusable = false` guard on a peeking edge column:
    //    Widen column 2 (`Mod+R` cycles 1/2 -> 2/3) so column 1 (w1) peeks partially on the left
    //    edge (`x < 0`, `right > 50`) with `hover_focusable == false`.
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+R").expect("parse Mod+R"))
        .expect("send Mod+R to widen col 2");
    let hover_poses = wait_for_poses(
        &harness.handle,
        &mut queue,
        &mut state,
        Duration::from_secs(2),
        |ps| {
            ps.iter().find(|p| p.id == WindowId(1)).is_some_and(|p1| {
                !p1.desired.hover_focusable
                    && p1.desired.rect.x < 0.0
                    && (p1.desired.rect.x + p1.desired.rect.width) > 40.0
            })
        },
    );
    std::thread::sleep(Duration::from_millis(250));
    queue.roundtrip(&mut state).expect("settle widened column");
    let settled_poses = harness.handle.window_poses().expect("settled hover poses");
    let p1 = settled_poses
        .iter()
        .find(|p| p.id == WindowId(1))
        .expect("w1 pose");
    assert!(!p1.desired.hover_focusable);
    let (p1_x, p1_y, p1_w, p1_h) = visual_rect_of(&p1.visual);
    let peek_x = ((p1_x + p1_w) * 0.5).clamp(16.0, (p1_x + p1_w - 8.0).max(16.0));
    let peek_y = p1_y + p1_h * 0.5;
    let _ = hover_poses;

    // Hover over the peeking left column (w1) without clicking -> focus MUST stay on w2!
    harness
        .handle
        .send_pointer_motion(peek_x, peek_y)
        .expect("hover peeking w1");
    std::thread::sleep(Duration::from_millis(120));
    queue
        .roundtrip(&mut state)
        .expect("roundtrip after peeking hover");
    assert!(
        state.windows[&2].activated && !state.windows[&1].activated,
        "hovering a peeking edge column with hover_focusable=false must NOT steal focus or oscillate camera"
    );

    // Explicitly clicking the peeking edge column DOES focus it.
    harness
        .handle
        .send_pointer_button(0x110, true)
        .expect("click peeking w1");
    harness
        .handle
        .send_pointer_button(0x110, false)
        .expect("release peeking w1");
    pump_until(&mut queue, &mut state, Duration::from_secs(2), |s| {
        s.windows.get(&1).is_some_and(|w| w.activated)
            && s.windows.get(&2).is_some_and(|w| !w.activated)
    });

    w3.destroy();
    w2.destroy();
    w1.destroy();
    let _ = w1_cleanup_noop(&mut queue, &mut state);
    harness.handle.stop().expect("clean scroll test shutdown");
}

#[test]
fn overview_mod_o_zero_reflow_keyboard_click_label_and_escape_cancel() {
    const KEY_ESC: u32 = 1;
    const KEY_W: u32 = 17;
    const KEY_ENTER: u32 = 28;
    const KEY_A: u32 = 30;
    const KEY_LEFT: u32 = 105;
    const KEY_RIGHT: u32 = 106;

    let harness = TestHarness::start_with_layout(Size::new(1280, 720), Some("kylver.scroll"));
    let (_conn, mut queue, mut state) = harness.connect();
    let qh = queue.handle();

    let w1 = ManagedTestWindow::create(1, &mut state, &qh);
    w1.toplevel.set_title("Alpha Editor".to_owned());
    w1.toplevel.set_app_id("dev.alpha".to_owned());
    w1.surface.commit();
    pump_until(&mut queue, &mut state, Duration::from_secs(2), |s| {
        s.windows.get(&1).is_some_and(|w| w.last_size.is_some())
    });
    w1.ack_and_attach(&mut state);

    let w2 = ManagedTestWindow::create(2, &mut state, &qh);
    w2.toplevel.set_title("Beta Term".to_owned());
    w2.toplevel.set_app_id("com.beta".to_owned());
    w2.surface.commit();
    pump_until(&mut queue, &mut state, Duration::from_secs(2), |s| {
        s.windows.get(&2).is_some_and(|w| w.last_size.is_some())
    });
    w2.ack_and_attach(&mut state);

    let w3 = ManagedTestWindow::create(3, &mut state, &qh);
    w3.toplevel.set_title("Gamma Docs".to_owned());
    w3.toplevel.set_app_id("org.gamma".to_owned());
    w3.surface.commit();
    pump_until(&mut queue, &mut state, Duration::from_secs(2), |s| {
        s.windows
            .get(&3)
            .is_some_and(|w| w.last_size.is_some() && w.activated)
    });
    w3.ack_and_attach(&mut state);
    queue.roundtrip(&mut state).expect("roundtrip 3 windows");

    // Put w3 into w2's column and switch to tabbed display so w2 is hidden (`hidden == true`).
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+BracketLeft").expect("parse Mod+BracketLeft"))
        .expect("consume w3 into w2 col");
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+T").expect("parse Mod+T"))
        .expect("tab col 2");
    let _ = wait_for_poses(
        &harness.handle,
        &mut queue,
        &mut state,
        Duration::from_secs(2),
        |ps| {
            ps.iter()
                .find(|p| p.id == WindowId(2))
                .is_some_and(|p| p.desired.hidden)
                && ps
                    .iter()
                    .find(|p| p.id == WindowId(3))
                    .is_some_and(|p| !p.desired.hidden)
        },
    );
    w1.ack_and_attach(&mut state);
    w2.ack_and_attach(&mut state);
    w3.ack_and_attach(&mut state);
    queue.roundtrip(&mut state).expect("flush before overview");

    // Snapshot configure counts right before entering overview to enforce ZERO reflow configures!
    let cfg_before = (
        state.windows[&1].configured_count,
        state.windows[&2].configured_count,
        state.windows[&3].configured_count,
    );

    // 1. Trigger `Mod+O` -> enter overview!
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+O").expect("parse Mod+O"))
        .expect("toggle overview on");

    let ov_poses = wait_for_poses(
        &harness.handle,
        &mut queue,
        &mut state,
        Duration::from_secs(2),
        |ps| {
            ps.len() == 3
                && ps
                    .iter()
                    .all(|p| !p.desired.hidden && !p.visual.hidden && p.desired.scale < 0.9)
        },
    );
    assert_eq!(ov_poses.len(), 3);

    // Wait for zoom springs to settle so visual scale < 1.0 and bounds match cards cleanly.
    std::thread::sleep(Duration::from_millis(280));
    queue
        .roundtrip(&mut state)
        .expect("roundtrip overview settle");

    let snap = harness
        .handle
        .compositor_snapshot()
        .expect("snapshot in overview");
    let ov = snap.overview.expect("overview snapshot must be active");
    assert!(ov.active);
    assert_eq!(ov.window_ids.len(), 3);
    let orig_sel = ov.selected_window_id.expect("selected window in overview");
    assert_eq!(orig_sel, 3);

    // Verify metadata sync + scaled visual bounds in window_summaries().
    let w1_summary = snap.windows.iter().find(|w| w.id == 1).expect("w1 summary");
    assert_eq!(w1_summary.title, "Alpha Editor");
    assert_eq!(w1_summary.app_id, "dev.alpha");
    let w1_orig_w = state.windows[&1].last_size.expect("w1 size").0;
    assert!(
        w1_summary.geometry[2] < w1_orig_w,
        "window_summaries() must report scaled visual width ({}) < unscaled width ({})",
        w1_summary.geometry[2],
        w1_orig_w
    );

    // Verify ALL 3 windows (including hidden tab w2!) are visible with visual.scale < 1.0 and
    // ZERO xdg_toplevel::configure events were sent!
    let settled_ov_poses = harness
        .handle
        .window_poses()
        .expect("settled overview poses");
    for p in &settled_ov_poses {
        assert!(!p.desired.hidden && !p.visual.hidden);
        assert!(
            p.visual.scale < 0.95 && p.visual.scale > 0.25,
            "overview visual scale for {:?} must be zoomed out, got {}",
            p.id,
            p.visual.scale
        );
    }
    assert_eq!(
        (
            state.windows[&1].configured_count,
            state.windows[&2].configured_count,
            state.windows[&3].configured_count,
        ),
        cfg_before,
        "entering overview MUST send zero xdg_toplevel::configure reflow events"
    );

    // 2. Real XKB keyboard navigation (`Right` / `Left` / stray `a` / `Escape` cancel).
    harness
        .handle
        .send_key(KEY_RIGHT, true)
        .expect("press Right");
    harness
        .handle
        .send_key(KEY_RIGHT, false)
        .expect("release Right");
    std::thread::sleep(Duration::from_millis(30));
    let after_right = harness
        .handle
        .compositor_snapshot()
        .expect("snap after Right")
        .overview
        .expect("still in overview")
        .selected_window_id;
    assert_ne!(after_right, Some(orig_sel), "Right must advance selection");

    harness.handle.send_key(KEY_LEFT, true).expect("press Left");
    harness
        .handle
        .send_key(KEY_LEFT, false)
        .expect("release Left");
    std::thread::sleep(Duration::from_millis(30));
    let after_left = harness
        .handle
        .compositor_snapshot()
        .expect("snap after Left")
        .overview
        .expect("still in overview")
        .selected_window_id;
    assert_eq!(
        after_left,
        Some(orig_sel),
        "Left must move selection back to original card"
    );

    // Move selection away again, type letter 'a' into live overview filter (must not leak to
    // clients), then verify two-stage Escape: first clears filter while staying in overview,
    // second cancels overview and restores original focus.
    harness
        .handle
        .send_key(KEY_RIGHT, true)
        .expect("press Right 2");
    harness
        .handle
        .send_key(KEY_RIGHT, false)
        .expect("release Right 2");
    harness.handle.send_key(KEY_A, true).expect("type a");
    harness.handle.send_key(KEY_A, false).expect("release a");
    std::thread::sleep(Duration::from_millis(30));
    let after_type = harness
        .handle
        .compositor_snapshot()
        .expect("snap after typing filter char")
        .overview
        .expect("typing filter char keeps overview open");
    assert_eq!(
        after_type.filter_query, "a",
        "printable letter in overview must append to live filter_query"
    );

    harness
        .handle
        .send_key(KEY_ESC, true)
        .expect("press Escape 1 to clear filter");
    harness
        .handle
        .send_key(KEY_ESC, false)
        .expect("release Escape 1");
    std::thread::sleep(Duration::from_millis(30));
    let after_esc_clear = harness
        .handle
        .compositor_snapshot()
        .expect("snap after first Escape")
        .overview
        .expect("first Escape with active filter must stay in overview");
    assert!(
        after_esc_clear.filter_query.is_empty(),
        "first Escape must clear overview filter_query"
    );

    harness
        .handle
        .send_key(KEY_ESC, true)
        .expect("press Escape 2 to cancel overview");
    harness
        .handle
        .send_key(KEY_ESC, false)
        .expect("release Escape 2");
    std::thread::sleep(Duration::from_millis(40));
    queue.roundtrip(&mut state).expect("roundtrip after Escape");
    let after_esc = harness
        .handle
        .compositor_snapshot()
        .expect("snap after Escape");
    assert!(
        after_esc.overview.is_none(),
        "second Escape with empty filter must exit overview mode"
    );
    assert_eq!(
        after_esc.focused_window_id,
        Some(3),
        "Escape cancel must restore original focused window (w3)"
    );

    // 3. Re-enter `Mod+O`, select hidden tab `w2`, and press `Enter` -> exits overview, unhides
    //    and focuses `w2`!
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+O").expect("parse Mod+O"))
        .expect("re-enter overview");
    std::thread::sleep(Duration::from_millis(40));
    for _ in 0..4 {
        let cur_sel = harness
            .handle
            .compositor_snapshot()
            .expect("snap seeking w2")
            .overview
            .expect("overview open")
            .selected_window_id;
        if cur_sel == Some(2) {
            break;
        }
        harness
            .handle
            .send_key(KEY_RIGHT, true)
            .expect("step Right");
        harness
            .handle
            .send_key(KEY_RIGHT, false)
            .expect("release Right");
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(
        harness
            .handle
            .compositor_snapshot()
            .expect("snap selected w2")
            .overview
            .expect("overview open")
            .selected_window_id,
        Some(2),
        "must be able to select formerly-hidden tab w2 in overview"
    );
    harness
        .handle
        .send_key(KEY_ENTER, true)
        .expect("press Enter to confirm w2");
    harness
        .handle
        .send_key(KEY_ENTER, false)
        .expect("release Enter");

    pump_until(&mut queue, &mut state, Duration::from_secs(2), |s| {
        s.windows.get(&2).is_some_and(|w| w.activated)
    });
    let after_confirm_poses = wait_for_poses(
        &harness.handle,
        &mut queue,
        &mut state,
        Duration::from_secs(2),
        |ps| {
            ps.iter()
                .find(|p| p.id == WindowId(2))
                .is_some_and(|p| !p.desired.hidden)
                && ps
                    .iter()
                    .find(|p| p.id == WindowId(3))
                    .is_some_and(|p| p.desired.hidden)
        },
    );
    assert!(
        after_confirm_poses
            .iter()
            .find(|p| p.id == WindowId(2))
            .is_some_and(|p| !p.desired.hidden)
    );
    assert!(
        harness
            .handle
            .compositor_snapshot()
            .expect("snap after Enter")
            .overview
            .is_none()
    );

    // 4. Re-enter `Mod+O`, click directly on Window 1's label pill underneath its card!
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+O").expect("parse Mod+O"))
        .expect("re-enter overview for label click");
    std::thread::sleep(Duration::from_millis(280));
    queue
        .roundtrip(&mut state)
        .expect("settle overview for label click");
    let label_poses = harness
        .handle
        .window_poses()
        .expect("poses for label click");
    let w1_pose = label_poses
        .iter()
        .find(|p| p.id == WindowId(1))
        .expect("w1 overview pose");
    let (w1_x, w1_y, w1_w, w1_h) = visual_rect_of(&w1_pose.visual);
    let label_click_x = w1_x + w1_w * 0.5;
    let label_click_y =
        w1_y + w1_h + f64::from(DEFAULT_OVERVIEW_LABEL_GAP) + f64::from(DEFAULT_LABEL_HEIGHT) * 0.5;
    assert!(
        label_click_y > w1_y + w1_h + 10.0,
        "label click must land strictly underneath the card rect"
    );

    harness
        .handle
        .send_pointer_motion(label_click_x, label_click_y)
        .expect("hover w1 label pill");
    harness
        .handle
        .send_pointer_button(0x110, true)
        .expect("click w1 label pill");
    harness
        .handle
        .send_pointer_button(0x110, false)
        .expect("release w1 label pill");

    pump_until(&mut queue, &mut state, Duration::from_secs(2), |s| {
        s.windows.get(&1).is_some_and(|w| w.activated)
    });
    assert!(
        harness
            .handle
            .compositor_snapshot()
            .expect("snap after label click")
            .overview
            .is_none(),
        "clicking w1's label pill must exit overview and focus w1"
    );

    // 5. Re-enter `Mod+O`, press `Mod+W` -> sends `xdg_toplevel::close` to selected window (w1)!
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+O").expect("parse Mod+O"))
        .expect("re-enter overview for close");
    std::thread::sleep(Duration::from_millis(40));
    assert_eq!(
        harness
            .handle
            .compositor_snapshot()
            .expect("snap before Mod+W close")
            .overview
            .expect("overview active")
            .selected_window_id,
        Some(1)
    );
    const KEY_LEFTMETA: u32 = 125;
    harness
        .handle
        .send_key(KEY_LEFTMETA, true)
        .expect("press Meta in overview");
    harness
        .handle
        .send_key(KEY_W, true)
        .expect("press Mod+W in overview");
    harness
        .handle
        .send_key(KEY_W, false)
        .expect("release Mod+W in overview");
    harness
        .handle
        .send_key(KEY_LEFTMETA, false)
        .expect("release Meta in overview");
    pump_until(&mut queue, &mut state, Duration::from_secs(2), |s| {
        s.windows.get(&1).is_some_and(|w| w.closed)
    });

    w3.destroy();
    w2.destroy();
    w1.destroy();
    let _ = w1_cleanup_noop(&mut queue, &mut state);
    harness.handle.stop().expect("clean overview test shutdown");
}

#[test]
fn headless_wayland_roundtrips_wake_immediately_without_poll_timeout() {
    let harness = TestHarness::start(Size::new(1000, 600));
    let (_conn, mut queue, mut state) = harness.connect();
    let qh = queue.handle();

    let w1 = ManagedTestWindow::create(1, &mut state, &qh);
    pump_until(&mut queue, &mut state, Duration::from_secs(2), |s| {
        s.windows
            .get(&1)
            .is_some_and(|w| w.last_size.is_some() && w.activated)
    });
    w1.ack_and_attach(&mut state);
    queue
        .roundtrip(&mut state)
        .expect("roundtrip after w1 attach");

    // Without `display.backend().poll_fd()` registered in `calloop`, each roundtrip sits unread
    // until the 4 ms `event_loop.dispatch` timeout expires (~80 ms for 20 sequential roundtrips).
    // With `poll_fd` registered, 20 roundtrips typically complete in < 2 ms; 30 ms leaves ample
    // CI headroom while reliably catching any regression back to timer-driven polling.
    const ROUNDTRIPS: usize = 20;
    let start = Instant::now();
    for _ in 0..ROUNDTRIPS {
        queue
            .roundtrip(&mut state)
            .expect("sequential Wayland roundtrip");
    }
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_millis(30),
        "{ROUNDTRIPS} sequential Wayland roundtrips took {elapsed:?} (expected < 30ms; \
         without Wayland poll_fd registration each roundtrip stalls on the 4ms dispatch timeout)"
    );

    w1.destroy();
    let _ = w1_cleanup_noop(&mut queue, &mut state);
    harness.handle.stop().expect("clean headless shutdown");
}

impl Dispatch<xdg_positioner::XdgPositioner, ()> for TestClient {
    fn event(
        _: &mut Self,
        _: &xdg_positioner::XdgPositioner,
        _: xdg_positioner::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<xdg_popup::XdgPopup, u32> for TestClient {
    fn event(
        state: &mut Self,
        _: &xdg_popup::XdgPopup,
        event: xdg_popup::Event,
        &tag: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let entry = state.popups.entry(tag).or_default();
        match event {
            xdg_popup::Event::Configure {
                x,
                y,
                width,
                height,
            } => {
                entry.last_geometry = Some((x, y, width, height));
            }
            xdg_popup::Event::Repositioned { token } => {
                entry.repositioned_tokens.push(token);
            }
            xdg_popup::Event::PopupDone => {
                entry.dismissed = true;
            }
            _ => {}
        }
    }
}

const KEY_TAB: u32 = 15;
const KEY_RIGHT: u32 = 106;
const KEY_LEFTMETA: u32 = 125;
const BTN_LEFT: u32 = 0x110;

fn point_in_rect(x: f64, y: f64, rect: (f64, f64, f64, f64)) -> bool {
    let (rx, ry, rw, rh) = rect;
    x >= rx && y >= ry && x < rx + rw && y < ry + rh
}

fn rects_overlap(a: (f64, f64, f64, f64), b: (f64, f64, f64, f64)) -> bool {
    let (ax, ay, aw, ah) = a;
    let (bx, by, bw, bh) = b;
    ax < bx + bw && ax + aw > bx && ay < by + bh && ay + ah > by
}

fn pose_rect(pose: &HeadlessWindowPose) -> (f64, f64, f64, f64) {
    visual_rect_of(&pose.visual)
}

fn pose_settled(pose: &HeadlessWindowPose) -> bool {
    let desired = &pose.desired.rect;
    let visual = &pose.visual.rect;
    (f64::from(desired.x) - f64::from(visual.x)).abs() < 1.5
        && (f64::from(desired.y) - f64::from(visual.y)).abs() < 1.5
        && (f64::from(desired.width) - f64::from(visual.width)).abs() < 1.5
        && (f64::from(desired.height) - f64::from(visual.height)).abs() < 1.5
        && (f64::from(pose.visual.scale) - 1.0).abs() < 0.05
        && !pose.visual.hidden
}

fn exposed_point_on_a(a: (f64, f64, f64, f64), b: (f64, f64, f64, f64)) -> (f64, f64) {
    let (ax, ay, aw, ah) = a;
    let candidates = [
        (ax + 24.0, ay + ah * 0.55),
        (ax + aw * 0.12, ay + ah * 0.72),
        (ax + 36.0, ay + ah * 0.35),
        (ax + aw * 0.08, ay + 64.0),
    ];
    for (x, y) in candidates {
        if point_in_rect(x, y, a) && !point_in_rect(x, y, b) {
            return (x, y);
        }
    }
    panic!("tiled window A has no point outside floating window B; A={a:?} B={b:?}");
}

/// niri-wm/niri#28 (fixed upstream in niri-wm/niri#58).
///
/// A bound chord's press is intercepted, but Smithay 0.7 still forwards a
/// `FilterResult::Forward` release. The focused client must not observe a
/// `wl_keyboard.key` RELEASED for a key it never saw pressed.
#[test]
fn repro_niri_28_bound_key_release_without_press() {
    let harness = TestHarness::start(Size::new(1000, 600));
    let (_conn, mut queue, mut state) = harness.connect();
    let qh = queue.handle();

    let window = ManagedTestWindow::create(1, &mut state, &qh);
    pump_until(&mut queue, &mut state, Duration::from_secs(2), |s| {
        s.windows
            .get(&1)
            .is_some_and(|w| w.last_size.is_some() && w.activated)
    });
    window.ack_and_attach(&mut state);
    queue.roundtrip(&mut state).expect("roundtrip after map");

    let _keyboard = state.seat.as_ref().expect("wl_seat").get_keyboard(&qh, ());
    pump_until(&mut queue, &mut state, Duration::from_secs(2), |s| {
        s.keyboard_focus.is_some()
    });
    state.key_events.clear();

    // Mod+Right is bound to ResizeFocused and does not move keyboard focus.
    harness
        .handle
        .send_key(KEY_LEFTMETA, true)
        .expect("press Super");
    harness
        .handle
        .send_key(KEY_RIGHT, true)
        .expect("press Right");
    harness
        .handle
        .send_key(KEY_RIGHT, false)
        .expect("release Right");
    harness
        .handle
        .send_key(KEY_LEFTMETA, false)
        .expect("release Super");

    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        queue.roundtrip(&mut state).expect("roundtrip keys");
        let (_meta_presses, meta_releases) =
            key_press_release_counts(&state.key_events, KEY_LEFTMETA);
        let (_right_presses, right_releases) =
            key_press_release_counts(&state.key_events, KEY_RIGHT);
        if meta_releases > 0 || right_releases > 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }

    let (meta_presses, _meta_releases) = key_press_release_counts(&state.key_events, KEY_LEFTMETA);
    let (right_presses, right_releases) = key_press_release_counts(&state.key_events, KEY_RIGHT);
    assert!(
        meta_presses >= 1,
        "precondition: focused client must receive unbound Super press so key delivery is live; events={:?}",
        state.key_events
    );
    assert_eq!(
        right_presses, 0,
        "precondition: Mod+Right press must be intercepted by the keybind filter; events={:?}",
        state.key_events
    );
    assert_eq!(
        right_releases, 0,
        "niri#28: client received wl_keyboard.key RELEASED for KEY_RIGHT ({KEY_RIGHT}) which it never saw pressed. events={:?}",
        state.key_events
    );
    assert!(
        state.windows.get(&1).is_some_and(|w| w.activated),
        "Mod+Right must not move keyboard focus"
    );

    window.destroy();
    let _ = w1_cleanup_noop(&mut queue, &mut state);
    harness.handle.stop().expect("clean headless shutdown");
}

/// niri-wm/niri#28, focus-changing bind: the release must not be delivered to the
/// client that gains focus and never saw the press.
#[test]
fn repro_niri_28_bound_key_release_after_focus_change() {
    let harness = TestHarness::start(Size::new(1000, 600));
    let (_conn_a, mut queue_a, mut state_a) = harness.connect();
    let qh_a = queue_a.handle();
    let (_conn_b, mut queue_b, mut state_b) = harness.connect();
    let qh_b = queue_b.handle();

    let win_a = ManagedTestWindow::create(1, &mut state_a, &qh_a);
    pump_until(&mut queue_a, &mut state_a, Duration::from_secs(2), |s| {
        s.windows.get(&1).is_some_and(|w| w.last_size.is_some())
    });
    win_a.ack_and_attach(&mut state_a);
    queue_a.roundtrip(&mut state_a).expect("roundtrip window A");

    let win_b = ManagedTestWindow::create(1, &mut state_b, &qh_b);
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        queue_a
            .roundtrip(&mut state_a)
            .expect("roundtrip A while mapping B");
        queue_b
            .roundtrip(&mut state_b)
            .expect("roundtrip B while mapping B");
        let a_ready = state_a
            .windows
            .get(&1)
            .is_some_and(|w| w.last_size.is_some());
        let b_ready = state_b
            .windows
            .get(&1)
            .is_some_and(|w| w.last_size.is_some() && w.activated);
        if a_ready && b_ready {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    win_a.ack_and_attach(&mut state_a);
    win_b.ack_and_attach(&mut state_b);
    queue_a.roundtrip(&mut state_a).expect("ack A");
    queue_b.roundtrip(&mut state_b).expect("ack B");
    assert!(
        state_b.windows.get(&1).is_some_and(|w| w.activated),
        "precondition: client B's window must start keyboard-focused"
    );
    assert!(
        !state_a.windows.get(&1).is_some_and(|w| w.activated),
        "precondition: client A must not start keyboard-focused"
    );

    let _keyboard_a = state_a
        .seat
        .as_ref()
        .expect("seat A")
        .get_keyboard(&qh_a, ());
    let _keyboard_b = state_b
        .seat
        .as_ref()
        .expect("seat B")
        .get_keyboard(&qh_b, ());
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        queue_a.roundtrip(&mut state_a).expect("keyboard A");
        queue_b.roundtrip(&mut state_b).expect("keyboard B");
        if state_b.keyboard_focus.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        state_b.keyboard_focus.is_some(),
        "precondition: client B must receive wl_keyboard.enter before the chord. enters={:?}",
        state_b.keyboard_entered_keys
    );
    state_a.key_events.clear();
    state_b.key_events.clear();

    // Mod+Tab is bound to FocusNext and moves keyboard focus from B to A.
    harness
        .handle
        .send_key(KEY_LEFTMETA, true)
        .expect("press Super");
    harness.handle.send_key(KEY_TAB, true).expect("press Tab");
    harness
        .handle
        .send_key(KEY_TAB, false)
        .expect("release Tab");
    harness
        .handle
        .send_key(KEY_LEFTMETA, false)
        .expect("release Super");

    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        queue_a.roundtrip(&mut state_a).expect("roundtrip A keys");
        queue_b.roundtrip(&mut state_b).expect("roundtrip B keys");
        let focused = harness
            .handle
            .compositor_snapshot()
            .expect("snapshot")
            .focused_window_id;
        let chord_finished = state_a
            .key_events
            .iter()
            .chain(state_b.key_events.iter())
            .any(|ev| ev.key == KEY_LEFTMETA && !ev.pressed)
            || state_a
                .key_events
                .iter()
                .chain(state_b.key_events.iter())
                .any(|ev| ev.key == KEY_TAB && !ev.pressed);
        if focused == Some(1) && chord_finished {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }

    let focused = harness
        .handle
        .compositor_snapshot()
        .expect("snapshot after Mod+Tab")
        .focused_window_id;
    assert_eq!(
        focused,
        Some(1),
        "precondition: Mod+Tab must move keyboard focus onto client A's window. A activated={:?} B activated={:?}",
        state_a.windows.get(&1).map(|w| w.activated),
        state_b.windows.get(&1).map(|w| w.activated)
    );

    let (tab_press_a, tab_release_a) = key_press_release_counts(&state_a.key_events, KEY_TAB);
    let (tab_press_b, tab_release_b) = key_press_release_counts(&state_b.key_events, KEY_TAB);
    let (meta_press_b, _) = key_press_release_counts(&state_b.key_events, KEY_LEFTMETA);
    assert!(
        meta_press_b >= 1
            || state_a
                .keyboard_entered_keys
                .iter()
                .flatten()
                .any(|k| *k == KEY_LEFTMETA),
        "precondition: Super must be forwarded before the bind consumes Tab. A events={:?} B events={:?} A enters={:?}",
        state_a.key_events,
        state_b.key_events,
        state_a.keyboard_entered_keys
    );
    assert_eq!(
        tab_press_a + tab_press_b,
        0,
        "precondition: Tab press must be intercepted. A events={:?} B events={:?}",
        state_a.key_events,
        state_b.key_events
    );
    assert_eq!(
        (tab_release_a, tab_release_b),
        (0, 0),
        "niri#28: a client received wl_keyboard.key RELEASED for KEY_TAB ({KEY_TAB}) which it never saw pressed after Mod+Tab moved focus. A events={:?} A enters={:?} B events={:?} B enters={:?}",
        state_a.key_events,
        state_a.keyboard_entered_keys,
        state_b.key_events,
        state_b.keyboard_entered_keys
    );

    win_b.destroy();
    win_a.destroy();
    let _ = w1_cleanup_noop(&mut queue_a, &mut state_a);
    let _ = w1_cleanup_noop(&mut queue_b, &mut state_b);
    harness.handle.stop().expect("clean headless shutdown");
}

/// niri-wm/niri#3729: `cursor_position_hint` moves `pointer_location` without pointer
/// motion, and the next click runs click-to-focus via `window_at_visual` without
/// checking `is_pointer_locked`. Keyboard focus must stay on the locked tiled window
/// and the lock must stay active.
#[test]
fn repro_niri_3729_cursor_position_hint_breaks_pointer_lock_on_click() {
    let harness = TestHarness::start_with_layout(Size::new(1000, 600), Some("kylver.master"));
    let (_conn, mut queue, mut state) = harness.connect();
    let qh = queue.handle();

    let win_a = ManagedTestWindow::create(1, &mut state, &qh);
    pump_until(&mut queue, &mut state, Duration::from_secs(2), |s| {
        s.windows.get(&1).is_some_and(|w| w.last_size.is_some())
    });
    win_a.ack_and_attach(&mut state);
    queue.roundtrip(&mut state).expect("roundtrip window A");

    let win_b = ManagedTestWindow::create(2, &mut state, &qh);
    pump_until(&mut queue, &mut state, Duration::from_secs(2), |s| {
        s.windows.get(&1).is_some_and(|w| w.last_size.is_some())
            && s.windows
                .get(&2)
                .is_some_and(|w| w.last_size.is_some() && w.activated)
    });
    win_a.ack_and_attach(&mut state);
    win_b.ack_and_attach(&mut state);
    queue.roundtrip(&mut state).expect("roundtrip both windows");

    let _ = wait_for_poses(
        &harness.handle,
        &mut queue,
        &mut state,
        Duration::from_secs(2),
        |poses| poses.len() == 2 && poses.iter().all(pose_settled),
    );

    // Float the focused window (B) so it overlaps the remaining tiled window (A).
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+V").expect("parse Mod+V"))
        .expect("toggle floating");
    pump_until(&mut queue, &mut state, Duration::from_secs(2), |s| {
        let a = s.windows.get(&1).and_then(|w| w.last_size);
        let b = s.windows.get(&2).and_then(|w| w.last_size);
        matches!((a, b), (Some((aw, _)), Some((bw, _))) if aw > bw)
    });
    win_a.ack_and_attach(&mut state);
    win_b.ack_and_attach(&mut state);
    queue.roundtrip(&mut state).expect("ack floating configure");

    let poses = wait_for_poses(
        &harness.handle,
        &mut queue,
        &mut state,
        Duration::from_secs(2),
        |poses| {
            poses.len() == 2
                && poses.iter().all(pose_settled)
                && poses.iter().any(|p| p.id == WindowId(1))
                && poses.iter().any(|p| p.id == WindowId(2))
        },
    );
    let pose_a = poses
        .iter()
        .find(|p| p.id == WindowId(1))
        .expect("tiled window A")
        .clone();
    let pose_b = poses
        .iter()
        .find(|p| p.id == WindowId(2))
        .expect("floating window B")
        .clone();
    let rect_a = pose_rect(&pose_a);
    let rect_b = pose_rect(&pose_b);
    assert!(
        rects_overlap(rect_a, rect_b),
        "precondition: floating B must overlap tiled A. A={rect_a:?} B={rect_b:?}"
    );
    assert!(
        pose_b.desired.z_index > pose_a.desired.z_index,
        "precondition: floating B must stack above tiled A (z {} vs {})",
        pose_b.desired.z_index,
        pose_a.desired.z_index
    );

    let (px, py) = exposed_point_on_a(rect_a, rect_b);
    harness
        .handle
        .send_pointer_motion(px, py)
        .expect("move pointer onto tiled A");
    pump_until(&mut queue, &mut state, Duration::from_secs(2), |s| {
        s.windows.get(&1).is_some_and(|w| w.activated)
            && s.windows.get(&2).is_some_and(|w| !w.activated)
    });
    let pointer_window = harness
        .handle
        .pointer_target_window()
        .expect("pointer target");
    assert_eq!(
        pointer_window,
        Some(WindowId(1)),
        "precondition: pointer focus must be on tiled window A before lock_pointer. target={pointer_window:?} at ({px}, {py})"
    );

    let pointer = state.seat.as_ref().expect("wl_seat").get_pointer(&qh, ());
    let constraints = state
        .pointer_constraints
        .as_ref()
        .expect("zwp_pointer_constraints_v1")
        .clone();
    let locked = constraints.lock_pointer(
        &win_a.surface,
        &pointer,
        None,
        zwp_pointer_constraints_v1::Lifetime::Persistent,
        &qh,
        (),
    );
    pump_until(&mut queue, &mut state, Duration::from_secs(2), |s| {
        s.pointer_lock_active
    });
    assert!(
        harness
            .handle
            .pointer_state()
            .expect("pointer state")
            .locked,
        "precondition: compositor lock must be active before the hint"
    );

    // Probe the compositor's surface origin, then aim the hint at the center of B.
    locked.set_cursor_position_hint(0.0, 0.0);
    win_a.surface.commit();
    queue
        .roundtrip(&mut state)
        .expect("commit cursor position hint origin");
    let origin = harness.handle.pointer_state().expect("hint origin");
    assert!(
        origin.locked,
        "cursor_position_hint must not drop the pointer lock"
    );
    let (bx, by, bw, bh) = rect_b;
    let target_x = bx + bw * 0.5;
    let target_y = by + bh * 0.5;
    locked.set_cursor_position_hint(target_x - origin.x, target_y - origin.y);
    win_a.surface.commit();
    queue
        .roundtrip(&mut state)
        .expect("commit cursor position hint over B");
    let hinted = harness.handle.pointer_state().expect("hinted pointer");
    assert!(
        point_in_rect(hinted.x, hinted.y, rect_b),
        "precondition: cursor_position_hint must move pointer_location inside floating B without a motion event. pointer=({}, {}), origin=({}, {}), B={rect_b:?}",
        hinted.x,
        hinted.y,
        origin.x,
        origin.y
    );
    assert!(
        hinted.locked && state.pointer_lock_active && state.pointer_lock_unlocks == 0,
        "precondition: lock must still be active after the hint. state={hinted:?} unlocks={}",
        state.pointer_lock_unlocks
    );

    harness
        .handle
        .send_pointer_button(BTN_LEFT, true)
        .expect("click at hinted position");
    let deadline = Instant::now() + Duration::from_millis(400);
    while Instant::now() < deadline {
        queue.roundtrip(&mut state).expect("roundtrip after click");
        std::thread::sleep(Duration::from_millis(5));
    }

    let after = harness.handle.pointer_state().expect("pointer after click");
    let focused = harness
        .handle
        .compositor_snapshot()
        .expect("snapshot after click")
        .focused_window_id;
    assert_eq!(
        focused,
        Some(1),
        "niri#3729: BTN_LEFT press after cursor_position_hint over floating B moved keyboard focus to {focused:?}; A activated={:?} B activated={:?} pointer=({}, {}) locked={}",
        state.windows.get(&1).map(|w| w.activated),
        state.windows.get(&2).map(|w| w.activated),
        after.x,
        after.y,
        after.locked
    );
    assert!(
        state.windows.get(&1).is_some_and(|w| w.activated)
            && state.windows.get(&2).is_some_and(|w| !w.activated),
        "niri#3729: xdg_toplevel activation followed the click onto floating B"
    );
    assert!(
        after.locked && state.pointer_lock_active && state.pointer_lock_unlocks == 0,
        "niri#3729: pointer lock dropped on click (unlocks={}, client_active={}, compositor_locked={})",
        state.pointer_lock_unlocks,
        state.pointer_lock_active,
        after.locked
    );

    locked.destroy();
    win_b.destroy();
    win_a.destroy();
    let _ = w1_cleanup_noop(&mut queue, &mut state);
    harness.handle.stop().expect("clean headless shutdown");
}

fn w1_cleanup_noop(
    queue: &mut EventQueue<TestClient>,
    state: &mut TestClient,
) -> Result<(), String> {
    let _ = queue.roundtrip(state);
    Ok(())
}
