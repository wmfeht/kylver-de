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
use kylver_core::{DEFAULT_OVERVIEW_LABEL_GAP, KeyChord, OutputId, Size, WindowId};
use kylver_protocol::ipc::OutputSummary;
use kylver_ssd::{DEFAULT_LABEL_HEIGHT, SsdEngine};
use kylver_tokens::SemanticTokens;
use rustix::fs::MemfdFlags;
use tempfile::TempDir;
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum,
    backend::ObjectId,
    protocol::{
        wl_buffer, wl_compositor, wl_data_device, wl_data_device_manager, wl_data_offer,
        wl_data_source, wl_keyboard, wl_output, wl_pointer, wl_region, wl_registry, wl_seat,
        wl_shm, wl_shm_pool, wl_subcompositor, wl_subsurface, wl_surface,
    },
};
use wayland_protocols::{
    wp::{
        fractional_scale::v1::client::{wp_fractional_scale_manager_v1, wp_fractional_scale_v1},
        pointer_constraints::zv1::client::{
            zwp_confined_pointer_v1, zwp_locked_pointer_v1, zwp_pointer_constraints_v1,
        },
        primary_selection::zv1::client::{
            zwp_primary_selection_device_manager_v1, zwp_primary_selection_device_v1,
            zwp_primary_selection_offer_v1, zwp_primary_selection_source_v1,
        },
    },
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

#[derive(Default)]
struct TestClient {
    globals: HashSet<String>,
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    decoration_manager: Option<zxdg_decoration_manager_v1::ZxdgDecorationManagerV1>,
    seat: Option<wl_seat::WlSeat>,
    data_device_manager: Option<wl_data_device_manager::WlDataDeviceManager>,
    pointer_constraints: Option<zwp_pointer_constraints_v1::ZwpPointerConstraintsV1>,
    pointer: Option<wl_pointer::WlPointer>,
    pointer_buttons: Vec<(u32, wl_pointer::ButtonState)>,
    pointer_axis_events: Vec<(wl_pointer::Axis, f64)>,
    last_pointer_enter_serial: Option<u32>,
    pointer_locked: bool,
    pointer_unlock_count: usize,
    pointer_confined: bool,
    pointer_unconfine_count: usize,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    keyboard_entered: bool,
    last_keyboard_enter_serial: Option<u32>,
    keyboard_enter_keys: Vec<Vec<u32>>,
    keyboard_events: Vec<(u32, wl_keyboard::KeyState)>,
    keyboard_modifiers: Vec<(u32, u32, u32, u32)>,
    data_device: Option<wl_data_device::WlDataDevice>,
    clipboard_selection_events: Vec<bool>,
    clipboard_selection_offer: Option<wl_data_offer::WlDataOffer>,
    primary_selection_manager:
        Option<zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1>,
    primary_selection_device: Option<zwp_primary_selection_device_v1::ZwpPrimarySelectionDeviceV1>,
    primary_selection_events: Vec<bool>,
    primary_selection_offer: Option<zwp_primary_selection_offer_v1::ZwpPrimarySelectionOfferV1>,
    primary_selection_mimes: Vec<String>,
    last_button_press_serial: Option<u32>,
    pointer_motion_count: usize,
    pointer_entered_surface: Option<ObjectId>,
    pointer_enter_count: usize,
    pointer_leave_count: usize,
    last_pointer_local: Option<(f64, f64)>,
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
                "zwp_pointer_constraints_v1" => {
                    state.pointer_constraints = Some(
                        registry.bind::<zwp_pointer_constraints_v1::ZwpPointerConstraintsV1, _, _>(
                            name,
                            version.min(1),
                            qh,
                            (),
                        ),
                    );
                }
                "zwp_primary_selection_device_manager_v1" => {
                    state.primary_selection_manager = Some(
                        registry.bind::<zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1, _, _>(
                            name,
                            version.min(1),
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
wayland_client::delegate_noop!(TestClient: ignore wl_region::WlRegion);
wayland_client::delegate_noop!(TestClient: ignore wl_surface::WlSurface);
wayland_client::delegate_noop!(TestClient: ignore wl_shm::WlShm);
wayland_client::delegate_noop!(TestClient: ignore wl_shm_pool::WlShmPool);
wayland_client::delegate_noop!(TestClient: ignore wl_buffer::WlBuffer);
wayland_client::delegate_noop!(TestClient: ignore wl_seat::WlSeat);
wayland_client::delegate_noop!(TestClient: ignore wl_output::WlOutput);
wayland_client::delegate_noop!(TestClient: ignore wl_data_device_manager::WlDataDeviceManager);
wayland_client::delegate_noop!(TestClient: ignore zxdg_decoration_manager_v1::ZxdgDecorationManagerV1);
wayland_client::delegate_noop!(TestClient: ignore zwp_pointer_constraints_v1::ZwpPointerConstraintsV1);
wayland_client::delegate_noop!(TestClient: ignore zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1);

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
                state.pointer_locked = true;
            }
            zwp_locked_pointer_v1::Event::Unlocked => {
                state.pointer_locked = false;
                state.pointer_unlock_count += 1;
            }
            _ => {}
        }
    }
}

impl Dispatch<zwp_confined_pointer_v1::ZwpConfinedPointerV1, ()> for TestClient {
    fn event(
        state: &mut Self,
        _: &zwp_confined_pointer_v1::ZwpConfinedPointerV1,
        event: zwp_confined_pointer_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_confined_pointer_v1::Event::Confined => {
                state.pointer_confined = true;
            }
            zwp_confined_pointer_v1::Event::Unconfined => {
                state.pointer_confined = false;
                state.pointer_unconfine_count += 1;
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for TestClient {
    fn event(
        state: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter {
                serial,
                surface,
                surface_x,
                surface_y,
            } => {
                state.last_pointer_enter_serial = Some(serial);
                state.pointer_entered_surface = Some(surface.id());
                state.pointer_enter_count += 1;
                state.last_pointer_local = Some((surface_x, surface_y));
            }
            wl_pointer::Event::Leave { .. } => {
                state.pointer_entered_surface = None;
                state.pointer_leave_count += 1;
            }
            wl_pointer::Event::Button {
                serial,
                button,
                state: WEnum::Value(btn_state),
                ..
            } => {
                state.pointer_buttons.push((button, btn_state));
                if btn_state == wl_pointer::ButtonState::Pressed {
                    state.last_button_press_serial = Some(serial);
                }
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                state.pointer_motion_count += 1;
                state.last_pointer_local = Some((surface_x, surface_y));
            }
            wl_pointer::Event::Axis {
                axis: WEnum::Value(axis),
                value,
                ..
            } => {
                state.pointer_axis_events.push((axis, value));
            }
            _ => {}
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
            wl_keyboard::Event::Enter { serial, keys, .. } => {
                state.keyboard_entered = true;
                state.last_keyboard_enter_serial = Some(serial);
                let parsed: Vec<u32> = keys
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .copied()
                    .map(u32::from_ne_bytes)
                    .collect();
                state.keyboard_enter_keys.push(parsed);
            }
            wl_keyboard::Event::Leave { .. } => {
                state.keyboard_entered = false;
            }
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(key_state),
                ..
            } => {
                state.keyboard_events.push((key, key_state));
            }
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                state
                    .keyboard_modifiers
                    .push((mods_depressed, mods_latched, mods_locked, group));
            }
            _ => {}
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
            wl_data_device::Event::Selection { id } => {
                state.clipboard_selection_events.push(id.is_some());
                state.clipboard_selection_offer = id;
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

impl Dispatch<zwp_primary_selection_device_v1::ZwpPrimarySelectionDeviceV1, ()> for TestClient {
    fn event(
        state: &mut Self,
        _: &zwp_primary_selection_device_v1::ZwpPrimarySelectionDeviceV1,
        event: zwp_primary_selection_device_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_primary_selection_device_v1::Event::DataOffer { .. } => {}
            zwp_primary_selection_device_v1::Event::Selection { id } => {
                state.primary_selection_events.push(id.is_some());
                state.primary_selection_offer = id;
            }
            _ => {}
        }
    }

    wayland_client::event_created_child!(
        TestClient,
        zwp_primary_selection_device_v1::ZwpPrimarySelectionDeviceV1,
        [
            zwp_primary_selection_device_v1::EVT_DATA_OFFER_OPCODE => (
                zwp_primary_selection_offer_v1::ZwpPrimarySelectionOfferV1,
                ()
            ),
        ]
    );
}

impl Dispatch<zwp_primary_selection_offer_v1::ZwpPrimarySelectionOfferV1, ()> for TestClient {
    fn event(
        state: &mut Self,
        _: &zwp_primary_selection_offer_v1::ZwpPrimarySelectionOfferV1,
        event: zwp_primary_selection_offer_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_primary_selection_offer_v1::Event::Offer { mime_type } = event {
            state.primary_selection_mimes.push(mime_type);
        }
    }
}

impl Dispatch<zwp_primary_selection_source_v1::ZwpPrimarySelectionSourceV1, ()> for TestClient {
    fn event(
        state: &mut Self,
        _: &zwp_primary_selection_source_v1::ZwpPrimarySelectionSourceV1,
        event: zwp_primary_selection_source_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_primary_selection_source_v1::Event::Send { fd, .. } => {
                if let Some(ref payload) = state.dnd_payload_to_send {
                    let mut file = File::from(fd);
                    let _ = file.write_all(payload.as_bytes());
                }
            }
            zwp_primary_selection_source_v1::Event::Cancelled => {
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

        // Wait briefly for the floating window spring animation to settle and resolve an exposed
        // coordinate inside w1's visual rect (since floating windows now re-frame to their
        // committed buffer size per issue #138).
        std::thread::sleep(Duration::from_millis(250));
        queue.roundtrip(&mut state).expect("roundtrip settle");
        let poses = harness.handle.window_poses().expect("query floating poses");
        let w1_rect = poses
            .iter()
            .min_by_key(|p| p.id.0)
            .expect("w1 pose")
            .visual
            .rect;
        let w1_x = f64::from(w1_rect.x + (w1_rect.width * 0.5).min(8.0));
        let w1_y = f64::from(w1_rect.y + (w1_rect.height * 0.5).min(8.0));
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

    // 2. Real XKB keyboard navigation (`Left` / `Right` with clamped ends / stray `a` / `Escape`).
    // Window 3 is the last card in the row, so `Left` steps backward and `Right` steps back to it.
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
    assert_ne!(after_left, Some(orig_sel), "Left must step selection back");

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
    assert_eq!(
        after_right,
        Some(orig_sel),
        "Right must move selection back to original card"
    );

    // Move selection away again, type letter 'a' into live overview filter (must not leak to
    // clients), then verify two-stage Escape: first clears filter while staying in overview,
    // second cancels overview and restores original focus.
    harness
        .handle
        .send_key(KEY_LEFT, true)
        .expect("press Left 2");
    harness
        .handle
        .send_key(KEY_LEFT, false)
        .expect("release Left 2");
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
        harness.handle.send_key(KEY_LEFT, true).expect("step Left");
        harness
            .handle
            .send_key(KEY_LEFT, false)
            .expect("release Left");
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

fn w1_cleanup_noop(
    queue: &mut EventQueue<TestClient>,
    state: &mut TestClient,
) -> Result<(), String> {
    let _ = queue.roundtrip(state);
    Ok(())
}

#[derive(Default)]
struct FractionalScaleTestClient {
    compositor_version_cap: u32,
    compositor: Option<wl_compositor::WlCompositor>,
    subcompositor: Option<wl_subcompositor::WlSubcompositor>,
    shm: Option<wl_shm::WlShm>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    fractional_scale_manager: Option<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1>,
    outputs: Vec<wl_output::WlOutput>,
    output_names: HashMap<ObjectId, String>,
    entered_outputs: Vec<String>,
    left_outputs: Vec<String>,
    preferred_scales: Vec<u32>,
    preferred_buffer_scales: Vec<i32>,
    preferred_buffer_transforms: Vec<wl_output::Transform>,
    subsurface_entered_outputs: Vec<String>,
    subsurface_left_outputs: Vec<String>,
    subsurface_preferred_scales: Vec<u32>,
    subsurface_preferred_buffer_scales: Vec<i32>,
    pending_configure_serial: Option<u32>,
}

impl FractionalScaleTestClient {
    fn connect(handle: &HeadlessHandle) -> (Connection, EventQueue<Self>, Self) {
        Self::connect_with_compositor_version(handle, 6)
    }

    fn connect_with_compositor_version(
        handle: &HeadlessHandle,
        compositor_version_cap: u32,
    ) -> (Connection, EventQueue<Self>, Self) {
        let stream =
            UnixStream::connect(handle.socket_path()).expect("connect fractional scale client");
        let conn = Connection::from_socket(stream).expect("create Wayland connection");
        let mut queue = conn.new_event_queue::<Self>();
        let qh = queue.handle();
        let _reg = conn.display().get_registry(&qh, ());
        let mut state = Self {
            compositor_version_cap,
            ..Self::default()
        };
        queue.roundtrip(&mut state).expect("registry roundtrip 1");
        queue.roundtrip(&mut state).expect("registry roundtrip 2");
        (conn, queue, state)
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for FractionalScaleTestClient {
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
            match interface.as_str() {
                "wl_compositor" => {
                    let cap = state.compositor_version_cap.max(1);
                    state.compositor = Some(registry.bind::<wl_compositor::WlCompositor, _, _>(
                        name,
                        version.min(cap),
                        qh,
                        (),
                    ));
                }
                "wl_subcompositor" => {
                    state.subcompositor =
                        Some(registry.bind::<wl_subcompositor::WlSubcompositor, _, _>(
                            name,
                            version.min(1),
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
                "wp_fractional_scale_manager_v1" => {
                    state.fractional_scale_manager = Some(
                        registry.bind::<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1, _, _>(
                            name,
                            version.min(1),
                            qh,
                            (),
                        ),
                    );
                }
                "wl_output" => {
                    let out =
                        registry.bind::<wl_output::WlOutput, _, _>(name, version.min(4), qh, ());
                    state.outputs.push(out);
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_output::WlOutput, ()> for FractionalScaleTestClient {
    fn event(
        state: &mut Self,
        output: &wl_output::WlOutput,
        event: wl_output::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = event {
            state.output_names.insert(output.id(), name);
        }
    }
}

impl Dispatch<wl_surface::WlSurface, ()> for FractionalScaleTestClient {
    fn event(
        state: &mut Self,
        _: &wl_surface::WlSurface,
        event: wl_surface::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_surface::Event::Enter { output } => {
                let name = state
                    .output_names
                    .get(&output.id())
                    .cloned()
                    .unwrap_or_else(|| format!("{:?}", output.id()));
                state.entered_outputs.push(name);
            }
            wl_surface::Event::Leave { output } => {
                let name = state
                    .output_names
                    .get(&output.id())
                    .cloned()
                    .unwrap_or_else(|| format!("{:?}", output.id()));
                state.left_outputs.push(name);
            }
            wl_surface::Event::PreferredBufferScale { factor } => {
                state.preferred_buffer_scales.push(factor);
            }
            wl_surface::Event::PreferredBufferTransform {
                transform: WEnum::Value(t),
            } => {
                state.preferred_buffer_transforms.push(t);
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_surface::WlSurface, u32> for FractionalScaleTestClient {
    fn event(
        state: &mut Self,
        _: &wl_surface::WlSurface,
        event: wl_surface::Event,
        &_tag: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_surface::Event::Enter { output } => {
                let name = state
                    .output_names
                    .get(&output.id())
                    .cloned()
                    .unwrap_or_else(|| format!("{:?}", output.id()));
                state.subsurface_entered_outputs.push(name);
            }
            wl_surface::Event::Leave { output } => {
                let name = state
                    .output_names
                    .get(&output.id())
                    .cloned()
                    .unwrap_or_else(|| format!("{:?}", output.id()));
                state.subsurface_left_outputs.push(name);
            }
            wl_surface::Event::PreferredBufferScale { factor } => {
                state.subsurface_preferred_buffer_scales.push(factor);
            }
            _ => {}
        }
    }
}

impl Dispatch<wp_fractional_scale_v1::WpFractionalScaleV1, ()> for FractionalScaleTestClient {
    fn event(
        state: &mut Self,
        _: &wp_fractional_scale_v1::WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            state.preferred_scales.push(scale);
        }
    }
}

impl Dispatch<wp_fractional_scale_v1::WpFractionalScaleV1, u32> for FractionalScaleTestClient {
    fn event(
        state: &mut Self,
        _: &wp_fractional_scale_v1::WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        &_tag: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            state.subsurface_preferred_scales.push(scale);
        }
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for FractionalScaleTestClient {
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

impl Dispatch<xdg_surface::XdgSurface, ()> for FractionalScaleTestClient {
    fn event(
        state: &mut Self,
        _: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            state.pending_configure_serial = Some(serial);
        }
    }
}

wayland_client::delegate_noop!(FractionalScaleTestClient: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(FractionalScaleTestClient: ignore wl_subcompositor::WlSubcompositor);
wayland_client::delegate_noop!(FractionalScaleTestClient: ignore wl_subsurface::WlSubsurface);
wayland_client::delegate_noop!(FractionalScaleTestClient: ignore wl_shm::WlShm);
wayland_client::delegate_noop!(FractionalScaleTestClient: ignore wl_shm_pool::WlShmPool);
wayland_client::delegate_noop!(FractionalScaleTestClient: ignore wl_buffer::WlBuffer);
wayland_client::delegate_noop!(FractionalScaleTestClient: ignore xdg_toplevel::XdgToplevel);
wayland_client::delegate_noop!(FractionalScaleTestClient: ignore wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1);

fn pump_fractional_until(
    queue: &mut EventQueue<FractionalScaleTestClient>,
    state: &mut FractionalScaleTestClient,
    timeout: Duration,
    mut predicate: impl FnMut(&FractionalScaleTestClient) -> bool,
) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        queue.roundtrip(state).expect("fractional scale roundtrip");
        if predicate(state) {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!(
        "timed out waiting for fractional scale event: scales={:?}, buffer_scales={:?}, \
         transforms={:?}, entered={:?}, left={:?}",
        state.preferred_scales,
        state.preferred_buffer_scales,
        state.preferred_buffer_transforms,
        state.entered_outputs,
        state.left_outputs,
    );
}

#[test]
fn fractional_scale_sends_150_immediately_on_1_25x_output_and_live_updates_to_240() {
    let harness = TestHarness::start(Size::new(1920, 1080));

    // Configure primary output to 1.25x (scale_120 = 150) before client binds/maps surface.
    harness
        .handle
        .reconfigure_output(
            OutputId(1),
            OutputSummary {
                name: "kylver-0".to_owned(),
                width: 1920,
                height: 1080,
                refresh_mhz: 60_000,
                scale_120: 150,
                transform: 0,
                x: 0,
                y: 0,
                enabled: true,
                ..OutputSummary::default()
            },
        )
        .expect("reconfigure kylver-0 to 1.25x");

    let (_conn, mut queue, mut client) = FractionalScaleTestClient::connect(&harness.handle);
    let qh = queue.handle();
    let compositor = client.compositor.clone().expect("wl_compositor");
    let wm_base = client.wm_base.clone().expect("xdg_wm_base");
    let fs_mgr = client
        .fractional_scale_manager
        .clone()
        .expect("wp_fractional_scale_manager_v1");

    // (a) Client binding wp_fractional_scale_manager_v1 receives preferred_scale(150) immediately.
    let surface = compositor.create_surface(&qh, ());
    let fractional = fs_mgr.get_fractional_scale(&surface, &qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg_surface.get_toplevel(&qh, ());
    surface.commit();

    pump_fractional_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        c.preferred_scales.last() == Some(&150)
            && c.preferred_buffer_scales.last() == Some(&2)
            && c.entered_outputs.iter().any(|n| n == "kylver-0")
    });

    // (b) Reconfigure output to 1.0x (120) then 2.0x (240) + Rotate90 without recreating surface:
    //     pushes preferred_scale(120) + preferred_buffer_scale(1), then preferred_scale(240) +
    //     preferred_buffer_scale(2) + preferred_buffer_transform(_90).
    harness
        .handle
        .reconfigure_output(
            OutputId(1),
            OutputSummary {
                name: "kylver-0".to_owned(),
                width: 1920,
                height: 1080,
                refresh_mhz: 60_000,
                scale_120: 120,
                transform: 0,
                x: 0,
                y: 0,
                enabled: true,
                ..OutputSummary::default()
            },
        )
        .expect("reconfigure kylver-0 to 1.0x");
    pump_fractional_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        c.preferred_scales.last() == Some(&120) && c.preferred_buffer_scales.last() == Some(&1)
    });

    harness
        .handle
        .reconfigure_output(
            OutputId(1),
            OutputSummary {
                name: "kylver-0".to_owned(),
                width: 1920,
                height: 1080,
                refresh_mhz: 60_000,
                scale_120: 240,
                transform: 1,
                x: 0,
                y: 0,
                enabled: true,
                ..OutputSummary::default()
            },
        )
        .expect("reconfigure kylver-0 to 2.0x rotated 90");
    pump_fractional_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        c.preferred_scales.last() == Some(&240)
            && c.preferred_buffer_scales.last() == Some(&2)
            && c.preferred_buffer_transforms.last() == Some(&wl_output::Transform::_90)
    });

    fractional.destroy();
    toplevel.destroy();
    xdg_surface.destroy();
    surface.destroy();
    let _ = queue.roundtrip(&mut client);
    harness
        .handle
        .stop()
        .expect("clean fractional scale shutdown");
}

#[test]
fn moving_window_from_1x_output_to_1_5x_output_sends_leave_enter_and_preferred_scale_180() {
    let harness = TestHarness::start_with_layout(Size::new(1280, 720), Some("kylver.floating"));

    // Add second output DP-2 to the right of kylver-0 at 1.5x (1920x1080 -> logical 1280x720).
    let out2_id = harness
        .handle
        .add_virtual_output(OutputSummary {
            name: "DP-2".to_owned(),
            width: 1920,
            height: 1080,
            refresh_mhz: 120_000,
            scale_120: 180,
            transform: 0,
            x: 1280,
            y: 0,
            enabled: true,
            ..OutputSummary::default()
        })
        .expect("add DP-2 at 1.5x");
    assert_eq!(out2_id, OutputId(2));

    let (_conn, mut queue, mut client) = FractionalScaleTestClient::connect(&harness.handle);
    let qh = queue.handle();
    let compositor = client.compositor.clone().expect("wl_compositor");
    let shm = client.shm.clone().expect("wl_shm");
    let wm_base = client.wm_base.clone().expect("xdg_wm_base");
    let fs_mgr = client
        .fractional_scale_manager
        .clone()
        .expect("wp_fractional_scale_manager_v1");

    let surface = compositor.create_surface(&qh, ());
    let fractional = fs_mgr.get_fractional_scale(&surface, &qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg_surface.get_toplevel(&qh, ());

    let fd =
        rustix::fs::memfd_create("kylver-fs-move-buf", MemfdFlags::CLOEXEC).expect("create memfd");
    let mut memfd = File::from(fd);
    let stride = 4 * 4;
    memfd
        .write_all(&vec![0xff_u8; (stride * 4) as usize])
        .expect("write shm bytes");
    let pool = shm.create_pool(memfd.as_fd(), stride * 4, &qh, ());
    let buffer = pool.create_buffer(0, 4, 4, stride, wl_shm::Format::Argb8888, &qh, ());

    surface.commit();
    pump_fractional_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        c.pending_configure_serial.is_some()
            && c.preferred_scales.last() == Some(&120)
            && c.entered_outputs.iter().any(|n| n == "kylver-0")
    });
    if let Some(serial) = client.pending_configure_serial.take() {
        xdg_surface.ack_configure(serial);
        surface.attach(Some(&buffer), 0, 0);
        surface.commit();
        queue.roundtrip(&mut client).expect("roundtrip attach");
    }

    // Wait for the open fade-in animation to make the window hit-testable (`opacity > 0.5`),
    // then Mod+LeftClick drag it completely onto DP-2.
    let pose = {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let poses = harness.handle.window_poses().expect("query window poses");
            if let Some(p) = poses.into_iter().next()
                && p.visual.opacity > 0.5
            {
                break p;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for floating window fade-in opacity > 0.5"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let start_x = f64::from(pose.visual.rect.x + pose.visual.rect.width * 0.5);
    let start_y = f64::from(pose.visual.rect.y + pose.visual.rect.height * 0.5);
    let target_x = start_x + 1280.0;

    const KEY_LEFTMETA: u32 = 125;
    const BTN_LEFT: u32 = 0x110;
    harness
        .handle
        .send_pointer_motion(start_x, start_y)
        .expect("move pointer onto window");
    harness
        .handle
        .send_key(KEY_LEFTMETA, true)
        .expect("press Mod");
    harness
        .handle
        .send_pointer_button(BTN_LEFT, true)
        .expect("begin Mod+LeftClick move");
    harness
        .handle
        .send_pointer_motion(target_x, start_y)
        .expect("drag window onto DP-2");
    harness
        .handle
        .send_pointer_button(BTN_LEFT, false)
        .expect("end Mod+LeftClick move");
    harness
        .handle
        .send_key(KEY_LEFTMETA, false)
        .expect("release Mod");

    let snap_after = harness
        .handle
        .compositor_snapshot()
        .expect("snap after drag");
    let poses_after = harness.handle.window_poses().expect("poses after drag");
    assert_eq!(
        snap_after.active_workspace, 2,
        "dragging window onto DP-2 must migrate it to workspace 2 (poses_before={pose:?}, poses_after={poses_after:?}, snap_after={snap_after:?})"
    );

    pump_fractional_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        c.left_outputs.iter().any(|n| n == "kylver-0")
            && c.entered_outputs.iter().any(|n| n == "DP-2")
            && c.preferred_scales.last() == Some(&180)
            && c.preferred_buffer_scales.last() == Some(&2)
    });

    fractional.destroy();
    toplevel.destroy();
    xdg_surface.destroy();
    buffer.destroy();
    surface.destroy();
    let _ = queue.roundtrip(&mut client);
    harness
        .handle
        .stop()
        .expect("clean cross-output move shutdown");
}

#[test]
fn fractional_scale_v5_compositor_client_receives_no_v6_surface_events_without_error() {
    let harness = TestHarness::start(Size::new(1920, 1080));

    harness
        .handle
        .reconfigure_output(
            OutputId(1),
            OutputSummary {
                name: "kylver-0".to_owned(),
                width: 1920,
                height: 1080,
                refresh_mhz: 60_000,
                scale_120: 180,
                transform: 0,
                x: 0,
                y: 0,
                enabled: true,
                ..OutputSummary::default()
            },
        )
        .expect("reconfigure kylver-0 to 1.5x");

    let (_conn, mut queue, mut client) =
        FractionalScaleTestClient::connect_with_compositor_version(&harness.handle, 5);
    let qh = queue.handle();
    let compositor = client.compositor.clone().expect("wl_compositor v5");
    assert_eq!(compositor.version(), 5);
    let wm_base = client.wm_base.clone().expect("xdg_wm_base");
    let fs_mgr = client
        .fractional_scale_manager
        .clone()
        .expect("wp_fractional_scale_manager_v1");

    let surface = compositor.create_surface(&qh, ());
    assert_eq!(surface.version(), 5);
    let fractional = fs_mgr.get_fractional_scale(&surface, &qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg_surface.get_toplevel(&qh, ());
    surface.commit();

    pump_fractional_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        c.preferred_scales.last() == Some(&180) && c.entered_outputs.iter().any(|n| n == "kylver-0")
    });
    assert!(
        client.preferred_buffer_scales.is_empty(),
        "wl_surface v5 must never receive v6 preferred_buffer_scale"
    );
    assert!(
        client.preferred_buffer_transforms.is_empty(),
        "wl_surface v5 must never receive v6 preferred_buffer_transform"
    );

    // Live reconfigure both scale and transform on v5 client: must push preferred_scale(240)
    // cleanly without any protocol error or v6 surface events.
    harness
        .handle
        .reconfigure_output(
            OutputId(1),
            OutputSummary {
                name: "kylver-0".to_owned(),
                width: 1920,
                height: 1080,
                refresh_mhz: 60_000,
                scale_120: 240,
                transform: 1,
                x: 0,
                y: 0,
                enabled: true,
                ..OutputSummary::default()
            },
        )
        .expect("reconfigure kylver-0 to 2.0x rotated 90");
    pump_fractional_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        c.preferred_scales.last() == Some(&240)
    });
    assert!(client.preferred_buffer_scales.is_empty());
    assert!(client.preferred_buffer_transforms.is_empty());

    fractional.destroy();
    toplevel.destroy();
    xdg_surface.destroy();
    surface.destroy();
    queue
        .roundtrip(&mut client)
        .expect("v5 client remains connected without protocol error");
    harness.handle.stop().expect("clean v5 client shutdown");
}

#[test]
fn subsurface_inherits_enter_leave_scale_and_remove_output_prunes_and_resyncs_scale() {
    let harness = TestHarness::start_with_layout(Size::new(1280, 720), Some("kylver.floating"));

    // Add second output DP-2 at 1.5x to the right of kylver-0 (1.0x).
    let out2_id = harness
        .handle
        .add_virtual_output(OutputSummary {
            name: "DP-2".to_owned(),
            width: 1920,
            height: 1080,
            refresh_mhz: 120_000,
            scale_120: 180,
            transform: 0,
            x: 1280,
            y: 0,
            enabled: true,
            ..OutputSummary::default()
        })
        .expect("add DP-2 at 1.5x");
    assert_eq!(out2_id, OutputId(2));

    let (_conn, mut queue, mut client) = FractionalScaleTestClient::connect(&harness.handle);
    let qh = queue.handle();
    let compositor = client.compositor.clone().expect("wl_compositor");
    let subcompositor = client.subcompositor.clone().expect("wl_subcompositor");
    let shm = client.shm.clone().expect("wl_shm");
    let wm_base = client.wm_base.clone().expect("xdg_wm_base");
    let fs_mgr = client
        .fractional_scale_manager
        .clone()
        .expect("wp_fractional_scale_manager_v1");

    let parent_surface = compositor.create_surface(&qh, ());
    let parent_fractional = fs_mgr.get_fractional_scale(&parent_surface, &qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&parent_surface, &qh, ());
    let toplevel = xdg_surface.get_toplevel(&qh, ());

    // Attach a child subsurface with its own wp_fractional_scale_v1 tracker (tag = 1).
    let child_surface = compositor.create_surface(&qh, 1_u32);
    let child_fractional = fs_mgr.get_fractional_scale(&child_surface, &qh, 1_u32);
    let subsurface = subcompositor.get_subsurface(&child_surface, &parent_surface, &qh, ());

    let fd = rustix::fs::memfd_create("kylver-fs-subsurf-buf", MemfdFlags::CLOEXEC).expect("memfd");
    let mut memfd = File::from(fd);
    let stride = 4 * 4;
    memfd
        .write_all(&vec![0xff_u8; (stride * 4) as usize])
        .expect("write shm bytes");
    let pool = shm.create_pool(memfd.as_fd(), stride * 4, &qh, ());
    let buffer = pool.create_buffer(0, 4, 4, stride, wl_shm::Format::Argb8888, &qh, ());

    child_surface.attach(Some(&buffer), 0, 0);
    child_surface.commit();
    parent_surface.commit();

    pump_fractional_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        c.pending_configure_serial.is_some()
            && c.preferred_scales.last() == Some(&120)
            && c.entered_outputs.iter().any(|n| n == "kylver-0")
            && c.subsurface_preferred_scales.last() == Some(&120)
            && c.subsurface_entered_outputs.iter().any(|n| n == "kylver-0")
    });
    if let Some(serial) = client.pending_configure_serial.take() {
        xdg_surface.ack_configure(serial);
        parent_surface.attach(Some(&buffer), 0, 0);
        parent_surface.commit();
        queue.roundtrip(&mut client).expect("roundtrip attach");
    }

    // Wait for fade-in opacity > 0.5, then Mod+LeftClick drag parent window onto DP-2 (1.5x).
    let pose = {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let poses = harness.handle.window_poses().expect("query window poses");
            if let Some(p) = poses.into_iter().next()
                && p.visual.opacity > 0.5
            {
                break p;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for floating window fade-in"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let start_x = f64::from(pose.visual.rect.x + pose.visual.rect.width * 0.5);
    let start_y = f64::from(pose.visual.rect.y + pose.visual.rect.height * 0.5);
    let target_x = start_x + 1280.0;

    const KEY_LEFTMETA: u32 = 125;
    const BTN_LEFT: u32 = 0x110;
    harness
        .handle
        .send_pointer_motion(start_x, start_y)
        .expect("pointer onto window");
    harness
        .handle
        .send_key(KEY_LEFTMETA, true)
        .expect("press Mod");
    harness
        .handle
        .send_pointer_button(BTN_LEFT, true)
        .expect("begin drag");
    harness
        .handle
        .send_pointer_motion(target_x, start_y)
        .expect("drag to DP-2");
    harness
        .handle
        .send_pointer_button(BTN_LEFT, false)
        .expect("end drag");
    harness
        .handle
        .send_key(KEY_LEFTMETA, false)
        .expect("release Mod");

    // Both parent and subsurface must leave kylver-0, enter DP-2, and receive preferred_scale(180).
    pump_fractional_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        c.left_outputs.iter().any(|n| n == "kylver-0")
            && c.entered_outputs.iter().any(|n| n == "DP-2")
            && c.preferred_scales.last() == Some(&180)
            && c.subsurface_left_outputs.iter().any(|n| n == "kylver-0")
            && c.subsurface_entered_outputs.iter().any(|n| n == "DP-2")
            && c.subsurface_preferred_scales.last() == Some(&180)
            && c.subsurface_preferred_buffer_scales.last() == Some(&2)
    });

    // Clear event history, then hot-unplug DP-2: dead OutputId(2) must be pruned and both parent
    // and child subsurface must leave DP-2, re-enter kylver-0, and scale back down to 120 (1.0x).
    client.entered_outputs.clear();
    client.left_outputs.clear();
    client.subsurface_entered_outputs.clear();
    client.subsurface_left_outputs.clear();

    assert!(
        harness
            .handle
            .remove_virtual_output(out2_id)
            .expect("remove DP-2")
    );
    pump_fractional_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        c.left_outputs.iter().any(|n| n == "DP-2")
            && c.entered_outputs.iter().any(|n| n == "kylver-0")
            && c.preferred_scales.last() == Some(&120)
            && c.preferred_buffer_scales.last() == Some(&1)
            && c.subsurface_left_outputs.iter().any(|n| n == "DP-2")
            && c.subsurface_entered_outputs.iter().any(|n| n == "kylver-0")
            && c.subsurface_preferred_scales.last() == Some(&120)
            && c.subsurface_preferred_buffer_scales.last() == Some(&1)
    });

    child_fractional.destroy();
    subsurface.destroy();
    child_surface.destroy();
    parent_fractional.destroy();
    toplevel.destroy();
    xdg_surface.destroy();
    buffer.destroy();
    parent_surface.destroy();
    let _ = queue.roundtrip(&mut client);
    harness
        .handle
        .stop()
        .expect("clean subsurface and remove_output shutdown");
}

#[test]
fn security_context_isolates_sandboxed_client_from_privileged_globals() {
    use std::os::unix::net::UnixListener;

    use wayland_protocols::wp::security_context::v1::client::{
        wp_security_context_manager_v1::{self, WpSecurityContextManagerV1},
        wp_security_context_v1::{self, WpSecurityContextV1},
    };

    #[derive(Default)]
    struct SecClient {
        globals: HashSet<String>,
        security_ctx_mgr: Option<WpSecurityContextManagerV1>,
        compositor: Option<wl_compositor::WlCompositor>,
        wm_base: Option<xdg_wm_base::XdgWmBase>,
        configured: bool,
    }

    impl Dispatch<wl_registry::WlRegistry, ()> for SecClient {
        fn event(
            state: &mut Self,
            registry: &wl_registry::WlRegistry,
            event: wl_registry::Event,
            _: &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = event
            {
                match interface.as_str() {
                    "wp_security_context_manager_v1" => {
                        state.security_ctx_mgr =
                            Some(registry.bind::<WpSecurityContextManagerV1, _, _>(
                                name,
                                version.min(1),
                                qh,
                                (),
                            ));
                    }
                    "wl_compositor" => {
                        state.compositor =
                            Some(registry.bind::<wl_compositor::WlCompositor, _, _>(
                                name,
                                version.min(5),
                                qh,
                                (),
                            ));
                    }
                    "xdg_wm_base" => {
                        state.wm_base = Some(registry.bind::<xdg_wm_base::XdgWmBase, _, _>(
                            name,
                            version.min(3),
                            qh,
                            (),
                        ));
                    }
                    _ => {}
                }
                state.globals.insert(interface);
            }
        }
    }
    impl Dispatch<WpSecurityContextManagerV1, ()> for SecClient {
        fn event(
            _: &mut Self,
            _: &WpSecurityContextManagerV1,
            _: wp_security_context_manager_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<WpSecurityContextV1, ()> for SecClient {
        fn event(
            _: &mut Self,
            _: &WpSecurityContextV1,
            _: wp_security_context_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<wl_compositor::WlCompositor, ()> for SecClient {
        fn event(
            _: &mut Self,
            _: &wl_compositor::WlCompositor,
            _: wl_compositor::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<wl_surface::WlSurface, ()> for SecClient {
        fn event(
            _: &mut Self,
            _: &wl_surface::WlSurface,
            _: wl_surface::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<xdg_wm_base::XdgWmBase, ()> for SecClient {
        fn event(
            _: &mut Self,
            wm_base: &xdg_wm_base::XdgWmBase,
            event: xdg_wm_base::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_wm_base::Event::Ping { serial } = event {
                wm_base.pong(serial);
            }
        }
    }
    impl Dispatch<xdg_surface::XdgSurface, ()> for SecClient {
        fn event(
            state: &mut Self,
            xdg_surface: &xdg_surface::XdgSurface,
            event: xdg_surface::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_surface::Event::Configure { serial } = event {
                xdg_surface.ack_configure(serial);
                state.configured = true;
            }
        }
    }
    impl Dispatch<xdg_toplevel::XdgToplevel, ()> for SecClient {
        fn event(
            _: &mut Self,
            _: &xdg_toplevel::XdgToplevel,
            _: xdg_toplevel::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    let harness = TestHarness::start(Size::new(1280, 720));

    // 1. Regular non-sandboxed client sees privileged desktop globals & wp_security_context_manager_v1,
    //    but NOT kylver_shell_manager_v1.
    let reg_stream =
        UnixStream::connect(harness.handle.socket_path()).expect("connect regular client");
    let reg_conn = Connection::from_socket(reg_stream).expect("regular Wayland conn");
    let mut reg_queue = reg_conn.new_event_queue::<SecClient>();
    let reg_qh = reg_queue.handle();
    let _reg_registry = reg_conn.display().get_registry(&reg_qh, ());
    let mut reg_client = SecClient::default();
    reg_queue
        .roundtrip(&mut reg_client)
        .expect("regular client roundtrip");

    assert!(
        reg_client
            .globals
            .contains("wp_security_context_manager_v1")
    );
    assert!(reg_client.globals.contains("zwlr_screencopy_manager_v1"));
    assert!(reg_client.globals.contains("zwlr_output_manager_v1"));
    assert!(reg_client.globals.contains("zwlr_gamma_control_manager_v1"));
    assert!(reg_client.globals.contains("ext_session_lock_manager_v1"));
    assert!(!reg_client.globals.contains("kylver_shell_manager_v1"));

    // 2. Trusted shell client sees BOTH kylver_shell_manager_v1 and wp_security_context_manager_v1.
    let shell_cli = harness
        .handle
        .connect_trusted_shell()
        .expect("connect trusted shell");
    let shell_conn = Connection::from_socket(shell_cli).expect("trusted shell conn");
    let mut shell_queue = shell_conn.new_event_queue::<SecClient>();
    let shell_qh = shell_queue.handle();
    let _shell_registry = shell_conn.display().get_registry(&shell_qh, ());
    let mut shell_client = SecClient::default();
    shell_queue
        .roundtrip(&mut shell_client)
        .expect("trusted shell roundtrip");
    assert!(shell_client.globals.contains("kylver_shell_manager_v1"));
    assert!(
        shell_client
            .globals
            .contains("wp_security_context_manager_v1")
    );

    // 3. Regular client creates a wp_security_context_v1 listener socket for a sandboxed app.
    let sbx_sock_path = harness._tmp.path().join("sandbox-flatpak.sock");
    let sbx_listener = UnixListener::bind(&sbx_sock_path).expect("bind sandbox listener");
    let (close_read, close_write) = UnixStream::pair().expect("close_fd pair");

    let mgr = reg_client
        .security_ctx_mgr
        .as_ref()
        .expect("wp_security_context_manager_v1 bound");
    let sec_ctx = mgr.create_listener(sbx_listener.as_fd(), close_read.as_fd(), &reg_qh, ());
    sec_ctx.set_sandbox_engine("flatpak".to_owned());
    sec_ctx.set_app_id("org.example.SandboxedApp".to_owned());
    sec_ctx.set_instance_id("inst-1".to_owned());
    sec_ctx.commit();
    sec_ctx.destroy();
    reg_queue
        .roundtrip(&mut reg_client)
        .expect("commit security context roundtrip");
    // Drop our copy of the listener & read end; compositor now owns the duplicated fds.
    drop(sbx_listener);
    drop(close_read);

    // 4. Sandboxed client connects through the security-context socket and enumerates globals.
    let sbx_stream = UnixStream::connect(&sbx_sock_path).expect("connect sandboxed client");
    let sbx_conn = Connection::from_socket(sbx_stream).expect("sandboxed Wayland conn");
    let mut sbx_queue = sbx_conn.new_event_queue::<SecClient>();
    let sbx_qh = sbx_queue.handle();
    let _sbx_registry = sbx_conn.display().get_registry(&sbx_qh, ());
    let mut sbx_client = SecClient::default();
    sbx_queue
        .roundtrip(&mut sbx_client)
        .expect("sandboxed client registry roundtrip");

    // Privileged globals MUST be hidden from sandboxed clients.
    for forbidden in [
        "wp_security_context_manager_v1",
        "kylver_shell_manager_v1",
        "zwlr_screencopy_manager_v1",
        "zwlr_output_manager_v1",
        "zwlr_gamma_control_manager_v1",
        "ext_session_lock_manager_v1",
    ] {
        assert!(
            !sbx_client.globals.contains(forbidden),
            "sandboxed client must NOT see privileged global {forbidden}, saw: {:?}",
            sbx_client.globals
        );
    }

    // Standard unprivileged desktop globals MUST remain visible.
    for allowed in [
        "wl_compositor",
        "xdg_wm_base",
        "xdg_activation_v1",
        "wl_data_device_manager",
        "kylver_rune_surface_manager_v1",
    ] {
        assert!(
            sbx_client.globals.contains(allowed),
            "sandboxed client must still see standard global {allowed}"
        );
    }

    // Sandboxed client can map a normal xdg_toplevel window cleanly.
    let surface = sbx_client
        .compositor
        .as_ref()
        .expect("sandbox wl_compositor")
        .create_surface(&sbx_qh, ());
    let xdg_surface = sbx_client
        .wm_base
        .as_ref()
        .expect("sandbox xdg_wm_base")
        .get_xdg_surface(&surface, &sbx_qh, ());
    let toplevel = xdg_surface.get_toplevel(&sbx_qh, ());
    surface.commit();
    sbx_queue
        .roundtrip(&mut sbx_client)
        .expect("sandbox xdg_toplevel configure roundtrip");
    assert!(
        sbx_client.configured,
        "sandboxed client xdg_toplevel must receive configure"
    );

    toplevel.destroy();
    xdg_surface.destroy();
    surface.destroy();
    let _ = sbx_queue.roundtrip(&mut sbx_client);

    // Dropping `close_fd` write end signals HUP to the compositor's `GuardedSecurityContextSource`,
    // unregistering and closing the listener socket so new connections fail.
    drop(close_write);
    let close_deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if UnixStream::connect(&sbx_sock_path).is_err() {
            break;
        }
        assert!(
            Instant::now() < close_deadline,
            "security-context listener socket must close after close_fd HUP"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    harness
        .handle
        .stop()
        .expect("clean security context shutdown");
}

#[test]
fn headless_xdg_activation_rejects_untrusted_focus_steal_and_accepts_clicked_client() {
    use wayland_protocols::xdg::activation::v1::client::{
        xdg_activation_token_v1::{self, XdgActivationTokenV1},
        xdg_activation_v1::{self, XdgActivationV1},
    };

    #[derive(Default)]
    struct ActivationClient {
        compositor: Option<wl_compositor::WlCompositor>,
        shm: Option<wl_shm::WlShm>,
        wm_base: Option<xdg_wm_base::XdgWmBase>,
        seat: Option<wl_seat::WlSeat>,
        pointer: Option<wl_pointer::WlPointer>,
        activation: Option<XdgActivationV1>,
        last_button_press_serial: Option<u32>,
        tokens: Vec<String>,
        configured: bool,
    }

    impl Dispatch<wl_registry::WlRegistry, ()> for ActivationClient {
        fn event(
            state: &mut Self,
            registry: &wl_registry::WlRegistry,
            event: wl_registry::Event,
            _: &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = event
            {
                match interface.as_str() {
                    "wl_compositor" => {
                        state.compositor =
                            Some(registry.bind::<wl_compositor::WlCompositor, _, _>(
                                name,
                                version.min(5),
                                qh,
                                (),
                            ));
                    }
                    "wl_shm" => {
                        state.shm = Some(registry.bind::<wl_shm::WlShm, _, _>(
                            name,
                            version.min(1),
                            qh,
                            (),
                        ));
                    }
                    "xdg_wm_base" => {
                        state.wm_base = Some(registry.bind::<xdg_wm_base::XdgWmBase, _, _>(
                            name,
                            version.min(3),
                            qh,
                            (),
                        ));
                    }
                    "wl_seat" => {
                        state.seat = Some(registry.bind::<wl_seat::WlSeat, _, _>(
                            name,
                            version.min(7),
                            qh,
                            (),
                        ));
                    }
                    "xdg_activation_v1" => {
                        state.activation = Some(registry.bind::<XdgActivationV1, _, _>(
                            name,
                            version.min(1),
                            qh,
                            (),
                        ));
                    }
                    _ => {}
                }
            }
        }
    }
    impl Dispatch<wl_compositor::WlCompositor, ()> for ActivationClient {
        fn event(
            _: &mut Self,
            _: &wl_compositor::WlCompositor,
            _: wl_compositor::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<wl_shm::WlShm, ()> for ActivationClient {
        fn event(
            _: &mut Self,
            _: &wl_shm::WlShm,
            _: wl_shm::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<wl_shm_pool::WlShmPool, ()> for ActivationClient {
        fn event(
            _: &mut Self,
            _: &wl_shm_pool::WlShmPool,
            _: wl_shm_pool::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<wl_buffer::WlBuffer, ()> for ActivationClient {
        fn event(
            _: &mut Self,
            _: &wl_buffer::WlBuffer,
            _: wl_buffer::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<wl_surface::WlSurface, ()> for ActivationClient {
        fn event(
            _: &mut Self,
            _: &wl_surface::WlSurface,
            _: wl_surface::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<xdg_wm_base::XdgWmBase, ()> for ActivationClient {
        fn event(
            _: &mut Self,
            wm_base: &xdg_wm_base::XdgWmBase,
            event: xdg_wm_base::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_wm_base::Event::Ping { serial } = event {
                wm_base.pong(serial);
            }
        }
    }
    impl Dispatch<xdg_surface::XdgSurface, ()> for ActivationClient {
        fn event(
            state: &mut Self,
            xdg_surface: &xdg_surface::XdgSurface,
            event: xdg_surface::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_surface::Event::Configure { serial } = event {
                xdg_surface.ack_configure(serial);
                state.configured = true;
            }
        }
    }
    impl Dispatch<xdg_toplevel::XdgToplevel, ()> for ActivationClient {
        fn event(
            _: &mut Self,
            _: &xdg_toplevel::XdgToplevel,
            _: xdg_toplevel::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<wl_seat::WlSeat, ()> for ActivationClient {
        fn event(
            state: &mut Self,
            seat: &wl_seat::WlSeat,
            event: wl_seat::Event,
            _: &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_seat::Event::Capabilities {
                capabilities: WEnum::Value(caps),
            } = event
                && caps.contains(wl_seat::Capability::Pointer)
                && state.pointer.is_none()
            {
                state.pointer = Some(seat.get_pointer(qh, ()));
            }
        }
    }
    impl Dispatch<wl_pointer::WlPointer, ()> for ActivationClient {
        fn event(
            state: &mut Self,
            _: &wl_pointer::WlPointer,
            event: wl_pointer::Event,
            _: &(),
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
    impl Dispatch<XdgActivationV1, ()> for ActivationClient {
        fn event(
            _: &mut Self,
            _: &XdgActivationV1,
            _: xdg_activation_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<XdgActivationTokenV1, ()> for ActivationClient {
        fn event(
            state: &mut Self,
            _: &XdgActivationTokenV1,
            event: xdg_activation_token_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_activation_token_v1::Event::Done { token } = event {
                state.tokens.push(token);
            }
        }
    }

    let connect_act = |handle: &HeadlessHandle| {
        let stream = UnixStream::connect(handle.socket_path()).expect("connect headless");
        let conn = Connection::from_socket(stream).expect("conn");
        let mut queue = conn.new_event_queue::<ActivationClient>();
        let qh = queue.handle();
        let _reg = conn.display().get_registry(&qh, ());
        let mut client = ActivationClient::default();
        queue.roundtrip(&mut client).expect("registry roundtrip");
        queue.roundtrip(&mut client).expect("seat caps roundtrip");
        (conn, queue, client)
    };

    let map_window = |queue: &mut EventQueue<ActivationClient>, client: &mut ActivationClient| {
        let qh = queue.handle();
        let comp = client.compositor.as_ref().expect("wl_compositor");
        let shm = client.shm.clone().expect("wl_shm");
        let wm_base = client.wm_base.as_ref().expect("xdg_wm_base");
        let surface = comp.create_surface(&qh, ());
        let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg_surface.get_toplevel(&qh, ());
        surface.commit();
        queue.roundtrip(client).expect("initial configure");
        assert!(client.configured);

        let fd = rustix::fs::memfd_create("kylver-act-buf", MemfdFlags::CLOEXEC).expect("memfd");
        let mut memfd = File::from(fd);
        let stride = 4 * 4;
        memfd
            .write_all(&vec![0xff_u8; (stride * 4) as usize])
            .expect("write shm");
        let pool = shm.create_pool(memfd.as_fd(), stride * 4, &qh, ());
        let buffer = pool.create_buffer(0, 4, 4, stride, wl_shm::Format::Argb8888, &qh, ());
        surface.attach(Some(&buffer), 0, 0);
        surface.commit();
        queue.roundtrip(client).expect("commit buffer");
        (surface, xdg_surface, toplevel, pool, buffer, memfd)
    };

    let harness = TestHarness::start(Size::new(1280, 720));
    let (_conn_a, mut q_a, mut c_a) = connect_act(&harness.handle);
    let (_conn_b, mut q_b, mut c_b) = connect_act(&harness.handle);

    let (surf_a, _xdg_a, _top_a, _pool_a, _buf_a, _fd_a) = map_window(&mut q_a, &mut c_a);
    let snap_a = harness.handle.compositor_snapshot().expect("snapshot A");
    let win_a = snap_a.focused_window_id.expect("win A focused");
    assert_eq!(snap_a.active_workspace, 1);

    // Switch to workspace 2 and map window B.
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+2").expect("Mod+2"))
        .expect("switch to ws 2");
    let (surf_b, _xdg_b, _top_b, _pool_b, _buf_b, _fd_b) = map_window(&mut q_b, &mut c_b);
    let snap_b = harness.handle.compositor_snapshot().expect("snapshot B");
    let win_b = snap_b.focused_window_id.expect("win B focused");
    assert_ne!(win_a, win_b);
    assert_eq!(snap_b.active_workspace, 2);

    // Return to workspace 1 (win A focused).
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+1").expect("Mod+1"))
        .expect("switch back to ws 1");
    let snap_ws1 = harness.handle.compositor_snapshot().expect("snapshot ws 1");
    assert_eq!(snap_ws1.active_workspace, 1);
    assert_eq!(snap_ws1.focused_window_id, Some(win_a));

    // 1. Unfocused Client B tries to steal focus without serial -> rejected, win B marked urgent!
    let qh_b = q_b.handle();
    let bad_tok = c_b
        .activation
        .as_ref()
        .expect("act B")
        .get_activation_token(&qh_b, ());
    bad_tok.set_surface(&surf_b);
    bad_tok.commit();
    q_b.roundtrip(&mut c_b).expect("bad token roundtrip");
    let bad_str = c_b.tokens.pop().expect("bad token done");
    c_b.activation
        .as_ref()
        .expect("act B")
        .activate(bad_str, &surf_b);
    q_b.roundtrip(&mut c_b).expect("bad activate roundtrip");

    let snap_rejected = harness
        .handle
        .compositor_snapshot()
        .expect("snapshot rejected");
    assert_eq!(snap_rejected.active_workspace, 1);
    assert_eq!(snap_rejected.focused_window_id, Some(win_a));
    assert!(
        snap_rejected
            .windows
            .iter()
            .find(|w| w.id == win_b)
            .expect("win B in snapshot")
            .urgent,
        "rejected xdg_activation_v1 must mark target window urgent"
    );
    assert!(
        snap_rejected
            .workspaces
            .iter()
            .find(|ws| ws.id == 2)
            .expect("ws 2 in snapshot")
            .urgent,
        "workspace holding urgent window must report urgent"
    );

    // 2. Click window A so Client A receives a real recent seat pointer-press serial.
    let deadline = Instant::now() + Duration::from_secs(2);
    let pose_a = loop {
        let poses = harness.handle.window_poses().expect("window poses");
        if let Some(p) = poses.into_iter().find(|p| p.id == WindowId(win_a))
            && p.visual.opacity > 0.5
        {
            break p;
        }
        assert!(Instant::now() < deadline, "timed out waiting for win A");
        std::thread::sleep(Duration::from_millis(10));
    };
    let cx = f64::from(pose_a.visual.rect.x + pose_a.visual.rect.width * 0.5);
    let cy = f64::from(pose_a.visual.rect.y + pose_a.visual.rect.height * 0.5);
    harness
        .handle
        .send_pointer_motion(cx, cy)
        .expect("pointer onto win A");
    harness
        .handle
        .send_pointer_button(0x110, true)
        .expect("click win A");
    harness
        .handle
        .send_pointer_button(0x110, false)
        .expect("release win A");

    let click_deadline = Instant::now() + Duration::from_secs(2);
    let press_serial = loop {
        q_a.roundtrip(&mut c_a)
            .expect("roundtrip A for button serial");
        if let Some(serial) = c_a.last_button_press_serial {
            break serial;
        }
        assert!(
            Instant::now() < click_deadline,
            "timed out waiting for wl_pointer.button press serial on Client A"
        );
        std::thread::sleep(Duration::from_millis(10));
    };

    // Focused Client A mints a token with the real press serial and passes it to Client B.
    let qh_a = q_a.handle();
    let good_tok = c_a
        .activation
        .as_ref()
        .expect("act A")
        .get_activation_token(&qh_a, ());
    good_tok.set_serial(press_serial, c_a.seat.as_ref().expect("seat A"));
    good_tok.set_surface(&surf_a);
    good_tok.commit();
    q_a.roundtrip(&mut c_a).expect("good token roundtrip");
    let good_str = c_a.tokens.pop().expect("good token done");

    c_b.activation
        .as_ref()
        .expect("act B")
        .activate(good_str.clone(), &surf_b);
    q_b.roundtrip(&mut c_b).expect("good activate roundtrip");

    let snap_accepted = harness
        .handle
        .compositor_snapshot()
        .expect("snapshot accepted");
    assert_eq!(snap_accepted.active_workspace, 2);
    assert_eq!(snap_accepted.focused_window_id, Some(win_b));
    assert!(
        !snap_accepted
            .windows
            .iter()
            .find(|w| w.id == win_b)
            .expect("win B")
            .urgent,
        "accepted activation must focus win B and clear urgency"
    );

    // 3. Single-use replay: switch back to ws 1 and replay `good_str` -> ignored!
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+1").expect("Mod+1"))
        .expect("switch to ws 1");
    c_b.activation
        .as_ref()
        .expect("act B")
        .activate(good_str, &surf_b);
    q_b.roundtrip(&mut c_b).expect("replay roundtrip");
    let snap_replay = harness
        .handle
        .compositor_snapshot()
        .expect("snapshot replay");
    assert_eq!(snap_replay.active_workspace, 1);
    assert_eq!(snap_replay.focused_window_id, Some(win_a));

    harness
        .handle
        .stop()
        .expect("clean xdg_activation shutdown");
}

#[test]
fn stalled_client_survives_pointer_motion_burst_without_disconnect() {
    let harness = TestHarness::start(Size::new(1000, 600));
    let (_conn, mut queue, mut state) = harness.connect();
    let qh = queue.handle();

    state.pointer = Some(
        state
            .seat
            .as_ref()
            .expect("wl_seat bound")
            .get_pointer(&qh, ()),
    );

    let win = ManagedTestWindow::create(1, &mut state, &qh);
    pump_until(&mut queue, &mut state, Duration::from_secs(2), |s| {
        s.windows.get(&1).is_some_and(|w| w.last_size.is_some())
    });
    win.ack_and_attach(&mut state);
    queue.roundtrip(&mut state).expect("initial map roundtrip");

    // Wait for the initial spawn scale spring (`0.94 -> 1.0`) to settle so continuous pointer
    // focus refresh does not emit additional surface-motion updates during the exact-count burst.
    let poses = wait_for_poses(
        &harness.handle,
        &mut queue,
        &mut state,
        Duration::from_secs(2),
        |ps| {
            ps.first()
                .is_some_and(|p| (p.visual.scale - p.desired.scale).abs() < 1e-3)
        },
    );
    let pose = poses
        .first()
        .expect("mapped window must have a visible pose");
    let cx = f64::from(pose.visual.rect.x + pose.visual.rect.width * 0.5);
    let cy = f64::from(pose.visual.rect.y + pose.visual.rect.height * 0.5);

    // Enter the mapped surface first while the client is actively reading.
    harness
        .handle
        .send_pointer_motion(cx, cy)
        .expect("initial pointer enter");
    queue
        .roundtrip(&mut state)
        .expect("roundtrip after pointer enter");
    let motions_before_burst = state.pointer_motion_count;

    // Simulate a temporarily stalled client: send a large burst of high-frequency pointer
    // motion events while the client does not read from its Wayland socket.
    // With wayland-backend's default 4 KiB per-client outgoing buffer, 15,000 motions
    // overflow the kernel socket buffer + 4 KiB user buffer and disconnect the client.
    const BURST_MOTIONS: usize = 15_000;
    for i in 0..BURST_MOTIONS {
        let offset = if i % 2 == 0 { 0.0 } else { 1.0 };
        harness
            .handle
            .send_pointer_motion(cx + offset, cy)
            .expect("send burst pointer motion");
    }

    // Barrier: wait until the compositor has processed all 15,000 motion events before
    // the client resumes reading.
    let _ = harness
        .handle
        .compositor_snapshot()
        .expect("compositor snapshot barrier after motion burst");

    // Client resumes reading; it must still be connected, complete a roundtrip cleanly,
    // and receive the queued burst of motion events.
    queue
        .roundtrip(&mut state)
        .expect("stalled client must survive 15,000 pointer motions without disconnect");
    let received_burst_motions = state.pointer_motion_count - motions_before_burst;
    assert_eq!(
        received_burst_motions, BURST_MOTIONS,
        "client must receive all {BURST_MOTIONS} buffered pointer motion events after resuming"
    );

    win.destroy();
    let _ = w1_cleanup_noop(&mut queue, &mut state);
    harness.handle.stop().expect("clean headless shutdown");
}

#[test]
fn bound_key_release_without_press() {
    const EV_LEFTMETA: u32 = 125;
    const EV_RIGHT: u32 = 106;
    const EV_A: u32 = 30;

    let harness = TestHarness::start(Size::new(1000, 600));
    let (_conn, mut queue, mut state) = harness.connect();
    let qh = queue.handle();

    state.keyboard = Some(
        state
            .seat
            .as_ref()
            .expect("wl_seat bound")
            .get_keyboard(&qh, ()),
    );
    queue
        .roundtrip(&mut state)
        .expect("wl_keyboard bind roundtrip");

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
    w1.ack_and_attach(&mut state);
    w2.ack_and_attach(&mut state);
    pump_until(&mut queue, &mut state, Duration::from_secs(2), |s| {
        s.keyboard_entered
    });

    state.keyboard_events.clear();
    state.keyboard_modifiers.clear();

    // Mod+Right triggers ResizeFocused(+64, 0) without changing focus.
    // Right's press is swallowed by the compositor, so its release must NOT leak to the client.
    harness
        .handle
        .send_key(EV_LEFTMETA, true)
        .expect("press Mod");
    harness
        .handle
        .send_key(EV_RIGHT, true)
        .expect("press Right");
    harness
        .handle
        .send_key(EV_RIGHT, false)
        .expect("release Right");
    harness
        .handle
        .send_key(EV_LEFTMETA, false)
        .expect("release Mod");

    pump_until(&mut queue, &mut state, Duration::from_secs(2), |s| {
        s.windows
            .get(&1)
            .is_some_and(|w| w.last_size == Some((595, 576)))
            && s.windows
                .get(&2)
                .is_some_and(|w| w.last_size == Some((371, 576)))
    });
    let _ = harness
        .handle
        .compositor_snapshot()
        .expect("barrier after Mod+Right");
    queue
        .roundtrip(&mut state)
        .expect("roundtrip after Mod+Right");

    let right_presses = state
        .keyboard_events
        .iter()
        .filter(|&&(k, st)| k == EV_RIGHT && st == wl_keyboard::KeyState::Pressed)
        .count();
    let right_releases = state
        .keyboard_events
        .iter()
        .filter(|&&(k, st)| k == EV_RIGHT && st == wl_keyboard::KeyState::Released)
        .count();
    assert_eq!(
        (right_presses, right_releases),
        (0, 0),
        "intercepted Mod+Right must deliver neither press nor release of key {EV_RIGHT}, got {:?}",
        state.keyboard_events
    );

    // Modifier key (Mod) WAS forwarded on press, so its release MUST still be forwarded.
    let mod_presses = state
        .keyboard_events
        .iter()
        .filter(|&&(k, st)| k == EV_LEFTMETA && st == wl_keyboard::KeyState::Pressed)
        .count();
    let mod_releases = state
        .keyboard_events
        .iter()
        .filter(|&&(k, st)| k == EV_LEFTMETA && st == wl_keyboard::KeyState::Released)
        .count();
    assert_eq!(
        (mod_presses, mod_releases),
        (1, 1),
        "forwarded modifier key must deliver both press and release, got {:?}",
        state.keyboard_events
    );
    assert_eq!(
        state.keyboard_modifiers.last().map(|m| m.0),
        Some(0),
        "depressed modifiers must return to 0 after releasing Mod"
    );

    // Normal unbound key still delivers both press and release cleanly.
    state.keyboard_events.clear();
    harness.handle.send_key(EV_A, true).expect("press A");
    harness.handle.send_key(EV_A, false).expect("release A");
    let _ = harness
        .handle
        .compositor_snapshot()
        .expect("barrier after A");
    queue.roundtrip(&mut state).expect("roundtrip after A");
    assert_eq!(
        state.keyboard_events,
        vec![
            (EV_A, wl_keyboard::KeyState::Pressed),
            (EV_A, wl_keyboard::KeyState::Released),
        ],
        "normal unbound key must deliver press and release"
    );

    w2.destroy();
    w1.destroy();
    let _ = w1_cleanup_noop(&mut queue, &mut state);
    harness.handle.stop().expect("clean headless shutdown");
}

#[test]
fn bound_key_release_after_focus_change() {
    const EV_LEFTMETA: u32 = 125;
    const EV_TAB: u32 = 15;
    const EV_A: u32 = 30;

    let harness = TestHarness::start(Size::new(1000, 600));

    let (_conn_a, mut queue_a, mut client_a) = harness.connect();
    let qh_a = queue_a.handle();
    client_a.keyboard = Some(
        client_a
            .seat
            .as_ref()
            .expect("client A wl_seat bound")
            .get_keyboard(&qh_a, ()),
    );
    queue_a
        .roundtrip(&mut client_a)
        .expect("client A keyboard bind");

    let (_conn_b, mut queue_b, mut client_b) = harness.connect();
    let qh_b = queue_b.handle();
    client_b.keyboard = Some(
        client_b
            .seat
            .as_ref()
            .expect("client B wl_seat bound")
            .get_keyboard(&qh_b, ()),
    );
    queue_b
        .roundtrip(&mut client_b)
        .expect("client B keyboard bind");

    let win_a = ManagedTestWindow::create(1, &mut client_a, &qh_a);
    pump_until(&mut queue_a, &mut client_a, Duration::from_secs(2), |s| {
        s.windows.get(&1).is_some_and(|w| w.last_size.is_some())
    });
    win_a.ack_and_attach(&mut client_a);
    queue_a.roundtrip(&mut client_a).expect("map window A");

    let win_b = ManagedTestWindow::create(2, &mut client_b, &qh_b);
    pump_until(&mut queue_b, &mut client_b, Duration::from_secs(2), |s| {
        s.windows
            .get(&2)
            .is_some_and(|w| w.last_size.is_some() && w.activated)
    });
    win_b.ack_and_attach(&mut client_b);
    pump_until(&mut queue_b, &mut client_b, Duration::from_secs(2), |s| {
        s.keyboard_entered
    });
    queue_a.roundtrip(&mut client_a).expect("sync client A");

    client_a.keyboard_events.clear();
    client_a.keyboard_enter_keys.clear();
    client_a.keyboard_modifiers.clear();
    client_b.keyboard_events.clear();
    client_b.keyboard_enter_keys.clear();
    client_b.keyboard_modifiers.clear();

    // Mod+Tab switches focus from B -> A.
    harness
        .handle
        .send_key(EV_LEFTMETA, true)
        .expect("press Mod");
    harness.handle.send_key(EV_TAB, true).expect("press Tab");

    pump_until(&mut queue_a, &mut client_a, Duration::from_secs(2), |s| {
        s.keyboard_entered && s.windows.get(&1).is_some_and(|w| w.activated)
    });
    assert_eq!(
        client_a.keyboard_enter_keys.last().map(Vec::as_slice),
        Some(&[EV_LEFTMETA][..]),
        "client A wl_keyboard.enter keys must contain only forwarded Mod ({EV_LEFTMETA}), not intercepted Tab"
    );

    // Release Tab while A has focus, then release Mod.
    harness.handle.send_key(EV_TAB, false).expect("release Tab");
    harness
        .handle
        .send_key(EV_LEFTMETA, false)
        .expect("release Mod");
    let _ = harness
        .handle
        .compositor_snapshot()
        .expect("barrier after Mod+Tab");
    queue_a.roundtrip(&mut client_a).expect("roundtrip A");
    queue_b.roundtrip(&mut client_b).expect("roundtrip B");

    let tab_events_a: Vec<_> = client_a
        .keyboard_events
        .iter()
        .copied()
        .filter(|&(k, _)| k == EV_TAB)
        .collect();
    let tab_events_b: Vec<_> = client_b
        .keyboard_events
        .iter()
        .copied()
        .filter(|&(k, _)| k == EV_TAB)
        .collect();
    assert!(
        tab_events_a.is_empty() && tab_events_b.is_empty(),
        "stray Tab key event leaked after Mod+Tab focus change: client_a={tab_events_a:?}, client_b={tab_events_b:?}"
    );
    assert!(
        client_a
            .keyboard_events
            .contains(&(EV_LEFTMETA, wl_keyboard::KeyState::Released)),
        "client A must receive Mod release since Mod was held on enter: {:?}",
        client_a.keyboard_events
    );
    assert_eq!(
        client_a.keyboard_modifiers.last().map(|m| m.0),
        Some(0),
        "client A depressed modifiers must clear after Mod release"
    );

    // Now test releasing Mod BEFORE releasing Tab (Mod+Tab A -> B, release Mod, then release Tab).
    client_a.keyboard_events.clear();
    client_b.keyboard_events.clear();
    harness
        .handle
        .send_key(EV_LEFTMETA, true)
        .expect("press Mod");
    harness.handle.send_key(EV_TAB, true).expect("press Tab");
    pump_until(&mut queue_b, &mut client_b, Duration::from_secs(2), |s| {
        s.keyboard_entered && s.windows.get(&2).is_some_and(|w| w.activated)
    });
    harness
        .handle
        .send_key(EV_LEFTMETA, false)
        .expect("release Mod first");
    harness
        .handle
        .send_key(EV_TAB, false)
        .expect("release Tab second");
    let _ = harness
        .handle
        .compositor_snapshot()
        .expect("barrier after reverse release order");
    queue_a.roundtrip(&mut client_a).expect("roundtrip A");
    queue_b.roundtrip(&mut client_b).expect("roundtrip B");

    assert!(
        client_a.keyboard_events.iter().all(|&(k, _)| k != EV_TAB)
            && client_b.keyboard_events.iter().all(|&(k, _)| k != EV_TAB),
        "releasing Mod before Tab must still suppress Tab release: a={:?}, b={:?}",
        client_a.keyboard_events,
        client_b.keyboard_events
    );

    // Verify normal unbound key still works on newly focused client B.
    client_b.keyboard_events.clear();
    harness.handle.send_key(EV_A, true).expect("press A");
    harness.handle.send_key(EV_A, false).expect("release A");
    let _ = harness
        .handle
        .compositor_snapshot()
        .expect("barrier after A");
    queue_b.roundtrip(&mut client_b).expect("roundtrip B");
    assert_eq!(
        client_b.keyboard_events,
        vec![
            (EV_A, wl_keyboard::KeyState::Pressed),
            (EV_A, wl_keyboard::KeyState::Released),
        ],
        "normal unbound key must still deliver press+release to focused client B"
    );

    win_b.destroy();
    win_a.destroy();
    let _ = w1_cleanup_noop(&mut queue_b, &mut client_b);
    let _ = w1_cleanup_noop(&mut queue_a, &mut client_a);
    harness.handle.stop().expect("clean headless shutdown");
}

#[test]
fn overview_key_release_does_not_leak_to_clients() {
    const EV_LEFTMETA: u32 = 125;
    const EV_O: u32 = 24;
    const EV_ESC: u32 = 1;

    let harness = TestHarness::start(Size::new(1000, 600));
    let (_conn, mut queue, mut state) = harness.connect();
    let qh = queue.handle();

    state.keyboard = Some(
        state
            .seat
            .as_ref()
            .expect("wl_seat bound")
            .get_keyboard(&qh, ()),
    );
    queue
        .roundtrip(&mut state)
        .expect("wl_keyboard bind roundtrip");

    let w1 = ManagedTestWindow::create(1, &mut state, &qh);
    pump_until(&mut queue, &mut state, Duration::from_secs(2), |s| {
        s.windows.get(&1).is_some_and(|w| w.last_size.is_some())
    });
    w1.ack_and_attach(&mut state);
    pump_until(&mut queue, &mut state, Duration::from_secs(2), |s| {
        s.keyboard_entered
    });

    state.keyboard_events.clear();

    // Open overview with Mod+O, then close with Escape.
    harness
        .handle
        .send_key(EV_LEFTMETA, true)
        .expect("press Mod");
    harness.handle.send_key(EV_O, true).expect("press O");
    harness.handle.send_key(EV_O, false).expect("release O");
    harness
        .handle
        .send_key(EV_LEFTMETA, false)
        .expect("release Mod");
    let snap = harness
        .handle
        .compositor_snapshot()
        .expect("snapshot while in overview");
    assert!(snap.overview.is_some(), "Mod+O must enter overview");

    harness.handle.send_key(EV_ESC, true).expect("press Esc");
    harness.handle.send_key(EV_ESC, false).expect("release Esc");
    let snap = harness
        .handle
        .compositor_snapshot()
        .expect("snapshot after exiting overview");
    assert!(snap.overview.is_none(), "Escape must exit overview");

    queue
        .roundtrip(&mut state)
        .expect("roundtrip after overview exit");

    let leaked: Vec<_> = state
        .keyboard_events
        .iter()
        .copied()
        .filter(|&(k, _)| k == EV_O || k == EV_ESC)
        .collect();
    assert!(
        leaked.is_empty(),
        "overview toggle/exit keys must not leak press or release to client: {leaked:?}"
    );

    // Also verify entering overview and exiting via Mod+O (where Mod is pressed while overview
    // is active, held across exit, and released afterwards): neither Mod nor O leaks a stray
    // key release, and the client's depressed modifiers still return to 0.
    state.keyboard_events.clear();
    state.keyboard_modifiers.clear();
    harness
        .handle
        .send_key(EV_LEFTMETA, true)
        .expect("press Mod to enter overview");
    harness
        .handle
        .send_key(EV_O, true)
        .expect("press O to enter overview");
    harness
        .handle
        .send_key(EV_O, false)
        .expect("release O after enter");
    harness
        .handle
        .send_key(EV_LEFTMETA, false)
        .expect("release Mod after enter");
    assert!(
        harness
            .handle
            .compositor_snapshot()
            .expect("snapshot in overview")
            .overview
            .is_some()
    );
    queue
        .roundtrip(&mut state)
        .expect("flush before Mod+O exit");
    state.keyboard_events.clear();
    state.keyboard_modifiers.clear();

    harness
        .handle
        .send_key(EV_LEFTMETA, true)
        .expect("press Mod inside overview");
    harness
        .handle
        .send_key(EV_O, true)
        .expect("press O to exit overview");
    harness
        .handle
        .send_key(EV_O, false)
        .expect("release O after exit");
    harness
        .handle
        .send_key(EV_LEFTMETA, false)
        .expect("release Mod after exit");
    assert!(
        harness
            .handle
            .compositor_snapshot()
            .expect("snapshot after Mod+O exit")
            .overview
            .is_none(),
        "Mod+O inside overview must exit overview"
    );
    queue
        .roundtrip(&mut state)
        .expect("roundtrip after Mod+O exit");

    assert!(
        state.keyboard_events.is_empty(),
        "keys pressed inside overview must not leak press or release after exit: {:?}",
        state.keyboard_events
    );
    if let Some(&(depressed, _, _, _)) = state.keyboard_modifiers.last() {
        assert_eq!(
            depressed, 0,
            "depressed modifiers must return to 0 after releasing suppressed Mod"
        );
    }

    w1.destroy();
    let _ = w1_cleanup_noop(&mut queue, &mut state);
    harness.handle.stop().expect("clean headless shutdown");
}

#[test]
fn cursor_position_hint_over_floating_window_does_not_steal_focus_or_break_pointer_lock() {
    const BTN_LEFT: u32 = 0x110;

    let harness = TestHarness::start_with_layout(Size::new(1280, 720), Some("kylver.tiling"));
    let (_conn_a, mut queue_a, mut client_a) = harness.connect();
    let qh_a = queue_a.handle();
    let (_conn_b, mut queue_b, mut client_b) = harness.connect();
    let qh_b = queue_b.handle();

    client_a.pointer = Some(
        client_a
            .seat
            .as_ref()
            .expect("client A wl_seat")
            .get_pointer(&qh_a, ()),
    );
    client_b.pointer = Some(
        client_b
            .seat
            .as_ref()
            .expect("client B wl_seat")
            .get_pointer(&qh_b, ()),
    );
    queue_a
        .roundtrip(&mut client_a)
        .expect("client A pointer bind");
    queue_b
        .roundtrip(&mut client_b)
        .expect("client B pointer bind");

    // Map tiled window A (window 1) and second window B (window 2).
    let win_a = ManagedTestWindow::create(1, &mut client_a, &qh_a);
    pump_until(&mut queue_a, &mut client_a, Duration::from_secs(2), |s| {
        s.windows.get(&1).is_some_and(|w| w.last_size.is_some())
    });
    win_a.ack_and_attach(&mut client_a);
    queue_a.roundtrip(&mut client_a).expect("commit A");

    let win_b = ManagedTestWindow::create(2, &mut client_b, &qh_b);
    pump_until(&mut queue_b, &mut client_b, Duration::from_secs(2), |s| {
        s.windows.get(&2).is_some_and(|w| w.last_size.is_some())
    });
    win_b.ack_and_attach(&mut client_b);
    queue_b.roundtrip(&mut client_b).expect("commit B");

    // Float window B so it overlaps tiled window A at a higher z-index.
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+V").expect("parse Mod+V"))
        .expect("float window B");

    // Wait for floating B's visual pose to settle above tiled A.
    let deadline = Instant::now() + Duration::from_secs(2);
    let (id_a, id_b, rect_a, rect_b) = loop {
        let _ = queue_a.roundtrip(&mut client_a);
        let _ = queue_b.roundtrip(&mut client_b);
        let poses = harness.handle.window_poses().expect("query window poses");
        if poses.len() == 2 {
            let mut sorted = poses;
            sorted.sort_by_key(|p| p.id);
            let pose_a = &sorted[0];
            let pose_b = &sorted[1];
            if pose_b.visual.z_index > pose_a.visual.z_index
                && pose_a.visual.opacity > 0.9
                && pose_b.visual.opacity > 0.9
                && pose_b.visual.rect.width > 100.0
                && pose_b.visual.rect.height > 100.0
            {
                break (pose_a.id, pose_b.id, pose_a.visual.rect, pose_b.visual.rect);
            }
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for tiled A + overlapping floating B poses"
        );
        std::thread::sleep(Duration::from_millis(10));
    };

    // Pick a point strictly inside A and outside B, and a hint point inside both A and B.
    let a_only_x = f64::from(rect_a.x + 24.0);
    let a_only_y = f64::from(rect_a.y + 24.0);
    assert!(
        a_only_x < f64::from(rect_b.x) || a_only_y < f64::from(rect_b.y),
        "expected uncovered corner of tiled A ({rect_a:?}) outside floating B ({rect_b:?})"
    );
    let overlap_x =
        f64::from(rect_b.x + rect_b.width * 0.5).min(f64::from(rect_a.x + rect_a.width - 10.0));
    let overlap_y =
        f64::from(rect_b.y + rect_b.height * 0.5).min(f64::from(rect_a.y + rect_a.height - 10.0));
    assert!(
        overlap_x >= f64::from(rect_b.x)
            && overlap_x < f64::from(rect_b.x + rect_b.width)
            && overlap_y >= f64::from(rect_b.y)
            && overlap_y < f64::from(rect_b.y + rect_b.height),
        "overlap point ({overlap_x}, {overlap_y}) must lie inside floating B ({rect_b:?})"
    );

    // Move pointer into uncovered region of tiled A and click to focus A cleanly.
    harness
        .handle
        .send_pointer_motion(a_only_x, a_only_y)
        .expect("move pointer into A");
    harness
        .handle
        .send_pointer_button(BTN_LEFT, true)
        .expect("press A");
    harness
        .handle
        .send_pointer_button(BTN_LEFT, false)
        .expect("release A");
    pump_until(&mut queue_a, &mut client_a, Duration::from_secs(2), |s| {
        s.windows.get(&1).is_some_and(|w| w.activated)
    });
    pump_until(&mut queue_b, &mut client_b, Duration::from_secs(2), |s| {
        s.windows.get(&2).is_some_and(|w| !w.activated)
    });
    assert_eq!(
        harness
            .handle
            .compositor_snapshot()
            .expect("snapshot")
            .focused_window_id,
        Some(id_a.0)
    );

    // Lock the pointer on tiled window A.
    let constraints_a = client_a
        .pointer_constraints
        .as_ref()
        .expect("client A zwp_pointer_constraints_v1");
    let pointer_a = client_a.pointer.as_ref().expect("client A wl_pointer");
    let locked_pointer = constraints_a.lock_pointer(
        &win_a.surface,
        pointer_a,
        None,
        zwp_pointer_constraints_v1::Lifetime::Persistent,
        &qh_a,
        (),
    );
    pump_until(&mut queue_a, &mut client_a, Duration::from_secs(2), |s| {
        s.pointer_locked
    });

    // Set cursor position hint to a surface-local coordinate on A that falls inside floating B's
    // visual bounds, then commit while keeping the lock active.
    client_a.pointer_buttons.clear();
    client_b.pointer_buttons.clear();
    let hint_local_x = overlap_x - f64::from(rect_a.x);
    let hint_local_y = overlap_y - f64::from(rect_a.y);
    locked_pointer.set_cursor_position_hint(hint_local_x, hint_local_y);
    win_a.surface.commit();
    queue_a
        .roundtrip(&mut client_a)
        .expect("commit cursor_position_hint");
    assert!(
        client_a.pointer_locked,
        "pointer lock must remain active after cursor_position_hint commit"
    );

    // Clicking while locked must NOT steal focus to floating B or deactivate A's pointer lock,
    // and the button press+release must be delivered to A (not B).
    harness
        .handle
        .send_pointer_button(BTN_LEFT, true)
        .expect("press while locked");
    harness
        .handle
        .send_pointer_button(BTN_LEFT, false)
        .expect("release while locked");
    // Drain the FIFO `control_tx` channel before Wayland roundtrips so both button events are
    // guaranteed processed and flushed on the compositor loop.
    let snap_locked = harness
        .handle
        .compositor_snapshot()
        .expect("snapshot after locked click");
    queue_a
        .roundtrip(&mut client_a)
        .expect("roundtrip A after locked click");
    queue_b
        .roundtrip(&mut client_b)
        .expect("roundtrip B after locked click");

    assert_eq!(
        snap_locked.focused_window_id,
        Some(id_a.0),
        "click while pointer lock is active must keep focus on A"
    );
    assert!(
        client_a.windows.get(&1).is_some_and(|w| w.activated),
        "window A must remain activated after click during pointer lock"
    );
    assert!(
        client_b.windows.get(&2).is_some_and(|w| !w.activated),
        "overlapping floating window B must NOT become activated during A's pointer lock"
    );
    assert!(
        client_a.pointer_locked && client_a.pointer_unlock_count == 0,
        "pointer lock on A must stay active (locked={}, unlocks={})",
        client_a.pointer_locked,
        client_a.pointer_unlock_count
    );
    assert_eq!(
        client_a.pointer_buttons,
        vec![
            (BTN_LEFT, wl_pointer::ButtonState::Pressed),
            (BTN_LEFT, wl_pointer::ButtonState::Released),
        ],
        "locked window A must receive the pointer button press+release"
    );
    assert!(
        client_b.pointer_buttons.is_empty(),
        "overlapping floating window B must NOT receive clicks while A holds a pointer lock: {:?}",
        client_b.pointer_buttons
    );

    // Once A destroys the pointer lock, clicking at the hinted location inside floating B must
    // focus B and deliver the button event to B (not A) with a strictly monotonic button serial.
    locked_pointer.destroy();
    queue_a
        .roundtrip(&mut client_a)
        .expect("roundtrip A after unlock");
    client_a.pointer_buttons.clear();
    client_b.pointer_buttons.clear();
    client_b.last_pointer_enter_serial = None;
    client_b.last_button_press_serial = None;

    harness
        .handle
        .send_pointer_button(BTN_LEFT, true)
        .expect("press B after unlock");
    harness
        .handle
        .send_pointer_button(BTN_LEFT, false)
        .expect("release B after unlock");
    let snap_unlocked = harness
        .handle
        .compositor_snapshot()
        .expect("snapshot after clicking B");
    queue_b
        .roundtrip(&mut client_b)
        .expect("roundtrip B after clicking B");
    queue_a
        .roundtrip(&mut client_a)
        .expect("roundtrip A after clicking B");

    assert_eq!(
        snap_unlocked.focused_window_id,
        Some(id_b.0),
        "clicking overlapping floating window B after unlock must focus B"
    );
    assert!(
        client_b.windows.get(&2).is_some_and(|w| w.activated),
        "window B must activate once clicked after unlock"
    );
    assert_eq!(
        client_b.pointer_buttons,
        vec![
            (BTN_LEFT, wl_pointer::ButtonState::Pressed),
            (BTN_LEFT, wl_pointer::ButtonState::Released),
        ],
        "window B must receive the post-unlock press+release"
    );
    let enter_serial = client_b
        .last_pointer_enter_serial
        .expect("client B must receive wl_pointer.enter on stale focus resync");
    let button_serial = client_b
        .last_button_press_serial
        .expect("client B must receive wl_pointer.button press serial");
    assert!(
        button_serial > enter_serial,
        "wl_pointer.button serial ({button_serial}) must be strictly newer than resynced wl_pointer.enter serial ({enter_serial})"
    );
    assert!(
        client_a.windows.get(&1).is_some_and(|w| !w.activated),
        "window A must deactivate once B is clicked after unlock"
    );
    assert!(
        client_a.pointer_buttons.is_empty(),
        "window A must NOT receive the post-unlock click that targeted B: {:?}",
        client_a.pointer_buttons
    );

    win_b.destroy();
    win_a.destroy();
    let _ = w1_cleanup_noop(&mut queue_b, &mut client_b);
    let _ = w1_cleanup_noop(&mut queue_a, &mut client_a);
    harness.handle.stop().expect("clean headless shutdown");
}

#[test]
fn confined_pointer_over_overlapping_floating_window_keeps_focus_and_confinement() {
    const BTN_LEFT: u32 = 0x110;

    let harness = TestHarness::start_with_layout(Size::new(1280, 720), Some("kylver.tiling"));
    let (_conn_a, mut queue_a, mut client_a) = harness.connect();
    let qh_a = queue_a.handle();
    let (_conn_b, mut queue_b, mut client_b) = harness.connect();
    let qh_b = queue_b.handle();

    client_a.pointer = Some(
        client_a
            .seat
            .as_ref()
            .expect("client A wl_seat")
            .get_pointer(&qh_a, ()),
    );
    client_b.pointer = Some(
        client_b
            .seat
            .as_ref()
            .expect("client B wl_seat")
            .get_pointer(&qh_b, ()),
    );
    queue_a
        .roundtrip(&mut client_a)
        .expect("client A pointer bind");
    queue_b
        .roundtrip(&mut client_b)
        .expect("client B pointer bind");

    let win_a = ManagedTestWindow::create(1, &mut client_a, &qh_a);
    pump_until(&mut queue_a, &mut client_a, Duration::from_secs(2), |s| {
        s.windows.get(&1).is_some_and(|w| w.last_size.is_some())
    });
    win_a.ack_and_attach(&mut client_a);
    queue_a.roundtrip(&mut client_a).expect("commit A");

    let win_b = ManagedTestWindow::create(2, &mut client_b, &qh_b);
    pump_until(&mut queue_b, &mut client_b, Duration::from_secs(2), |s| {
        s.windows.get(&2).is_some_and(|w| w.last_size.is_some())
    });
    win_b.ack_and_attach(&mut client_b);
    queue_b.roundtrip(&mut client_b).expect("commit B");

    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+V").expect("parse Mod+V"))
        .expect("float window B");

    let deadline = Instant::now() + Duration::from_secs(2);
    let (id_a, id_b, rect_a, rect_b) = loop {
        let _ = queue_a.roundtrip(&mut client_a);
        let _ = queue_b.roundtrip(&mut client_b);
        let poses = harness.handle.window_poses().expect("query window poses");
        if poses.len() == 2 {
            let mut sorted = poses;
            sorted.sort_by_key(|p| p.id);
            let pose_a = &sorted[0];
            let pose_b = &sorted[1];
            if pose_b.visual.z_index > pose_a.visual.z_index
                && pose_a.visual.opacity > 0.9
                && pose_b.visual.opacity > 0.9
                && pose_b.visual.rect.width > 100.0
                && pose_b.visual.rect.height > 100.0
            {
                break (pose_a.id, pose_b.id, pose_a.visual.rect, pose_b.visual.rect);
            }
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for tiled A + overlapping floating B poses"
        );
        std::thread::sleep(Duration::from_millis(10));
    };

    let a_only_x = f64::from(rect_a.x + 24.0);
    let a_only_y = f64::from(rect_a.y + 24.0);
    let overlap_x =
        f64::from(rect_b.x + rect_b.width * 0.5).min(f64::from(rect_a.x + rect_a.width - 10.0));
    let overlap_y =
        f64::from(rect_b.y + rect_b.height * 0.5).min(f64::from(rect_a.y + rect_a.height - 10.0));

    harness
        .handle
        .send_pointer_motion(a_only_x, a_only_y)
        .expect("move pointer into A");
    harness
        .handle
        .send_pointer_button(BTN_LEFT, true)
        .expect("press A");
    harness
        .handle
        .send_pointer_button(BTN_LEFT, false)
        .expect("release A");
    assert_eq!(
        harness
            .handle
            .compositor_snapshot()
            .expect("snapshot after focusing A")
            .focused_window_id,
        Some(id_a.0)
    );
    pump_until(&mut queue_a, &mut client_a, Duration::from_secs(2), |s| {
        s.windows.get(&1).is_some_and(|w| w.activated)
    });

    // Confine the pointer to tiled window A.
    let constraints_a = client_a
        .pointer_constraints
        .as_ref()
        .expect("client A zwp_pointer_constraints_v1");
    let pointer_a = client_a.pointer.as_ref().expect("client A wl_pointer");
    let confined_pointer = constraints_a.confine_pointer(
        &win_a.surface,
        pointer_a,
        None,
        zwp_pointer_constraints_v1::Lifetime::Persistent,
        &qh_a,
        (),
    );
    pump_until(&mut queue_a, &mut client_a, Duration::from_secs(2), |s| {
        s.pointer_confined
    });

    // Move pointer into the region of A covered by floating B and click while confined.
    client_a.pointer_buttons.clear();
    client_b.pointer_buttons.clear();
    harness
        .handle
        .send_pointer_motion(overlap_x, overlap_y)
        .expect("move confined pointer into overlap");
    harness
        .handle
        .send_pointer_button(BTN_LEFT, true)
        .expect("press while confined");
    harness
        .handle
        .send_pointer_button(BTN_LEFT, false)
        .expect("release while confined");
    // Drain the FIFO `control_tx` channel before Wayland roundtrips so motion + both button events
    // are guaranteed processed and flushed on the compositor loop.
    let snap_confined = harness
        .handle
        .compositor_snapshot()
        .expect("snapshot after confined click");
    queue_a
        .roundtrip(&mut client_a)
        .expect("roundtrip A after confined click");
    queue_b
        .roundtrip(&mut client_b)
        .expect("roundtrip B after confined click");

    assert_eq!(
        snap_confined.focused_window_id,
        Some(id_a.0),
        "click while pointer confinement is active must keep focus on A"
    );
    assert!(
        client_a.pointer_confined && client_a.pointer_unconfine_count == 0,
        "pointer confinement on A must remain active (confined={}, unconfines={})",
        client_a.pointer_confined,
        client_a.pointer_unconfine_count
    );
    assert_eq!(
        client_a.pointer_buttons,
        vec![
            (BTN_LEFT, wl_pointer::ButtonState::Pressed),
            (BTN_LEFT, wl_pointer::ButtonState::Released),
        ],
        "confined window A must receive the button event"
    );
    assert!(
        client_b.pointer_buttons.is_empty(),
        "overlapping floating window B must NOT steal clicks while A is confined"
    );

    // Destroy confinement; clicking at the overlap now focuses B and delivers to B.
    confined_pointer.destroy();
    queue_a
        .roundtrip(&mut client_a)
        .expect("roundtrip A after unconfine");
    client_a.pointer_buttons.clear();
    client_b.pointer_buttons.clear();

    harness
        .handle
        .send_pointer_button(BTN_LEFT, true)
        .expect("press B after unconfine");
    harness
        .handle
        .send_pointer_button(BTN_LEFT, false)
        .expect("release B after unconfine");
    let snap_unconfined = harness
        .handle
        .compositor_snapshot()
        .expect("snapshot after clicking B");
    queue_b
        .roundtrip(&mut client_b)
        .expect("roundtrip B after clicking B");
    queue_a
        .roundtrip(&mut client_a)
        .expect("roundtrip A after clicking B");

    assert_eq!(snap_unconfined.focused_window_id, Some(id_b.0));
    assert!(client_b.windows.get(&2).is_some_and(|w| w.activated));
    assert_eq!(
        client_b.pointer_buttons,
        vec![
            (BTN_LEFT, wl_pointer::ButtonState::Pressed),
            (BTN_LEFT, wl_pointer::ButtonState::Released),
        ]
    );
    assert!(client_a.pointer_buttons.is_empty());

    win_b.destroy();
    win_a.destroy();
    let _ = w1_cleanup_noop(&mut queue_b, &mut client_b);
    let _ = w1_cleanup_noop(&mut queue_a, &mut client_a);
    harness.handle.stop().expect("clean headless shutdown");
}

#[test]
fn pointer_focus_leaves_on_workspace_switch_and_reenters_on_switch_back_without_motion() {
    let harness = TestHarness::start(Size::new(1280, 720));
    let (_conn, mut queue, mut client) = harness.connect();
    let qh = queue.handle();

    client.pointer = Some(
        client
            .seat
            .as_ref()
            .expect("wl_seat bound")
            .get_pointer(&qh, ()),
    );

    let win = ManagedTestWindow::create(1, &mut client, &qh);
    pump_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        c.windows.get(&1).is_some_and(|w| w.last_size.is_some())
    });
    win.ack_and_attach(&mut client);
    queue.roundtrip(&mut client).expect("initial map roundtrip");

    // Wait briefly for initial spawn animation to settle so the window sits at its final rect.
    std::thread::sleep(Duration::from_millis(260));
    let poses = harness.handle.window_poses().expect("window poses");
    let pose = poses
        .first()
        .expect("mapped window must have a visible pose");
    let cx = f64::from(pose.visual.rect.x + pose.visual.rect.width * 0.5);
    let cy = f64::from(pose.visual.rect.y + pose.visual.rect.height * 0.5);

    harness
        .handle
        .send_pointer_motion(cx, cy)
        .expect("move pointer over window");
    pump_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        c.pointer_entered_surface.as_ref() == Some(&win.surface.id())
    });

    // Switch to empty workspace 2 via keyboard without moving the mouse.
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+Next").expect("parse Mod+Next"))
        .expect("switch to workspace 2");
    let snap = harness
        .handle
        .compositor_snapshot()
        .expect("snapshot on workspace 2");
    assert_eq!(snap.active_workspace, 2);
    assert_eq!(
        harness
            .handle
            .pointer_target_window()
            .expect("pointer target on empty workspace"),
        None
    );

    // Hidden window on workspace 1 must immediately lose wl_pointer focus without any motion.
    pump_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        c.pointer_entered_surface.is_none() && c.pointer_leave_count >= 1
    });

    // Switch back to workspace 1 via keyboard without moving the mouse: window must re-enter.
    let enters_before_return = client.pointer_enter_count;
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+Prior").expect("parse Mod+Prior"))
        .expect("switch back to workspace 1");
    pump_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        c.pointer_entered_surface.as_ref() == Some(&win.surface.id())
            && c.pointer_enter_count > enters_before_return
    });

    // Once the workspace slide animation settles, idle ticks must NOT spam redundant wl_pointer.motion.
    std::thread::sleep(Duration::from_millis(350));
    queue
        .roundtrip(&mut client)
        .expect("roundtrip after slide settle");
    let settled_motions = client.pointer_motion_count;
    std::thread::sleep(Duration::from_millis(80));
    queue
        .roundtrip(&mut client)
        .expect("roundtrip after idle wait");
    assert_eq!(
        client.pointer_motion_count, settled_motions,
        "idle animation ticks must not emit redundant wl_pointer.motion events"
    );

    win.destroy();
    let _ = w1_cleanup_noop(&mut queue, &mut client);
    harness.handle.stop().expect("clean headless shutdown");
}

#[test]
fn pointer_focus_updates_on_window_map_and_close_under_still_cursor() {
    let harness = TestHarness::start(Size::new(1280, 720));
    let (_conn, mut queue, mut client) = harness.connect();
    let qh = queue.handle();

    client.pointer = Some(
        client
            .seat
            .as_ref()
            .expect("wl_seat bound")
            .get_pointer(&qh, ()),
    );

    // Park the pointer in the center of empty workspace 1.
    harness
        .handle
        .send_pointer_motion(640.0, 360.0)
        .expect("park pointer on empty workspace");
    queue
        .roundtrip(&mut client)
        .expect("roundtrip after parking pointer");
    assert_eq!(client.pointer_entered_surface, None);

    // Map Window 1 directly under the still cursor: it must receive wl_pointer.enter without motion.
    let win1 = ManagedTestWindow::create(1, &mut client, &qh);
    pump_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        c.windows.get(&1).is_some_and(|w| w.last_size.is_some())
    });
    win1.ack_and_attach(&mut client);
    pump_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        c.pointer_entered_surface.as_ref() == Some(&win1.surface.id())
    });

    // Destroy Window 1 under the still cursor: it must immediately receive wl_pointer.leave.
    let leaves_before_close = client.pointer_leave_count;
    win1.destroy();
    pump_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        c.pointer_entered_surface.is_none() && c.pointer_leave_count > leaves_before_close
    });

    let _ = w1_cleanup_noop(&mut queue, &mut client);
    harness.handle.stop().expect("clean headless shutdown");
}

#[test]
fn pointer_focus_updates_when_scroll_camera_moves_window_away_from_still_cursor() {
    let harness = TestHarness::start_with_layout(Size::new(1000, 600), Some("kylver.scroll"));
    let (_conn, mut queue, mut client) = harness.connect();
    let qh = queue.handle();

    client.pointer = Some(
        client
            .seat
            .as_ref()
            .expect("wl_seat bound")
            .get_pointer(&qh, ()),
    );

    let win1 = ManagedTestWindow::create(1, &mut client, &qh);
    pump_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        c.windows.get(&1).is_some_and(|w| w.last_size.is_some())
    });
    win1.ack_and_attach(&mut client);

    let win2 = ManagedTestWindow::create(2, &mut client, &qh);
    pump_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        c.windows.get(&2).is_some_and(|w| w.last_size.is_some())
    });
    win2.ack_and_attach(&mut client);

    let win3 = ManagedTestWindow::create(3, &mut client, &qh);
    pump_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        c.windows.get(&3).is_some_and(|w| w.last_size.is_some())
    });
    win3.ack_and_attach(&mut client);
    queue.roundtrip(&mut client).expect("roundtrip 3 windows");

    // Focus back to Window 1 via keyboard so Window 1 is on-screen at the left edge.
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+Left").expect("parse Mod+Left"))
        .expect("focus win2");
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+Left").expect("parse Mod+Left"))
        .expect("focus win1");

    let poses = wait_for_poses(
        &harness.handle,
        &mut queue,
        &mut client,
        Duration::from_secs(2),
        |ps| {
            ps.iter().find(|p| p.id == WindowId(1)).is_some_and(|p| {
                (p.visual.rect.x - p.desired.rect.x).abs() < 1.0
                    && (p.visual.scale - 1.0).abs() < 1e-3
                    && p.visual.rect.x >= 0.0
                    && p.visual.rect.x + p.visual.rect.width <= 1000.0
            })
        },
    );
    let p1 = poses
        .iter()
        .find(|p| p.id == WindowId(1))
        .expect("win1 pose");
    let px = f64::from(p1.visual.rect.x + p1.visual.rect.width * 0.5);
    let py = f64::from(p1.visual.rect.y + p1.visual.rect.height * 0.5);

    // Move pointer over Window 1 and verify it enters Window 1.
    harness
        .handle
        .send_pointer_motion(px, py)
        .expect("move pointer over win1");
    pump_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        c.pointer_entered_surface.as_ref() == Some(&win1.surface.id())
    });

    // Focus Window 3 via keyboard without moving the mouse: scroll camera slides Window 1 offscreen
    // to the left and brings another column under the still cursor.
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+Right").expect("parse Mod+Right"))
        .expect("focus win2");
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+Right").expect("parse Mod+Right"))
        .expect("focus win3");

    // Wait for scroll camera to settle with Window 1 scrolled away from (px, py).
    let settled = wait_for_poses(
        &harness.handle,
        &mut queue,
        &mut client,
        Duration::from_secs(2),
        |ps| {
            let p1 = ps.iter().find(|p| p.id == WindowId(1));
            let p3 = ps.iter().find(|p| p.id == WindowId(3));
            matches!(
                (p1, p3),
                (Some(p1), Some(p3))
                    if (p1.visual.rect.x - p1.desired.rect.x).abs() < 1.0
                        && (p3.visual.rect.x - p3.desired.rect.x).abs() < 1.0
                        && f64::from(p1.visual.rect.x + p1.visual.rect.width) < px
            )
        },
    );
    let _ = settled;

    let expected_target = harness
        .handle
        .pointer_target_window()
        .expect("pointer target after scroll")
        .expect("another column must now sit under the still cursor");
    assert_ne!(
        expected_target,
        WindowId(1),
        "Window 1 must have scrolled away from under the cursor"
    );
    let expected_surface_id = match expected_target.0 {
        2 => win2.surface.id(),
        3 => win3.surface.id(),
        other => panic!("unexpected window id {other} under cursor"),
    };

    pump_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        c.pointer_entered_surface.as_ref() == Some(&expected_surface_id)
    });

    // Continuous pointer focus refresh must NOT trigger hover-focus stealing away from Window 3.
    let snap = harness
        .handle
        .compositor_snapshot()
        .expect("snapshot after scroll");
    assert_eq!(
        snap.focused_window_id,
        Some(3),
        "keyboard scroll focus must stay on Window 3 without hover-focus stealing"
    );

    win3.destroy();
    win2.destroy();
    win1.destroy();
    let _ = w1_cleanup_noop(&mut queue, &mut client);
    harness.handle.stop().expect("clean headless shutdown");
}

#[test]
fn pointer_focus_refresh_preserves_active_pointer_constraint() {
    let harness = TestHarness::start_with_layout(Size::new(1280, 720), Some("kylver.tiling"));
    let (_conn_a, mut queue_a, mut client_a) = harness.connect();
    let qh_a = queue_a.handle();
    let (_conn_b, mut queue_b, mut client_b) = harness.connect();
    let qh_b = queue_b.handle();

    client_a.pointer = Some(
        client_a
            .seat
            .as_ref()
            .expect("wl_seat bound for A")
            .get_pointer(&qh_a, ()),
    );
    client_b.pointer = Some(
        client_b
            .seat
            .as_ref()
            .expect("wl_seat bound for B")
            .get_pointer(&qh_b, ()),
    );

    let win_a = ManagedTestWindow::create(1, &mut client_a, &qh_a);
    pump_until(&mut queue_a, &mut client_a, Duration::from_secs(2), |c| {
        c.windows.get(&1).is_some_and(|w| w.last_size.is_some())
    });
    win_a.ack_and_attach(&mut client_a);
    queue_a.roundtrip(&mut client_a).expect("map A");

    let win_b = ManagedTestWindow::create(2, &mut client_b, &qh_b);
    pump_until(&mut queue_b, &mut client_b, Duration::from_secs(2), |c| {
        c.windows.get(&2).is_some_and(|w| w.last_size.is_some())
    });
    win_b.ack_and_attach(&mut client_b);
    queue_b.roundtrip(&mut client_b).expect("map B");

    // Float B so it overlaps tiled A, then focus A and lock the pointer on A.
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+V").expect("parse Mod+V"))
        .expect("float B");
    let poses = wait_for_poses(
        &harness.handle,
        &mut queue_a,
        &mut client_a,
        Duration::from_secs(2),
        |ps| {
            ps.len() == 2
                && ps.iter().all(|p| (p.visual.scale - 1.0).abs() < 1e-3)
                && ps
                    .iter()
                    .any(|p| p.id == WindowId(2) && p.desired.z_index > 0)
        },
    );
    let pose_a = poses.iter().find(|p| p.id == WindowId(1)).expect("pose A");
    let pose_b = poses.iter().find(|p| p.id == WindowId(2)).expect("pose B");

    // Pick a point inside A that is outside floating B to enter & lock A.
    let ax = f64::from(pose_a.visual.rect.x + 24.0);
    let ay = f64::from(pose_a.visual.rect.y + 48.0);
    harness
        .handle
        .send_pointer_motion(ax, ay)
        .expect("move pointer into A");
    harness
        .handle
        .send_pointer_button(0x110, true)
        .expect("click A press");
    harness
        .handle
        .send_pointer_button(0x110, false)
        .expect("click A release");
    pump_until(&mut queue_a, &mut client_a, Duration::from_secs(2), |c| {
        c.pointer_entered_surface.as_ref() == Some(&win_a.surface.id())
            && c.windows.get(&1).is_some_and(|w| w.activated)
    });

    let locked_pointer = client_a
        .pointer_constraints
        .as_ref()
        .expect("pointer constraints global")
        .lock_pointer(
            &win_a.surface,
            client_a.pointer.as_ref().expect("pointer A"),
            None,
            zwp_pointer_constraints_v1::Lifetime::Persistent,
            &qh_a,
            (),
        );
    win_a.surface.commit();
    pump_until(&mut queue_a, &mut client_a, Duration::from_secs(2), |c| {
        c.pointer_locked
    });

    // Move pointer_location inside overlapping floating B via cursor_position_hint while locked.
    let hint_x = f64::from(pose_b.visual.rect.x + pose_b.visual.rect.width * 0.5)
        - f64::from(pose_a.visual.rect.x);
    let hint_y = f64::from(pose_b.visual.rect.y + pose_b.visual.rect.height * 0.5)
        - f64::from(pose_a.visual.rect.y);
    locked_pointer.set_cursor_position_hint(hint_x, hint_y);
    win_a.surface.commit();
    queue_a.roundtrip(&mut client_a).expect("commit hint");
    queue_b.roundtrip(&mut client_b).expect("drain B");
    client_b.pointer_enter_count = 0;
    client_b.pointer_motion_count = 0;

    // Trigger layout dispatch + animation ticks while A stays focused and locked.
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+R").expect("parse Mod+R"))
        .expect("dispatch resize action while locked");
    std::thread::sleep(Duration::from_millis(80));
    queue_a.roundtrip(&mut client_a).expect("roundtrip A");
    queue_b.roundtrip(&mut client_b).expect("roundtrip B");

    assert!(
        client_a.pointer_locked && client_a.pointer_unlock_count == 0,
        "continuous pointer focus refresh must NOT break an active pointer lock"
    );
    assert_eq!(
        client_b.pointer_entered_surface, None,
        "overlapping window B must NOT receive wl_pointer.enter while A holds an active pointer lock"
    );
    assert_eq!(
        client_b.pointer_enter_count, 0,
        "overlapping window B must receive zero enter events while A is locked"
    );

    locked_pointer.destroy();
    win_b.destroy();
    win_a.destroy();
    let _ = w1_cleanup_noop(&mut queue_b, &mut client_b);
    let _ = w1_cleanup_noop(&mut queue_a, &mut client_a);
    harness.handle.stop().expect("clean headless shutdown");
}

#[derive(Debug, Default, Clone)]
struct TrackedSurfaceEvents {
    entered_outputs: Vec<String>,
    left_outputs: Vec<String>,
    preferred_buffer_scales: Vec<i32>,
    preferred_buffer_transforms: Vec<wl_output::Transform>,
    preferred_scales: Vec<u32>,
}

#[derive(Default)]
struct CursorScaleTestClient {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    seat: Option<wl_seat::WlSeat>,
    pointer: Option<wl_pointer::WlPointer>,
    fractional_scale_manager: Option<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1>,
    outputs: Vec<wl_output::WlOutput>,
    output_names: HashMap<ObjectId, String>,
    output_scales: HashMap<ObjectId, i32>,
    pending_configure_serial: Option<u32>,
    pointer_enter_serial: Option<u32>,
    pointer_entered_surface: Option<ObjectId>,
    surfaces: HashMap<u32, TrackedSurfaceEvents>,
}

impl CursorScaleTestClient {
    fn connect(handle: &HeadlessHandle) -> (Connection, EventQueue<Self>, Self) {
        let stream =
            UnixStream::connect(handle.socket_path()).expect("connect cursor scale client");
        let conn = Connection::from_socket(stream).expect("create Wayland connection");
        let mut queue = conn.new_event_queue::<Self>();
        let qh = queue.handle();
        let _reg = conn.display().get_registry(&qh, ());
        let mut state = Self::default();
        queue.roundtrip(&mut state).expect("registry roundtrip 1");
        queue.roundtrip(&mut state).expect("registry roundtrip 2");
        (conn, queue, state)
    }

    fn surface_events(&self, tag: u32) -> TrackedSurfaceEvents {
        self.surfaces.get(&tag).cloned().unwrap_or_default()
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for CursorScaleTestClient {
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
                "wl_seat" => {
                    state.seat =
                        Some(registry.bind::<wl_seat::WlSeat, _, _>(name, version.min(7), qh, ()));
                }
                "wp_fractional_scale_manager_v1" => {
                    state.fractional_scale_manager = Some(
                        registry.bind::<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1, _, _>(
                            name,
                            version.min(1),
                            qh,
                            (),
                        ),
                    );
                }
                "wl_output" => {
                    let out =
                        registry.bind::<wl_output::WlOutput, _, _>(name, version.min(4), qh, ());
                    state.outputs.push(out);
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for CursorScaleTestClient {
    fn event(
        state: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
            && caps.contains(wl_seat::Capability::Pointer)
            && state.pointer.is_none()
        {
            state.pointer = Some(seat.get_pointer(qh, ()));
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for CursorScaleTestClient {
    fn event(
        state: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter {
                serial, surface, ..
            } => {
                state.pointer_enter_serial = Some(serial);
                state.pointer_entered_surface = Some(surface.id());
            }
            wl_pointer::Event::Leave { .. } => {
                state.pointer_entered_surface = None;
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_output::WlOutput, ()> for CursorScaleTestClient {
    fn event(
        state: &mut Self,
        output: &wl_output::WlOutput,
        event: wl_output::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_output::Event::Name { name } => {
                state.output_names.insert(output.id(), name);
            }
            wl_output::Event::Scale { factor } => {
                state.output_scales.insert(output.id(), factor);
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_surface::WlSurface, u32> for CursorScaleTestClient {
    fn event(
        state: &mut Self,
        _: &wl_surface::WlSurface,
        event: wl_surface::Event,
        &tag: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let entry = state.surfaces.entry(tag).or_default();
        match event {
            wl_surface::Event::Enter { output } => {
                let name = state
                    .output_names
                    .get(&output.id())
                    .cloned()
                    .unwrap_or_else(|| format!("{:?}", output.id()));
                entry.entered_outputs.push(name);
            }
            wl_surface::Event::Leave { output } => {
                let name = state
                    .output_names
                    .get(&output.id())
                    .cloned()
                    .unwrap_or_else(|| format!("{:?}", output.id()));
                entry.left_outputs.push(name);
            }
            wl_surface::Event::PreferredBufferScale { factor } => {
                entry.preferred_buffer_scales.push(factor);
            }
            wl_surface::Event::PreferredBufferTransform {
                transform: WEnum::Value(t),
            } => {
                entry.preferred_buffer_transforms.push(t);
            }
            _ => {}
        }
    }
}

impl Dispatch<wp_fractional_scale_v1::WpFractionalScaleV1, u32> for CursorScaleTestClient {
    fn event(
        state: &mut Self,
        _: &wp_fractional_scale_v1::WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        &tag: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            state
                .surfaces
                .entry(tag)
                .or_default()
                .preferred_scales
                .push(scale);
        }
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for CursorScaleTestClient {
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

impl Dispatch<xdg_surface::XdgSurface, ()> for CursorScaleTestClient {
    fn event(
        state: &mut Self,
        _: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            state.pending_configure_serial = Some(serial);
        }
    }
}

wayland_client::delegate_noop!(CursorScaleTestClient: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(CursorScaleTestClient: ignore wl_shm::WlShm);
wayland_client::delegate_noop!(CursorScaleTestClient: ignore wl_shm_pool::WlShmPool);
wayland_client::delegate_noop!(CursorScaleTestClient: ignore wl_buffer::WlBuffer);
wayland_client::delegate_noop!(CursorScaleTestClient: ignore xdg_toplevel::XdgToplevel);
wayland_client::delegate_noop!(CursorScaleTestClient: ignore wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1);

fn pump_cursor_scale_until(
    queue: &mut EventQueue<CursorScaleTestClient>,
    state: &mut CursorScaleTestClient,
    timeout: Duration,
    mut predicate: impl FnMut(&CursorScaleTestClient) -> bool,
) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        queue.roundtrip(state).expect("cursor scale roundtrip");
        if predicate(state) {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!(
        "timed out waiting for cursor scale event: surfaces={:?}, pointer_enter_serial={:?}, pointer_entered_surface={:?}",
        state.surfaces, state.pointer_enter_serial, state.pointer_entered_surface,
    );
}

fn create_cursor_test_shm_buffer(
    shm: &wl_shm::WlShm,
    qh: &QueueHandle<CursorScaleTestClient>,
    w: i32,
    h: i32,
) -> (File, wl_shm_pool::WlShmPool, wl_buffer::WlBuffer) {
    let fd = rustix::fs::memfd_create("kylver-cursor-test-buf", MemfdFlags::CLOEXEC)
        .expect("create memfd");
    let mut memfd = File::from(fd);
    let stride = w * 4;
    memfd
        .write_all(&vec![0xff_u8; (stride * h) as usize])
        .expect("write shm bytes");
    let pool = shm.create_pool(memfd.as_fd(), stride * h, qh, ());
    let buffer = pool.create_buffer(0, w, h, stride, wl_shm::Format::Argb8888, qh, ());
    (memfd, pool, buffer)
}

#[test]
fn cursor_surface_enters_scaled_output_and_switches_or_hides_cleanly() {
    let harness = TestHarness::start(Size::new(1920, 1080));
    harness
        .handle
        .reconfigure_output(
            OutputId(1),
            OutputSummary {
                name: "kylver-0".to_owned(),
                width: 1920,
                height: 1080,
                refresh_mhz: 60_000,
                scale_120: 240,
                transform: 0,
                x: 0,
                y: 0,
                enabled: true,
                ..OutputSummary::default()
            },
        )
        .expect("reconfigure kylver-0 to 2.0x");

    let (_conn, mut queue, mut client) = CursorScaleTestClient::connect(&harness.handle);
    let qh = queue.handle();
    let compositor = client.compositor.clone().expect("wl_compositor");
    let shm = client.shm.clone().expect("wl_shm");
    let wm_base = client.wm_base.clone().expect("xdg_wm_base");
    let pointer = client.pointer.clone().expect("wl_pointer");
    let fs_mgr = client
        .fractional_scale_manager
        .clone()
        .expect("wp_fractional_scale_manager_v1");

    // Verify wl_output.scale = 2 is advertised for kylver-0.
    assert!(
        client.output_scales.values().any(|&s| s == 2),
        "expected wl_output.scale = 2 on kylver-0, got {:?}",
        client.output_scales
    );

    const TAG_TOPLEVEL: u32 = 1;
    const TAG_CURSOR_A: u32 = 2;
    const TAG_CURSOR_B: u32 = 3;

    let surface = compositor.create_surface(&qh, TAG_TOPLEVEL);
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg_surface.get_toplevel(&qh, ());
    let (_win_memfd, win_pool, win_buf) = create_cursor_test_shm_buffer(&shm, &qh, 400, 300);
    surface.commit();

    pump_cursor_scale_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        c.pending_configure_serial.is_some()
            && c.surface_events(TAG_TOPLEVEL)
                .entered_outputs
                .iter()
                .any(|n| n == "kylver-0")
    });
    let configure_serial = client
        .pending_configure_serial
        .take()
        .expect("configure serial");
    xdg_surface.ack_configure(configure_serial);
    surface.attach(Some(&win_buf), 0, 0);
    surface.commit();
    queue.roundtrip(&mut client).expect("commit toplevel");

    // Wait for window fade-in so hit-testing sees it, then move pointer inside.
    let pose = {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let poses = harness.handle.window_poses().expect("query poses");
            if let Some(p) = poses.into_iter().next()
                && p.visual.opacity > 0.5
            {
                break p;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for window visibility"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let px = f64::from(pose.visual.rect.x + pose.visual.rect.width * 0.5);
    let py = f64::from(pose.visual.rect.y + pose.visual.rect.height * 0.5);
    harness
        .handle
        .send_pointer_motion(px, py)
        .expect("move pointer into toplevel");

    pump_cursor_scale_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        c.pointer_enter_serial.is_some() && c.pointer_entered_surface == Some(surface.id())
    });
    let enter_serial = client.pointer_enter_serial.expect("pointer enter serial");

    // 1. Set cursor surface A (fractional scale requested BEFORE set_cursor).
    let cursor_a = compositor.create_surface(&qh, TAG_CURSOR_A);
    let cursor_a_fs = fs_mgr.get_fractional_scale(&cursor_a, &qh, TAG_CURSOR_A);
    let (_ca_memfd, ca_pool, ca_buf) = create_cursor_test_shm_buffer(&shm, &qh, 48, 48);
    cursor_a.set_buffer_scale(2);
    cursor_a.attach(Some(&ca_buf), 0, 0);
    cursor_a.commit();
    pointer.set_cursor(enter_serial, Some(&cursor_a), 0, 0);

    pump_cursor_scale_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        let ev = c.surface_events(TAG_CURSOR_A);
        ev.entered_outputs == vec!["kylver-0"]
            && ev.preferred_buffer_scales.last() == Some(&2)
            && ev.preferred_scales.last() == Some(&240)
    });

    // 2. Switch to cursor surface B BEFORE requesting wp_fractional_scale_v1:
    //    cursor A must leave kylver-0, and cursor B must immediately receive wl_surface.enter
    //    and preferred_buffer_scale(2) even without wp_fractional_scale_v1.
    let cursor_b = compositor.create_surface(&qh, TAG_CURSOR_B);
    let (_cb_memfd, cb_pool, cb_buf) = create_cursor_test_shm_buffer(&shm, &qh, 48, 48);
    cursor_b.set_buffer_scale(2);
    cursor_b.attach(Some(&cb_buf), 0, 0);
    cursor_b.commit();
    pointer.set_cursor(enter_serial, Some(&cursor_b), 0, 0);

    pump_cursor_scale_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        let ev_a = c.surface_events(TAG_CURSOR_A);
        let ev_b = c.surface_events(TAG_CURSOR_B);
        ev_a.left_outputs == vec!["kylver-0"]
            && ev_b.entered_outputs == vec!["kylver-0"]
            && ev_b.preferred_buffer_scales.last() == Some(&2)
    });

    // Requesting wp_fractional_scale_v1 after set_cursor must immediately report 240.
    let cursor_b_fs = fs_mgr.get_fractional_scale(&cursor_b, &qh, TAG_CURSOR_B);
    pump_cursor_scale_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        c.surface_events(TAG_CURSOR_B).preferred_scales.last() == Some(&240)
    });

    // 3. Hide cursor (surface = None): cursor B must leave kylver-0.
    pointer.set_cursor(enter_serial, None, 0, 0);
    pump_cursor_scale_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        c.surface_events(TAG_CURSOR_B).left_outputs == vec!["kylver-0"]
    });

    // 4. Re-activate cursor A, then destroy it while active: compositor must not retain dead handles.
    pointer.set_cursor(enter_serial, Some(&cursor_a), 0, 0);
    pump_cursor_scale_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        c.surface_events(TAG_CURSOR_A).entered_outputs == vec!["kylver-0", "kylver-0"]
    });
    cursor_a_fs.destroy();
    cursor_a.destroy();
    queue
        .roundtrip(&mut client)
        .expect("destroy active cursor A");

    // Re-activating cursor B after A's destruction must still cleanly enter kylver-0.
    pointer.set_cursor(enter_serial, Some(&cursor_b), 0, 0);
    pump_cursor_scale_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        c.surface_events(TAG_CURSOR_B).entered_outputs == vec!["kylver-0", "kylver-0"]
    });

    cursor_b_fs.destroy();
    cursor_b.destroy();
    ca_buf.destroy();
    ca_pool.destroy();
    cb_buf.destroy();
    cb_pool.destroy();
    toplevel.destroy();
    xdg_surface.destroy();
    win_buf.destroy();
    win_pool.destroy();
    surface.destroy();
    let _ = queue.roundtrip(&mut client);
    harness.handle.stop().expect("clean cursor scale shutdown");
}

#[test]
fn cursor_surface_tracks_pointer_crossing_different_scale_outputs_and_output_removal() {
    let harness = TestHarness::start_with_layout(Size::new(1280, 720), Some("kylver.floating"));

    // Add second output DP-2 at x = 1280 with 2.0x scale (1920x1080 -> logical 960x540).
    let out2_id = harness
        .handle
        .add_virtual_output(OutputSummary {
            name: "DP-2".to_owned(),
            width: 1920,
            height: 1080,
            refresh_mhz: 120_000,
            scale_120: 240,
            transform: 0,
            x: 1280,
            y: 0,
            enabled: true,
            ..OutputSummary::default()
        })
        .expect("add DP-2 at 2.0x");
    assert_eq!(out2_id, OutputId(2));

    let (_conn, mut queue, mut client) = CursorScaleTestClient::connect(&harness.handle);
    let qh = queue.handle();
    let compositor = client.compositor.clone().expect("wl_compositor");
    let shm = client.shm.clone().expect("wl_shm");
    let wm_base = client.wm_base.clone().expect("xdg_wm_base");
    let pointer = client.pointer.clone().expect("wl_pointer");
    let fs_mgr = client
        .fractional_scale_manager
        .clone()
        .expect("wp_fractional_scale_manager_v1");

    const TAG_TOPLEVEL: u32 = 1;
    const TAG_CURSOR: u32 = 2;

    let surface = compositor.create_surface(&qh, TAG_TOPLEVEL);
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg_surface.get_toplevel(&qh, ());
    let (_win_memfd, win_pool, win_buf) = create_cursor_test_shm_buffer(&shm, &qh, 600, 400);
    surface.commit();

    pump_cursor_scale_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        c.pending_configure_serial.is_some()
            && c.surface_events(TAG_TOPLEVEL)
                .entered_outputs
                .iter()
                .any(|n| n == "kylver-0")
    });
    let configure_serial = client
        .pending_configure_serial
        .take()
        .expect("configure serial");
    xdg_surface.ack_configure(configure_serial);
    surface.attach(Some(&win_buf), 0, 0);
    surface.commit();
    queue
        .roundtrip(&mut client)
        .expect("commit floating window");

    let pose = {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let poses = harness.handle.window_poses().expect("query poses");
            if let Some(p) = poses.into_iter().next()
                && p.visual.opacity > 0.5
            {
                break p;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for floating window fade-in"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    };

    // Drag the floating window so it straddles the boundary x = 1280 between kylver-0 and DP-2
    // while keeping its center on kylver-0 (workspace 1).
    let start_x = f64::from(pose.visual.rect.x + pose.visual.rect.width * 0.5);
    let start_y = f64::from(pose.visual.rect.y + pose.visual.rect.height * 0.5);
    const KEY_LEFTMETA: u32 = 125;
    const BTN_LEFT: u32 = 0x110;
    harness
        .handle
        .send_pointer_motion(start_x, start_y)
        .expect("move pointer onto window");
    harness
        .handle
        .send_key(KEY_LEFTMETA, true)
        .expect("press Mod");
    harness
        .handle
        .send_pointer_button(BTN_LEFT, true)
        .expect("begin drag");
    harness
        .handle
        .send_pointer_motion(1160.0, 260.0)
        .expect("drag window across boundary");
    harness
        .handle
        .send_pointer_button(BTN_LEFT, false)
        .expect("end drag");
    harness
        .handle
        .send_key(KEY_LEFTMETA, false)
        .expect("release Mod");

    // Wait for spring settle so the window spans both outputs around x = 1280.
    let straddling = {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let poses = harness.handle.window_poses().expect("query poses");
            if let Some(p) = poses.into_iter().next()
                && p.visual.rect.x < 1200.0
                && p.visual.rect.x + p.visual.rect.width > 1360.0
            {
                break p;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for straddling window pose"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let mid_y = f64::from(straddling.visual.rect.y + straddling.visual.rect.height * 0.5);

    // Place pointer on the kylver-0 (1.0x) half of the window and set a custom cursor surface.
    harness
        .handle
        .send_pointer_motion(1200.0, mid_y)
        .expect("move pointer to kylver-0 half");
    pump_cursor_scale_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        c.pointer_enter_serial.is_some() && c.pointer_entered_surface == Some(surface.id())
    });
    let enter_serial = client.pointer_enter_serial.expect("pointer enter serial");

    let cursor = compositor.create_surface(&qh, TAG_CURSOR);
    let cursor_fs = fs_mgr.get_fractional_scale(&cursor, &qh, TAG_CURSOR);
    let (_c_memfd, c_pool, c_buf) = create_cursor_test_shm_buffer(&shm, &qh, 24, 24);
    cursor.attach(Some(&c_buf), 0, 0);
    cursor.commit();
    pointer.set_cursor(enter_serial, Some(&cursor), 0, 0);

    pump_cursor_scale_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        let ev = c.surface_events(TAG_CURSOR);
        ev.entered_outputs == vec!["kylver-0"]
            && ev.preferred_scales.last() == Some(&120)
            && ev.preferred_buffer_scales.last() == Some(&1)
    });

    // Move pointer across into the DP-2 (2.0x) half of the same window: cursor stays active and
    // must leave kylver-0, enter DP-2, and update preferred scale to 240 / 2.
    harness
        .handle
        .send_pointer_motion(1360.0, mid_y)
        .expect("move pointer to DP-2 half");
    pump_cursor_scale_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        let ev = c.surface_events(TAG_CURSOR);
        ev.left_outputs.last().map(String::as_str) == Some("kylver-0")
            && ev.entered_outputs.last().map(String::as_str) == Some("DP-2")
            && ev.preferred_scales.last() == Some(&240)
            && ev.preferred_buffer_scales.last() == Some(&2)
    });

    // Move pointer back to kylver-0 (1.0x): must leave DP-2, enter kylver-0, scale back to 120 / 1.
    harness
        .handle
        .send_pointer_motion(1200.0, mid_y)
        .expect("move pointer back to kylver-0 half");
    pump_cursor_scale_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        let ev = c.surface_events(TAG_CURSOR);
        ev.left_outputs.last().map(String::as_str) == Some("DP-2")
            && ev.entered_outputs.last().map(String::as_str) == Some("kylver-0")
            && ev.preferred_scales.last() == Some(&120)
            && ev.preferred_buffer_scales.last() == Some(&1)
    });

    // Cross back to DP-2, then hot-unplug DP-2: cursor must leave DP-2, enter kylver-0, and
    // drop preferred scale back to 120 / 1.
    harness
        .handle
        .send_pointer_motion(1360.0, mid_y)
        .expect("move pointer to DP-2 before removal");
    pump_cursor_scale_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        let ev = c.surface_events(TAG_CURSOR);
        ev.entered_outputs.last().map(String::as_str) == Some("DP-2")
            && ev.preferred_scales.last() == Some(&240)
    });

    assert!(
        harness
            .handle
            .remove_virtual_output(out2_id)
            .expect("remove DP-2")
    );
    pump_cursor_scale_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        let ev = c.surface_events(TAG_CURSOR);
        ev.left_outputs.last().map(String::as_str) == Some("DP-2")
            && ev.entered_outputs.last().map(String::as_str) == Some("kylver-0")
            && ev.preferred_scales.last() == Some(&120)
            && ev.preferred_buffer_scales.last() == Some(&1)
    });

    cursor_fs.destroy();
    cursor.destroy();
    c_buf.destroy();
    c_pool.destroy();
    toplevel.destroy();
    xdg_surface.destroy();
    win_buf.destroy();
    win_pool.destroy();
    surface.destroy();
    let _ = queue.roundtrip(&mut client);
    harness
        .handle
        .stop()
        .expect("clean cross-output cursor shutdown");
}

