// SPDX-License-Identifier: MIT

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Write;
use std::os::fd::AsFd;
use std::os::unix::net::{UnixListener, UnixStream};

use kylver_compositor::state::ClientState;
use kylver_protocol::wayland::client::kylver_portal_bridge_manager_v1::{
    InputCaptureCapability, KylverPortalBridgeManagerV1,
};
use kylver_protocol::wayland::client::kylver_portal_input_capture_v1::{
    self, KylverPortalInputCaptureV1,
};
use rustix::fs::{MemfdFlags, memfd_create};
use smithay::reexports::wayland_server::Client as ServerClient;
use wayland_client::backend::ObjectId;
use wayland_client::protocol::{
    wl_buffer::WlBuffer,
    wl_compositor::WlCompositor,
    wl_data_device::{self, WlDataDevice},
    wl_data_device_manager::{DndAction, WlDataDeviceManager},
    wl_data_offer::WlDataOffer,
    wl_data_source::{self, WlDataSource},
    wl_output::WlOutput,
    wl_pointer::{self, WlPointer},
    wl_registry::{self, WlRegistry},
    wl_seat::{self, WlSeat},
    wl_shm::{Format as ShmFormat, WlShm},
    wl_shm_pool::WlShmPool,
    wl_surface::{self, WlSurface},
    wl_touch::{self, WlTouch},
};
use wayland_client::{Connection, EventQueue, Proxy, QueueHandle, WEnum};
use wayland_protocols::ext::session_lock::v1::client::{
    ext_session_lock_manager_v1::ExtSessionLockManagerV1,
    ext_session_lock_surface_v1::{self, ExtSessionLockSurfaceV1},
    ext_session_lock_v1::{self, ExtSessionLockV1},
};
use wayland_protocols::wp::security_context::v1::client::{
    wp_security_context_manager_v1::WpSecurityContextManagerV1,
    wp_security_context_v1::WpSecurityContextV1,
};
use wayland_protocols::xdg::shell::client::{
    xdg_popup::{self, XdgPopup},
    xdg_positioner::{self, XdgPositioner},
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::XdgToplevel,
    xdg_wm_base::{self, XdgWmBase},
};
use wayland_protocols::xdg::toplevel_drag::v1::client::{
    xdg_toplevel_drag_manager_v1::XdgToplevelDragManagerV1, xdg_toplevel_drag_v1::XdgToplevelDragV1,
};
use wayland_protocols::xdg::toplevel_tag::v1::client::xdg_toplevel_tag_manager_v1::XdgToplevelTagManagerV1;

use kylver_tear_support::wire::{
    IsolatedCompositor, drain_raw_events, wl_encode_string, wl_msg_u32s,
};

pub const DND_MIME: &str = "application/x-kylver-tear-tab";

struct DragDispatch;

trait OnDragEvent<I: Proxy>: Sized {
    fn on_event(&mut self, proxy: &I, event: I::Event, qh: &QueueHandle<Self>);

    fn on_child(
        _opcode: u16,
        _qh: &QueueHandle<Self>,
    ) -> std::sync::Arc<dyn wayland_client::backend::ObjectData> {
        panic!("unexpected child object for {}", I::interface().name);
    }
}

kylver_tear_support::impl_client_dispatch!(DragDispatch, OnDragEvent);

#[derive(Default)]
pub struct DragClientData {
    pub compositor: Option<WlCompositor>,
    pub shm: Option<WlShm>,
    pub wm_base: Option<XdgWmBase>,
    pub seat: Option<WlSeat>,
    pub pointer: Option<WlPointer>,
    pub touch: Option<WlTouch>,
    pub ddm: Option<WlDataDeviceManager>,
    pub data_device: Option<WlDataDevice>,
    pub drag_mgr: Option<XdgToplevelDragManagerV1>,
    pub drag_mgr_version: Option<u32>,
    pub tag_mgr: Option<XdgToplevelTagManagerV1>,
    pub sec_ctx_mgr: Option<WpSecurityContextManagerV1>,
    pub outputs: HashMap<u32, WlOutput>,
    pub entered_surfaces: HashMap<ObjectId, HashSet<u32>>,
    pub pending_configures: HashMap<ObjectId, u32>,
    pub last_press_serial: Option<u32>,
    pub last_touch_down_serial: Option<u32>,
    pub last_dnd_enter_serial: Option<u32>,
    pub active_offer: Option<WlDataOffer>,
    pub old_offers: Vec<WlDataOffer>,
    pub auto_accept_mime: Option<String>,
    pub auto_accept_action: Option<DndAction>,
    pub dnd_enter_count: usize,
    pub dnd_enter_surfaces: Vec<ObjectId>,
    pub dnd_motion_count: usize,
    pub dnd_leave_count: usize,
    pub drop_count: usize,
    pub drop_performed_count: usize,
    pub cancelled_count: usize,
    pub finished_count: usize,
}

