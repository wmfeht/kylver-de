// SPDX-License-Identifier: MIT

use std::collections::HashSet;
use std::fs::File;
use std::io::Write;
use std::os::fd::AsFd;

use kylver_compositor::state::ClientState;
use rustix::fs::{MemfdFlags, memfd_create};
use wayland_client::backend::ObjectId;
use wayland_client::protocol::{
    wl_buffer::WlBuffer,
    wl_compositor::WlCompositor,
    wl_data_device::{self, WlDataDevice},
    wl_data_device_manager::WlDataDeviceManager,
    wl_data_offer::{self, WlDataOffer},
    wl_data_source::{self, WlDataSource},
    wl_keyboard::{self, WlKeyboard},
    wl_registry::{self, WlRegistry},
    wl_seat::{self, WlSeat},
    wl_shm::{Format as ShmFormat, WlShm},
    wl_shm_pool::WlShmPool,
    wl_surface::WlSurface,
};
use wayland_client::{Connection, EventQueue, Proxy, QueueHandle, WEnum};
use wayland_protocols::wp::primary_selection::zv1::client::{
    zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1,
    zwp_primary_selection_device_v1::{self, ZwpPrimarySelectionDeviceV1},
    zwp_primary_selection_offer_v1::{self, ZwpPrimarySelectionOfferV1},
    zwp_primary_selection_source_v1::{self, ZwpPrimarySelectionSourceV1},
};
use wayland_protocols::xdg::shell::client::{
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::XdgToplevel,
    xdg_wm_base::{self, XdgWmBase},
};

use super::dispatch::{DcDispatch, OfferBook, OnDcEvent, SourcePayloadMap, pump_event_queue};
use kylver_tear_support::wire::IsolatedCompositor;

#[derive(Default)]
pub struct NormalAppState {
    pub compositor: Option<WlCompositor>,
    pub shm: Option<WlShm>,
    pub wm_base: Option<XdgWmBase>,
    pub seat: Option<WlSeat>,
    pub keyboard: Option<WlKeyboard>,
    pub dd_mgr: Option<WlDataDeviceManager>,
    pub dd: Option<WlDataDevice>,
    pub ps_mgr: Option<ZwpPrimarySelectionDeviceManagerV1>,
    pub ps_dev: Option<ZwpPrimarySelectionDeviceV1>,
    pub pending_configure: Option<u32>,
    pub last_serial: u32,
    pub clip_offers: OfferBook<WlDataOffer>,
    pub primary_offers: OfferBook<ZwpPrimarySelectionOfferV1>,
    pub payloads: SourcePayloadMap,
    pub cancelled_sources: HashSet<ObjectId>,
    pub send_count: usize,
}

wayland_client::delegate_noop!(NormalAppState: ignore WlCompositor);
wayland_client::delegate_noop!(NormalAppState: ignore WlSurface);
wayland_client::delegate_noop!(NormalAppState: ignore WlShm);
wayland_client::delegate_noop!(NormalAppState: ignore WlShmPool);
wayland_client::delegate_noop!(NormalAppState: ignore WlBuffer);
wayland_client::delegate_noop!(NormalAppState: ignore XdgToplevel);
wayland_client::delegate_noop!(NormalAppState: ignore WlDataDeviceManager);
wayland_client::delegate_noop!(NormalAppState: ignore ZwpPrimarySelectionDeviceManagerV1);

wayland_client::delegate_dispatch!(NormalAppState: [WlRegistry: ()] => DcDispatch);
impl OnDcEvent<WlRegistry> for NormalAppState {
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
            "wl_compositor" => self.compositor = Some(reg.bind(name, version.min(5), qh, ())),
            "wl_shm" => self.shm = Some(reg.bind(name, version.min(1), qh, ())),
            "xdg_wm_base" => self.wm_base = Some(reg.bind(name, version.min(5), qh, ())),
            "wl_seat" => self.seat = Some(reg.bind(name, version.min(7), qh, ())),
            "wl_data_device_manager" => {
                self.dd_mgr = Some(reg.bind(name, version.min(3), qh, ()));
            }
            "zwp_primary_selection_device_manager_v1" => {
                self.ps_mgr = Some(reg.bind(name, version.min(1), qh, ()));
            }
            _ => {}
        }
    }
}