#[test]
fn cursor_surface_updates_preferred_scale_and_transform_on_live_output_reconfigure() {
    let harness = TestHarness::start(Size::new(1920, 1080));

    let (_conn, mut queue, mut client) = CursorScaleTestClient::connect(&harness.handle);
    let qh = queue.handle();
    let compositor = client.compositor.clone().expect("wl_compositor");
    let shm = client.shm.clone().expect("wl_shm");
    let wm_base = client.wm_base.clone().expect("xdg_wm_base");
    let pointer = client.pointer.clone().expect("wl_pointer");
    let fs_mgr = client
        .fractional_scale_manager
        .clone()
        .expect("wp_fractional_scale_manager_v1");

    const TAG_TOPLEVEL: u32 = 1;
    const TAG_CURSOR: u32 = 2;

    let surface = compositor.create_surface(&qh, TAG_TOPLEVEL);
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg_surface.get_toplevel(&qh, ());
    let (_win_memfd, win_pool, win_buf) = create_cursor_test_shm_buffer(&shm, &qh, 400, 300);
    surface.commit();

    pump_cursor_scale_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        c.pending_configure_serial.is_some()
    });
    let configure_serial = client
        .pending_configure_serial
        .take()
        .expect("configure serial");
    xdg_surface.ack_configure(configure_serial);
    surface.attach(Some(&win_buf), 0, 0);
    surface.commit();
    queue.roundtrip(&mut client).expect("commit toplevel");

    let pose = {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let poses = harness.handle.window_poses().expect("query poses");
            if let Some(p) = poses.into_iter().next()
                && p.visual.opacity > 0.5
            {
                break p;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for window fade-in"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let px = f64::from(pose.visual.rect.x + pose.visual.rect.width * 0.5);
    let py = f64::from(pose.visual.rect.y + pose.visual.rect.height * 0.5);
    harness
        .handle
        .send_pointer_motion(px, py)
        .expect("move pointer into toplevel");
    pump_cursor_scale_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        c.pointer_enter_serial.is_some() && c.pointer_entered_surface == Some(surface.id())
    });
    let enter_serial = client.pointer_enter_serial.expect("pointer enter serial");

    let cursor = compositor.create_surface(&qh, TAG_CURSOR);
    let cursor_fs = fs_mgr.get_fractional_scale(&cursor, &qh, TAG_CURSOR);
    let (_c_memfd, c_pool, c_buf) = create_cursor_test_shm_buffer(&shm, &qh, 24, 24);
    cursor.attach(Some(&c_buf), 0, 0);
    cursor.commit();
    pointer.set_cursor(enter_serial, Some(&cursor), 0, 0);

    pump_cursor_scale_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        let ev = c.surface_events(TAG_CURSOR);
        ev.entered_outputs == vec!["kylver-0"]
            && ev.preferred_scales.last() == Some(&120)
            && ev.preferred_buffer_scales.last() == Some(&1)
    });

    // Live reconfigure output to 1.5x (180) + 90-degree transform while cursor surface is active.
    harness
        .handle
        .reconfigure_output(
            OutputId(1),
            OutputSummary {
                name: "kylver-0".to_owned(),
                width: 1920,
                height: 1080,
                refresh_mhz: 60_000,
                scale_120: 180,
                transform: 1,
                x: 0,
                y: 0,
                enabled: true,
                ..OutputSummary::default()
            },
        )
        .expect("reconfigure kylver-0 to 1.5x rotated 90");

    pump_cursor_scale_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        let ev = c.surface_events(TAG_CURSOR);
        ev.preferred_scales.last() == Some(&180)
            && ev.preferred_buffer_scales.last() == Some(&2)
            && ev.preferred_buffer_transforms.last() == Some(&wl_output::Transform::_90)
    });

    // Live reconfigure output to 2.0x (240) + Normal transform.
    harness
        .handle
        .reconfigure_output(
            OutputId(1),
            OutputSummary {
                name: "kylver-0".to_owned(),
                width: 1920,
                height: 1080,
                refresh_mhz: 60_000,
                scale_120: 240,
                transform: 0,
                x: 0,
                y: 0,
                enabled: true,
                ..OutputSummary::default()
            },
        )
        .expect("reconfigure kylver-0 to 2.0x normal");

    pump_cursor_scale_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        let ev = c.surface_events(TAG_CURSOR);
        ev.preferred_scales.last() == Some(&240)
            && ev.preferred_buffer_scales.last() == Some(&2)
            && ev.preferred_buffer_transforms.last() == Some(&wl_output::Transform::Normal)
    });

    cursor_fs.destroy();
    cursor.destroy();
    c_buf.destroy();
    c_pool.destroy();
    toplevel.destroy();
    xdg_surface.destroy();
    win_buf.destroy();
    win_pool.destroy();
    surface.destroy();
    let _ = queue.roundtrip(&mut client);
    harness
        .handle
        .stop()
        .expect("clean live reconfigure cursor shutdown");
}