impl DragClientData {
    pub fn reset_dnd_counters(&mut self) {
        self.dnd_enter_count = 0;
        self.dnd_enter_surfaces.clear();
        self.dnd_motion_count = 0;
        self.dnd_leave_count = 0;
        self.drop_count = 0;
        self.drop_performed_count = 0;
        self.cancelled_count = 0;
        self.finished_count = 0;
    }

    pub fn entered_output_count(&self, surf: &WlSurface) -> usize {
        self.entered_surfaces
            .get(&surf.id())
            .map_or(0, HashSet::len)
    }

    pub fn finish_and_clear_offers(&mut self) {
        if let Some(offer) = self.active_offer.take() {
            offer.finish();
            offer.destroy();
        }
        for offer in self.old_offers.drain(..) {
            offer.destroy();
        }
    }

    pub fn destroy_old_offers(&mut self) {
        if let Some(offer) = self.active_offer.take() {
            offer.destroy();
        }
        for offer in self.old_offers.drain(..) {
            offer.destroy();
        }
    }
}

wayland_client::delegate_noop!(DragClientData: ignore WlCompositor);
wayland_client::delegate_noop!(DragClientData: ignore WlShm);
wayland_client::delegate_noop!(DragClientData: ignore WlShmPool);
wayland_client::delegate_noop!(DragClientData: ignore WlBuffer);
wayland_client::delegate_noop!(DragClientData: ignore WlOutput);
wayland_client::delegate_noop!(DragClientData: ignore XdgToplevel);
wayland_client::delegate_noop!(DragClientData: ignore XdgPositioner);
wayland_client::delegate_noop!(DragClientData: ignore WlDataDeviceManager);
wayland_client::delegate_noop!(DragClientData: ignore WlDataOffer);
wayland_client::delegate_noop!(DragClientData: ignore XdgToplevelDragManagerV1);
wayland_client::delegate_noop!(DragClientData: ignore XdgToplevelDragV1);
wayland_client::delegate_noop!(DragClientData: ignore XdgToplevelTagManagerV1);
wayland_client::delegate_noop!(DragClientData: ignore WpSecurityContextManagerV1);
wayland_client::delegate_noop!(DragClientData: ignore WpSecurityContextV1);

wayland_client::delegate_dispatch!(DragClientData: [WlRegistry: ()] => DragDispatch);
impl OnDragEvent<WlRegistry> for DragClientData {
    fn on_event(&mut self, reg: &WlRegistry, ev: wl_registry::Event, qh: &QueueHandle<Self>) {
        let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = ev
        else {
            return;
        };
        match interface.as_str() {
            "wl_compositor" => self.compositor = Some(reg.bind(name, version.min(6), qh, ())),
            "wl_shm" => self.shm = Some(reg.bind(name, version.min(1), qh, ())),
            "xdg_wm_base" => self.wm_base = Some(reg.bind(name, version.min(6), qh, ())),
            "wl_seat" => self.seat = Some(reg.bind(name, version.min(7), qh, ())),
            "wl_output" => {
                self.outputs
                    .insert(name, reg.bind(name, version.min(4), qh, ()));
            }
            "wl_data_device_manager" => {
                self.ddm = Some(reg.bind(name, version.min(3), qh, ()));
            }
            "xdg_toplevel_drag_manager_v1" => {
                self.drag_mgr_version = Some(version);
                self.drag_mgr = Some(reg.bind(name, version.min(1), qh, ()));
            }
            "xdg_toplevel_tag_manager_v1" => {
                self.tag_mgr = Some(reg.bind(name, version.min(1), qh, ()));
            }
            "wp_security_context_manager_v1" => {
                self.sec_ctx_mgr = Some(reg.bind(name, version.min(1), qh, ()));
            }
            _ => {}
        }
    }
}

wayland_client::delegate_dispatch!(DragClientData: [XdgWmBase: ()] => DragDispatch);
impl OnDragEvent<XdgWmBase> for DragClientData {
    fn on_event(&mut self, wm: &XdgWmBase, ev: xdg_wm_base::Event, _: &QueueHandle<Self>) {
        if let xdg_wm_base::Event::Ping { serial } = ev {
            wm.pong(serial);
        }
    }
}

wayland_client::delegate_dispatch!(DragClientData: [XdgSurface: ()] => DragDispatch);
impl OnDragEvent<XdgSurface> for DragClientData {
    fn on_event(&mut self, xdg: &XdgSurface, ev: xdg_surface::Event, _: &QueueHandle<Self>) {
        if let xdg_surface::Event::Configure { serial } = ev {
            self.pending_configures.insert(xdg.id(), serial);
        }
    }
}

wayland_client::delegate_dispatch!(DragClientData: [XdgPopup: ()] => DragDispatch);
impl OnDragEvent<XdgPopup> for DragClientData {
    fn on_event(&mut self, _: &XdgPopup, _: xdg_popup::Event, _: &QueueHandle<Self>) {}
}