wayland_client::delegate_dispatch!(NormalAppState: [XdgWmBase: ()] => DcDispatch);
impl OnDcEvent<XdgWmBase> for NormalAppState {
    fn on_event(&mut self, wm: &XdgWmBase, ev: xdg_wm_base::Event, _: &QueueHandle<Self>) {
        if let xdg_wm_base::Event::Ping { serial } = ev {
            wm.pong(serial);
        }
    }
}

wayland_client::delegate_dispatch!(NormalAppState: [XdgSurface: ()] => DcDispatch);
impl OnDcEvent<XdgSurface> for NormalAppState {
    fn on_event(&mut self, _: &XdgSurface, ev: xdg_surface::Event, _: &QueueHandle<Self>) {
        if let xdg_surface::Event::Configure { serial } = ev {
            self.pending_configure = Some(serial);
        }
    }
}

wayland_client::delegate_dispatch!(NormalAppState: [WlSeat: ()] => DcDispatch);
impl OnDcEvent<WlSeat> for NormalAppState {
    fn on_event(&mut self, seat: &WlSeat, ev: wl_seat::Event, qh: &QueueHandle<Self>) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = ev
            && caps.contains(wl_seat::Capability::Keyboard)
            && self.keyboard.is_none()
        {
            self.keyboard = Some(seat.get_keyboard(qh, ()));
        }
    }
}

wayland_client::delegate_dispatch!(NormalAppState: [WlKeyboard: ()] => DcDispatch);
impl OnDcEvent<WlKeyboard> for NormalAppState {
    fn on_event(&mut self, _: &WlKeyboard, ev: wl_keyboard::Event, _: &QueueHandle<Self>) {
        match ev {
            wl_keyboard::Event::Enter { serial, .. } | wl_keyboard::Event::Key { serial, .. } => {
                self.last_serial = serial;
            }
            _ => {}
        }
    }
}

wayland_client::delegate_dispatch!(NormalAppState: [WlDataDevice: ()] => DcDispatch);
impl OnDcEvent<WlDataDevice> for NormalAppState {
    fn on_event(&mut self, _: &WlDataDevice, ev: wl_data_device::Event, _: &QueueHandle<Self>) {
        match ev {
            wl_data_device::Event::DataOffer { id } => self.clip_offers.announce(&id),
            wl_data_device::Event::Selection { id } => self.clip_offers.select(id),
            _ => {}
        }
    }

    fn on_child(
        opcode: u16,
        qh: &QueueHandle<Self>,
    ) -> std::sync::Arc<dyn wayland_client::backend::ObjectData> {
        if opcode == wl_data_device::EVT_DATA_OFFER_OPCODE {
            return qh.make_data::<WlDataOffer, ()>(());
        }
        panic!("unexpected wl_data_device child opcode {opcode}");
    }
}

wayland_client::delegate_dispatch!(NormalAppState: [WlDataOffer: ()] => DcDispatch);
impl OnDcEvent<WlDataOffer> for NormalAppState {
    fn on_event(&mut self, offer: &WlDataOffer, ev: wl_data_offer::Event, _: &QueueHandle<Self>) {
        if let wl_data_offer::Event::Offer { mime_type } = ev {
            self.clip_offers.advertise(offer, mime_type);
        }
    }
}

macro_rules! impl_source_events {
    ($src_ty:ty, $ev_mod:ident) => {
        wayland_client::delegate_dispatch!(NormalAppState: [$src_ty: ()] => DcDispatch);
        impl OnDcEvent<$src_ty> for NormalAppState {
            fn on_event(&mut self, src: &$src_ty, ev: $ev_mod::Event, _: &QueueHandle<Self>) {
                match ev {
                    $ev_mod::Event::Send { mime_type, fd } => {
                        self.serve_source(src.id(), &mime_type, fd);
                    }
                    $ev_mod::Event::Cancelled => self.cancel_source(src.id()),
                    _ => {}
                }
            }
        }
    };
}