#[test]
fn clipboard_selection_cleared_when_owner_disconnects() {
    let harness = TestHarness::start(Size::new(1000, 600));
    let (conn_a, mut queue_a, mut state_a) = harness.connect();
    let qh_a = queue_a.handle();
    let (_conn_b, mut queue_b, mut state_b) = harness.connect();
    let qh_b = queue_b.handle();

    state_a.keyboard = Some(
        state_a
            .seat
            .as_ref()
            .expect("seat A")
            .get_keyboard(&qh_a, ()),
    );
    state_a.data_device = Some(
        state_a
            .data_device_manager
            .as_ref()
            .expect("ddm A")
            .get_data_device(state_a.seat.as_ref().expect("seat A"), &qh_a, ()),
    );
    state_b.keyboard = Some(
        state_b
            .seat
            .as_ref()
            .expect("seat B")
            .get_keyboard(&qh_b, ()),
    );
    state_b.data_device = Some(
        state_b
            .data_device_manager
            .as_ref()
            .expect("ddm B")
            .get_data_device(state_b.seat.as_ref().expect("seat B"), &qh_b, ()),
    );

    // 1. Client A maps a window, takes keyboard focus, and sets clipboard selection.
    let win_a = ManagedTestWindow::create(1, &mut state_a, &qh_a);
    pump_until(&mut queue_a, &mut state_a, Duration::from_secs(2), |s| {
        s.windows.get(&1).is_some_and(|w| w.last_size.is_some())
    });
    win_a.ack_and_attach(&mut state_a);
    pump_until(&mut queue_a, &mut state_a, Duration::from_secs(2), |s| {
        s.keyboard_entered && s.last_keyboard_enter_serial.is_some()
    });
    let serial_a = state_a.last_keyboard_enter_serial.expect("serial A");

    let source_a = state_a
        .data_device_manager
        .as_ref()
        .expect("ddm A")
        .create_data_source(&qh_a, ());
    source_a.offer("text/plain".to_owned());
    state_a
        .data_device
        .as_ref()
        .expect("dd A")
        .set_selection(Some(&source_a), serial_a);
    queue_a
        .roundtrip(&mut state_a)
        .expect("roundtrip A set_selection");

    // 2. Client B maps a window, takes focus, and receives the selection offer.
    let win_b = ManagedTestWindow::create(2, &mut state_b, &qh_b);
    pump_until(&mut queue_b, &mut state_b, Duration::from_secs(2), |s| {
        s.windows.get(&2).is_some_and(|w| w.last_size.is_some())
    });
    win_b.ack_and_attach(&mut state_b);
    pump_until(&mut queue_b, &mut state_b, Duration::from_secs(2), |s| {
        s.clipboard_selection_events.last() == Some(&true)
    });
    assert!(state_b.clipboard_selection_offer.is_some());

    // 3. Client A disconnects abruptly (socket shut down & resources dropped).
    drop(source_a);
    drop(win_a);
    drop(queue_a);
    drop(state_a);
    drop(conn_a);

    // 4. Client B must promptly receive wl_data_device.selection(None).
    pump_until(&mut queue_b, &mut state_b, Duration::from_secs(2), |s| {
        s.clipboard_selection_events.last() == Some(&false)
    });
    assert!(
        state_b.clipboard_selection_offer.is_none(),
        "Client B must receive wl_data_device.selection(None) when owner disconnects; events={:?}",
        state_b.clipboard_selection_events
    );

    win_b.destroy();
    let _ = w1_cleanup_noop(&mut queue_b, &mut state_b);
    harness.handle.stop().expect("clean shutdown");
}