wayland_client::delegate_dispatch!(DragClientData: [WlSeat: ()] => DragDispatch);
impl OnDragEvent<WlSeat> for DragClientData {
    fn on_event(&mut self, seat: &WlSeat, ev: wl_seat::Event, qh: &QueueHandle<Self>) {
        let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = ev
        else {
            return;
        };
        if caps.contains(wl_seat::Capability::Pointer) && self.pointer.is_none() {
            self.pointer = Some(seat.get_pointer(qh, ()));
        }
        if caps.contains(wl_seat::Capability::Touch) && self.touch.is_none() {
            self.touch = Some(seat.get_touch(qh, ()));
        }
    }
}

wayland_client::delegate_dispatch!(DragClientData: [WlPointer: ()] => DragDispatch);
impl OnDragEvent<WlPointer> for DragClientData {
    fn on_event(&mut self, _: &WlPointer, ev: wl_pointer::Event, _: &QueueHandle<Self>) {
        if let wl_pointer::Event::Button {
            serial,
            state: WEnum::Value(wl_pointer::ButtonState::Pressed),
            ..
        } = ev
        {
            self.last_press_serial = Some(serial);
        }
    }
}

wayland_client::delegate_dispatch!(DragClientData: [WlTouch: ()] => DragDispatch);
impl OnDragEvent<WlTouch> for DragClientData {
    fn on_event(&mut self, _: &WlTouch, ev: wl_touch::Event, _: &QueueHandle<Self>) {
        if let wl_touch::Event::Down { serial, .. } = ev {
            self.last_touch_down_serial = Some(serial);
        }
    }
}

wayland_client::delegate_dispatch!(DragClientData: [WlDataSource: ()] => DragDispatch);
impl OnDragEvent<WlDataSource> for DragClientData {
    fn on_event(&mut self, _: &WlDataSource, ev: wl_data_source::Event, _: &QueueHandle<Self>) {
        match ev {
            wl_data_source::Event::DndDropPerformed => self.drop_performed_count += 1,
            wl_data_source::Event::Cancelled => self.cancelled_count += 1,
            wl_data_source::Event::DndFinished => self.finished_count += 1,
            _ => {}
        }
    }
}

wayland_client::delegate_dispatch!(DragClientData: [WlDataDevice: ()] => DragDispatch);
impl OnDragEvent<WlDataDevice> for DragClientData {
    fn on_event(&mut self, _: &WlDataDevice, ev: wl_data_device::Event, _: &QueueHandle<Self>) {
        match ev {
            wl_data_device::Event::DataOffer { id } => {
                if let Some(prev) = self.active_offer.replace(id) {
                    self.old_offers.push(prev);
                }
            }
            wl_data_device::Event::Enter {
                serial,
                surface,
                id,
                ..
            } => {
                self.last_dnd_enter_serial = Some(serial);
                self.dnd_enter_count += 1;
                self.dnd_enter_surfaces.push(surface.id());
                if let Some(offer) = id {
                    if let Some(mime) = self.auto_accept_mime.clone() {
                        offer.accept(serial, Some(mime));
                    }
                    if let Some(action) = self.auto_accept_action {
                        offer.set_actions(action, action);
                    }
                    self.active_offer = Some(offer);
                }
            }
            wl_data_device::Event::Motion { .. } => {
                self.dnd_motion_count += 1;
            }
            wl_data_device::Event::Leave => {
                self.dnd_leave_count += 1;
            }
            wl_data_device::Event::Drop => {
                self.drop_count += 1;
            }
            _ => {}
        }
    }

    fn on_child(
        opcode: u16,
        qh: &QueueHandle<Self>,
    ) -> std::sync::Arc<dyn wayland_client::backend::ObjectData> {
        assert_eq!(opcode, wl_data_device::EVT_DATA_OFFER_OPCODE);
        qh.make_data::<WlDataOffer, ()>(())
    }
}

wayland_client::delegate_dispatch!(DragClientData: [WlSurface: ()] => DragDispatch);
impl OnDragEvent<WlSurface> for DragClientData {
    fn on_event(&mut self, surf: &WlSurface, ev: wl_surface::Event, _: &QueueHandle<Self>) {
        let id = surf.id();
        match ev {
            wl_surface::Event::Enter { output } => {
                if let Some((&name, _)) = self.outputs.iter().find(|(_, o)| **o == output) {
                    self.entered_surfaces.entry(id).or_default().insert(name);
                }
            }
            wl_surface::Event::Leave { output } => {
                if let Some((&name, _)) = self.outputs.iter().find(|(_, o)| **o == output)
                    && let Some(set) = self.entered_surfaces.get_mut(&id)
                {
                    set.remove(&name);
                }
            }
            _ => {}
        }
    }
}

pub struct ShmBuf {
    pub file: File,
    pub pool: WlShmPool,
    pub buffer: WlBuffer,
    pub size: (i32, i32),
}

