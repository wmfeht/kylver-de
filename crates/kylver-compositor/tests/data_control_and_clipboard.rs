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
    BackendKind, CompositorConfig, ShellOwnershipMode,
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
    protocol::{
        wl_buffer, wl_compositor, wl_data_device, wl_data_device_manager, wl_data_offer,
        wl_data_source, wl_pointer, wl_registry, wl_seat, wl_shm, wl_shm_pool, wl_surface,
    },
};
use wayland_protocols::{
    ext::data_control::v1::client::{
        ext_data_control_device_v1::{self, ExtDataControlDeviceV1},
        ext_data_control_manager_v1::{self, ExtDataControlManagerV1},
        ext_data_control_offer_v1::{self, ExtDataControlOfferV1},
        ext_data_control_source_v1::{self, ExtDataControlSourceV1},
    },
    xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base},
};

// ---------------------------------------------------------------------------
// Standard `wl_data_device` + `xdg_toplevel` Wayland application client
// ---------------------------------------------------------------------------

#[derive(Default)]
struct AppClient {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    seat: Option<wl_seat::WlSeat>,
    pointer: Option<wl_pointer::WlPointer>,
    dd_mgr: Option<wl_data_device_manager::WlDataDeviceManager>,
    dd: Option<wl_data_device::WlDataDevice>,
    pending_configure: Option<u32>,
    last_button_serial: Option<u32>,
    payloads: HashMap<String, Vec<u8>>,
    send_requests: Vec<String>,
    cancelled_count: usize,
    offer_mimes: HashMap<ClientObjectId, Vec<String>>,
    current_offer: Option<wl_data_offer::WlDataOffer>,
    selection_events: usize,
}