#[test]
fn clipboard_selection_cleared_when_live_owner_destroys_data_source() {
    let harness = TestHarness::start(Size::new(1000, 600));
    let (_conn_a, mut queue_a, mut state_a) = harness.connect();
    let qh_a = queue_a.handle();
    let (_conn_b, mut queue_b, mut state_b) = harness.connect();
    let qh_b = queue_b.handle();

    // Even when Client A answers eager snapshot sends with a non-empty payload,
    // explicitly destroying wl_data_source while still connected must clear the selection
    // rather than leaving a dead offer or resurrecting a destroyed source.
    state_a.dnd_payload_to_send = Some("live-client-copied".to_owned());
    state_a.keyboard = Some(
        state_a
            .seat
            .as_ref()
            .expect("seat A")
            .get_keyboard(&qh_a, ()),
    );
    state_a.data_device = Some(
        state_a
            .data_device_manager
            .as_ref()
            .expect("ddm A")
            .get_data_device(state_a.seat.as_ref().expect("seat A"), &qh_a, ()),
    );
    state_b.keyboard = Some(
        state_b
            .seat
            .as_ref()
            .expect("seat B")
            .get_keyboard(&qh_b, ()),
    );
    state_b.data_device = Some(
        state_b
            .data_device_manager
            .as_ref()
            .expect("ddm B")
            .get_data_device(state_b.seat.as_ref().expect("seat B"), &qh_b, ()),
    );

    let win_a = ManagedTestWindow::create(1, &mut state_a, &qh_a);
    pump_until(&mut queue_a, &mut state_a, Duration::from_secs(2), |s| {
        s.windows.get(&1).is_some_and(|w| w.last_size.is_some())
    });
    win_a.ack_and_attach(&mut state_a);
    pump_until(&mut queue_a, &mut state_a, Duration::from_secs(2), |s| {
        s.keyboard_entered && s.last_keyboard_enter_serial.is_some()
    });
    let serial_a = state_a.last_keyboard_enter_serial.expect("serial A");

    let source_a = state_a
        .data_device_manager
        .as_ref()
        .expect("ddm A")
        .create_data_source(&qh_a, ());
    source_a.offer("text/plain".to_owned());
    state_a
        .data_device
        .as_ref()
        .expect("dd A")
        .set_selection(Some(&source_a), serial_a);
    queue_a
        .roundtrip(&mut state_a)
        .expect("roundtrip A set_selection");

    // Pump A once more so it handles any eager snapshot `send` event.
    std::thread::sleep(Duration::from_millis(25));
    queue_a
        .roundtrip(&mut state_a)
        .expect("roundtrip A snapshot");

    let win_b = ManagedTestWindow::create(2, &mut state_b, &qh_b);
    pump_until(&mut queue_b, &mut state_b, Duration::from_secs(2), |s| {
        s.windows.get(&2).is_some_and(|w| w.last_size.is_some())
    });
    win_b.ack_and_attach(&mut state_b);
    pump_until(&mut queue_b, &mut state_b, Duration::from_secs(2), |s| {
        s.clipboard_selection_events.last() == Some(&true)
    });

    // Client A stays connected, but explicitly destroys its wl_data_source.
    source_a.destroy();
    queue_a
        .roundtrip(&mut state_a)
        .expect("roundtrip A destroy source");

    pump_until(&mut queue_b, &mut state_b, Duration::from_secs(2), |s| {
        s.clipboard_selection_events.last() == Some(&false)
    });
    assert!(
        state_b.clipboard_selection_offer.is_none(),
        "Client B must receive wl_data_device.selection(None) when owner destroys wl_data_source; events={:?}",
        state_b.clipboard_selection_events
    );

    win_a.destroy();
    win_b.destroy();
    let _ = w1_cleanup_noop(&mut queue_a, &mut state_a);
    let _ = w1_cleanup_noop(&mut queue_b, &mut state_b);
    harness.handle.stop().expect("clean shutdown");
}

