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

use kylver_compositor::{BackendKind, CompositorConfig, HeadlessHandle, spawn_headless};
use kylver_core::{KeyChord, Size};
use rustix::fs::MemfdFlags;
use tempfile::TempDir;
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, WEnum,
    protocol::{
        wl_buffer, wl_compositor, wl_data_device, wl_data_device_manager, wl_data_offer,
        wl_data_source, wl_output, wl_pointer, wl_registry, wl_seat, wl_shm, wl_shm_pool,
        wl_surface,
    },
};
use wayland_protocols::xdg::{
    decoration::zv1::client::{zxdg_decoration_manager_v1, zxdg_toplevel_decoration_v1},
    shell::client::{xdg_popup, xdg_positioner, xdg_surface, xdg_toplevel, xdg_wm_base},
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

fn w1_cleanup_noop(
    queue: &mut EventQueue<TestClient>,
    state: &mut TestClient,
) -> Result<(), String> {
    let _ = queue.roundtrip(state);
    Ok(())
}
