// SPDX-License-Identifier: MIT

//! Standard `wl_data_device` + `xdg_toplevel` Wayland application client

use super::*;

#[derive(Default)]
pub(super) struct AppClient {
    pub(super) compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    pub(super) seat: Option<wl_seat::WlSeat>,
    pointer: Option<wl_pointer::WlPointer>,
    pub(super) dd_mgr: Option<wl_data_device_manager::WlDataDeviceManager>,
    pub(super) dd: Option<wl_data_device::WlDataDevice>,
    pending_configure: Option<u32>,
    pub(super) last_button_serial: Option<u32>,
    pub(super) payloads: HashMap<String, Vec<u8>>,
    send_requests: Vec<String>,
    cancelled_count: usize,
    pub(super) offers: Offers<wl_data_offer::WlDataOffer>,
}

delegate_dispatch!(AppClient: [wl_registry::WlRegistry: ()] => TestDispatch);
impl HandleEvent<wl_registry::WlRegistry> for AppClient {
    fn handle(
        &mut self,
        reg: &wl_registry::WlRegistry,
        ev: wl_registry::Event,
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
                    self.compositor = Some(reg.bind(name, version.min(5), qh, ()));
                }
                "wl_shm" => self.shm = Some(reg.bind(name, version.min(1), qh, ())),
                "xdg_wm_base" => self.wm_base = Some(reg.bind(name, version.min(5), qh, ())),
                "wl_seat" => self.seat = Some(reg.bind(name, version.min(7), qh, ())),
                "wl_data_device_manager" => {
                    self.dd_mgr = Some(reg.bind(name, version.min(3), qh, ()));
                }
                _ => {}
            }
        }
    }
}

delegate_noop!(AppClient: ignore wl_compositor::WlCompositor);

delegate_noop!(AppClient: ignore wl_surface::WlSurface);

delegate_noop!(AppClient: ignore wl_shm::WlShm);

delegate_noop!(AppClient: ignore wl_shm_pool::WlShmPool);

delegate_noop!(AppClient: ignore wl_buffer::WlBuffer);

delegate_dispatch!(AppClient: [xdg_wm_base::XdgWmBase: ()] => TestDispatch);
impl HandleEvent<xdg_wm_base::XdgWmBase> for AppClient {
    fn handle(
        &mut self,
        wm: &xdg_wm_base::XdgWmBase,
        ev: xdg_wm_base::Event,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = ev {
            wm.pong(serial);
        }
    }
}

delegate_dispatch!(AppClient: [xdg_surface::XdgSurface: ()] => TestDispatch);
impl HandleEvent<xdg_surface::XdgSurface> for AppClient {
    fn handle(
        &mut self,
        _: &xdg_surface::XdgSurface,
        ev: xdg_surface::Event,
        _: &QueueHandle<Self>,
    ) {
        let xdg_surface::Event::Configure { serial } = ev else {
            return;
        };
        self.pending_configure = Some(serial);
    }
}

delegate_noop!(AppClient: ignore xdg_toplevel::XdgToplevel);

delegate_dispatch!(AppClient: [wl_seat::WlSeat: ()] => TestDispatch);
impl HandleEvent<wl_seat::WlSeat> for AppClient {
    fn handle(&mut self, seat: &wl_seat::WlSeat, ev: wl_seat::Event, qh: &QueueHandle<Self>) {
        if let wl_seat::Event::Capabilities { .. } = ev
            && self.pointer.is_none()
        {
            self.pointer = Some(seat.get_pointer(qh, ()));
        }
    }
}

delegate_dispatch!(AppClient: [wl_pointer::WlPointer: ()] => TestDispatch);
impl HandleEvent<wl_pointer::WlPointer> for AppClient {
    fn handle(&mut self, _: &wl_pointer::WlPointer, ev: wl_pointer::Event, _: &QueueHandle<Self>) {
        if let wl_pointer::Event::Button {
            serial,
            state: wayland_client::WEnum::Value(wl_pointer::ButtonState::Pressed),
            ..
        } = ev
        {
            self.last_button_serial = Some(serial);
        }
    }
}

delegate_noop!(AppClient: ignore wl_data_device_manager::WlDataDeviceManager);

delegate_dispatch!(AppClient: [wl_data_device::WlDataDevice: ()] => TestDispatch);
impl HandleEvent<wl_data_device::WlDataDevice> for AppClient {
    fn handle(
        &mut self,
        _: &wl_data_device::WlDataDevice,
        ev: wl_data_device::Event,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            wl_data_device::Event::DataOffer { id } => {
                self.offers.announce(&id);
            }
            wl_data_device::Event::Selection { id } => {
                self.offers.select(id);
            }
            _ => {}
        }
    }

    wayland_client::event_created_child!(AppClient, wl_data_device::WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (wl_data_offer::WlDataOffer, ()),
    ]);
}

delegate_dispatch!(AppClient: [wl_data_offer::WlDataOffer: ()] => TestDispatch);
impl HandleEvent<wl_data_offer::WlDataOffer> for AppClient {
    fn handle(
        &mut self,
        offer: &wl_data_offer::WlDataOffer,
        ev: wl_data_offer::Event,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_offer::Event::Offer { mime_type } = ev {
            self.offers.advertise(offer, mime_type);
        }
    }
}

delegate_dispatch!(AppClient: [wl_data_source::WlDataSource: ()] => TestDispatch);
impl HandleEvent<wl_data_source::WlDataSource> for AppClient {
    fn handle(
        &mut self,
        _: &wl_data_source::WlDataSource,
        ev: wl_data_source::Event,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            wl_data_source::Event::Send { mime_type, fd } => {
                self.send_requests.push(mime_type.clone());
                let mut file = File::from(fd);
                if let Some(bytes) = self.payloads.get(&mime_type) {
                    let _ = file.write_all(bytes);
                }
            }
            wl_data_source::Event::Cancelled => {
                self.cancelled_count += 1;
            }
            _ => {}
        }
    }
}

pub(super) struct MappedAppWindow {
    _surface: wl_surface::WlSurface,
    _xdg_surface: xdg_surface::XdgSurface,
    _toplevel: xdg_toplevel::XdgToplevel,
    _pool: wl_shm_pool::WlShmPool,
    _buffer: wl_buffer::WlBuffer,
    _memfd: File,
}

pub(super) fn map_app_window(
    queue: &mut EventQueue<AppClient>,
    state: &mut AppClient,
) -> MappedAppWindow {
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