#[test]
fn clipboard_selection_not_cleared_when_superseded_owner_disconnects() {
    let harness = TestHarness::start(Size::new(1000, 600));
    let (conn_a, mut queue_a, mut state_a) = harness.connect();
    let qh_a = queue_a.handle();
    let (_conn_b, mut queue_b, mut state_b) = harness.connect();
    let qh_b = queue_b.handle();

    state_a.keyboard = Some(
        state_a
            .seat
            .as_ref()
            .expect("seat A")
            .get_keyboard(&qh_a, ()),
    );
    state_a.data_device = Some(
        state_a
            .data_device_manager
            .as_ref()
            .expect("ddm A")
            .get_data_device(state_a.seat.as_ref().expect("seat A"), &qh_a, ()),
    );
    state_b.keyboard = Some(
        state_b
            .seat
            .as_ref()
            .expect("seat B")
            .get_keyboard(&qh_b, ()),
    );
    state_b.data_device = Some(
        state_b
            .data_device_manager
            .as_ref()
            .expect("ddm B")
            .get_data_device(state_b.seat.as_ref().expect("seat B"), &qh_b, ()),
    );

    let win_a = ManagedTestWindow::create(1, &mut state_a, &qh_a);
    pump_until(&mut queue_a, &mut state_a, Duration::from_secs(2), |s| {
        s.windows.get(&1).is_some_and(|w| w.last_size.is_some())
    });
    win_a.ack_and_attach(&mut state_a);
    pump_until(&mut queue_a, &mut state_a, Duration::from_secs(2), |s| {
        s.keyboard_entered && s.last_keyboard_enter_serial.is_some()
    });
    let serial_a = state_a.last_keyboard_enter_serial.expect("serial A");

    let source_a = state_a
        .data_device_manager
        .as_ref()
        .expect("ddm A")
        .create_data_source(&qh_a, ());
    source_a.offer("text/plain".to_owned());
    state_a
        .data_device
        .as_ref()
        .expect("dd A")
        .set_selection(Some(&source_a), serial_a);
    queue_a.roundtrip(&mut state_a).expect("roundtrip A");

    // Client B maps, takes focus, and takes over clipboard ownership.
    let win_b = ManagedTestWindow::create(2, &mut state_b, &qh_b);
    pump_until(&mut queue_b, &mut state_b, Duration::from_secs(2), |s| {
        s.windows.get(&2).is_some_and(|w| w.last_size.is_some())
    });
    win_b.ack_and_attach(&mut state_b);
    pump_until(&mut queue_b, &mut state_b, Duration::from_secs(2), |s| {
        s.keyboard_entered && s.last_keyboard_enter_serial.is_some()
    });
    let serial_b = state_b.last_keyboard_enter_serial.expect("serial B");

    let source_b = state_b
        .data_device_manager
        .as_ref()
        .expect("ddm B")
        .create_data_source(&qh_b, ());
    source_b.offer("text/plain".to_owned());
    state_b
        .data_device
        .as_ref()
        .expect("dd B")
        .set_selection(Some(&source_b), serial_b);
    queue_b
        .roundtrip(&mut state_b)
        .expect("roundtrip B takeover");
    pump_until(&mut queue_b, &mut state_b, Duration::from_secs(2), |s| {
        s.clipboard_selection_events.last() == Some(&true)
    });
    let events_before_a_exit = state_b.clipboard_selection_events.len();

    // Previous owner A disconnects.
    drop(source_a);
    drop(win_a);
    drop(queue_a);
    drop(state_a);
    drop(conn_a);

    // Wait a few event-loop ticks and verify Client B's clipboard was NOT cleared.
    std::thread::sleep(Duration::from_millis(80));
    queue_b
        .roundtrip(&mut state_b)
        .expect("roundtrip B after A exit");
    assert_eq!(
        state_b.clipboard_selection_events.len(),
        events_before_a_exit,
        "disconnecting superseded owner A must not emit selection(None) to B; events={:?}",
        state_b.clipboard_selection_events
    );
    assert!(state_b.clipboard_selection_offer.is_some());

    source_b.destroy();
    win_b.destroy();
    let _ = w1_cleanup_noop(&mut queue_b, &mut state_b);
    harness.handle.stop().expect("clean shutdown");
}