impl ShmBuf {
    pub fn create(shm: &WlShm, qh: &QueueHandle<DragClientData>, size: (i32, i32)) -> Self {
        let w = size.0.max(1);
        let h = size.1.max(1);
        let stride = w * 4;
        let len = usize::try_from(stride * h).expect("positive shm len");
        let fd = memfd_create(c"kylver-tear-drag-shm", MemfdFlags::CLOEXEC).expect("memfd_create");
        let mut file = File::from(fd);
        file.write_all(&vec![0xee_u8; len]).expect("write shm");
        let pool = shm.create_pool(file.as_fd(), stride * h, qh, ());
        let buffer = pool.create_buffer(0, w, h, stride, ShmFormat::Argb8888, qh, ());
        Self {
            file,
            pool,
            buffer,
            size: (w, h),
        }
    }

    pub fn destroy(self) {
        self.buffer.destroy();
        self.pool.destroy();
        drop(self.file);
    }
}

pub struct PopupHandle {
    pub surface: WlSurface,
    pub xdg_surface: XdgSurface,
    pub popup: XdgPopup,
    pub shm: Option<ShmBuf>,
}

impl PopupHandle {
    pub fn destroy(self) {
        if self.shm.is_some() {
            self.surface.attach(None, 0, 0);
            self.surface.commit();
        }
        if let Some(shm) = self.shm {
            shm.destroy();
        }
        self.popup.destroy();
        self.xdg_surface.destroy();
        self.surface.destroy();
    }
}

pub struct ToplevelHandle {
    pub surface: WlSurface,
    pub xdg_surface: XdgSurface,
    pub toplevel: XdgToplevel,
    pub shm: Option<ShmBuf>,
    pub popup: Option<PopupHandle>,
    pub geom_origin: (i32, i32),
    pub mapped: bool,
    pub alive: bool,
}

impl ToplevelHandle {
    pub fn attach_and_commit_buffer(
        &mut self,
        shm_global: &WlShm,
        qh: &QueueHandle<DragClientData>,
        data: &mut DragClientData,
        size: (i32, i32),
        geom_origin: (i32, i32),
    ) {
        if let Some(serial) = data.pending_configures.remove(&self.xdg_surface.id()) {
            self.xdg_surface.ack_configure(serial);
        }
        let next_shm = ShmBuf::create(shm_global, qh, size);
        let (gx, gy) = geom_origin;
        let gw = (size.0 - gx * 2).max(1);
        let gh = (size.1 - gy * 2).max(1);
        self.xdg_surface.set_window_geometry(gx, gy, gw, gh);
        self.surface.attach(Some(&next_shm.buffer), 0, 0);
        self.surface.commit();
        if let Some(old) = self.shm.replace(next_shm) {
            old.destroy();
        }
        self.geom_origin = geom_origin;
        self.mapped = true;
    }

    pub fn unmap(&mut self) {
        if !self.alive || !self.mapped {
            return;
        }
        if let Some(popup) = self.popup.take() {
            popup.destroy();
        }
        self.surface.attach(None, 0, 0);
        self.surface.commit();
        self.mapped = false;
    }

    pub fn destroy_all(mut self) {
        if let Some(popup) = self.popup.take() {
            popup.destroy();
        }
        if self.alive {
            self.surface.attach(None, 0, 0);
            self.surface.commit();
        }
        if let Some(shm) = self.shm.take() {
            shm.destroy();
        }
        if self.alive {
            self.toplevel.destroy();
            self.xdg_surface.destroy();
            self.surface.destroy();
            self.alive = false;
        }
    }
}

pub struct DragClient {
    pub _server: ServerClient,
    pub conn: Connection,
    pub queue: EventQueue<DragClientData>,
    pub data: DragClientData,
    pub _registry: WlRegistry,
}

impl DragClient {
    pub fn connect(comp: &mut IsolatedCompositor, client_state: ClientState) -> Self {
        let (server, cli) = comp.insert_client(client_state);
        Self::from_stream(comp, server, cli)
    }