impl Dispatch<wl_registry::WlRegistry, ()> for AppClient {
    fn event(
        state: &mut Self,
        reg: &wl_registry::WlRegistry,
        ev: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = ev
        {
            match interface.as_str() {
                "wl_compositor" => {
                    state.compositor = Some(reg.bind(name, version.min(5), qh, ()));
                }
                "wl_shm" => state.shm = Some(reg.bind(name, version.min(1), qh, ())),
                "xdg_wm_base" => state.wm_base = Some(reg.bind(name, version.min(5), qh, ())),
                "wl_seat" => state.seat = Some(reg.bind(name, version.min(7), qh, ())),
                "wl_data_device_manager" => {
                    state.dd_mgr = Some(reg.bind(name, version.min(3), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_compositor::WlCompositor, ()> for AppClient {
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

impl Dispatch<wl_surface::WlSurface, ()> for AppClient {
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

impl Dispatch<wl_shm::WlShm, ()> for AppClient {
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

impl Dispatch<wl_shm_pool::WlShmPool, ()> for AppClient {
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

impl Dispatch<wl_buffer::WlBuffer, ()> for AppClient {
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

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for AppClient {
    fn event(
        _: &mut Self,
        wm: &xdg_wm_base::XdgWmBase,
        ev: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = ev {
            wm.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for AppClient {
    fn event(
        state: &mut Self,
        _: &xdg_surface::XdgSurface,
        ev: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = ev {
            state.pending_configure = Some(serial);
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for AppClient {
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

impl Dispatch<wl_seat::WlSeat, ()> for AppClient {
    fn event(
        state: &mut Self,
        seat: &wl_seat::WlSeat,
        ev: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities { .. } = ev
            && state.pointer.is_none()
        {
            state.pointer = Some(seat.get_pointer(qh, ()));
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for AppClient {
    fn event(
        state: &mut Self,
        _: &wl_pointer::WlPointer,
        ev: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_pointer::Event::Button {
            serial,
            state: wayland_client::WEnum::Value(wl_pointer::ButtonState::Pressed),
            ..
        } = ev
        {
            state.last_button_serial = Some(serial);
        }
    }
}

impl Dispatch<wl_data_device_manager::WlDataDeviceManager, ()> for AppClient {
    fn event(
        _: &mut Self,
        _: &wl_data_device_manager::WlDataDeviceManager,
        _: wl_data_device_manager::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_data_device::WlDataDevice, ()> for AppClient {
    fn event(
        state: &mut Self,
        _: &wl_data_device::WlDataDevice,
        ev: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            wl_data_device::Event::DataOffer { id } => {
                state.offer_mimes.insert(id.id(), Vec::new());
            }
            wl_data_device::Event::Selection { id } => {
                state.selection_events += 1;
                state.current_offer = id;
            }
            _ => {}
        }
    }

    wayland_client::event_created_child!(AppClient, wl_data_device::WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (wl_data_offer::WlDataOffer, ()),
    ]);
}

impl Dispatch<wl_data_offer::WlDataOffer, ()> for AppClient {
    fn event(
        state: &mut Self,
        offer: &wl_data_offer::WlDataOffer,
        ev: wl_data_offer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_offer::Event::Offer { mime_type } = ev {
            state
                .offer_mimes
                .entry(offer.id())
                .or_default()
                .push(mime_type);
        }
    }
}

impl Dispatch<wl_data_source::WlDataSource, ()> for AppClient {
    fn event(
        state: &mut Self,
        _: &wl_data_source::WlDataSource,
        ev: wl_data_source::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            wl_data_source::Event::Send { mime_type, fd } => {
                state.send_requests.push(mime_type.clone());
                let mut file = File::from(fd);
                if let Some(bytes) = state.payloads.get(&mime_type) {
                    let _ = file.write_all(bytes);
                }
            }
            wl_data_source::Event::Cancelled => {
                state.cancelled_count += 1;
            }
            _ => {}
        }
    }
}

struct MappedAppWindow {
    _surface: wl_surface::WlSurface,
    _xdg_surface: xdg_surface::XdgSurface,
    _toplevel: xdg_toplevel::XdgToplevel,
    _pool: wl_shm_pool::WlShmPool,
    _buffer: wl_buffer::WlBuffer,
    _memfd: File,
}

fn map_app_window(queue: &mut EventQueue<AppClient>, state: &mut AppClient) -> MappedAppWindow {
    let qh = queue.handle();
    let comp = state.compositor.clone().expect("wl_compositor bound");
    let shm = state.shm.clone().expect("wl_shm bound");
    let wm = state.wm_base.clone().expect("xdg_wm_base bound");

    let surface = comp.create_surface(&qh, ());
    let xdg_surface = wm.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg_surface.get_toplevel(&qh, ());
    surface.commit();

    let deadline = Instant::now() + Duration::from_secs(3);
    while state.pending_configure.is_none() && Instant::now() < deadline {
        queue.roundtrip(state).expect("configure roundtrip");
    }
    let serial = state
        .pending_configure
        .take()
        .expect("initial xdg configure");

    let fd = rustix::fs::memfd_create("kylver-clip-win", MemfdFlags::CLOEXEC).expect("memfd");
    let mut memfd = File::from(fd);
    let stride = 64 * 4;
    memfd
        .write_all(&vec![0xff_u8; (stride * 64) as usize])
        .expect("write shm buffer");
    let pool = shm.create_pool(memfd.as_fd(), stride * 64, &qh, ());
    let buffer = pool.create_buffer(0, 64, 64, stride, wl_shm::Format::Argb8888, &qh, ());

    xdg_surface.ack_configure(serial);
    surface.attach(Some(&buffer), 0, 0);
    surface.commit();
    queue.roundtrip(state).expect("commit roundtrip");

    MappedAppWindow {
        _surface: surface,
        _xdg_surface: xdg_surface,
        _toplevel: toplevel,
        _pool: pool,
        _buffer: buffer,
        _memfd: memfd,
    }
}

// ---------------------------------------------------------------------------
// `ext_data_control_v1` + optional `kylver_shell_manager_v1` watcher client
// ---------------------------------------------------------------------------

#[derive(Default)]
struct ExtDataControlClient {
    seat: Option<wl_seat::WlSeat>,
    dc_mgr: Option<ExtDataControlManagerV1>,
    dc_dev: Option<ExtDataControlDeviceV1>,
    shell_mgr: Option<KylverShellManagerV1>,
    offer_mimes: HashMap<ClientObjectId, Vec<String>>,
    current_offer: Option<ExtDataControlOfferV1>,
    selection_events: usize,
    payloads: HashMap<String, Vec<u8>>,
    streamed_payloads: HashMap<String, usize>,
    stream_threads: Vec<thread::JoinHandle<()>>,
    send_requests: Vec<String>,
    cancelled_count: usize,
    capture_events: Vec<CaptureEventPayload>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for ExtDataControlClient {
    fn event(
        state: &mut Self,
        reg: &wl_registry::WlRegistry,
        ev: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = ev
        {
            match interface.as_str() {
                "wl_seat" => state.seat = Some(reg.bind(name, version.min(7), qh, ())),
                "ext_data_control_manager_v1" => {
                    state.dc_mgr = Some(reg.bind(name, version.min(1), qh, ()));
                }
                "kylver_shell_manager_v1" if state.shell_mgr.is_none() => {
                    state.shell_mgr = Some(reg.bind(name, version.min(1), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for ExtDataControlClient {
    fn event(
        _: &mut Self,
        _: &wl_seat::WlSeat,
        _: wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtDataControlManagerV1, ()> for ExtDataControlClient {
    fn event(
        _: &mut Self,
        _: &ExtDataControlManagerV1,
        _: ext_data_control_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtDataControlDeviceV1, ()> for ExtDataControlClient {
    fn event(
        state: &mut Self,
        _: &ExtDataControlDeviceV1,
        ev: ext_data_control_device_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            ext_data_control_device_v1::Event::DataOffer { id } => {
                state.offer_mimes.insert(id.id(), Vec::new());
            }
            ext_data_control_device_v1::Event::Selection { id } => {
                state.selection_events += 1;
                state.current_offer = id;
            }
            _ => {}
        }
    }

    wayland_client::event_created_child!(ExtDataControlClient, ExtDataControlDeviceV1, [
        ext_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ExtDataControlOfferV1, ()),
    ]);
}

impl Dispatch<ExtDataControlOfferV1, ()> for ExtDataControlClient {
    fn event(
        state: &mut Self,
        offer: &ExtDataControlOfferV1,
        ev: ext_data_control_offer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_data_control_offer_v1::Event::Offer { mime_type } = ev {
            state
                .offer_mimes
                .entry(offer.id())
                .or_default()
                .push(mime_type);
        }
    }
}

impl Dispatch<ExtDataControlSourceV1, ()> for ExtDataControlClient {
    fn event(
        state: &mut Self,
        _: &ExtDataControlSourceV1,
        ev: ext_data_control_source_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            ext_data_control_source_v1::Event::Send { mime_type, fd } => {
                state.send_requests.push(mime_type.clone());
                if let Some(&byte_count) = state.streamed_payloads.get(&mime_type) {
                    let handle = thread::spawn(move || {
                        use smithay::reexports::rustix::event::{PollFd, PollFlags, poll};
                        let mut file = File::from(fd);
                        let chunk = vec![b'Z'; 64 * 1024];
                        let mut remaining = byte_count;
                        while remaining > 0 {
                            let n = remaining.min(chunk.len());
                            let mut offset = 0;
                            while offset < n {
                                match file.write(&chunk[offset..n]) {
                                    Ok(0) => return,
                                    Ok(written) => offset += written,
                                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                                        let mut fds = [PollFd::new(&file, PollFlags::OUT)];
                                        if poll(&mut fds, None).is_err() {
                                            return;
                                        }
                                    }
                                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {
                                        continue;
                                    }
                                    Err(_) => return,
                                }
                            }
                            remaining -= n;
                        }
                    });
                    state.stream_threads.push(handle);
                } else {
                    let mut file = File::from(fd);
                    if let Some(bytes) = state.payloads.get(&mime_type) {
                        let _ = file.write_all(bytes);
                    }
                }
            }
            ext_data_control_source_v1::Event::Cancelled => {
                state.cancelled_count += 1;
            }
            _ => {}
        }
    }
}

impl Dispatch<KylverShellManagerV1, ()> for ExtDataControlClient {
    fn event(
        state: &mut Self,
        _: &KylverShellManagerV1,
        ev: kylver_shell_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let kylver_shell_manager_v1::Event::CaptureEvent { event_json } = ev
            && let Ok(parsed) = serde_json::from_str::<CaptureEventPayload>(&event_json)
        {
            state.capture_events.push(parsed);
        }
    }
}

impl ExtDataControlClient {
    fn attach_device(&mut self, qh: &QueueHandle<Self>) {
        let seat = self.seat.clone().expect("wl_seat bound");
        let mgr = self
            .dc_mgr
            .clone()
            .expect("ext_data_control_manager_v1 bound");
        self.dc_dev = Some(mgr.get_data_device(&seat, qh, ()));
    }

    fn current_offer_mimes(&self) -> Vec<String> {
        self.current_offer
            .as_ref()
            .and_then(|o| self.offer_mimes.get(&o.id()).cloned())
            .unwrap_or_default()
    }
}

// ---------------------------------------------------------------------------
// Safe raw wire client for `zwlr_data_control_manager_v1` (no `unsafe`)
// ---------------------------------------------------------------------------

#[derive(Default)]
struct WlrLog {
    offers: Vec<(ClientObjectId, Vec<String>)>,
    current_selection: Option<ClientObjectId>,
    selection_events: usize,
    payloads: HashMap<String, Vec<u8>>,
}

struct WlrOfferData(Arc<Mutex<WlrLog>>);

impl ObjectData for WlrOfferData {
    fn event(
        self: Arc<Self>,
        _: &Backend,
        msg: Message<ClientObjectId, OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        // zwlr_data_control_offer_v1::offer(mime_type: string) = opcode 0
        if msg.opcode == 0
            && let Some(Argument::Str(Some(cstr))) = msg.args.first()
            && let Ok(mime) = cstr.to_str()
        {
            let mut log = self
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some((_, mimes)) = log.offers.iter_mut().find(|(id, _)| *id == msg.sender_id) {
                mimes.push(mime.to_owned());
            }
        }
        None
    }

    fn destroyed(&self, _: ClientObjectId) {}
}

struct WlrDeviceData(Arc<Mutex<WlrLog>>);

impl ObjectData for WlrDeviceData {
    fn event(
        self: Arc<Self>,
        _: &Backend,
        msg: Message<ClientObjectId, OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        match msg.opcode {
            // data_offer(new_id) = opcode 0
            0 => {
                if let Some(Argument::NewId(offer_id)) = msg.args.first() {
                    let mut log = self
                        .0
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    log.offers.push((offer_id.clone(), Vec::new()));
                    return Some(Arc::new(WlrOfferData(Arc::clone(&self.0))));
                }
                None
            }
            // selection(object?) = opcode 1
            1 => {
                if let Some(Argument::Object(obj_id)) = msg.args.first() {
                    let mut log = self
                        .0
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    log.selection_events += 1;
                    log.current_selection = (!obj_id.is_null()).then(|| obj_id.clone());
                }
                None
            }
            _ => None,
        }
    }

    fn destroyed(&self, _: ClientObjectId) {}
}

struct WlrSourceData(Arc<Mutex<WlrLog>>);

impl ObjectData for WlrSourceData {
    fn event(
        self: Arc<Self>,
        _: &Backend,
        msg: Message<ClientObjectId, OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        // zwlr_data_control_source_v1::send(mime_type: string, fd: fd) = opcode 0
        if msg.opcode == 0
            && let [Argument::Str(Some(cstr)), Argument::Fd(fd)] = msg.args.as_slice()
            && let Ok(mime) = cstr.to_str()
        {
            let bytes = {
                let log = self
                    .0
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                log.payloads.get(mime).cloned()
            };
            if let Some(bytes) = bytes
                && let Ok(dup_fd) = fd.try_clone()
            {
                let mut file = File::from(dup_fd);
                let _ = file.write_all(&bytes);
            }
        }
        None
    }

    fn destroyed(&self, _: ClientObjectId) {}
}

struct WlrNoopData;

impl ObjectData for WlrNoopData {
    fn event(
        self: Arc<Self>,
        _: &Backend,
        _: Message<ClientObjectId, OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        None
    }

    fn destroyed(&self, _: ClientObjectId) {}
}

#[derive(Default)]
struct WlrClientState {
    seat: Option<wl_seat::WlSeat>,
    wlr_global: Option<(u32, u32)>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for WlrClientState {
    fn event(
        state: &mut Self,
        reg: &wl_registry::WlRegistry,
        ev: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = ev
        {
            match interface.as_str() {
                "wl_seat" => state.seat = Some(reg.bind(name, version.min(7), qh, ())),
                "zwlr_data_control_manager_v1" => {
                    state.wlr_global = Some((name, version.min(2)));
                }
                _ => {}
            }
        }
    }
}

wayland_client::delegate_noop!(WlrClientState: ignore wl_seat::WlSeat);

struct WlrDataControlPeer {
    conn: Connection,
    queue: EventQueue<WlrClientState>,
    state: WlrClientState,
    _mgr_id: ClientObjectId,
    _dev_id: ClientObjectId,
    log: Arc<Mutex<WlrLog>>,
}

impl WlrDataControlPeer {
    fn connect(stream: UnixStream) -> Self {
        let conn = Connection::from_socket(stream).expect("wlr Wayland connection");
        let mut queue = conn.new_event_queue::<WlrClientState>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let mut state = WlrClientState::default();
        queue.roundtrip(&mut state).expect("wlr initial roundtrip");

        let (global_name, version) = state
            .wlr_global
            .expect("zwlr_data_control_manager_v1 must be advertised");
        let seat = state.seat.clone().expect("wl_seat bound");
        let log = Arc::new(Mutex::new(WlrLog::default()));

        let mgr_iface =
            smithay::reexports::wayland_protocols_wlr::data_control::v1::server::zwlr_data_control_manager_v1::ZwlrDataControlManagerV1::interface();
        let dev_iface =
            smithay::reexports::wayland_protocols_wlr::data_control::v1::server::zwlr_data_control_device_v1::ZwlrDataControlDeviceV1::interface();

        let mgr_id = conn
            .backend()
            .send_request(
                Message {
                    sender_id: registry.id(),
                    opcode: 0, // wl_registry::bind
                    args: vec![
                        Argument::Uint(global_name),
                        Argument::Str(Some(Box::new(
                            CString::new("zwlr_data_control_manager_v1").expect("cstr"),
                        ))),
                        Argument::Uint(version),
                        Argument::NewId(ClientObjectId::null()),
                    ]
                    .into(),
                },
                Some(Arc::new(WlrNoopData)),
                Some((mgr_iface, version)),
            )
            .expect("bind zwlr_data_control_manager_v1");

        // get_data_device(id: new_id, seat: object) = opcode 1
        let dev_id = conn
            .backend()
            .send_request(
                Message {
                    sender_id: mgr_id.clone(),
                    opcode: 1,
                    args: vec![
                        Argument::NewId(ClientObjectId::null()),
                        Argument::Object(seat.id()),
                    ]
                    .into(),
                },
                Some(Arc::new(WlrDeviceData(Arc::clone(&log)))),
                Some((dev_iface, version)),
            )
            .expect("zwlr_data_control_manager_v1::get_data_device");

        let mut peer = Self {
            conn,
            queue,
            state,
            _mgr_id: mgr_id,
            _dev_id: dev_id,
            log,
        };
        peer.roundtrip();
        peer
    }

    fn roundtrip(&mut self) {
        self.queue
            .roundtrip(&mut self.state)
            .expect("wlr roundtrip");
    }

    fn current_offer_id_and_mimes(&self) -> Option<(ClientObjectId, Vec<String>)> {
        let log = self
            .log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let id = log.current_selection.clone()?;
        let mimes = log
            .offers
            .iter()
            .find(|(oid, _)| *oid == id)
            .map(|(_, m)| m.clone())
            .unwrap_or_default();
        Some((id, mimes))
    }

    fn request_receive(&mut self, offer_id: &ClientObjectId, mime: &str) -> OwnedFd {
        let (read_fd, write_fd) = pipe_with(PipeFlags::CLOEXEC).expect("pipe");
        // zwlr_data_control_offer_v1::receive(mime_type: string, fd: fd) = opcode 0
        self.conn
            .backend()
            .send_request(
                Message {
                    sender_id: offer_id.clone(),
                    opcode: 0,
                    args: vec![
                        Argument::Str(Some(Box::new(CString::new(mime).expect("mime cstr")))),
                        Argument::Fd(write_fd.as_raw_fd()),
                    ]
                    .into(),
                },
                None,
                None,
            )
            .expect("zwlr_data_control_offer_v1::receive");
        drop(write_fd);
        self.roundtrip();
        read_fd
    }

    fn set_selection(&mut self, mime: &str, payload: Vec<u8>) {
        {
            let mut log = self
                .log
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            log.payloads.insert(mime.to_owned(), payload);
        }
        let src_iface =
            smithay::reexports::wayland_protocols_wlr::data_control::v1::server::zwlr_data_control_source_v1::ZwlrDataControlSourceV1::interface();
        // create_data_source(id: new_id) = opcode 0
        let src_id = self
            .conn
            .backend()
            .send_request(
                Message {
                    sender_id: self._mgr_id.clone(),
                    opcode: 0,
                    args: vec![Argument::NewId(ClientObjectId::null())].into(),
                },
                Some(Arc::new(WlrSourceData(Arc::clone(&self.log)))),
                Some((src_iface, 2)),
            )
            .expect("create_data_source");
        // offer(mime_type: string) = opcode 0
        self.conn
            .backend()
            .send_request(
                Message {
                    sender_id: src_id.clone(),
                    opcode: 0,
                    args: vec![Argument::Str(Some(Box::new(
                        CString::new(mime).expect("mime cstr"),
                    )))]
                    .into(),
                },
                None,
                None,
            )
            .expect("source.offer");
        // set_selection(source: object?) = opcode 0
        self.conn
            .backend()
            .send_request(
                Message {
                    sender_id: self._dev_id.clone(),
                    opcode: 0,
                    args: vec![Argument::Object(src_id)].into(),
                },
                None,
                None,
            )
            .expect("device.set_selection");
        self.roundtrip();
    }
}

fn read_fd_bytes(fd: OwnedFd) -> Vec<u8> {
    let mut out = Vec::new();
    File::from(fd)
        .read_to_end(&mut out)
        .expect("read clipboard pipe");
    out
}

fn pump_inproc_ext(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    conn: &Connection,
    queue: &mut EventQueue<ExtDataControlClient>,
    client: &mut ExtDataControlClient,
) {
    for _ in 0..4 {
        let _ = conn.flush();
        display.dispatch_clients(state).expect("dispatch clients");
        let _ = state.poll_clipboard_persistence();
        display.flush_clients().expect("flush clients");
        if let Some(guard) = queue.prepare_read() {
            let _ = guard.read();
        }
        queue.dispatch_pending(client).expect("dispatch pending");
    }
}

fn pump_inproc_app(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    conn: &Connection,
    queue: &mut EventQueue<AppClient>,
    client: &mut AppClient,
) {
    for _ in 0..4 {
        let _ = conn.flush();
        display.dispatch_clients(state).expect("dispatch clients");
        let _ = state.poll_clipboard_persistence();
        display.flush_clients().expect("flush clients");
        if let Some(guard) = queue.prepare_read() {
            let _ = guard.read();
        }
        queue.dispatch_pending(client).expect("dispatch pending");
    }
}

fn pump_inproc_wlr(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    conn: &Connection,
    queue: &mut EventQueue<WlrClientState>,
    client: &mut WlrClientState,
) {
    for _ in 0..4 {
        let _ = conn.flush();
        display.dispatch_clients(state).expect("dispatch clients");
        let _ = state.poll_clipboard_persistence();
        display.flush_clients().expect("flush clients");
        if let Some(guard) = queue.prepare_read() {
            let _ = guard.read();
        }
        queue.dispatch_pending(client).expect("dispatch pending");
    }
}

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
    let mut owner_q = owner_conn.new_event_queue::<AppClient>();
    let owner_qh = owner_q.handle();
    let _owner_reg = owner_conn.display().get_registry(&owner_qh, ());
    let mut owner = AppClient::default();
    owner_q.roundtrip(&mut owner).expect("owner registry");
    let owner_dd = owner
        .dd_mgr
        .as_ref()
        .expect("wl_data_device_manager")
        .get_data_device(owner.seat.as_ref().expect("wl_seat"), &owner_qh, ());
    owner.dd = Some(owner_dd.clone());
    owner_q.roundtrip(&mut owner).expect("owner dd roundtrip");
    let _owner_win = map_app_window(&mut owner_q, &mut owner);

    // Click inside the mapped window's settled content area to obtain a genuine seat button serial.
    let poses = handle.window_poses().expect("window poses");
    let pose = poses.first().expect("mapped window pose");
    let click_x = f64::from(pose.desired.rect.x + pose.desired.rect.width * 0.5);
    let click_y = f64::from(pose.desired.rect.y + pose.desired.rect.height * 0.5);
    handle
        .send_pointer_motion(click_x, click_y)
        .expect("motion");
    handle.send_pointer_button(0x110, true).expect("press");
    handle.send_pointer_button(0x110, false).expect("release");
    let serial_deadline = Instant::now() + Duration::from_secs(2);
    while owner.last_button_serial.is_none() && Instant::now() < serial_deadline {
        owner_q.roundtrip(&mut owner).expect("serial roundtrip");
    }
    let click_serial = owner.last_button_serial.expect("real pointer press serial");

    // 2. Connect BOTH `ext_data_control_v1` and `zwlr_data_control_v1` watchers.
    let ext_conn = Connection::from_socket(
        UnixStream::connect(handle.socket_path()).expect("connect ext watcher"),
    )
    .expect("ext connection");
    let mut ext_q = ext_conn.new_event_queue::<ExtDataControlClient>();
    let ext_qh = ext_q.handle();
    let _ext_reg = ext_conn.display().get_registry(&ext_qh, ());
    let mut ext_watcher = ExtDataControlClient::default();
    ext_q.roundtrip(&mut ext_watcher).expect("ext registry");
    ext_watcher.attach_device(&ext_qh);
    ext_q.roundtrip(&mut ext_watcher).expect("ext device");

    let mut wlr_watcher =
        WlrDataControlPeer::connect(UnixStream::connect(handle.socket_path()).expect("wlr sock"));

    // 3. Owner sets a live `wl_data_device` selection.
    let live_payload = b"live wayland offer bytes".to_vec();
    owner
        .payloads
        .insert("text/plain;charset=utf-8".to_owned(), live_payload.clone());
    owner
        .payloads
        .insert("text/plain".to_owned(), live_payload.clone());
    let source = owner
        .dd_mgr
        .as_ref()
        .expect("dd_mgr")
        .create_data_source(&owner_qh, ());
    source.offer("text/plain;charset=utf-8".to_owned());
    source.offer("text/plain".to_owned());
    owner_dd.set_selection(Some(&source), click_serial);
    owner_q.roundtrip(&mut owner).expect("set_selection");

    // 4. Both watchers must observe the live offer and receive exact bytes over pipes.
    let offer_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < offer_deadline {
        ext_q.roundtrip(&mut ext_watcher).expect("ext poll");
        wlr_watcher.roundtrip();
        owner_q.roundtrip(&mut owner).expect("owner pump");
        if ext_watcher.current_offer.is_some() && wlr_watcher.current_offer_id_and_mimes().is_some()
        {
            break;
        }
    }

    let ext_offer = ext_watcher
        .current_offer
        .clone()
        .expect("ext_data_control must receive live selection offer");
    assert!(
        ext_watcher
            .current_offer_mimes()
            .contains(&"text/plain;charset=utf-8".to_owned()),
        "ext offer mimes: {:?}",
        ext_watcher.current_offer_mimes()
    );
    let (ext_r, ext_w) = pipe_with(PipeFlags::CLOEXEC).expect("ext pipe");
    ext_offer.receive("text/plain;charset=utf-8".to_owned(), ext_w.as_fd());
    drop(ext_w);
    ext_q.roundtrip(&mut ext_watcher).expect("ext receive");
    owner_q.roundtrip(&mut owner).expect("owner serve ext");
    assert_eq!(read_fd_bytes(ext_r), live_payload);

    let (wlr_offer_id, wlr_mimes) = wlr_watcher
        .current_offer_id_and_mimes()
        .expect("zwlr_data_control must receive live selection offer");
    assert!(
        wlr_mimes.contains(&"text/plain;charset=utf-8".to_owned()),
        "wlr offer mimes: {wlr_mimes:?}"
    );
    let wlr_r = wlr_watcher.request_receive(&wlr_offer_id, "text/plain;charset=utf-8");
    owner_q.roundtrip(&mut owner).expect("owner serve wlr");
    assert_eq!(read_fd_bytes(wlr_r), live_payload);

    // 5. Reverse direction: `zwlr_data_control_v1` sets a selection and `ext_data_control_v1`
    //    receives its live bytes over a pipe.
    let wlr_payload = b"from zwlr data control".to_vec();
    let prev_ext_sel_events = ext_watcher.selection_events;
    wlr_watcher.set_selection("text/plain", wlr_payload.clone());

    let rev_deadline = Instant::now() + Duration::from_secs(2);
    while ext_watcher.selection_events == prev_ext_sel_events && Instant::now() < rev_deadline {
        ext_q.roundtrip(&mut ext_watcher).expect("ext wait rev");
        wlr_watcher.roundtrip();
    }
    let ext_rev_offer = ext_watcher
        .current_offer
        .clone()
        .expect("ext_data_control must see zwlr selection");
    let (rev_r, rev_w) = pipe_with(PipeFlags::CLOEXEC).expect("rev pipe");
    ext_rev_offer.receive("text/plain".to_owned(), rev_w.as_fd());
    drop(rev_w);
    ext_q.roundtrip(&mut ext_watcher).expect("ext receive rev");
    wlr_watcher.roundtrip();
    assert_eq!(read_fd_bytes(rev_r), wlr_payload);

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
    let mut watch_q = watch_conn.new_event_queue::<ExtDataControlClient>();
    let watch_qh = watch_q.handle();
    let _watch_reg = watch_conn.display().get_registry(&watch_qh, ());
    let mut watcher = ExtDataControlClient::default();
    watch_q.roundtrip(&mut watcher).expect("watcher registry");
    watcher.attach_device(&watch_qh);
    watch_q.roundtrip(&mut watcher).expect("watcher device");

    // Client A sets `"hello persisted"` via `ext_data_control_v1`.
    {
        let a_conn = Connection::from_socket(
            UnixStream::connect(handle.socket_path()).expect("connect client A"),
        )
        .expect("client A conn");
        let mut a_q = a_conn.new_event_queue::<ExtDataControlClient>();
        let a_qh = a_q.handle();
        let _a_reg = a_conn.display().get_registry(&a_qh, ());
        let mut client_a = ExtDataControlClient::default();
        a_q.roundtrip(&mut client_a).expect("A registry");
        client_a.attach_device(&a_qh);
        a_q.roundtrip(&mut client_a).expect("A device");

        client_a.payloads.insert(
            "text/plain;charset=utf-8".to_owned(),
            b"hello persisted".to_vec(),
        );
        let src = client_a
            .dc_mgr
            .as_ref()
            .expect("dc_mgr")
            .create_data_source(&a_qh, ());
        src.offer("text/plain;charset=utf-8".to_owned());
        client_a
            .dc_dev
            .as_ref()
            .expect("dc_dev")
            .set_selection(Some(&src));
        a_q.roundtrip(&mut client_a).expect("A set_selection");

        // Pump Client A until the compositor's eager snapshot reader has pulled the payload.
        let snap_deadline = Instant::now() + Duration::from_secs(2);
        while client_a.send_requests.is_empty() && Instant::now() < snap_deadline {
            a_q.roundtrip(&mut client_a).expect("A snapshot pump");
        }
        assert!(
            client_a
                .send_requests
                .iter()
                .any(|m| m == "text/plain;charset=utf-8"),
            "compositor must eagerly snapshot non-secret selection before Client A exits"
        );
        // Pump watcher once so its baseline selection event count reflects Client A's live offer.
        watch_q
            .roundtrip(&mut watcher)
            .expect("watcher pre-disconnect");
        // Drop Client A connection here -> simulates source app exiting!
    }

    // Wait for compositor to detect disconnect and promote persisted cache.
    let prev_events = watcher.selection_events;
    let promo_deadline = Instant::now() + Duration::from_secs(2);
    while watcher.selection_events == prev_events && Instant::now() < promo_deadline {
        watch_q.roundtrip(&mut watcher).expect("wait promotion");
    }
    assert!(
        watcher.selection_events > prev_events,
        "watcher must receive a fresh promoted selection event after Client A disconnects"
    );
    assert!(
        watcher.current_offer.is_some(),
        "clipboard must remain populated after Client A disconnects"
    );

    // Client B (brand-new normal Wayland app with focused toplevel + `wl_data_device`) pastes!
    let b_conn = Connection::from_socket(
        UnixStream::connect(handle.socket_path()).expect("connect client B"),
    )
    .expect("client B conn");
    let mut b_q = b_conn.new_event_queue::<AppClient>();
    let b_qh = b_q.handle();
    let _b_reg = b_conn.display().get_registry(&b_qh, ());
    let mut client_b = AppClient::default();
    b_q.roundtrip(&mut client_b).expect("B registry");
    client_b.dd = Some(client_b.dd_mgr.as_ref().expect("dd_mgr").get_data_device(
        client_b.seat.as_ref().expect("wl_seat"),
        &b_qh,
        (),
    ));
    b_q.roundtrip(&mut client_b).expect("B dd");
    let _b_win = map_app_window(&mut b_q, &mut client_b);

    let b_deadline = Instant::now() + Duration::from_secs(2);
    while client_b.current_offer.is_none() && Instant::now() < b_deadline {
        b_q.roundtrip(&mut client_b).expect("B wait selection");
    }
    let b_offer = client_b
        .current_offer
        .clone()
        .expect("Client B must receive persisted wl_data_device selection");
    let (r_fd, w_fd) = pipe_with(PipeFlags::CLOEXEC).expect("paste pipe");
    b_offer.receive("text/plain;charset=utf-8".to_owned(), w_fd.as_fd());
    drop(w_fd);
    b_q.roundtrip(&mut client_b).expect("B receive roundtrip");
    assert_eq!(
        read_fd_bytes(r_fd),
        b"hello persisted",
        "Client B must paste exact persisted bytes after Client A disconnected"
    );

    // Explicit clear while alive MUST NOT resurrect cached clipboard on disconnect.
    {
        let c_conn = Connection::from_socket(
            UnixStream::connect(handle.socket_path()).expect("connect client C"),
        )
        .expect("client C conn");
        let mut c_q = c_conn.new_event_queue::<ExtDataControlClient>();
        let c_qh = c_q.handle();
        let _c_reg = c_conn.display().get_registry(&c_qh, ());
        let mut client_c = ExtDataControlClient::default();
        c_q.roundtrip(&mut client_c).expect("C registry");
        client_c.attach_device(&c_qh);
        c_q.roundtrip(&mut client_c).expect("C device");

        client_c
            .payloads
            .insert("text/plain".to_owned(), b"temporary".to_vec());
        let src = client_c
            .dc_mgr
            .as_ref()
            .expect("dc_mgr")
            .create_data_source(&c_qh, ());
        src.offer("text/plain".to_owned());
        client_c
            .dc_dev
            .as_ref()
            .expect("dc_dev")
            .set_selection(Some(&src));
        c_q.roundtrip(&mut client_c).expect("C set");

        let snap_dl = Instant::now() + Duration::from_secs(2);
        while client_c.send_requests.is_empty() && Instant::now() < snap_dl {
            c_q.roundtrip(&mut client_c).expect("C snap");
        }
        assert!(
            client_c.send_requests.iter().any(|m| m == "text/plain"),
            "compositor must eagerly snapshot Client C before explicit clear"
        );

        // Now explicitly clear while still live.
        client_c
            .dc_dev
            .as_ref()
            .expect("dc_dev")
            .set_selection(None);
        c_q.roundtrip(&mut client_c).expect("C explicit clear");
    }

    let clear_deadline = Instant::now() + Duration::from_secs(2);
    while watcher.current_offer.is_some() && Instant::now() < clear_deadline {
        watch_q.roundtrip(&mut watcher).expect("wait clear");
    }
    assert!(
        watcher.current_offer.is_none(),
        "explicit set_selection(None) must keep clipboard empty after owner exits"
    );

    handle.stop().expect("stop headless compositor");
}

// ---------------------------------------------------------------------------
// 3. Strict secret non-persistence (`x-kde-passwordManagerHint`)
// ---------------------------------------------------------------------------

#[test]
fn secret_password_manager_hint_is_never_persisted_and_watchers_receive_hint() {
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "wayland-dc-secret".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("KylverState");
    state.headless_mode = true;

    // Connect an `ext_data_control_v1` watcher and a `zwlr_data_control_v1` watcher.
    let (ext_srv, ext_cli) = UnixStream::pair().expect("ext pair");
    display
        .handle()
        .insert_client(ext_srv, Arc::new(ClientState::default()))
        .expect("insert ext watcher");
    let ext_conn = Connection::from_socket(ext_cli).expect("ext conn");
    let mut ext_q = ext_conn.new_event_queue::<ExtDataControlClient>();
    let ext_qh = ext_q.handle();
    let _ext_reg = ext_conn.display().get_registry(&ext_qh, ());
    let mut ext_watcher = ExtDataControlClient::default();
    pump_inproc_ext(
        &mut display,
        &mut state,
        &ext_conn,
        &mut ext_q,
        &mut ext_watcher,
    );
    ext_watcher.attach_device(&ext_qh);
    pump_inproc_ext(
        &mut display,
        &mut state,
        &ext_conn,
        &mut ext_q,
        &mut ext_watcher,
    );

    let (wlr_srv, wlr_cli) = UnixStream::pair().expect("wlr pair");
    display
        .handle()
        .insert_client(wlr_srv, Arc::new(ClientState::default()))
        .expect("insert wlr watcher");
    let wlr_conn = Connection::from_socket(wlr_cli).expect("wlr conn");
    let mut wlr_q = wlr_conn.new_event_queue::<WlrClientState>();
    let wlr_qh = wlr_q.handle();
    let wlr_reg = wlr_conn.display().get_registry(&wlr_qh, ());
    let mut wlr_state = WlrClientState::default();
    pump_inproc_wlr(
        &mut display,
        &mut state,
        &wlr_conn,
        &mut wlr_q,
        &mut wlr_state,
    );
    let (wlr_name, wlr_ver) = wlr_state
        .wlr_global
        .expect("zwlr_data_control_manager_v1 advertised");
    let wlr_log = Arc::new(Mutex::new(WlrLog::default()));
    let wlr_mgr_iface =
        smithay::reexports::wayland_protocols_wlr::data_control::v1::server::zwlr_data_control_manager_v1::ZwlrDataControlManagerV1::interface();
    let wlr_dev_iface =
        smithay::reexports::wayland_protocols_wlr::data_control::v1::server::zwlr_data_control_device_v1::ZwlrDataControlDeviceV1::interface();
    let wlr_mgr_id = wlr_conn
        .backend()
        .send_request(
            Message {
                sender_id: wlr_reg.id(),
                opcode: 0,
                args: vec![
                    Argument::Uint(wlr_name),
                    Argument::Str(Some(Box::new(
                        CString::new("zwlr_data_control_manager_v1").expect("cstr"),
                    ))),
                    Argument::Uint(wlr_ver),
                    Argument::NewId(ClientObjectId::null()),
                ]
                .into(),
            },
            Some(Arc::new(WlrNoopData)),
            Some((wlr_mgr_iface, wlr_ver)),
        )
        .expect("bind wlr mgr");
    let _wlr_dev_id = wlr_conn
        .backend()
        .send_request(
            Message {
                sender_id: wlr_mgr_id,
                opcode: 1,
                args: vec![
                    Argument::NewId(ClientObjectId::null()),
                    Argument::Object(wlr_state.seat.as_ref().expect("wlr seat").id()),
                ]
                .into(),
            },
            Some(Arc::new(WlrDeviceData(Arc::clone(&wlr_log)))),
            Some((wlr_dev_iface, wlr_ver)),
        )
        .expect("wlr get_data_device");
    pump_inproc_wlr(
        &mut display,
        &mut state,
        &wlr_conn,
        &mut wlr_q,
        &mut wlr_state,
    );

    // Seed a non-secret selection first so we prove secret selection scrubs prior cached bytes too.
    assert!(state.publish_compositor_clipboard(vec![(
        "text/plain".to_owned(),
        b"prior public text".to_vec(),
    )]));
    assert!(state.clipboard_persistence.cached_bytes() > 0);

    // Connect Client A (password manager) and publish `"s3cr3t"` with `x-kde-passwordManagerHint`.
    {
        let (a_srv, a_cli) = UnixStream::pair().expect("client A pair");
        display
            .handle()
            .insert_client(a_srv, Arc::new(ClientState::default()))
            .expect("insert client A");
        let a_conn = Connection::from_socket(a_cli).expect("A conn");
        let mut a_q = a_conn.new_event_queue::<ExtDataControlClient>();
        let a_qh = a_q.handle();
        let _a_reg = a_conn.display().get_registry(&a_qh, ());
        let mut client_a = ExtDataControlClient::default();
        pump_inproc_ext(&mut display, &mut state, &a_conn, &mut a_q, &mut client_a);
        client_a.attach_device(&a_qh);
        pump_inproc_ext(&mut display, &mut state, &a_conn, &mut a_q, &mut client_a);

        client_a
            .payloads
            .insert("text/plain;charset=utf-8".to_owned(), b"s3cr3t".to_vec());
        client_a
            .payloads
            .insert(PASSWORD_MANAGER_HINT_MIME.to_owned(), b"secret".to_vec());
        let src = client_a
            .dc_mgr
            .as_ref()
            .expect("dc_mgr")
            .create_data_source(&a_qh, ());
        src.offer("text/plain;charset=utf-8".to_owned());
        src.offer(PASSWORD_MANAGER_HINT_MIME.to_owned());
        client_a
            .dc_dev
            .as_ref()
            .expect("dc_dev")
            .set_selection(Some(&src));
        pump_inproc_ext(&mut display, &mut state, &a_conn, &mut a_q, &mut client_a);
        pump_inproc_ext(
            &mut display,
            &mut state,
            &ext_conn,
            &mut ext_q,
            &mut ext_watcher,
        );
        pump_inproc_wlr(
            &mut display,
            &mut state,
            &wlr_conn,
            &mut wlr_q,
            &mut wlr_state,
        );

        // Compositor MUST immediately mark selection sensitive, zero prior cache, and NEVER read it.
        assert!(
            state.clipboard_persistence.is_active_source_sensitive(),
            "active selection must be marked sensitive"
        );
        assert_eq!(
            state.clipboard_persistence.cached_bytes(),
            0,
            "persistence cache must hold ZERO bytes on sensitive selection"
        );
        assert!(
            state.clipboard_persistence.cached_mimes().is_empty(),
            "persistence cache must hold ZERO MIME entries on sensitive selection"
        );
        assert!(
            client_a.send_requests.is_empty(),
            "compositor must NEVER send eager snapshot read requests for secret selections"
        );

        // Both data-control watchers MUST receive `x-kde-passwordManagerHint` so
        // `ClipboardHistoryService` skips recording.
        let ext_mimes = ext_watcher.current_offer_mimes();
        assert!(
            ext_mimes.iter().any(|m| m == PASSWORD_MANAGER_HINT_MIME),
            "ext_data_control watcher must observe {PASSWORD_MANAGER_HINT_MIME}, got {ext_mimes:?}"
        );
        let wlr_mimes = {
            let log = wlr_log
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let sel = log
                .current_selection
                .clone()
                .expect("wlr watcher must see live offer");
            log.offers
                .iter()
                .find(|(id, _)| *id == sel)
                .map(|(_, m)| m.clone())
                .unwrap_or_default()
        };
        assert!(
            wlr_mimes.iter().any(|m| m == PASSWORD_MANAGER_HINT_MIME),
            "zwlr_data_control watcher must observe {PASSWORD_MANAGER_HINT_MIME}, got {wlr_mimes:?}"
        );
        // Disconnect Client A!
    }

    // Pump compositor + watchers after Client A exits.
    for _ in 0..6 {
        display.dispatch_clients(&mut state).expect("dispatch");
        let _ = state.poll_clipboard_persistence();
        display.flush_clients().expect("flush");
    }
    pump_inproc_ext(
        &mut display,
        &mut state,
        &ext_conn,
        &mut ext_q,
        &mut ext_watcher,
    );
    pump_inproc_wlr(
        &mut display,
        &mut state,
        &wlr_conn,
        &mut wlr_q,
        &mut wlr_state,
    );

    assert_eq!(
        state.clipboard_persistence.cached_bytes(),
        0,
        "cache must hold zero bytes after password manager disconnects"
    );
    assert!(
        state.clipboard_persistence.cached_mimes().is_empty(),
        "cached mimes must remain empty after password manager disconnects"
    );
    assert!(
        ext_watcher.current_offer.is_none(),
        "clipboard must be cleared (empty) after password manager disconnects (persistence={:?}, ext_events={}, ext_offer={:?})",
        state.clipboard_persistence,
        ext_watcher.selection_events,
        ext_watcher.current_offer
    );
    assert!(
        wlr_log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .current_selection
            .is_none(),
        "zwlr_data_control must also observe cleared clipboard after password manager disconnects"
    );
}

// ---------------------------------------------------------------------------
// 4. Bounded memory cap (> 8 MiB single MIME & > 16 MiB total)
// ---------------------------------------------------------------------------

#[test]
fn bounded_memory_cap_rejects_oversized_mime_and_caps_total_bytes_without_stall() {
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "wayland-dc-cap".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("KylverState");
    state.headless_mode = true;

    let (w_srv, w_cli) = UnixStream::pair().expect("watcher pair");
    display
        .handle()
        .insert_client(w_srv, Arc::new(ClientState::default()))
        .expect("insert watcher");
    let w_conn = Connection::from_socket(w_cli).expect("watcher conn");
    let mut w_q = w_conn.new_event_queue::<ExtDataControlClient>();
    let w_qh = w_q.handle();
    let _w_reg = w_conn.display().get_registry(&w_qh, ());
    let mut watcher = ExtDataControlClient::default();
    pump_inproc_ext(&mut display, &mut state, &w_conn, &mut w_q, &mut watcher);
    watcher.attach_device(&w_qh);
    pump_inproc_ext(&mut display, &mut state, &w_conn, &mut w_q, &mut watcher);

    // Case A: Single MIME payload exceeding `MAX_PERSISTED_MIME_BYTES` (8 MiB + 64 KiB).
    {
        let (a_srv, a_cli) = UnixStream::pair().expect("A pair");
        display
            .handle()
            .insert_client(a_srv, Arc::new(ClientState::default()))
            .expect("insert A");
        let a_conn = Connection::from_socket(a_cli).expect("A conn");
        let mut a_q = a_conn.new_event_queue::<ExtDataControlClient>();
        let a_qh = a_q.handle();
        let _a_reg = a_conn.display().get_registry(&a_qh, ());
        let mut client_a = ExtDataControlClient::default();
        pump_inproc_ext(&mut display, &mut state, &a_conn, &mut a_q, &mut client_a);
        client_a.attach_device(&a_qh);
        pump_inproc_ext(&mut display, &mut state, &a_conn, &mut a_q, &mut client_a);

        let oversized_len = MAX_PERSISTED_MIME_BYTES + 64 * 1024;
        client_a
            .streamed_payloads
            .insert("application/octet-stream".to_owned(), oversized_len);
        let src = client_a
            .dc_mgr
            .as_ref()
            .expect("dc_mgr")
            .create_data_source(&a_qh, ());
        src.offer("application/octet-stream".to_owned());
        client_a
            .dc_dev
            .as_ref()
            .expect("dc_dev")
            .set_selection(Some(&src));

        let dl = Instant::now() + Duration::from_secs(3);
        while client_a.send_requests.is_empty() && Instant::now() < dl {
            pump_inproc_ext(&mut display, &mut state, &a_conn, &mut a_q, &mut client_a);
        }
        assert_eq!(client_a.send_requests, vec!["application/octet-stream"]);

        // Ensure `watcher` observes Client A's live selection BEFORE Client A disconnects so the
        // post-disconnect `Some -> None` clear transition is genuinely exercised.
        pump_inproc_ext(&mut display, &mut state, &w_conn, &mut w_q, &mut watcher);
        assert!(
            watcher.current_offer.is_some(),
            "watcher must observe Client A's live oversized selection before disconnect"
        );
        assert!(
            watcher
                .current_offer_mimes()
                .contains(&"application/octet-stream".to_owned()),
            "watcher must observe application/octet-stream MIME, got {:?}",
            watcher.current_offer_mimes()
        );

        // Wait deterministically for the writer thread to finish (the snapshot worker closes the
        // pipe immediately upon exceeding `MAX_PERSISTED_MIME_BYTES`).
        for handle in client_a.stream_threads.drain(..) {
            handle.join().expect("join oversized writer thread");
        }
        // Disconnect A so the compositor immediately clears selection once the oversized snapshot
        // completes (proving zero bytes were cached and no stale offer lingers).
    }

    let clear_deadline = Instant::now() + Duration::from_secs(2);
    while watcher.current_offer.is_some() && Instant::now() < clear_deadline {
        pump_inproc_ext(&mut display, &mut state, &w_conn, &mut w_q, &mut watcher);
        if watcher.current_offer.is_some() {
            thread::sleep(Duration::from_millis(5));
        }
    }
    assert_eq!(
        state.clipboard_persistence.cached_bytes(),
        0,
        "single MIME payload > 8 MiB must NOT be cached"
    );
    assert!(state.clipboard_persistence.cached_mimes().is_empty());
    assert!(
        watcher.current_offer.is_none(),
        "disconnecting owner of oversized > 8 MiB payload must leave clipboard empty"
    );

    // Case B: Three 6 MiB MIMEs (18 MiB total > 16 MiB `MAX_PERSISTED_CLIPBOARD_BYTES`).
    // Each MIME is individually <= 8 MiB, so the store must keep at most 12 MiB (2 MIMEs)
    // and strictly never exceed `MAX_PERSISTED_CLIPBOARD_BYTES`.
    {
        let (b_srv, b_cli) = UnixStream::pair().expect("B pair");
        display
            .handle()
            .insert_client(b_srv, Arc::new(ClientState::default()))
            .expect("insert B");
        let b_conn = Connection::from_socket(b_cli).expect("B conn");
        let mut b_q = b_conn.new_event_queue::<ExtDataControlClient>();
        let b_qh = b_q.handle();
        let _b_reg = b_conn.display().get_registry(&b_qh, ());
        let mut client_b = ExtDataControlClient::default();
        pump_inproc_ext(&mut display, &mut state, &b_conn, &mut b_q, &mut client_b);
        client_b.attach_device(&b_qh);
        pump_inproc_ext(&mut display, &mut state, &b_conn, &mut b_q, &mut client_b);

        let six_mib = 6 * 1024 * 1024;
        for mime in ["text/plain;charset=utf-8", "text/html", "image/png"] {
            client_b.streamed_payloads.insert(mime.to_owned(), six_mib);
        }
        let src = client_b
            .dc_mgr
            .as_ref()
            .expect("dc_mgr")
            .create_data_source(&b_qh, ());
        src.offer("text/plain;charset=utf-8".to_owned());
        src.offer("text/html".to_owned());
        src.offer("image/png".to_owned());
        client_b
            .dc_dev
            .as_ref()
            .expect("dc_dev")
            .set_selection(Some(&src));

        let dl = Instant::now() + Duration::from_secs(3);
        while client_b.send_requests.len() < 3 && Instant::now() < dl {
            pump_inproc_ext(&mut display, &mut state, &b_conn, &mut b_q, &mut client_b);
        }
        assert_eq!(client_b.send_requests.len(), 3);

        for handle in client_b.stream_threads.drain(..) {
            handle.join().expect("join 6 MiB writer thread");
        }

        let snap_dl = Instant::now() + Duration::from_secs(3);
        while state.clipboard_persistence.cached_bytes() == 0 && Instant::now() < snap_dl {
            let _ = state.poll_clipboard_persistence();
            thread::sleep(Duration::from_millis(5));
        }

        let cached = state.clipboard_persistence.cached_bytes();
        assert!(
            cached > 0 && cached <= MAX_PERSISTED_CLIPBOARD_BYTES,
            "cached clipboard bytes ({cached}) must stay strictly within 1..={MAX_PERSISTED_CLIPBOARD_BYTES}"
        );
        assert!(
            state.clipboard_persistence.cached_mimes().len() <= 2,
            "at most two 6 MiB MIMEs fit inside 16 MiB cap, got {:?}",
            state.clipboard_persistence.cached_mimes()
        );
    }

    // Verify compositor responds immediately to a fresh client after disconnecting B.
    let (ping_srv, ping_cli) = UnixStream::pair().expect("ping pair");
    display
        .handle()
        .insert_client(ping_srv, Arc::new(ClientState::default()))
        .expect("insert ping client");
    let ping_conn = Connection::from_socket(ping_cli).expect("ping conn");
    let mut ping_q = ping_conn.new_event_queue::<AppClient>();
    let ping_qh = ping_q.handle();
    let _ping_reg = ping_conn.display().get_registry(&ping_qh, ());
    let mut ping_client = AppClient::default();
    pump_inproc_app(
        &mut display,
        &mut state,
        &ping_conn,
        &mut ping_q,
        &mut ping_client,
    );
    assert!(
        ping_client.compositor.is_some(),
        "compositor must remain completely responsive after bounded-cap enforcement"
    );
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
    let mut shell_q = shell_conn.new_event_queue::<ExtDataControlClient>();
    let shell_qh = shell_q.handle();
    let _shell_reg = shell_conn.display().get_registry(&shell_qh, ());
    let mut watcher = ExtDataControlClient::default();
    shell_q.roundtrip(&mut watcher).expect("shell registry");
    watcher.attach_device(&shell_qh);
    shell_q.roundtrip(&mut watcher).expect("shell dc device");

    // 2. Connect a focused normal Wayland application client (`wl_data_device`) so we also
    //    verify native screenshot clipboard publication reaches regular paste targets directly.
    let app_conn =
        Connection::from_socket(UnixStream::connect(handle.socket_path()).expect("connect app"))
            .expect("app conn");
    let mut app_q = app_conn.new_event_queue::<AppClient>();
    let app_qh = app_q.handle();
    let _app_reg = app_conn.display().get_registry(&app_qh, ());
    let mut app = AppClient::default();
    app_q.roundtrip(&mut app).expect("app registry");
    app.dd = Some(app.dd_mgr.as_ref().expect("dd_mgr").get_data_device(
        app.seat.as_ref().expect("wl_seat"),
        &app_qh,
        (),
    ));
    app_q.roundtrip(&mut app).expect("app dd");
    let _app_win = map_app_window(&mut app_q, &mut app);

    // 3. Trigger native screenshot-to-clipboard via Control IPC (in-process compositor publication,
    //    zero `wl-copy` subprocess spawned).
    let resp = send_request(
        &control_sock,
        &ControlRequest::Capture {
            action: CaptureAction::Screenshot {
                target: CaptureTarget::Region {
                    x: 8,
                    y: 12,
                    width: 80,
                    height: 60,
                },
                include_cursor: false,
                copy_to_clipboard: true,
                save_path: Some(shot_path.to_string_lossy().into_owned()),
            },
        },
    )
    .expect("send screenshot IPC");
    assert!(resp.is_ok(), "unexpected screenshot IPC error: {resp:?}");

    let deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < deadline {
        shell_q.roundtrip(&mut watcher).expect("watcher roundtrip");
        app_q.roundtrip(&mut app).expect("app roundtrip");
        let saved_ok = watcher.capture_events.iter().any(|ev| {
            matches!(
                ev,
                CaptureEventPayload::ScreenshotSaved {
                    width: 80,
                    height: 60,
                    copied_to_clipboard: true,
                    ..
                }
            )
        });
        if saved_ok && watcher.current_offer.is_some() && app.current_offer.is_some() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }

    assert!(
        watcher.capture_events.iter().any(|ev| matches!(
            ev,
            CaptureEventPayload::ScreenshotSaved {
                width: 80,
                height: 60,
                copied_to_clipboard: true,
                ..
            }
        )),
        "expected ScreenshotSaved {{ copied_to_clipboard: true }}, got {:?}",
        watcher.capture_events
    );

    // 4. Read `image/png` from `ext_data_control_offer_v1` and verify valid PNG + exact bytes.
    let ext_offer = watcher
        .current_offer
        .clone()
        .expect("ext_data_control must receive image/png offer");
    assert_eq!(watcher.current_offer_mimes(), vec!["image/png".to_owned()]);
    let (ext_r, ext_w) = pipe_with(PipeFlags::CLOEXEC).expect("ext png pipe");
    ext_offer.receive("image/png".to_owned(), ext_w.as_fd());
    drop(ext_w);
    shell_q.roundtrip(&mut watcher).expect("ext png roundtrip");
    let ext_png = read_fd_bytes(ext_r);

    // 5. Read `image/png` from regular focused client's `wl_data_offer` and verify exact bytes.
    let app_offer = app
        .current_offer
        .clone()
        .expect("focused wl_data_device client must receive image/png offer");
    let app_mimes = app
        .offer_mimes
        .get(&app_offer.id())
        .cloned()
        .unwrap_or_default();
    assert_eq!(app_mimes, vec!["image/png".to_owned()]);
    let (app_r, app_w) = pipe_with(PipeFlags::CLOEXEC).expect("app png pipe");
    app_offer.receive("image/png".to_owned(), app_w.as_fd());
    drop(app_w);
    app_q.roundtrip(&mut app).expect("app png roundtrip");
    let app_png = read_fd_bytes(app_r);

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
