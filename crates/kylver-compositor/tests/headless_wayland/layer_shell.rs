// SPDX-License-Identifier: MIT

use std::{
    ffi::CString,
    os::unix::io::{OwnedFd, RawFd},
    sync::{Arc, Mutex},
};

use kylver_protocol::{
    ipc::{ControlRequest, ControlResponse, LayerSurfaceSummary, OverviewAction, send_request},
    wayland::client::{
        kylver_shell_manager_v1::{
            self, KylverShellManagerV1, PanelLayer as ShellPanelLayer, PanelRole as ShellPanelRole,
        },
        kylver_shell_panel_v1::{self, KylverShellPanelV1},
    },
};
use smithay::reexports::{
    wayland_protocols::ext::session_lock::v1::client::{
        ext_session_lock_manager_v1::{self, ExtSessionLockManagerV1},
        ext_session_lock_v1::{self, ExtSessionLockV1},
    },
    wayland_protocols_wlr::layer_shell::v1::server::{
        zwlr_layer_shell_v1::ZwlrLayerShellV1, zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
    },
    wayland_server::Resource,
};
use wayland_client::backend::{
    Backend, ObjectData, ObjectId as ClientObjectId,
    protocol::{Argument, Message},
};

use super::*;

const LAYER_BACKGROUND: u32 = 0;
const LAYER_BOTTOM: u32 = 1;
const LAYER_TOP: u32 = 2;
const LAYER_OVERLAY: u32 = 3;

const ANCHOR_TOP: u32 = 1;
const ANCHOR_LEFT: u32 = 4;
const ANCHOR_RIGHT: u32 = 8;

const KB_NONE: u32 = 0;
const KB_EXCLUSIVE: u32 = 1;

const BTN_LEFT: u32 = 0x110;
const KEY_WAIT_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Default)]
struct LayerLog {
    configures: Vec<(u32, u32, u32)>,
    closed: bool,
}

struct NoopData;

impl ObjectData for NoopData {
    fn event(
        self: Arc<Self>,
        _: &Backend,
        _: Message<ClientObjectId, OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        None
    }

    fn destroyed(&self, _: ClientObjectId) {}
}

struct LayerSurfaceData(Arc<Mutex<LayerLog>>);

impl ObjectData for LayerSurfaceData {
    fn event(
        self: Arc<Self>,
        _: &Backend,
        msg: Message<ClientObjectId, OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        let mut log = lock_mutex(&self.0);
        match msg.opcode {
            0 => {
                if let [Argument::Uint(serial), Argument::Uint(w), Argument::Uint(h)] =
                    msg.args.as_slice()
                {
                    log.configures.push((*serial, *w, *h));
                }
            }
            1 => {
                log.closed = true;
            }
            _ => {}
        }
        None
    }

    fn destroyed(&self, _: ClientObjectId) {}
}

fn lock_mutex<T>(mutex: &Arc<Mutex<T>>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[derive(Default)]
struct LayerPopupLog {
    last_geometry: Option<(i32, i32, i32, i32)>,
    configure_count: usize,
    pending_serial: Option<u32>,
    done_count: usize,
}

#[derive(Default)]
struct LayerClientState {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    seat: Option<wl_seat::WlSeat>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pointer: Option<wl_pointer::WlPointer>,
    layer_shell_global: Option<(u32, u32)>,
    outputs: HashMap<u32, wl_output::WlOutput>,
    output_names: HashMap<u32, String>,
    keyboard_entered: bool,
    pointer_entered_surface: Option<ObjectId>,
    last_button_press_serial: Option<u32>,
    popups: HashMap<u32, LayerPopupLog>,
}

dispatch!(LayerClientState, wl_registry::WlRegistry, () => on_layer_registry(proxy, queue));

fn on_layer_registry(
    state: &mut LayerClientState,
    event: wl_registry::Event,
    registry: &wl_registry::WlRegistry,
    qh: &QueueHandle<LayerClientState>,
) {
    match event {
        wl_registry::Event::Global {
            name,
            interface,
            version,
        } => match interface.as_str() {
            "wl_compositor" => {
                state.compositor = Some(registry.bind(name, version.min(6), qh, ()));
            }
            "wl_shm" => state.shm = Some(registry.bind(name, version.min(1), qh, ())),
            "xdg_wm_base" => state.wm_base = Some(registry.bind(name, version.min(5), qh, ())),
            "wl_seat" => state.seat = Some(registry.bind(name, version.min(7), qh, ())),
            "wl_output" => {
                let out = registry.bind(name, version.min(4), qh, name);
                state.outputs.insert(name, out);
            }
            "zwlr_layer_shell_v1" => state.layer_shell_global = Some((name, version)),
            _ => {}
        },
        wl_registry::Event::GlobalRemove { name } => {
            state.outputs.remove(&name);
            state.output_names.remove(&name);
        }
        _ => {}
    }
}

dispatch!(LayerClientState, wl_output::WlOutput, u32 => on_layer_output(tag));

fn on_layer_output(state: &mut LayerClientState, event: wl_output::Event, global_name: u32) {
    if let wl_output::Event::Name { name } = event {
        state.output_names.insert(global_name, name);
    }
}

dispatch!(LayerClientState, xdg_wm_base::XdgWmBase, () => pong(proxy));
dispatch!(LayerClientState, xdg_surface::XdgSurface, u32 => on_layer_xdg_surface(tag));

fn on_layer_xdg_surface(state: &mut LayerClientState, event: xdg_surface::Event, tag: u32) {
    if let xdg_surface::Event::Configure { serial } = event {
        let entry = state.popups.entry(tag).or_default();
        entry.configure_count += 1;
        entry.pending_serial = Some(serial);
    }
}

dispatch!(LayerClientState, xdg_popup::XdgPopup, u32 => on_layer_xdg_popup(tag));

fn on_layer_xdg_popup(state: &mut LayerClientState, event: xdg_popup::Event, tag: u32) {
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
        xdg_popup::Event::PopupDone => {
            entry.done_count += 1;
        }
        _ => {}
    }
}

dispatch!(LayerClientState, wl_keyboard::WlKeyboard, () => on_layer_keyboard);

fn on_layer_keyboard(state: &mut LayerClientState, event: wl_keyboard::Event) {
    match event {
        wl_keyboard::Event::Enter { .. } => state.keyboard_entered = true,
        wl_keyboard::Event::Leave { .. } => state.keyboard_entered = false,
        _ => {}
    }
}

dispatch!(LayerClientState, wl_pointer::WlPointer, () => on_layer_pointer);

fn on_layer_pointer(state: &mut LayerClientState, event: wl_pointer::Event) {
    match event {
        wl_pointer::Event::Enter { surface, .. } => {
            state.pointer_entered_surface = Some(surface.id());
        }
        wl_pointer::Event::Leave { .. } => {
            state.pointer_entered_surface = None;
        }
        wl_pointer::Event::Button {
            serial,
            state: WEnum::Value(wl_pointer::ButtonState::Pressed),
            ..
        } => {
            state.last_button_press_serial = Some(serial);
        }
        _ => {}
    }
}