    pub fn connect_sandboxed(
        comp: &mut IsolatedCompositor,
        host: &mut DragClient,
        app_id: &str,
    ) -> Self {
        let dir = tempfile::tempdir().expect("sandbox tempdir");
        let sock_path = dir.path().join("sandbox.sock");
        let listener = UnixListener::bind(&sock_path).expect("bind sandbox listener");
        listener.set_nonblocking(true).expect("nb listener");
        let close_fd = rustix::fs::memfd_create(c"tear-drag-secctx-close", MemfdFlags::CLOEXEC)
            .expect("close memfd");

        let qh = host.queue.handle();
        let mgr = host
            .data
            .sec_ctx_mgr
            .clone()
            .expect("wp_security_context_manager_v1");
        let ctx = mgr.create_listener(listener.as_fd(), close_fd.as_fd(), &qh, ());
        ctx.set_sandbox_engine("tear.sandbox".to_owned());
        ctx.set_app_id(app_id.to_owned());
        ctx.commit();
        host.pump(comp);

        let cli = UnixStream::connect(&sock_path).expect("connect sandbox sock");
        let _ = cli.set_nonblocking(true);
        let (srv, _) = listener.accept().expect("accept sandbox sock");
        let _ = srv.set_nonblocking(true);
        let _ = comp.state.take_pending_security_contexts();
        let server_client = comp
            .display
            .handle()
            .insert_client(
                srv,
                std::sync::Arc::new(ClientState::sandboxed(
                    smithay::wayland::security_context::SecurityContext {
                        sandbox_engine: Some("tear.sandbox".to_owned()),
                        app_id: Some(app_id.to_owned()),
                        instance_id: Some("inst-1".to_owned()),
                        creator_client_id: host._server.id(),
                    },
                )),
            )
            .expect("insert sandboxed client");
        drop(ctx);
        drop(close_fd);
        drop(listener);
        drop(dir);
        Self::from_stream(comp, server_client, cli)
    }

    fn from_stream(
        comp: &mut IsolatedCompositor,
        server: ServerClient,
        stream: UnixStream,
    ) -> Self {
        let _ = stream.set_nonblocking(true);
        let conn = Connection::from_socket(stream).expect("Connection::from_socket");
        let queue = conn.new_event_queue::<DragClientData>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let mut this = Self {
            _server: server,
            conn,
            queue,
            data: DragClientData::default(),
            _registry: registry,
        };
        this.pump(comp);
        this.pump(comp);
        if let Some(seat) = this.data.seat.clone()
            && let Some(ddm) = this.data.ddm.clone()
            && this.data.data_device.is_none()
        {
            let qh = this.queue.handle();
            this.data.data_device = Some(ddm.get_data_device(&seat, &qh, ()));
        }
        this.pump(comp);
        this
    }

    pub fn handle(&self) -> QueueHandle<DragClientData> {
        self.queue.handle()
    }

    pub fn pump(&mut self, comp: &mut IsolatedCompositor) {
        for _ in 0..4 {
            let _ = self.conn.flush();
            comp.dispatch();
            let _ = self.queue.dispatch_pending(&mut self.data);
            if let Some(guard) = self.queue.prepare_read() {
                let _ = guard.read();
            }
            let _ = self.queue.dispatch_pending(&mut self.data);
        }
    }

    pub fn create_unmapped_toplevel(&mut self, comp: &mut IsolatedCompositor) -> ToplevelHandle {
        let qh = self.handle();
        let compositor = self.data.compositor.clone().expect("wl_compositor");
        let wm = self.data.wm_base.clone().expect("xdg_wm_base");
        let surface = compositor.create_surface(&qh, ());
        let xdg_surface = wm.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg_surface.get_toplevel(&qh, ());
        surface.commit();
        self.pump(comp);
        ToplevelHandle {
            surface,
            xdg_surface,
            toplevel,
            shm: None,
            popup: None,
            geom_origin: (0, 0),
            mapped: false,
            alive: true,
        }
    }

    pub fn map_toplevel(
        &mut self,
        comp: &mut IsolatedCompositor,
        size: (i32, i32),
        geom_origin: (i32, i32),
    ) -> ToplevelHandle {
        let mut handle = self.create_unmapped_toplevel(comp);
        let shm = self.data.shm.clone().expect("wl_shm");
        let qh = self.handle();
        handle.attach_and_commit_buffer(&shm, &qh, &mut self.data, size, geom_origin);
        self.pump(comp);
        handle
    }

    pub fn attach_popup(
        &mut self,
        comp: &mut IsolatedCompositor,
        parent: &mut ToplevelHandle,
        anchor_rect: (i32, i32, i32, i32),
        size: (i32, i32),
    ) {
        let qh = self.handle();
        let compositor = self.data.compositor.clone().expect("wl_compositor");
        let shm = self.data.shm.clone().expect("wl_shm");
        let wm = self.data.wm_base.clone().expect("xdg_wm_base");
        let pos: XdgPositioner = wm.create_positioner(&qh, ());
        pos.set_size(size.0, size.1);
        pos.set_anchor_rect(anchor_rect.0, anchor_rect.1, anchor_rect.2, anchor_rect.3);
        pos.set_anchor(xdg_positioner::Anchor::BottomLeft);
        pos.set_gravity(xdg_positioner::Gravity::BottomRight);
        let surface = compositor.create_surface(&qh, ());
        let xdg_surface = wm.get_xdg_surface(&surface, &qh, ());
        let popup = xdg_surface.get_popup(Some(&parent.xdg_surface), &pos, &qh, ());
        pos.destroy();
        surface.commit();
        self.pump(comp);
        if let Some(serial) = self.data.pending_configures.remove(&xdg_surface.id()) {
            xdg_surface.ack_configure(serial);
        }
        let shm_buf = ShmBuf::create(&shm, &qh, size);
        surface.attach(Some(&shm_buf.buffer), 0, 0);
        surface.commit();
        self.pump(comp);
        if let Some(old) = parent.popup.replace(PopupHandle {
            surface,
            xdg_surface,
            popup,
            shm: Some(shm_buf),
        }) {
            old.destroy();
        }
    }

