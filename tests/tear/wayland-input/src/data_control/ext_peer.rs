// SPDX-License-Identifier: MIT

use std::collections::HashSet;

use kylver_compositor::state::ClientState;
use wayland_client::backend::ObjectId;
use wayland_client::protocol::{
    wl_registry::{self, WlRegistry},
    wl_seat::WlSeat,
};
use wayland_client::{Connection, EventQueue, Proxy, QueueHandle};
use wayland_protocols::ext::data_control::v1::client::{
    ext_data_control_device_v1::{self, ExtDataControlDeviceV1},
    ext_data_control_manager_v1::ExtDataControlManagerV1,
    ext_data_control_offer_v1::{self, ExtDataControlOfferV1},
    ext_data_control_source_v1::{self, ExtDataControlSourceV1},
};

use super::dispatch::{DcDispatch, OfferBook, OnDcEvent, SourcePayloadMap, pump_event_queue};
use kylver_tear_support::wire::IsolatedCompositor;

#[derive(Default)]
pub struct ExtControlState {
    pub seat: Option<WlSeat>,
    pub mgr: Option<ExtDataControlManagerV1>,
    pub dev: Option<ExtDataControlDeviceV1>,
    pub clip_offers: OfferBook<ExtDataControlOfferV1>,
    pub primary_offers: OfferBook<ExtDataControlOfferV1>,
    pub payloads: SourcePayloadMap,
    pub cancelled_sources: HashSet<ObjectId>,
    pub send_count: usize,
}

wayland_client::delegate_noop!(ExtControlState: ignore WlSeat);
wayland_client::delegate_noop!(ExtControlState: ignore ExtDataControlManagerV1);

wayland_client::delegate_dispatch!(ExtControlState: [WlRegistry: ()] => DcDispatch);
impl OnDcEvent<WlRegistry> for ExtControlState {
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
            "wl_seat" => self.seat = Some(reg.bind(name, version.min(7), qh, ())),
            "ext_data_control_manager_v1" => {
                self.mgr = Some(reg.bind(name, version.min(1), qh, ()));
            }
            _ => {}
        }
    }
}

wayland_client::delegate_dispatch!(ExtControlState: [ExtDataControlDeviceV1: ()] => DcDispatch);
impl OnDcEvent<ExtDataControlDeviceV1> for ExtControlState {
    fn on_event(
        &mut self,
        _: &ExtDataControlDeviceV1,
        ev: ext_data_control_device_v1::Event,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            ext_data_control_device_v1::Event::DataOffer { id } => {
                self.clip_offers.announce(&id);
                self.primary_offers.announce(&id);
            }
            ext_data_control_device_v1::Event::Selection { id } => self.clip_offers.select(id),
            ext_data_control_device_v1::Event::PrimarySelection { id } => {
                self.primary_offers.select(id);
            }
            _ => {}
        }
    }

    fn on_child(
        opcode: u16,
        qh: &QueueHandle<Self>,
    ) -> std::sync::Arc<dyn wayland_client::backend::ObjectData> {
        if opcode == ext_data_control_device_v1::EVT_DATA_OFFER_OPCODE {
            return qh.make_data::<ExtDataControlOfferV1, ()>(());
        }
        panic!("unexpected ext_data_control child opcode {opcode}");
    }
}

wayland_client::delegate_dispatch!(ExtControlState: [ExtDataControlOfferV1: ()] => DcDispatch);
impl OnDcEvent<ExtDataControlOfferV1> for ExtControlState {
    fn on_event(
        &mut self,
        offer: &ExtDataControlOfferV1,
        ev: ext_data_control_offer_v1::Event,
        _: &QueueHandle<Self>,
    ) {
        if let ext_data_control_offer_v1::Event::Offer { mime_type } = ev {
            self.clip_offers.advertise(offer, mime_type.clone());
            self.primary_offers.advertise(offer, mime_type);
        }
    }
}

wayland_client::delegate_dispatch!(ExtControlState: [ExtDataControlSourceV1: ()] => DcDispatch);
impl OnDcEvent<ExtDataControlSourceV1> for ExtControlState {
    fn on_event(
        &mut self,
        src: &ExtDataControlSourceV1,
        ev: ext_data_control_source_v1::Event,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            ext_data_control_source_v1::Event::Send { mime_type, fd } => {
                self.send_count += 1;
                self.payloads.serve(&src.id(), &mime_type, fd);
            }
            ext_data_control_source_v1::Event::Cancelled => {
                self.cancelled_sources.insert(src.id());
            }
            _ => {}
        }
    }
}

pub struct ExtControlPeer {
    pub conn: Connection,
    pub queue: EventQueue<ExtControlState>,
    pub state: ExtControlState,
    pub active_clip_source: Option<ExtDataControlSourceV1>,
    pub active_primary_source: Option<ExtDataControlSourceV1>,
    pub _registry: WlRegistry,
}

impl ExtControlPeer {
    pub fn connect(comp: &mut IsolatedCompositor) -> Self {
        let (_server_client, cli) = comp.insert_client(ClientState::default());
        let conn = Connection::from_socket(cli).expect("ext conn");
        let mut queue = conn.new_event_queue::<ExtControlState>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let mut state = ExtControlState::default();

        pump_event_queue(&conn, &mut queue, &mut state, comp);
        let seat = state.seat.clone().expect("wl_seat");
        state.dev = Some(
            state
                .mgr
                .clone()
                .expect("ext_data_control_manager_v1")
                .get_data_device(&seat, &qh, ()),
        );
        pump_event_queue(&conn, &mut queue, &mut state, comp);

        Self {
            conn,
            queue,
            state,
            active_clip_source: None,
            active_primary_source: None,
            _registry: registry,
        }
    }

    pub fn pump(&mut self, comp: &mut IsolatedCompositor) {
        pump_event_queue(&self.conn, &mut self.queue, &mut self.state, comp);
    }

    pub fn set_selection(&mut self, primary: bool, payloads: Vec<(String, Vec<u8>)>) -> ObjectId {
        let qh = self.queue.handle();
        let src = self
            .state
            .mgr
            .as_ref()
            .expect("ext mgr")
            .create_data_source(&qh, ());
        for (mime, _) in &payloads {
            src.offer(mime.clone());
        }
        let id = src.id();
        self.state.payloads.insert(id.clone(), payloads);
        let dev = self.state.dev.as_ref().expect("ext dev");
        if primary {
            dev.set_primary_selection(Some(&src));
            self.active_primary_source = Some(src);
        } else {
            dev.set_selection(Some(&src));
            self.active_clip_source = Some(src);
        }
        id
    }

    pub fn clear_selection(&mut self, primary: bool) {
        let dev = self.state.dev.as_ref().expect("ext dev");
        if primary {
            dev.set_primary_selection(None);
            self.active_primary_source = None;
        } else {
            dev.set_selection(None);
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
}