wayland_client::delegate_noop!(LayerClientState: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(LayerClientState: ignore wl_surface::WlSurface);
wayland_client::delegate_noop!(LayerClientState: ignore wl_shm::WlShm);
wayland_client::delegate_noop!(LayerClientState: ignore wl_shm_pool::WlShmPool);
wayland_client::delegate_noop!(LayerClientState: ignore wl_buffer::WlBuffer);
wayland_client::delegate_noop!(LayerClientState: ignore wl_seat::WlSeat);
wayland_client::delegate_noop!(LayerClientState: ignore xdg_positioner::XdgPositioner);

struct ShmBuf {
    _file: File,
    _pool: wl_shm_pool::WlShmPool,
    _buffer: wl_buffer::WlBuffer,
}

struct LayerClient {
    conn: Connection,
    queue: EventQueue<LayerClientState>,
    qh: QueueHandle<LayerClientState>,
    registry: wl_registry::WlRegistry,
    state: LayerClientState,
    buffers: Vec<ShmBuf>,
}

struct LayerSurfaceSpec<'a> {
    layer: u32,
    anchor: u32,
    size: (u32, u32),
    buf_size: (i32, i32),
    margin: (i32, i32, i32, i32),
    exclusive_zone: i32,
    exclusive_edge_before_anchor: Option<u32>,
    keyboard_interactivity: u32,
    namespace: &'a str,
}

impl Default for LayerSurfaceSpec<'_> {
    fn default() -> Self {
        Self {
            layer: LAYER_TOP,
            anchor: ANCHOR_TOP | ANCHOR_LEFT | ANCHOR_RIGHT,
            size: (0, 32),
            buf_size: (1280, 32),
            margin: (0, 0, 0, 0),
            exclusive_zone: 0,
            exclusive_edge_before_anchor: None,
            keyboard_interactivity: KB_NONE,
            namespace: "test-layer",
        }
    }
}

struct LayerSurfaceHandle {
    wl_surface: wl_surface::WlSurface,
    ls_id: ClientObjectId,
    log: Arc<Mutex<LayerLog>>,
}

impl LayerClient {
    fn connect(socket_path: &Path) -> Self {
        let stream = UnixStream::connect(socket_path).expect("connect layer client");
        let conn = Connection::from_socket(stream).expect("layer Wayland connection");
        let mut queue = conn.new_event_queue::<LayerClientState>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let mut state = LayerClientState::default();
        queue
            .roundtrip(&mut state)
            .expect("layer initial roundtrip");
        queue
            .roundtrip(&mut state)
            .expect("layer output names roundtrip");
        Self {
            conn,
            queue,
            qh,
            registry,
            state,
            buffers: Vec::new(),
        }
    }

    fn sync(&mut self, msg: &str) {
        self.queue.roundtrip(&mut self.state).expect(msg);
    }

    fn try_sync(&mut self) -> Result<usize, wayland_client::DispatchError> {
        self.queue.roundtrip(&mut self.state)
    }