    pub fn create_source_and_drag(&mut self) -> (WlDataSource, XdgToplevelDragV1) {
        let qh = self.handle();
        let src = self
            .data
            .ddm
            .as_ref()
            .expect("wl_data_device_manager")
            .create_data_source(&qh, ());
        src.offer(DND_MIME.to_owned());
        src.set_actions(DndAction::Move | DndAction::Copy);
        let drag = self
            .data
            .drag_mgr
            .as_ref()
            .expect("xdg_toplevel_drag_manager_v1")
            .get_xdg_toplevel_drag(&src, &qh, ());
        (src, drag)
    }

    pub fn protocol_error(&self) -> Option<String> {
        self.conn.protocol_error().map(|e| format!("{e:?}"))
    }
}

pub fn pump_clients(comp: &mut IsolatedCompositor, clients: &mut [&mut DragClient]) {
    for _ in 0..4 {
        for c in clients.iter() {
            let _ = c.conn.flush();
        }
        comp.dispatch();
        for c in clients.iter_mut() {
            let _ = c.queue.dispatch_pending(&mut c.data);
            if let Some(guard) = c.queue.prepare_read() {
                let _ = guard.read();
            }
            let _ = c.queue.dispatch_pending(&mut c.data);
        }
    }
}

#[derive(Default)]
pub struct LockerState {
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    outputs: Vec<WlOutput>,
    lock_mgr: Option<ExtSessionLockManagerV1>,
    pending_configures: HashMap<ObjectId, u32>,
    pub locked_events: usize,
    pub finished_events: usize,
}

wayland_client::delegate_noop!(LockerState: ignore WlCompositor);
wayland_client::delegate_noop!(LockerState: ignore WlSurface);
wayland_client::delegate_noop!(LockerState: ignore WlShm);
wayland_client::delegate_noop!(LockerState: ignore WlShmPool);
wayland_client::delegate_noop!(LockerState: ignore WlBuffer);
wayland_client::delegate_noop!(LockerState: ignore WlOutput);
wayland_client::delegate_noop!(LockerState: ignore ExtSessionLockManagerV1);

wayland_client::delegate_dispatch!(LockerState: [WlRegistry: ()] => DragDispatch);
impl OnDragEvent<WlRegistry> for LockerState {
    fn on_event(&mut self, reg: &WlRegistry, ev: wl_registry::Event, qh: &QueueHandle<Self>) {
        let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = ev
        else {
            return;
        };
        match interface.as_str() {
            "wl_compositor" => self.compositor = Some(reg.bind(name, version.min(6), qh, ())),
            "wl_shm" => self.shm = Some(reg.bind(name, version.min(1), qh, ())),
            "wl_output" => self.outputs.push(reg.bind(name, version.min(4), qh, ())),
            "ext_session_lock_manager_v1" => {
                self.lock_mgr = Some(reg.bind(name, version.min(1), qh, ()));
            }
            _ => {}
        }
    }
}

wayland_client::delegate_dispatch!(LockerState: [ExtSessionLockV1: ()] => DragDispatch);
impl OnDragEvent<ExtSessionLockV1> for LockerState {
    fn on_event(
        &mut self,
        _: &ExtSessionLockV1,
        ev: ext_session_lock_v1::Event,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            ext_session_lock_v1::Event::Locked => self.locked_events += 1,
            ext_session_lock_v1::Event::Finished => self.finished_events += 1,
            _ => {}
        }
    }
}

wayland_client::delegate_dispatch!(LockerState: [ExtSessionLockSurfaceV1: ()] => DragDispatch);
impl OnDragEvent<ExtSessionLockSurfaceV1> for LockerState {
    fn on_event(
        &mut self,
        ls: &ExtSessionLockSurfaceV1,
        ev: ext_session_lock_surface_v1::Event,
        _: &QueueHandle<Self>,
    ) {
        if let ext_session_lock_surface_v1::Event::Configure { serial, .. } = ev {
            self.pending_configures.insert(ls.id(), serial);
        }
    }
}

struct LockSurfEntry {
    lock_surface: ExtSessionLockSurfaceV1,
    surface: WlSurface,
    pool: WlShmPool,
    buffer: WlBuffer,
    file: File,
}

struct ActiveLock {
    lock: ExtSessionLockV1,
    entries: Vec<LockSurfEntry>,
    locked_confirmed: bool,
}