impl_source_events!(WlDataSource, wl_data_source);

wayland_client::delegate_dispatch!(NormalAppState: [ZwpPrimarySelectionDeviceV1: ()] => DcDispatch);
impl OnDcEvent<ZwpPrimarySelectionDeviceV1> for NormalAppState {
    fn on_event(
        &mut self,
        _: &ZwpPrimarySelectionDeviceV1,
        ev: zwp_primary_selection_device_v1::Event,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            zwp_primary_selection_device_v1::Event::DataOffer { offer } => {
                self.primary_offers.announce(&offer);
            }
            zwp_primary_selection_device_v1::Event::Selection { id } => {
                self.primary_offers.select(id);
            }
            _ => {}
        }
    }

    fn on_child(
        opcode: u16,
        qh: &QueueHandle<Self>,
    ) -> std::sync::Arc<dyn wayland_client::backend::ObjectData> {
        if opcode == zwp_primary_selection_device_v1::EVT_DATA_OFFER_OPCODE {
            return qh.make_data::<ZwpPrimarySelectionOfferV1, ()>(());
        }
        panic!("unexpected primary_selection child opcode {opcode}");
    }
}

wayland_client::delegate_dispatch!(NormalAppState: [ZwpPrimarySelectionOfferV1: ()] => DcDispatch);
impl OnDcEvent<ZwpPrimarySelectionOfferV1> for NormalAppState {
    fn on_event(
        &mut self,
        offer: &ZwpPrimarySelectionOfferV1,
        ev: zwp_primary_selection_offer_v1::Event,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_primary_selection_offer_v1::Event::Offer { mime_type } = ev {
            self.primary_offers.advertise(offer, mime_type);
        }
    }
}

impl_source_events!(ZwpPrimarySelectionSourceV1, zwp_primary_selection_source_v1);

impl NormalAppState {
    fn serve_source(&mut self, id: ObjectId, mime: &str, fd: std::os::fd::OwnedFd) {
        self.send_count += 1;
        self.payloads.serve(&id, mime, fd);
    }

    fn cancel_source(&mut self, id: ObjectId) {
        self.cancelled_sources.insert(id);
    }
}

pub struct NormalAppPeer {
    pub conn: Connection,
    pub queue: EventQueue<NormalAppState>,
    pub state: NormalAppState,
    pub active_clip_source: Option<WlDataSource>,
    pub active_primary_source: Option<ZwpPrimarySelectionSourceV1>,
    pub _registry: WlRegistry,
    pub _surface: WlSurface,
    pub _xdg_surface: XdgSurface,
    pub _toplevel: XdgToplevel,
    pub _pool: WlShmPool,
    pub _buffer: WlBuffer,
    pub _memfd: File,
}

impl NormalAppPeer {
    pub fn connect_and_map(comp: &mut IsolatedCompositor) -> Self {
        let (_server_client, cli) = comp.insert_client(ClientState::default());
        let conn = Connection::from_socket(cli).expect("Connection");
        let mut queue = conn.new_event_queue::<NormalAppState>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let mut state = NormalAppState::default();

        pump_event_queue(&conn, &mut queue, &mut state, comp);
        pump_event_queue(&conn, &mut queue, &mut state, comp);
        attach_selection_devices(&mut state, &qh);

        let (surface, xdg_surface, toplevel, memfd, pool, buffer) =
            map_shm_toplevel(&conn, &mut queue, &mut state, comp);
        comp.settle_animations();

        Self {
            conn,
            queue,
            state,
            active_clip_source: None,
            active_primary_source: None,
            _registry: registry,
            _surface: surface,
            _xdg_surface: xdg_surface,
            _toplevel: toplevel,
            _pool: pool,
            _buffer: buffer,
            _memfd: memfd,
        }
    }

    pub fn pump(&mut self, comp: &mut IsolatedCompositor) {
        pump_event_queue(&self.conn, &mut self.queue, &mut self.state, comp);
    }