#[test]
fn primary_selection_cleared_on_owner_disconnect_and_source_destroy_but_not_after_takeover() {
    let harness = TestHarness::start(Size::new(1000, 600));
    let (conn_a, mut queue_a, mut state_a) = harness.connect();
    let qh_a = queue_a.handle();
    let (_conn_b, mut queue_b, mut state_b) = harness.connect();
    let qh_b = queue_b.handle();

    state_a.keyboard = Some(
        state_a
            .seat
            .as_ref()
            .expect("seat A")
            .get_keyboard(&qh_a, ()),
    );
    state_a.primary_selection_device = Some(
        state_a
            .primary_selection_manager
            .as_ref()
            .expect("psm A")
            .get_device(state_a.seat.as_ref().expect("seat A"), &qh_a, ()),
    );
    state_b.keyboard = Some(
        state_b
            .seat
            .as_ref()
            .expect("seat B")
            .get_keyboard(&qh_b, ()),
    );
    state_b.primary_selection_device = Some(
        state_b
            .primary_selection_manager
            .as_ref()
            .expect("psm B")
            .get_device(state_b.seat.as_ref().expect("seat B"), &qh_b, ()),
    );

    // 1. Client A maps, takes focus, sets primary selection source_a1.
    let win_a = ManagedTestWindow::create(1, &mut state_a, &qh_a);
    pump_until(&mut queue_a, &mut state_a, Duration::from_secs(2), |s| {
        s.windows.get(&1).is_some_and(|w| w.last_size.is_some())
    });
    win_a.ack_and_attach(&mut state_a);
    pump_until(&mut queue_a, &mut state_a, Duration::from_secs(2), |s| {
        s.keyboard_entered && s.last_keyboard_enter_serial.is_some()
    });
    let serial_a = state_a.last_keyboard_enter_serial.expect("serial A");

    let source_a1 = state_a
        .primary_selection_manager
        .as_ref()
        .expect("psm A")
        .create_source(&qh_a, ());
    source_a1.offer("text/plain".to_owned());
    state_a
        .primary_selection_device
        .as_ref()
        .expect("psd A")
        .set_selection(Some(&source_a1), serial_a);
    queue_a
        .roundtrip(&mut state_a)
        .expect("roundtrip A primary1");

    // 2. Client B maps, takes focus, receives primary selection offer.
    let win_b = ManagedTestWindow::create(2, &mut state_b, &qh_b);
    pump_until(&mut queue_b, &mut state_b, Duration::from_secs(2), |s| {
        s.windows.get(&2).is_some_and(|w| w.last_size.is_some())
    });
    win_b.ack_and_attach(&mut state_b);
    pump_until(&mut queue_b, &mut state_b, Duration::from_secs(2), |s| {
        s.primary_selection_events.last() == Some(&true)
    });

    // 3. Client A explicitly destroys source_a1 while still connected -> B receives selection(None).
    source_a1.destroy();
    queue_a
        .roundtrip(&mut state_a)
        .expect("roundtrip A destroy primary1");
    pump_until(&mut queue_b, &mut state_b, Duration::from_secs(2), |s| {
        s.primary_selection_events.last() == Some(&false)
    });
    assert!(
        state_b.primary_selection_offer.is_none(),
        "Client B must receive primary selection(None) when owner destroys source; events={:?}",
        state_b.primary_selection_events
    );

    // 4. Focus back to A via Mod+Tab, set source_a2, then focus B via Mod+Tab
    //    and disconnect A -> B receives primary selection(None).
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+Tab").expect("parse Mod+Tab"))
        .expect("focus A via Mod+Tab");
    pump_until(&mut queue_a, &mut state_a, Duration::from_secs(2), |s| {
        s.keyboard_entered
    });
    // Drain Client B's keyboard Leave before focusing back onto B.
    pump_until(&mut queue_b, &mut state_b, Duration::from_secs(2), |s| {
        !s.keyboard_entered
    });
    let serial_a2 = state_a.last_keyboard_enter_serial.expect("serial A2");

    let source_a2 = state_a
        .primary_selection_manager
        .as_ref()
        .expect("psm A")
        .create_source(&qh_a, ());
    source_a2.offer("text/plain".to_owned());
    state_a
        .primary_selection_device
        .as_ref()
        .expect("psd A")
        .set_selection(Some(&source_a2), serial_a2);
    queue_a
        .roundtrip(&mut state_a)
        .expect("roundtrip A primary2");

    // Focus B via Mod+Tab.
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+Tab").expect("parse Mod+Tab"))
        .expect("focus B via Mod+Tab");
    pump_until(&mut queue_b, &mut state_b, Duration::from_secs(2), |s| {
        s.keyboard_entered && s.primary_selection_events.last() == Some(&true)
    });

    // Disconnect A -> B must receive primary selection(None).
    drop(source_a2);
    drop(win_a);
    drop(queue_a);
    drop(state_a);
    drop(conn_a);

    pump_until(&mut queue_b, &mut state_b, Duration::from_secs(2), |s| {
        s.primary_selection_events.last() == Some(&false)
    });
    assert!(
        state_b.primary_selection_offer.is_none(),
        "Client B must receive primary selection(None) when owner disconnects; events={:?}",
        state_b.primary_selection_events
    );

    // 5. Connect Client C, C takes primary, then B takes over primary, then C disconnects ->
    //    B's primary selection must NOT be cleared.
    let (conn_c, mut queue_c, mut state_c) = harness.connect();
    let qh_c = queue_c.handle();
    state_c.keyboard = Some(
        state_c
            .seat
            .as_ref()
            .expect("seat C")
            .get_keyboard(&qh_c, ()),
    );
    state_c.primary_selection_device = Some(
        state_c
            .primary_selection_manager
            .as_ref()
            .expect("psm C")
            .get_device(state_c.seat.as_ref().expect("seat C"), &qh_c, ()),
    );
    let win_c = ManagedTestWindow::create(3, &mut state_c, &qh_c);
    pump_until(&mut queue_c, &mut state_c, Duration::from_secs(2), |s| {
        s.windows.get(&3).is_some_and(|w| w.last_size.is_some())
    });
    win_c.ack_and_attach(&mut state_c);
    pump_until(&mut queue_c, &mut state_c, Duration::from_secs(2), |s| {
        s.keyboard_entered && s.last_keyboard_enter_serial.is_some()
    });
    let serial_c = state_c.last_keyboard_enter_serial.expect("serial C");
    let source_c = state_c
        .primary_selection_manager
        .as_ref()
        .expect("psm C")
        .create_source(&qh_c, ());
    source_c.offer("text/plain".to_owned());
    state_c
        .primary_selection_device
        .as_ref()
        .expect("psd C")
        .set_selection(Some(&source_c), serial_c);
    queue_c
        .roundtrip(&mut state_c)
        .expect("roundtrip C primary");
    // Drain Client B's keyboard Leave (from C mapping and taking focus) before focusing B.
    pump_until(&mut queue_b, &mut state_b, Duration::from_secs(2), |s| {
        !s.keyboard_entered
    });

    // Focus B via Mod+Tab (toggles focus from C back to B).
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+Tab").expect("parse Mod+Tab"))
        .expect("focus B via Mod+Tab");
    pump_until(&mut queue_b, &mut state_b, Duration::from_secs(2), |s| {
        s.keyboard_entered && s.last_keyboard_enter_serial.is_some()
    });
    let serial_b = state_b.last_keyboard_enter_serial.expect("serial B");
    let source_b = state_b
        .primary_selection_manager
        .as_ref()
        .expect("psm B")
        .create_source(&qh_b, ());
    source_b.offer("text/plain".to_owned());
    state_b
        .primary_selection_device
        .as_ref()
        .expect("psd B")
        .set_selection(Some(&source_b), serial_b);
    queue_b
        .roundtrip(&mut state_b)
        .expect("roundtrip B primary takeover");
    pump_until(&mut queue_b, &mut state_b, Duration::from_secs(2), |s| {
        s.primary_selection_events.last() == Some(&true)
    });
    let primary_events_before_c_exit = state_b.primary_selection_events.len();

    drop(source_c);
    drop(win_c);
    drop(queue_c);
    drop(state_c);
    drop(conn_c);

    std::thread::sleep(Duration::from_millis(80));
    queue_b
        .roundtrip(&mut state_b)
        .expect("roundtrip B after C exit");
    assert_eq!(
        state_b.primary_selection_events.len(),
        primary_events_before_c_exit,
        "disconnecting superseded primary owner C must not clear B's primary selection; events={:?}",
        state_b.primary_selection_events
    );
    assert!(state_b.primary_selection_offer.is_some());

    source_b.destroy();
    win_b.destroy();
    let _ = w1_cleanup_noop(&mut queue_b, &mut state_b);
    harness.handle.stop().expect("clean shutdown");
}