impl ActiveLock {
    fn release_surfaces(self, unlock: bool) {
        for e in self.entries {
            e.lock_surface.destroy();
            e.surface.destroy();
            e.buffer.destroy();
            e.pool.destroy();
            drop(e.file);
        }
        if unlock && self.locked_confirmed {
            self.lock.unlock_and_destroy();
        } else {
            self.lock.destroy();
        }
    }
}

pub struct LockerClient {
    conn: Connection,
    queue: EventQueue<LockerState>,
    state: LockerState,
    _registry: WlRegistry,
    active: Option<ActiveLock>,
}

impl LockerClient {
    pub fn connect(comp: &mut IsolatedCompositor) -> Self {
        let (_srv, cli) = comp.insert_client(ClientState::trusted_shell());
        let conn = Connection::from_socket(cli).expect("locker Connection");
        let queue = conn.new_event_queue::<LockerState>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let mut this = Self {
            conn,
            queue,
            state: LockerState::default(),
            _registry: registry,
            active: None,
        };
        this.pump(comp);
        this.pump(comp);
        this
    }

    pub fn pump(&mut self, comp: &mut IsolatedCompositor) {
        for _ in 0..4 {
            let _ = self.conn.flush();
            comp.dispatch();
            if let Some(guard) = self.queue.prepare_read() {
                let _ = guard.read();
            }
            let _ = self.queue.dispatch_pending(&mut self.state);
        }
    }

    pub fn lock(&mut self, comp: &mut IsolatedCompositor) -> bool {
        if self.active.is_some() {
            return false;
        }
        let mgr = self.state.lock_mgr.clone().expect("lock mgr");
        let compositor = self.state.compositor.clone().expect("wl_compositor");
        let shm = self.state.shm.clone().expect("wl_shm");
        let outputs = self.state.outputs.clone();
        let qh = self.queue.handle();

        let prev_locked = self.state.locked_events;
        let prev_finished = self.state.finished_events;
        let lock = mgr.lock(&qh, ());
        let mut pending_surfs = Vec::new();
        for output in &outputs {
            let surface = compositor.create_surface(&qh, ());
            let lock_surface = lock.get_lock_surface(&surface, output, &qh, ());
            pending_surfs.push((surface, lock_surface));
        }
        self.pump(comp);
        if self.state.finished_events > prev_finished {
            for (surface, lock_surface) in pending_surfs {
                lock_surface.destroy();
                surface.destroy();
            }
            lock.destroy();
            self.pump(comp);
            return false;
        }

        let mut entries = Vec::new();
        let w = 1280;
        let h = 720;
        let stride = w * 4;
        for (surface, lock_surface) in pending_surfs {
            let fd = memfd_create(c"tear-drag-lock-shm", MemfdFlags::CLOEXEC).expect("lock memfd");
            let mut file = File::from(fd);
            file.write_all(&vec![0x11_u8; (stride * h) as usize])
                .expect("write lock shm");
            let pool = shm.create_pool(file.as_fd(), stride * h, &qh, ());
            let buffer = pool.create_buffer(0, w, h, stride, ShmFormat::Argb8888, &qh, ());
            if let Some(serial) = self.state.pending_configures.remove(&lock_surface.id()) {
                lock_surface.ack_configure(serial);
            }
            surface.attach(Some(&buffer), 0, 0);
            surface.commit();
            entries.push(LockSurfEntry {
                lock_surface,
                surface,
                pool,
                buffer,
                file,
            });
        }
        self.pump(comp);
        let _ = comp.state.mark_all_outputs_locked_frame_presented();
        self.pump(comp);
        let locked_confirmed = self.state.locked_events > prev_locked;
        self.active = Some(ActiveLock {
            lock,
            entries,
            locked_confirmed,
        });
        true
    }

    pub fn unlock(&mut self, comp: &mut IsolatedCompositor) {
        if let Some(active) = self.active.take() {
            active.release_surfaces(true);
            self.pump(comp);
        }
    }

    pub fn cleanup(&mut self, comp: &mut IsolatedCompositor) {
        if let Some(active) = self.active.take() {
            active.release_surfaces(true);
            self.pump(comp);
        }
    }

    pub fn protocol_error(&self) -> Option<String> {
        self.conn.protocol_error().map(|e| format!("{e:?}"))
    }
}

#[derive(Default)]
pub struct PortalIcState {
    manager: Option<KylverPortalBridgeManagerV1>,
    pub zone_set: Option<u32>,
    pub active_id: Option<u32>,
}

wayland_client::delegate_noop!(PortalIcState: ignore KylverPortalBridgeManagerV1);

wayland_client::delegate_dispatch!(PortalIcState: [WlRegistry: ()] => DragDispatch);
impl OnDragEvent<WlRegistry> for PortalIcState {
    fn on_event(&mut self, reg: &WlRegistry, ev: wl_registry::Event, qh: &QueueHandle<Self>) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = ev
            && interface == "kylver_portal_bridge_manager_v1"
        {
            self.manager = Some(reg.bind(name, version.min(4), qh, ()));
        }
    }
}