    pub fn set_selection(&mut self, primary: bool, payloads: Vec<(String, Vec<u8>)>) -> ObjectId {
        let qh = self.queue.handle();
        let serial = self.state.last_serial;
        if primary {
            let src = self
                .state
                .ps_mgr
                .as_ref()
                .expect("ps_mgr")
                .create_source(&qh, ());
            let id = self.register_payloads(src.id(), payloads, |m| src.offer(m));
            self.state
                .ps_dev
                .as_ref()
                .expect("ps_dev")
                .set_selection(Some(&src), serial);
            self.active_primary_source = Some(src);
            id
        } else {
            let src = self
                .state
                .dd_mgr
                .as_ref()
                .expect("dd_mgr")
                .create_data_source(&qh, ());
            let id = self.register_payloads(src.id(), payloads, |m| src.offer(m));
            self.state
                .dd
                .as_ref()
                .expect("dd")
                .set_selection(Some(&src), serial);
            self.active_clip_source = Some(src);
            id
        }
    }

    pub fn clear_selection(&mut self, primary: bool) {
        if primary {
            self.state
                .ps_dev
                .as_ref()
                .expect("ps_dev")
                .set_selection(None, self.state.last_serial);
            self.active_primary_source = None;
        } else {
            self.state
                .dd
                .as_ref()
                .expect("dd")
                .set_selection(None, self.state.last_serial);
            self.active_clip_source = None;
        }
    }

    pub fn destroy_source(&mut self, primary: bool) {
        if primary {
            if let Some(src) = self.active_primary_source.take() {
                src.destroy();
            }
        } else if let Some(src) = self.active_clip_source.take() {
            src.destroy();
        }
    }

    fn register_payloads(
        &mut self,
        id: ObjectId,
        payloads: Vec<(String, Vec<u8>)>,
        offer_mime: impl Fn(String),
    ) -> ObjectId {
        for (mime, _) in &payloads {
            offer_mime(mime.clone());
        }
        self.state.payloads.insert(id.clone(), payloads);
        id
    }
}

fn attach_selection_devices(state: &mut NormalAppState, qh: &QueueHandle<NormalAppState>) {
    let seat = state.seat.clone().expect("wl_seat");
    state.dd = Some(
        state
            .dd_mgr
            .clone()
            .expect("wl_data_device_manager")
            .get_data_device(&seat, qh, ()),
    );
    state.ps_dev = Some(
        state
            .ps_mgr
            .clone()
            .expect("zwp_primary_selection_device_manager_v1")
            .get_device(&seat, qh, ()),
    );
}

fn map_shm_toplevel(
    conn: &Connection,
    queue: &mut EventQueue<NormalAppState>,
    state: &mut NormalAppState,
    comp: &mut IsolatedCompositor,
) -> (
    WlSurface,
    XdgSurface,
    XdgToplevel,
    File,
    WlShmPool,
    WlBuffer,
) {
    let qh = queue.handle();
    let compositor = state.compositor.clone().expect("wl_compositor");
    let shm = state.shm.clone().expect("wl_shm");
    let wm = state.wm_base.clone().expect("xdg_wm_base");

    let surface = compositor.create_surface(&qh, ());
    let xdg_surface = wm.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg_surface.get_toplevel(&qh, ());
    surface.commit();
    pump_event_queue(conn, queue, state, comp);

    let serial = state.pending_configure.take().expect("xdg configure");
    let fd = memfd_create(c"tear-dc-win", MemfdFlags::CLOEXEC).expect("memfd");
    let mut memfd = File::from(fd);
    let stride = 64 * 4;
    memfd
        .write_all(&vec![0xff_u8; (stride * 64) as usize])
        .expect("write shm");
    let pool = shm.create_pool(memfd.as_fd(), stride * 64, &qh, ());
    let buffer = pool.create_buffer(0, 64, 64, stride, ShmFormat::Argb8888, &qh, ());
    xdg_surface.ack_configure(serial);
    surface.attach(Some(&buffer), 0, 0);
    surface.commit();
    pump_event_queue(conn, queue, state, comp);
    (surface, xdg_surface, toplevel, memfd, pool, buffer)
}