#[test]
fn pointer_focus_moves_to_surface_under_cursor_after_button_release() {
    const BTN_LEFT: u32 = 0x110;

    let harness = TestHarness::start_with_layout(Size::new(1280, 720), Some("kylver.dwindle"));
    let (_conn_a, mut queue_a, mut state_a) = harness.connect();
    let qh_a = queue_a.handle();
    let (_conn_b, mut queue_b, mut state_b) = harness.connect();
    let qh_b = queue_b.handle();

    state_a.pointer = Some(
        state_a
            .seat
            .as_ref()
            .expect("seat A")
            .get_pointer(&qh_a, ()),
    );
    state_b.pointer = Some(
        state_b
            .seat
            .as_ref()
            .expect("seat B")
            .get_pointer(&qh_b, ()),
    );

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

    // Wait for both tiled windows to settle side by side in kylver.dwindle.
    let poses = wait_for_poses(
        &harness.handle,
        &mut queue_a,
        &mut state_a,
        Duration::from_secs(2),
        |poses| {
            poses.len() == 2
                && poses.iter().all(|p| {
                    p.visual.rect.width > 100.0
                        && (p.visual.rect.x - p.desired.rect.x).abs() < 2.0
                        && (p.visual.rect.width - p.desired.rect.width).abs() < 2.0
                })
        },
    );
    let mut sorted = poses;
    sorted.sort_by(|a, b| {
        a.visual
            .rect
            .x
            .partial_cmp(&b.visual.rect.x)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let left_rect = sorted[0].visual.rect;
    let right_rect = sorted[1].visual.rect;
    let left_pt = (
        f64::from(left_rect.x + left_rect.width * 0.5),
        f64::from(left_rect.y + left_rect.height * 0.5),
    );
    let right_pt = (
        f64::from(right_rect.x + right_rect.width * 0.5),
        f64::from(right_rect.y + right_rect.height * 0.5),
    );

    // Determine which client owns the left tile vs the right tile by hovering left_pt first.
    harness
        .handle
        .send_pointer_motion(left_pt.0, left_pt.1)
        .expect("hover left");
    std::thread::sleep(Duration::from_millis(50));
    queue_a.roundtrip(&mut state_a).expect("rt A hover");
    queue_b.roundtrip(&mut state_b).expect("rt B hover");

    let ((origin_q, origin_s, origin_pt), (target_q, target_s, target_pt)) =
        if state_a.pointer_entered_surface.is_some() {
            (
                (&mut queue_a, &mut state_a, left_pt),
                (&mut queue_b, &mut state_b, right_pt),
            )
        } else {
            assert!(
                state_b.pointer_entered_surface.is_some(),
                "left tile must enter one of the two clients"
            );
            (
                (&mut queue_b, &mut state_b, left_pt),
                (&mut queue_a, &mut state_a, right_pt),
            )
        };

    // 1. Press BTN_LEFT over origin window A.
    let _ = origin_pt;
    harness
        .handle
        .send_pointer_button(BTN_LEFT, true)
        .expect("press over A");
    pump_until(origin_q, origin_s, Duration::from_secs(2), |s| {
        s.pointer_buttons
            .contains(&(BTN_LEFT, wl_pointer::ButtonState::Pressed))
    });

    // 2. Drag pointer onto target window B while BTN_LEFT stays held -> implicit grab keeps focus on A.
    harness
        .handle
        .send_pointer_motion(target_pt.0, target_pt.1)
        .expect("drag onto B");
    std::thread::sleep(Duration::from_millis(50));
    origin_q.roundtrip(origin_s).expect("rt A drag");
    target_q.roundtrip(target_s).expect("rt B drag");
    assert!(
        origin_s.pointer_entered_surface.is_some(),
        "origin window A must retain wl_pointer focus during implicit button grab"
    );
    assert!(
        target_s.pointer_entered_surface.is_none(),
        "target window B must NOT receive wl_pointer.enter while button is held"
    );

    // 3. Release BTN_LEFT over B WITHOUT any further pointer motion -> A must immediately receive
    //    wl_pointer.leave and B must immediately receive wl_pointer.enter.
    harness
        .handle
        .send_pointer_button(BTN_LEFT, false)
        .expect("release over B");
    pump_until(origin_q, origin_s, Duration::from_secs(2), |s| {
        s.pointer_buttons
            .contains(&(BTN_LEFT, wl_pointer::ButtonState::Released))
            && s.pointer_entered_surface.is_none()
    });
    pump_until(target_q, target_s, Duration::from_secs(2), |s| {
        s.pointer_entered_surface.is_some()
    });

    // 4. Scroll immediately without moving the cursor -> scroll must be delivered to B, NOT A.
    origin_s.pointer_axis_events.clear();
    target_s.pointer_axis_events.clear();
    harness
        .handle
        .send_pointer_axis(0.0, 15.0)
        .expect("scroll over B after release");
    pump_until(target_q, target_s, Duration::from_secs(2), |s| {
        !s.pointer_axis_events.is_empty()
    });
    origin_q.roundtrip(origin_s).expect("rt A after scroll");
    assert!(
        origin_s.pointer_axis_events.is_empty(),
        "scroll after button release must NOT go to press-origin surface A: {:?}",
        origin_s.pointer_axis_events
    );
    assert_eq!(
        target_s.pointer_axis_events[0].0,
        wl_pointer::Axis::VerticalScroll
    );
    assert!((target_s.pointer_axis_events[0].1 - 15.0).abs() < 1e-6);

    win_b.destroy();
    win_a.destroy();
    let _ = w1_cleanup_noop(&mut queue_a, &mut state_a);
    let _ = w1_cleanup_noop(&mut queue_b, &mut state_b);
    harness.handle.stop().expect("clean shutdown");
}

#[test]
fn negative_and_zero_size_wl_region_does_not_panic_compositor() {
    let harness = TestHarness::start(Size::new(1000, 600));
    let (_conn, mut queue, mut state) = harness.connect();
    let qh = queue.handle();

    let win = ManagedTestWindow::create(1, &mut state, &qh);
    pump_until(&mut queue, &mut state, Duration::from_secs(2), |s| {
        s.windows.get(&1).is_some_and(|w| w.last_size.is_some())
    });
    win.ack_and_attach(&mut state);
    queue.roundtrip(&mut state).expect("initial map roundtrip");

    let compositor = state.compositor.clone().expect("wl_compositor");

    // 1. Negative width/height on both `add` and `subtract` (LibreOffice sends (-1, -1)) MUST
    //    NOT panic the compositor in debug builds, and roundtrip MUST succeed cleanly.
    let neg_region = compositor.create_region(&qh, ());
    neg_region.add(0, 0, -1, -1);
    neg_region.subtract(0, 0, -5, -5);
    neg_region.add(10, 10, -2, 50);
    neg_region.subtract(10, 10, 50, -3);
    neg_region.add(0, 0, 0, 100);
    neg_region.add(0, 0, 100, 0);
    win.surface.set_input_region(Some(&neg_region));
    win.surface.set_opaque_region(Some(&neg_region));
    win.surface.commit();
    queue
        .roundtrip(&mut state)
        .expect("roundtrip after negative-size wl_region must succeed");
    neg_region.destroy();

    // 2. Valid positive rectangles mixed with negative/zero rectangles MUST keep working normally.
    let mixed_region = compositor.create_region(&qh, ());
    mixed_region.add(0, 0, 400, 300);
    mixed_region.add(0, 0, -1, -1);
    mixed_region.subtract(10, 10, 40, 40);
    mixed_region.subtract(0, 0, -8, -8);
    win.surface.set_input_region(Some(&mixed_region));
    win.surface.set_opaque_region(Some(&mixed_region));
    win.surface.commit();
    queue
        .roundtrip(&mut state)
        .expect("roundtrip after mixed valid + negative wl_region must succeed");
    mixed_region.destroy();

    // Verify compositor is still alive and responsive to queries.
    let poses = harness.handle.window_poses().expect("compositor alive");
    assert_eq!(poses.len(), 1, "mapped window must remain tracked");

    win.destroy();
    let _ = w1_cleanup_noop(&mut queue, &mut state);
    harness.handle.stop().expect("clean shutdown");
}