wayland_client::delegate_dispatch!(PortalIcState: [KylverPortalInputCaptureV1: ()] => DragDispatch);
impl OnDragEvent<KylverPortalInputCaptureV1> for PortalIcState {
    fn on_event(
        &mut self,
        _: &KylverPortalInputCaptureV1,
        ev: kylver_portal_input_capture_v1::Event,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            kylver_portal_input_capture_v1::Event::ZonesChanged { zone_set } => {
                self.zone_set = Some(zone_set);
            }
            kylver_portal_input_capture_v1::Event::Activated { activation_id, .. } => {
                self.active_id = Some(activation_id);
            }
            kylver_portal_input_capture_v1::Event::Deactivated { .. }
            | kylver_portal_input_capture_v1::Event::Disabled => {
                self.active_id = None;
            }
            _ => {}
        }
    }
}

pub struct PortalIcClient {
    conn: Connection,
    queue: EventQueue<PortalIcState>,
    pub state: PortalIcState,
    _registry: WlRegistry,
    pub session: Option<KylverPortalInputCaptureV1>,
}

impl PortalIcClient {
    pub fn connect(comp: &mut IsolatedCompositor) -> Self {
        let (_srv, cli) = comp.insert_client(ClientState::trusted_shell());
        let conn = Connection::from_socket(cli).expect("portal ic Connection");
        let queue = conn.new_event_queue::<PortalIcState>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let mut this = Self {
            conn,
            queue,
            state: PortalIcState::default(),
            _registry: registry,
            session: None,
        };
        this.pump(comp);
        this.pump(comp);
        this
    }

    pub fn pump(&mut self, comp: &mut IsolatedCompositor) {
        for _ in 0..4 {
            let _ = self.conn.flush();
            comp.dispatch();
            if let Some(guard) = self.queue.prepare_read() {
                let _ = guard.read();
            }
            let _ = self.queue.dispatch_pending(&mut self.state);
        }
    }

    pub fn enable_top_barrier(&mut self, comp: &mut IsolatedCompositor) {
        if self.session.is_none() {
            let mgr = self.state.manager.clone().expect("portal bridge mgr");
            let qh = self.queue.handle();
            let s = mgr.create_input_capture_session(
                "org.tear.DragBarrier".to_owned(),
                InputCaptureCapability::Keyboard as u32 | InputCaptureCapability::Pointer as u32,
                &qh,
                (),
            );
            self.session = Some(s);
            self.pump(comp);
        }
        let zs = self.state.zone_set.expect("zone_set");
        let session = self.session.as_ref().expect("ic session");
        session.clear_pending_barriers();
        session.add_barrier(1, 0, 0, 1279, 0);
        session.commit_barriers(zs, 1);
        session.enable();
        self.pump(comp);
    }

    pub fn release_and_destroy(&mut self, comp: &mut IsolatedCompositor) {
        if let Some(session) = self.session.take() {
            if let Some(id) = self.state.active_id.take() {
                session.release(id, 1, 600.0, 300.0);
            }
            session.destroy();
            self.pump(comp);
        }
    }
}

pub struct WlrClipboardClient {
    stream: UnixStream,
    dev_id: u32,
    mgr_id: u32,
    next_id: u32,
}

impl WlrClipboardClient {
    pub fn connect(comp: &mut IsolatedCompositor) -> Option<Self> {
        let (_srv, mut stream) = comp.insert_client(ClientState::trusted_shell());
        let globals = comp.raw_registry(&mut stream);
        let seat = globals.get("wl_seat")?;
        let mgr = globals.get("zwlr_data_control_manager_v1")?;
        let mut msg = Vec::new();
        msg.extend_from_slice(&seat.bind(7, 3));
        msg.extend_from_slice(&mgr.bind(1, 4));
        // get_data_device(id=5, seat=3)
        msg.extend_from_slice(&wl_msg_u32s(4, 1, &[5, 3]));
        comp.send_raw(&mut stream, &msg);
        let _ = drain_raw_events(&mut stream);
        Some(Self {
            stream,
            dev_id: 5,
            mgr_id: 4,
            next_id: 6,
        })
    }

    pub fn set_clipboard_text(&mut self, comp: &mut IsolatedCompositor, mime: &str) {
        let src_id = self.next_id;
        self.next_id += 1;
        let mut msg = Vec::new();
        // create_data_source(id)
        msg.extend_from_slice(&wl_msg_u32s(self.mgr_id, 0, &[src_id]));
        // offer(mime_type)
        let mut mime_words = Vec::new();
        wl_encode_string(&mut mime_words, mime);
        msg.extend_from_slice(&wl_msg_u32s(src_id, 0, &mime_words));
        // set_selection(source)
        msg.extend_from_slice(&wl_msg_u32s(self.dev_id, 0, &[src_id]));
        comp.send_raw(&mut self.stream, &msg);
        let _ = drain_raw_events(&mut self.stream);
    }
}