    fn wait(&mut self, mut pred: impl FnMut(&LayerClientState) -> bool) {
        let deadline = Instant::now() + KEY_WAIT_TIMEOUT;
        while Instant::now() < deadline {
            self.sync("layer wait roundtrip");
            if pred(&self.state) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("timed out waiting for expected layer client state");
    }

    fn wait_log(&mut self, log: &Arc<Mutex<LayerLog>>, mut pred: impl FnMut(&LayerLog) -> bool) {
        let deadline = Instant::now() + KEY_WAIT_TIMEOUT;
        while Instant::now() < deadline {
            self.sync("layer log wait roundtrip");
            if pred(&lock_mutex(log)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("timed out waiting for expected zwlr_layer_surface_v1 event");
    }

    fn bind_keyboard(&mut self) {
        let seat = self.state.seat.as_ref().expect("wl_seat").clone();
        self.state.keyboard = Some(seat.get_keyboard(&self.qh, ()));
        self.sync("bind layer keyboard");
    }

    fn bind_pointer(&mut self) {
        let seat = self.state.seat.as_ref().expect("wl_seat").clone();
        self.state.pointer = Some(seat.get_pointer(&self.qh, ()));
        self.sync("bind layer pointer");
    }

    fn output_by_name(&self, target: &str) -> wl_output::WlOutput {
        let global_name = self
            .state
            .output_names
            .iter()
            .find_map(|(&g, name)| (name == target).then_some(g))
            .unwrap_or_else(|| {
                panic!("output {target} not found in {:?}", self.state.output_names)
            });
        self.state.outputs[&global_name].clone()
    }

    fn bind_layer_shell(&self, version: u32) -> ClientObjectId {
        let (global_name, max_ver) = self
            .state
            .layer_shell_global
            .expect("zwlr_layer_shell_v1 must be advertised");
        assert!(version <= max_ver);
        self.conn
            .backend()
            .send_request(
                Message {
                    sender_id: self.registry.id(),
                    opcode: 0,
                    args: vec![
                        Argument::Uint(global_name),
                        Argument::Str(Some(Box::new(
                            CString::new("zwlr_layer_shell_v1").expect("cstr"),
                        ))),
                        Argument::Uint(version),
                        Argument::NewId(ClientObjectId::null()),
                    ]
                    .into(),
                },
                Some(Arc::new(NoopData)),
                Some((ZwlrLayerShellV1::interface(), version)),
            )
            .expect("bind zwlr_layer_shell_v1")
    }

    fn create_surface(&self) -> wl_surface::WlSurface {
        self.state
            .compositor
            .as_ref()
            .expect("wl_compositor")
            .create_surface(&self.qh, ())
    }

    fn create_shm_buffer(&mut self, w: i32, h: i32) -> wl_buffer::WlBuffer {
        let stride = w * 4;
        let len = (stride * h) as usize;
        let fd = rustix::fs::memfd_create("kylver-layer-e2e", MemfdFlags::CLOEXEC)
            .expect("create memfd");
        let file = File::from(fd);
        file.set_len(len as u64).expect("size shm memfd");
        let pool = self.state.shm.as_ref().expect("wl_shm").create_pool(
            file.as_fd(),
            len as i32,
            &self.qh,
            (),
        );
        let buffer = pool.create_buffer(0, w, h, stride, wl_shm::Format::Argb8888, &self.qh, ());
        let clone = buffer.clone();
        self.buffers.push(ShmBuf {
            _file: file,
            _pool: pool,
            _buffer: buffer,
        });
        clone
    }

    fn get_layer_surface(
        &self,
        shell: &ClientObjectId,
        surface: &wl_surface::WlSurface,
        output: Option<&wl_output::WlOutput>,
        layer: u32,
        namespace: &str,
        version: u32,
    ) -> (ClientObjectId, Arc<Mutex<LayerLog>>) {
        let log = Arc::new(Mutex::new(LayerLog::default()));
        let out_arg = output.map_or_else(ClientObjectId::null, Proxy::id);
        let id = self
            .conn
            .backend()
            .send_request(
                Message {
                    sender_id: shell.clone(),
                    opcode: 0,
                    args: vec![
                        Argument::NewId(ClientObjectId::null()),
                        Argument::Object(surface.id()),
                        Argument::Object(out_arg),
                        Argument::Uint(layer),
                        Argument::Str(Some(Box::new(CString::new(namespace).expect("cstr")))),
                    ]
                    .into(),
                },
                Some(Arc::new(LayerSurfaceData(Arc::clone(&log)))),
                Some((ZwlrLayerSurfaceV1::interface(), version)),
            )
            .expect("get_layer_surface");
        (id, log)
    }

    fn send_ls(
        &self,
        id: &ClientObjectId,
        opcode: u16,
        args: Vec<Argument<ClientObjectId, RawFd>>,
    ) {
        self.conn
            .backend()
            .send_request(
                Message {
                    sender_id: id.clone(),
                    opcode,
                    args: args.into(),
                },
                None,
                None,
            )
            .expect("zwlr_layer_surface_v1 request");
    }

    fn set_size(&self, id: &ClientObjectId, w: u32, h: u32) {
        self.send_ls(id, 0, vec![Argument::Uint(w), Argument::Uint(h)]);
    }

    fn set_anchor(&self, id: &ClientObjectId, bits: u32) {
        self.send_ls(id, 1, vec![Argument::Uint(bits)]);
    }

    fn set_exclusive_zone(&self, id: &ClientObjectId, zone: i32) {
        self.send_ls(id, 2, vec![Argument::Int(zone)]);
    }

    fn set_margin(&self, id: &ClientObjectId, top: i32, right: i32, bottom: i32, left: i32) {
        self.send_ls(
            id,
            3,
            vec![
                Argument::Int(top),
                Argument::Int(right),
                Argument::Int(bottom),
                Argument::Int(left),
            ],
        );
    }

    fn set_keyboard_interactivity(&self, id: &ClientObjectId, mode: u32) {
        self.send_ls(id, 4, vec![Argument::Uint(mode)]);
    }

    fn get_popup(&self, id: &ClientObjectId, popup: &xdg_popup::XdgPopup) {
        self.send_ls(id, 5, vec![Argument::Object(popup.id())]);
    }

    fn ack_configure(&self, id: &ClientObjectId, serial: u32) {
        self.send_ls(id, 6, vec![Argument::Uint(serial)]);
    }

    fn destroy_ls(&self, id: &ClientObjectId) {
        self.send_ls(id, 7, vec![]);
    }

    fn set_layer(&self, id: &ClientObjectId, layer: u32) {
        self.send_ls(id, 8, vec![Argument::Uint(layer)]);
    }

    fn set_exclusive_edge(&self, id: &ClientObjectId, edge: u32) {
        self.send_ls(id, 9, vec![Argument::Uint(edge)]);
    }

    fn map_layer(
        &mut self,
        shell: &ClientObjectId,
        output: Option<&wl_output::WlOutput>,
        spec: LayerSurfaceSpec<'_>,
    ) -> (LayerSurfaceHandle, (u32, u32, u32)) {
        let wl_surface = self.create_surface();
        let (ls_id, log) =
            self.get_layer_surface(shell, &wl_surface, output, spec.layer, spec.namespace, 5);
        if let Some(edge) = spec.exclusive_edge_before_anchor {
            self.set_exclusive_edge(&ls_id, edge);
        }
        self.set_anchor(&ls_id, spec.anchor);
        self.set_size(&ls_id, spec.size.0, spec.size.1);
        self.set_margin(
            &ls_id,
            spec.margin.0,
            spec.margin.1,
            spec.margin.2,
            spec.margin.3,
        );
        self.set_exclusive_zone(&ls_id, spec.exclusive_zone);
        self.set_keyboard_interactivity(&ls_id, spec.keyboard_interactivity);
        wl_surface.commit();
        self.wait_log(&log, |l| !l.configures.is_empty());
        let cfg = lock_mutex(&log).configures[0];
        let buf = self.create_shm_buffer(spec.buf_size.0, spec.buf_size.1);
        self.ack_configure(&ls_id, cfg.0);
        wl_surface.attach(Some(&buf), 0, 0);
        wl_surface.commit();
        self.sync("commit mapped layer surface");
        (
            LayerSurfaceHandle {
                wl_surface,
                ls_id,
                log,
            },
            cfg,
        )
    }

    fn create_popup(
        &mut self,
        tag: u32,
        parent: Option<&xdg_surface::XdgSurface>,
        pos_size: (i32, i32),
        anchor_rect: (i32, i32, i32, i32),
    ) -> (
        wl_surface::WlSurface,
        xdg_surface::XdgSurface,
        xdg_popup::XdgPopup,
    ) {
        let surf = self.create_surface();
        let wm = self.state.wm_base.as_ref().expect("xdg_wm_base").clone();
        let xsurf = wm.get_xdg_surface(&surf, &self.qh, tag);
        let pos = wm.create_positioner(&self.qh, ());
        pos.set_size(pos_size.0, pos_size.1);
        pos.set_anchor_rect(anchor_rect.0, anchor_rect.1, anchor_rect.2, anchor_rect.3);
        pos.set_anchor(xdg_positioner::Anchor::BottomLeft);
        pos.set_gravity(xdg_positioner::Gravity::BottomRight);
        let popup = xsurf.get_popup(parent, &pos, &self.qh, tag);
        pos.destroy();
        (surf, xsurf, popup)
    }

    fn map_popup(
        &mut self,
        tag: u32,
        surf: &wl_surface::WlSurface,
        xsurf: &xdg_surface::XdgSurface,
        buf_size: (i32, i32),
    ) {
        self.wait(|s| {
            s.popups
                .get(&tag)
                .is_some_and(|p| p.pending_serial.is_some())
        });
        let serial = self.state.popups[&tag]
            .pending_serial
            .expect("popup configure serial");
        let buf = self.create_shm_buffer(buf_size.0, buf_size.1);
        xsurf.ack_configure(serial);
        surf.attach(Some(&buf), 0, 0);
        surf.commit();
        self.sync("commit mapped popup");
    }
}

#[derive(Default)]
struct TrustedModalState {
    compositor: Option<wl_compositor::WlCompositor>,
    manager: Option<KylverShellManagerV1>,
}

dispatch!(TrustedModalState, wl_registry::WlRegistry, () => on_modal_registry(proxy, queue));

fn on_modal_registry(
    state: &mut TrustedModalState,
    event: wl_registry::Event,
    registry: &wl_registry::WlRegistry,
    qh: &QueueHandle<TrustedModalState>,
) {
    if let wl_registry::Event::Global {
        name,
        interface,
        version,
    } = event
    {
        match interface.as_str() {
            "wl_compositor" => {
                state.compositor = Some(registry.bind(name, version.min(6), qh, ()));
            }
            "kylver_shell_manager_v1" => {
                state.manager = Some(registry.bind(
                    name,
                    version.min(KylverShellManagerV1::interface().version),
                    qh,
                    (),
                ));
            }
            _ => {}
        }
    }
}

dispatch!(TrustedModalState, KylverShellManagerV1, () => on_modal_manager);
fn on_modal_manager(_: &mut TrustedModalState, _: kylver_shell_manager_v1::Event) {}

dispatch!(TrustedModalState, KylverShellPanelV1, () => on_modal_panel);
fn on_modal_panel(_: &mut TrustedModalState, _: kylver_shell_panel_v1::Event) {}

wayland_client::delegate_noop!(TrustedModalState: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(TrustedModalState: ignore wl_surface::WlSurface);

#[derive(Default)]
struct LockerClientState {
    mgr: Option<ExtSessionLockManagerV1>,
    locked: bool,
}

dispatch!(LockerClientState, wl_registry::WlRegistry, () => on_locker_registry(proxy, queue));

fn on_locker_registry(
    state: &mut LockerClientState,
    event: wl_registry::Event,
    registry: &wl_registry::WlRegistry,
    qh: &QueueHandle<LockerClientState>,
) {
    if let wl_registry::Event::Global {
        name,
        interface,
        version,
    } = event
        && interface == "ext_session_lock_manager_v1"
    {
        state.mgr = Some(registry.bind(name, version.min(1), qh, ()));
    }
}

dispatch!(LockerClientState, ExtSessionLockManagerV1, () => on_locker_mgr);
fn on_locker_mgr(_: &mut LockerClientState, _: ext_session_lock_manager_v1::Event) {}

dispatch!(LockerClientState, ExtSessionLockV1, () => on_locker_event);
fn on_locker_event(state: &mut LockerClientState, event: ext_session_lock_v1::Event) {
    if matches!(event, ext_session_lock_v1::Event::Locked) {
        state.locked = true;
    }
}

fn control_layers(control_sock: &Path) -> Vec<LayerSurfaceSummary> {
    let resp = send_request(control_sock, &ControlRequest::Layers).expect("Layers IPC");
    match resp {
        ControlResponse::Ok {
            data: Some(val), ..
        } => serde_json::from_value(val).expect("deserialize LayerSurfaceSummary list"),
        other => panic!("expected Ok with layer summary list, got {other:?}"),
    }
}

fn control_shell_status(control_sock: &Path) -> serde_json::Value {
    let resp = send_request(control_sock, &ControlRequest::ShellStatus).expect("ShellStatus IPC");
    match resp {
        ControlResponse::Ok {
            data: Some(val), ..
        } => val,
        other => panic!("expected Ok with ShellStatus payload, got {other:?}"),
    }
}

fn control_ok(control_sock: &Path, request: &ControlRequest) {
    let resp = send_request(control_sock, request).expect("control request");
    assert!(
        matches!(resp, ControlResponse::Ok { .. }),
        "expected Ok for {request:?}, got {resp:?}"
    );
}

fn wait_for_snapshot(
    handle: &HeadlessHandle,
    mut pred: impl FnMut(&kylver_protocol::ipc::CompositorSnapshot) -> bool,
) -> kylver_protocol::ipc::CompositorSnapshot {
    let deadline = Instant::now() + KEY_WAIT_TIMEOUT;
    while Instant::now() < deadline {
        let snap = handle.compositor_snapshot().expect("compositor snapshot");
        if pred(&snap) {
            return snap;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("timed out waiting for expected compositor snapshot");
}

fn secondary_output(x: i32, mirror_of: Option<&str>, enabled: bool) -> OutputSummary {
    OutputSummary {
        name: "DP-2".to_owned(),
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
        scale_120: 120,
        x,
        y: 0,
        enabled,
        mirror_of: mirror_of.map(str::to_owned),
        ..OutputSummary::default()
    }
}

#[test]
fn layer_shell_v5_lifecycle_and_layers_ipc_summary() {
    let harness = TestHarness::start_with_control(Size::new(1280, 720));
    let control_sock = harness
        .handle
        .control_socket_path()
        .expect("control socket");
    assert!(control_layers(control_sock).is_empty());

    let mut client = LayerClient::connect(harness.handle.socket_path());
    assert_eq!(client.state.layer_shell_global.map(|(_, v)| v), Some(5));
    let shell = client.bind_layer_shell(5);

    let (bar, cfg) = client.map_layer(
        &shell,
        None,
        LayerSurfaceSpec {
            layer: LAYER_TOP,
            anchor: ANCHOR_TOP | ANCHOR_LEFT | ANCHOR_RIGHT,
            size: (0, 32),
            buf_size: (1280, 32),
            exclusive_zone: 32,
            namespace: "waybar",
            ..LayerSurfaceSpec::default()
        },
    );
    assert_eq!((cfg.1, cfg.2), (1280, 32));

    let snap = wait_for_snapshot(&harness.handle, |s| {
        s.layer_surfaces.len() == 1 && s.layer_surfaces[0].mapped
    });
    let summary = &snap.layer_surfaces[0];
    assert_eq!(summary.namespace, "waybar");
    assert_eq!(summary.layer, "top");
    assert_eq!(summary.output_name, "kylver-0");
    assert_eq!(
        (summary.x, summary.y, summary.width, summary.height),
        (0, 0, 1280, 32)
    );
    assert_eq!(summary.exclusive_zone, 32);
    assert_eq!(summary.keyboard_interactivity, "none");

    let ipc_layers = control_layers(control_sock);
    assert_eq!(ipc_layers, snap.layer_surfaces);
    assert_eq!(control_shell_status(control_sock)["layer_surface_count"], 1);

    client.destroy_ls(&bar.ls_id);
    bar.wl_surface.destroy();
    client.sync("destroy bar");
    let _ = wait_for_snapshot(&harness.handle, |s| s.layer_surfaces.is_empty());
    assert!(control_layers(control_sock).is_empty());
    harness.handle.stop().expect("clean headless shutdown");
}

#[test]
fn layer_shell_v5_exclusive_edge_window_insets_and_unmap_remap() {
    let harness = TestHarness::start(Size::new(1280, 720));
    let mut app = harness.connect();
    let w1 = app.map(1);
    app.wait(|s| {
        s.windows
            .get(&1)
            .is_some_and(|w| w.last_size == Some((1256, 696)))
    });

    let mut layer = LayerClient::connect(harness.handle.socket_path());
    let shell = layer.bind_layer_shell(5);

    // Send set_exclusive_edge(Top) before set_anchor(Top | Left | Right) in the same commit.
    let (top_bar, top_cfg) = layer.map_layer(
        &shell,
        None,
        LayerSurfaceSpec {
            layer: LAYER_TOP,
            anchor: ANCHOR_TOP | ANCHOR_LEFT | ANCHOR_RIGHT,
            size: (0, 32),
            buf_size: (1280, 32),
            margin: (4, 0, 0, 0),
            exclusive_zone: 32,
            exclusive_edge_before_anchor: Some(ANCHOR_TOP),
            namespace: "top-bar",
            ..LayerSurfaceSpec::default()
        },
    );
    assert_eq!((top_cfg.1, top_cfg.2), (1280, 32));
    app.wait(|s| {
        s.windows
            .get(&1)
            .is_some_and(|w| w.last_size == Some((1256, 660)))
    });

    // Null-buffer unmap releases insets back to full height.
    top_bar.wl_surface.attach(None, 0, 0);
    top_bar.wl_surface.commit();
    layer.sync("null-buffer unmap");
    let _ = wait_for_snapshot(&harness.handle, |s| {
        s.layer_surfaces.len() == 1 && !s.layer_surfaces[0].mapped
    });
    app.wait(|s| {
        s.windows
            .get(&1)
            .is_some_and(|w| w.last_size == Some((1256, 696)))
    });

    // Remapping requires a fresh bufferless commit -> configure -> ack cycle.
    top_bar.wl_surface.commit();
    layer.wait_log(&top_bar.log, |l| l.configures.len() >= 2);
    let serial2 = lock_mutex(&top_bar.log).configures[1].0;
    assert_ne!(serial2, top_cfg.0);
    let buf = layer.create_shm_buffer(1280, 32);
    layer.ack_configure(&top_bar.ls_id, serial2);
    top_bar.wl_surface.attach(Some(&buf), 0, 0);
    top_bar.wl_surface.commit();
    layer.sync("remap top bar");
    app.wait(|s| {
        s.windows
            .get(&1)
            .is_some_and(|w| w.last_size == Some((1256, 660)))
    });

    // Switch exclusive edge to Left with Top|Left|Right anchor -> shrinks width instead of height.
    layer.set_exclusive_edge(&top_bar.ls_id, ANCHOR_LEFT);
    layer.set_size(&top_bar.ls_id, 100, 32);
    layer.set_margin(&top_bar.ls_id, 0, 0, 0, 0);
    layer.set_exclusive_zone(&top_bar.ls_id, 100);
    top_bar.wl_surface.commit();
    layer.sync("switch exclusive edge to left");
    app.wait(|s| {
        s.windows
            .get(&1)
            .is_some_and(|w| w.last_size == Some((1156, 696)))
    });

    // Separate client verifying attaching a buffer immediately after null-buffer unmap errors.
    let mut bad = LayerClient::connect(harness.handle.socket_path());
    let bad_shell = bad.bind_layer_shell(5);
    let (bad_ls, _) = bad.map_layer(
        &bad_shell,
        None,
        LayerSurfaceSpec {
            anchor: ANCHOR_TOP,
            size: (64, 32),
            buf_size: (64, 32),
            namespace: "remap-err",
            ..LayerSurfaceSpec::default()
        },
    );
    bad_ls.wl_surface.attach(None, 0, 0);
    bad_ls.wl_surface.commit();
    bad.sync("unmap bad surface");
    let bad_buf = bad.create_shm_buffer(64, 32);
    bad_ls.wl_surface.attach(Some(&bad_buf), 0, 0);
    bad_ls.wl_surface.commit();
    let _ = bad.try_sync();
    assert_eq!(
        bad.conn.protocol_error().map(|err| err.code),
        Some(0),
        "attaching buffer before fresh configure/ack after unmap must post InvalidSurfaceState"
    );

    layer.destroy_ls(&top_bar.ls_id);
    top_bar.wl_surface.destroy();
    w1.destroy();
    harness.handle.stop().expect("clean headless shutdown");
}

#[test]
fn layer_shell_surface_destroyed_first_and_dynamic_set_layer() {
    let harness = TestHarness::start(Size::new(1280, 720));
    let mut app = harness.connect();
    app.bind_keyboard("bind app keyboard");
    let w1 = app.map(1);
    app.wait(|s| s.keyboard_entered);

    let mut layer = LayerClient::connect(harness.handle.socket_path());
    layer.bind_keyboard();
    let shell = layer.bind_layer_shell(5);

    let (bar, _) = layer.map_layer(
        &shell,
        None,
        LayerSurfaceSpec {
            layer: LAYER_TOP,
            anchor: ANCHOR_TOP | ANCHOR_LEFT | ANCHOR_RIGHT,
            size: (0, 40),
            buf_size: (1280, 40),
            exclusive_zone: 40,
            namespace: "bar",
            ..LayerSurfaceSpec::default()
        },
    );
    app.wait(|s| {
        s.windows
            .get(&1)
            .is_some_and(|w| w.last_size == Some((1256, 656)))
    });

    // Bottom requesting Exclusive must not take keyboard focus.
    let (launcher, _) = layer.map_layer(
        &shell,
        None,
        LayerSurfaceSpec {
            layer: LAYER_BOTTOM,
            anchor: 0,
            size: (320, 200),
            buf_size: (320, 200),
            keyboard_interactivity: KB_EXCLUSIVE,
            namespace: "launcher",
            ..LayerSurfaceSpec::default()
        },
    );
    layer.sync("bottom exclusive check");
    app.sync("app focus retained check");
    assert!(!layer.state.keyboard_entered);
    assert!(app.state.keyboard_entered);

    // Promote Bottom -> Overlay -> steals keyboard focus.
    layer.set_layer(&launcher.ls_id, LAYER_OVERLAY);
    launcher.wl_surface.commit();
    layer.wait(|s| s.keyboard_entered);
    app.wait(|s| !s.keyboard_entered);

    // Demote Overlay -> Background -> releases keyboard focus back to window.
    layer.set_layer(&launcher.ls_id, LAYER_BACKGROUND);
    launcher.wl_surface.commit();
    layer.wait(|s| !s.keyboard_entered);
    app.wait(|s| s.keyboard_entered);

    // Promote Background -> Top -> steals keyboard focus when no fullscreen window exists.
    layer.set_layer(&launcher.ls_id, LAYER_TOP);
    launcher.wl_surface.commit();
    layer.wait(|s| s.keyboard_entered);
    app.wait(|s| !s.keyboard_entered);

    // Destroy wl_surface before zwlr_layer_surface_v1 for both surfaces.
    launcher.wl_surface.destroy();
    layer.sync("destroy launcher wl_surface first");
    app.wait(|s| s.keyboard_entered);

    bar.wl_surface.destroy();
    layer.sync("destroy bar wl_surface first");
    let _ = wait_for_snapshot(&harness.handle, |s| s.layer_surfaces.is_empty());
    app.wait(|s| {
        s.windows
            .get(&1)
            .is_some_and(|w| w.last_size == Some((1256, 696)))
    });

    layer.destroy_ls(&launcher.ls_id);
    layer.destroy_ls(&bar.ls_id);
    layer.sync("destroy lingering layer surface objects");
    w1.destroy();
    harness.handle.stop().expect("clean headless shutdown");
}

#[test]
fn layer_shell_multi_output_binding_disable_mirror_and_remove() {
    let harness = TestHarness::start(Size::new(1280, 720));
    let out2_id = harness
        .handle
        .add_virtual_output(secondary_output(1280, None, true))
        .expect("add DP-2");

    let mut layer = LayerClient::connect(harness.handle.socket_path());
    let shell = layer.bind_layer_shell(5);
    let dp2 = layer.output_by_name("DP-2");

    let (primary_bar, primary_cfg) = layer.map_layer(
        &shell,
        None,
        LayerSurfaceSpec {
            anchor: ANCHOR_TOP | ANCHOR_LEFT | ANCHOR_RIGHT,
            size: (0, 28),
            buf_size: (1280, 28),
            exclusive_zone: 28,
            namespace: "primary-bar",
            ..LayerSurfaceSpec::default()
        },
    );
    assert_eq!((primary_cfg.1, primary_cfg.2), (1280, 28));

    let (dp2_bar_disable, dp2_cfg) = layer.map_layer(
        &shell,
        Some(&dp2),
        LayerSurfaceSpec {
            anchor: ANCHOR_TOP | ANCHOR_LEFT | ANCHOR_RIGHT,
            size: (0, 40),
            buf_size: (1920, 40),
            exclusive_zone: 40,
            namespace: "dp2-disable",
            ..LayerSurfaceSpec::default()
        },
    );
    assert_eq!((dp2_cfg.1, dp2_cfg.2), (1920, 40));
    let snap = wait_for_snapshot(&harness.handle, |s| {
        s.layer_surfaces.len() == 2 && s.layer_surfaces.iter().all(|l| l.mapped)
    });
    assert!(
        snap.layer_surfaces
            .iter()
            .any(|l| l.namespace == "primary-bar" && l.output_name == "kylver-0")
    );
    assert!(
        snap.layer_surfaces
            .iter()
            .any(|l| l.namespace == "dp2-disable" && l.output_name == "DP-2")
    );

    // Disabling DP-2 sends closed to dp2-disable and clears its record.
    harness
        .handle
        .reconfigure_output(out2_id, secondary_output(1280, None, false))
        .expect("disable DP-2");
    layer.wait_log(&dp2_bar_disable.log, |l| l.closed);
    layer.destroy_ls(&dp2_bar_disable.ls_id);
    dp2_bar_disable.wl_surface.destroy();
    let _ = wait_for_snapshot(&harness.handle, |s| s.layer_surfaces.len() == 1);

    // Re-enable DP-2, map another surface, then mirror DP-2 onto kylver-0.
    harness
        .handle
        .reconfigure_output(out2_id, secondary_output(1280, None, true))
        .expect("re-enable DP-2");
    layer.sync("re-enabled DP-2 globals");
    layer.sync("re-enabled DP-2 output names");
    let dp2_reenabled = layer.output_by_name("DP-2");
    let (dp2_bar_mirror, _) = layer.map_layer(
        &shell,
        Some(&dp2_reenabled),
        LayerSurfaceSpec {
            anchor: ANCHOR_TOP | ANCHOR_LEFT | ANCHOR_RIGHT,
            size: (0, 36),
            buf_size: (1920, 36),
            exclusive_zone: 36,
            namespace: "dp2-mirror",
            ..LayerSurfaceSpec::default()
        },
    );
    harness
        .handle
        .reconfigure_output(out2_id, secondary_output(1280, Some("kylver-0"), true))
        .expect("mirror DP-2 onto kylver-0");
    layer.wait_log(&dp2_bar_mirror.log, |l| l.closed);
    layer.destroy_ls(&dp2_bar_mirror.ls_id);
    dp2_bar_mirror.wl_surface.destroy();

    // Unmirror DP-2, map a surface, then remove DP-2 completely.
    harness
        .handle
        .reconfigure_output(out2_id, secondary_output(1280, None, true))
        .expect("unmirror DP-2");
    layer.sync("unmirrored DP-2 globals");
    layer.sync("unmirrored DP-2 output names");
    let dp2_unmirrored = layer.output_by_name("DP-2");
    let (dp2_bar_remove, _) = layer.map_layer(
        &shell,
        Some(&dp2_unmirrored),
        LayerSurfaceSpec {
            anchor: ANCHOR_TOP | ANCHOR_LEFT | ANCHOR_RIGHT,
            size: (0, 44),
            buf_size: (1920, 44),
            exclusive_zone: 44,
            namespace: "dp2-remove",
            ..LayerSurfaceSpec::default()
        },
    );
    assert!(
        harness
            .handle
            .remove_virtual_output(out2_id)
            .expect("remove DP-2")
    );
    layer.wait_log(&dp2_bar_remove.log, |l| l.closed);
    assert!(!lock_mutex(&primary_bar.log).closed);
    let post = wait_for_snapshot(&harness.handle, |s| s.layer_surfaces.len() == 1);
    assert_eq!(post.layer_surfaces[0].namespace, "primary-bar");
    assert!(post.layer_surfaces[0].mapped);

    layer.destroy_ls(&dp2_bar_remove.ls_id);
    dp2_bar_remove.wl_surface.destroy();
    layer.destroy_ls(&primary_bar.ls_id);
    primary_bar.wl_surface.destroy();
    harness.handle.stop().expect("clean headless shutdown");
}

#[test]
fn layer_shell_popups_nested_none_focus_protected_modal_and_lock_dismiss() {
    let harness = TestHarness::start(Size::new(1280, 720));
    let mut app = harness.connect();
    app.bind_keyboard("bind app keyboard");
    let w1 = app.map(1);
    app.wait(|s| s.keyboard_entered);

    let mut layer = LayerClient::connect(harness.handle.socket_path());
    layer.bind_pointer();
    let shell = layer.bind_layer_shell(5);

    let (bar, _) = layer.map_layer(
        &shell,
        None,
        LayerSurfaceSpec {
            layer: LAYER_TOP,
            anchor: ANCHOR_TOP | ANCHOR_LEFT | ANCHOR_RIGHT,
            size: (0, 32),
            buf_size: (1280, 32),
            exclusive_zone: 32,
            keyboard_interactivity: KB_NONE,
            namespace: "waybar",
            ..LayerSurfaceSpec::default()
        },
    );

    // Click the bar so we have a real button-press serial for xdg_popup.grab.
    harness
        .handle
        .send_pointer_motion(20.0, 16.0)
        .expect("move pointer onto bar");
    harness
        .handle
        .send_pointer_button(BTN_LEFT, true)
        .expect("press left button on bar");
    layer.wait(|s| s.last_button_press_serial.is_some());
    harness
        .handle
        .send_pointer_button(BTN_LEFT, false)
        .expect("release left button on bar");
    let click_serial = layer
        .state
        .last_button_press_serial
        .expect("button press serial");

    // Parentless xdg_popup bound via get_popup configures once and extends past the bar's 32px zone.
    let seat = layer.state.seat.as_ref().expect("wl_seat").clone();
    let (p1_surf, p1_xsurf, p1_popup) = layer.create_popup(10, None, (180, 120), (10, 0, 10, 32));
    layer.get_popup(&bar.ls_id, &p1_popup);
    p1_popup.grab(&seat, click_serial);
    p1_surf.commit();
    layer.wait(|s| s.popups.get(&10).and_then(|p| p.last_geometry).is_some());
    let p1_state = &layer.state.popups[&10];
    assert_eq!(p1_state.configure_count, 1);
    let (_, p1_y, p1_w, p1_h) = p1_state.last_geometry.expect("p1 geometry");
    assert_eq!((p1_w, p1_h), (180, 120));
    assert!(p1_y + p1_h > 32);
    layer.map_popup(10, &p1_surf, &p1_xsurf, (180, 120));

    // Nested submenu parented to p1 configures cleanly and does not steal app keyboard focus.
    let (p2_surf, p2_xsurf, p2_popup) =
        layer.create_popup(11, Some(&p1_xsurf), (140, 80), (160, 10, 10, 20));
    p2_surf.commit();
    layer.map_popup(11, &p2_surf, &p2_xsurf, (140, 80));
    app.sync("app focus remains after None bar popup grab");
    assert!(app.state.keyboard_entered);
    assert_eq!(layer.state.popups[&10].done_count, 0);

    // Null-buffer unmap of parent bar dismisses both parent and nested popup.
    bar.wl_surface.attach(None, 0, 0);
    bar.wl_surface.commit();
    layer.wait(|s| {
        s.popups.get(&10).is_some_and(|p| p.done_count >= 1)
            && s.popups.get(&11).is_some_and(|p| p.done_count >= 1)
    });
    p2_popup.destroy();
    p2_xsurf.destroy();
    p2_surf.destroy();
    p1_popup.destroy();
    p1_xsurf.destroy();
    p1_surf.destroy();

    // Remap bar for protected-modal grab rejection check.
    bar.wl_surface.commit();
    layer.wait_log(&bar.log, |l| l.configures.len() >= 2);
    let remap_serial = lock_mutex(&bar.log).configures[1].0;
    let bar_buf = layer.create_shm_buffer(1280, 32);
    layer.ack_configure(&bar.ls_id, remap_serial);
    bar.wl_surface.attach(Some(&bar_buf), 0, 0);
    bar.wl_surface.commit();
    layer.sync("bar remapped");

    // Mount a protected kylver_shell_v1 modal -> popup grab must be rejected with popup_done.
    let modal_stream = harness
        .handle
        .connect_trusted_shell()
        .expect("trusted shell");
    let modal_conn = Connection::from_socket(modal_stream).expect("modal conn");
    let mut modal_queue = modal_conn.new_event_queue::<TrustedModalState>();
    let modal_qh = modal_queue.handle();
    let _modal_reg = modal_conn.display().get_registry(&modal_qh, ());
    let mut modal_state = TrustedModalState::default();
    modal_queue
        .roundtrip(&mut modal_state)
        .expect("modal roundtrip");
    let modal_surface = modal_state
        .compositor
        .as_ref()
        .expect("modal compositor")
        .create_surface(&modal_qh, ());
    let modal_panel = modal_state
        .manager
        .as_ref()
        .expect("kylver_shell_manager_v1")
        .create_panel(
            &modal_surface,
            None,
            ShellPanelRole::Modal,
            ShellPanelLayer::Overlay,
            "polkit-prompt".to_owned(),
            &modal_qh,
            (),
        );
    modal_panel.set_geometry(0, 0, 400, 200);
    modal_panel.set_protected(1);
    modal_panel.set_visible(1);
    modal_queue
        .roundtrip(&mut modal_state)
        .expect("show protected modal");

    let (p3_surf, p3_xsurf, p3_popup) = layer.create_popup(12, None, (120, 80), (20, 0, 10, 32));
    layer.get_popup(&bar.ls_id, &p3_popup);
    p3_popup.grab(&seat, click_serial);
    p3_surf.commit();
    layer.wait(|s| s.popups.get(&12).is_some_and(|p| p.done_count >= 1));
    p3_popup.destroy();
    p3_xsurf.destroy();
    p3_surf.destroy();

    // Hide protected modal, open a fresh popup, then lock via ext-session-lock-v1 -> popup dismissed.
    modal_panel.set_visible(0);
    modal_panel.set_protected(0);
    modal_queue
        .roundtrip(&mut modal_state)
        .expect("hide protected modal");
    let (p4_surf, p4_xsurf, p4_popup) = layer.create_popup(13, None, (120, 80), (20, 0, 10, 32));
    layer.get_popup(&bar.ls_id, &p4_popup);
    p4_surf.commit();
    layer.map_popup(13, &p4_surf, &p4_xsurf, (120, 80));

    let locker_stream =
        UnixStream::connect(harness.handle.socket_path()).expect("connect locker client");
    let locker_conn = Connection::from_socket(locker_stream).expect("locker conn");
    let mut locker_queue = locker_conn.new_event_queue::<LockerClientState>();
    let locker_qh = locker_queue.handle();
    let _locker_reg = locker_conn.display().get_registry(&locker_qh, ());
    let mut locker_state = LockerClientState::default();
    locker_queue
        .roundtrip(&mut locker_state)
        .expect("locker globals");
    let lock = locker_state
        .mgr
        .as_ref()
        .expect("ext_session_lock_manager_v1")
        .lock(&locker_qh, ());
    let deadline = Instant::now() + KEY_WAIT_TIMEOUT;
    while Instant::now() < deadline && !locker_state.locked {
        locker_queue
            .roundtrip(&mut locker_state)
            .expect("wait lock confirmed");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(locker_state.locked);
    layer.wait(|s| s.popups.get(&13).is_some_and(|p| p.done_count >= 1));

    lock.unlock_and_destroy();
    locker_queue
        .roundtrip(&mut locker_state)
        .expect("unlock session");
    p4_popup.destroy();
    p4_xsurf.destroy();
    p4_surf.destroy();
    modal_panel.destroy();
    modal_surface.destroy();
    layer.destroy_ls(&bar.ls_id);
    bar.wl_surface.destroy();
    w1.destroy();
    harness.handle.stop().expect("clean headless shutdown");
}

#[test]
fn layer_shell_fullscreen_occlusion_workspace_switch_and_overlay_priority() {
    let harness = TestHarness::start_with_control(Size::new(1280, 720));
    let control_sock = harness
        .handle
        .control_socket_path()
        .expect("control socket");

    let mut app = harness.connect();
    app.bind_keyboard("bind app keyboard");
    let w1 = app.map(1);
    app.wait(|s| s.keyboard_entered);

    let mut layer = LayerClient::connect(harness.handle.socket_path());
    layer.bind_keyboard();
    let shell = layer.bind_layer_shell(5);

    let (top_ex, _) = layer.map_layer(
        &shell,
        None,
        LayerSurfaceSpec {
            layer: LAYER_TOP,
            anchor: 0,
            size: (320, 200),
            buf_size: (320, 200),
            keyboard_interactivity: KB_EXCLUSIVE,
            namespace: "top-launcher",
            ..LayerSurfaceSpec::default()
        },
    );
    layer.wait(|s| s.keyboard_entered);
    app.wait(|s| !s.keyboard_entered);

    // Fullscreen window on workspace 1 occludes Top exclusive -> focus returns to window.
    w1.toplevel.set_fullscreen(None);
    app.wait(|s| s.windows.get(&1).is_some_and(|w| w.fullscreen));
    w1.ack_and_attach(&mut app.state);
    app.wait(|s| s.keyboard_entered);
    layer.wait(|s| !s.keyboard_entered);

    // Switching to empty workspace 2 unoccludes Top exclusive -> regains focus.
    control_ok(
        control_sock,
        &ControlRequest::SwitchWorkspace {
            id: 2,
            output: None,
        },
    );
    layer.wait(|s| s.keyboard_entered);
    app.wait(|s| !s.keyboard_entered);

    // Switching back to workspace 1 re-occludes Top exclusive -> window regains focus.
    control_ok(
        control_sock,
        &ControlRequest::SwitchWorkspace {
            id: 1,
            output: None,
        },
    );
    app.wait(|s| s.keyboard_entered);
    layer.wait(|s| !s.keyboard_entered);

    // Overlay exclusive stays visible and focused above the fullscreen window.
    let (ov_ex, _) = layer.map_layer(
        &shell,
        None,
        LayerSurfaceSpec {
            layer: LAYER_OVERLAY,
            anchor: 0,
            size: (300, 180),
            buf_size: (300, 180),
            keyboard_interactivity: KB_EXCLUSIVE,
            namespace: "overlay-launcher",
            ..LayerSurfaceSpec::default()
        },
    );
    layer.wait(|s| s.keyboard_entered);
    app.wait(|s| !s.keyboard_entered);

    // Unmapping Overlay returns focus to fullscreen window; unfullscreen restores Top exclusive.
    ov_ex.wl_surface.attach(None, 0, 0);
    ov_ex.wl_surface.commit();
    layer.wait(|s| !s.keyboard_entered);
    app.wait(|s| s.keyboard_entered);

    w1.toplevel.unset_fullscreen();
    app.wait(|s| s.windows.get(&1).is_some_and(|w| !w.fullscreen));
    w1.ack_and_attach(&mut app.state);
    layer.wait(|s| s.keyboard_entered);
    app.wait(|s| !s.keyboard_entered);

    layer.destroy_ls(&ov_ex.ls_id);
    ov_ex.wl_surface.destroy();
    layer.destroy_ls(&top_ex.ls_id);
    top_ex.wl_surface.destroy();
    w1.destroy();
    harness.handle.stop().expect("clean headless shutdown");
}

#[test]
fn layer_shell_overview_show_top_chrome_toggles_insets_and_hit_testing() {
    const CHILD_ENV: &str = "KYLVER_LAYER_OVERVIEW_CHILD";
    if std::env::var_os(CHILD_ENV).is_none() {
        let tmp = TempDir::new().expect("tempdir for isolated overview config");
        let status = std::process::Command::new(std::env::current_exe().expect("current_exe"))
            .args([
                "--exact",
                "layer_shell::layer_shell_overview_show_top_chrome_toggles_insets_and_hit_testing",
                "--nocapture",
            ])
            .env(CHILD_ENV, "1")
            .env("XDG_CONFIG_HOME", tmp.path().join("config"))
            .env("HOME", tmp.path().join("home"))
            .status()
            .expect("spawn isolated overview child");
        assert!(status.success(), "overview child failed: {status}");
        return;
    }

    let config_dir =
        Path::new(&std::env::var_os("XDG_CONFIG_HOME").expect("XDG_CONFIG_HOME")).join("kylver");
    std::fs::create_dir_all(&config_dir).expect("create isolated config dir");
    let kylver_toml = config_dir.join("kylver.toml");
    std::fs::write(&kylver_toml, "[overview]\nshow_top_chrome = true\n")
        .expect("write initial kylver.toml");

    let harness = TestHarness::start_with_control(Size::new(1280, 720));
    let control_sock = harness
        .handle
        .control_socket_path()
        .expect("control socket");
    let mut app = harness.connect();
    let w1 = app.map(1);

    let mut layer = LayerClient::connect(harness.handle.socket_path());
    layer.bind_pointer();
    let shell = layer.bind_layer_shell(5);
    let (bar, _) = layer.map_layer(
        &shell,
        None,
        LayerSurfaceSpec {
            layer: LAYER_TOP,
            anchor: ANCHOR_TOP | ANCHOR_LEFT | ANCHOR_RIGHT,
            size: (0, 32),
            buf_size: (1280, 32),
            exclusive_zone: 32,
            namespace: "top-bar",
            ..LayerSurfaceSpec::default()
        },
    );
    let (overlay, _) = layer.map_layer(
        &shell,
        None,
        LayerSurfaceSpec {
            layer: LAYER_OVERLAY,
            anchor: ANCHOR_TOP | ANCHOR_RIGHT,
            size: (100, 60),
            buf_size: (100, 60),
            namespace: "overlay-osd",
            ..LayerSurfaceSpec::default()
        },
    );

    control_ok(
        control_sock,
        &ControlRequest::Overview {
            action: OverviewAction::Open,
        },
    );
    let _ = app.wait_for_poses(&harness.handle, |ps| {
        ps.len() == 1 && ps[0].desired.scale < 0.9
    });
    let shown_scroll_y = harness
        .handle
        .compositor_snapshot()
        .expect("shown overview snapshot")
        .overview
        .expect("shown overview state")
        .scroll_y;

    // show_top_chrome = true -> both Top bar and Overlay (placed below the 32px bar at y=32..92) are hit-testable in Overview.
    harness
        .handle
        .send_pointer_motion(20.0, 16.0)
        .expect("hover top bar");
    layer.wait(|s| s.pointer_entered_surface == Some(bar.wl_surface.id()));
    harness
        .handle
        .send_pointer_motion(1220.0, 50.0)
        .expect("hover overlay");
    layer.wait(|s| s.pointer_entered_surface == Some(overlay.wl_surface.id()));

    // Toggle show_top_chrome = false and reload via ShellReload, then reopen Overview to recompute camera_y.
    std::fs::write(&kylver_toml, "[overview]\nshow_top_chrome = false\n")
        .expect("update kylver.toml");
    control_ok(control_sock, &ControlRequest::ShellReload);
    control_ok(
        control_sock,
        &ControlRequest::Overview {
            action: OverviewAction::Close { confirm: false },
        },
    );
    control_ok(
        control_sock,
        &ControlRequest::Overview {
            action: OverviewAction::Open,
        },
    );
    let _ = app.wait_for_poses(&harness.handle, |ps| {
        ps.len() == 1 && ps[0].desired.scale < 0.9
    });
    let hidden_scroll_y = harness
        .handle
        .compositor_snapshot()
        .expect("hidden overview snapshot")
        .overview
        .expect("hidden overview state")
        .scroll_y;
    assert!(
        (hidden_scroll_y - shown_scroll_y - 16.0).abs() < 0.5,
        "overview camera_y must shift +16px (cards move up 16px) when 32px top chrome is hidden: shown={shown_scroll_y} hidden={hidden_scroll_y}"
    );

    // Top bar is no longer hit-testable in Overview, while Overlay stays above Overview.
    harness
        .handle
        .send_pointer_motion(20.0, 16.0)
        .expect("hover hidden top bar");
    layer.wait(|s| s.pointer_entered_surface.is_none());
    harness
        .handle
        .send_pointer_motion(1220.0, 50.0)
        .expect("hover overlay with top chrome hidden");
    layer.wait(|s| s.pointer_entered_surface == Some(overlay.wl_surface.id()));

    layer.destroy_ls(&overlay.ls_id);
    overlay.wl_surface.destroy();
    layer.destroy_ls(&bar.ls_id);
    bar.wl_surface.destroy();
    w1.destroy();
    harness.handle.stop().expect("clean headless shutdown");
}
