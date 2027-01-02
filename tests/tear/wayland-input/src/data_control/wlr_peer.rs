// SPDX-License-Identifier: MIT

use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::fs::File;
use std::io::Write;
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::{Arc, Mutex};

use kylver_compositor::state::ClientState;
use smithay::reexports::rustix::pipe::{PipeFlags, pipe_with};
use smithay::reexports::wayland_protocols_wlr::data_control::v1::server::{
    zwlr_data_control_device_v1::ZwlrDataControlDeviceV1,
    zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
    zwlr_data_control_source_v1::ZwlrDataControlSourceV1,
};
use smithay::reexports::wayland_server::Resource;
use wayland_client::backend::{
    Backend, ObjectData, ObjectId,
    protocol::{Argument, Message},
};
use wayland_client::protocol::{
    wl_registry::{self, WlRegistry},
    wl_seat::WlSeat,
};
use wayland_client::{Connection, EventQueue, Proxy, QueueHandle};

use super::dispatch::{DcDispatch, OnDcEvent, SourcePayloadMap, pump_event_queue};
use kylver_tear_support::wire::IsolatedCompositor;

#[derive(Default)]
pub struct WlrLog {
    pub offers: HashMap<ObjectId, Vec<String>>,
    pub current_selection: Option<ObjectId>,
    pub current_primary: Option<ObjectId>,
    pub payloads: SourcePayloadMap,
    pub cancelled_sources: HashSet<ObjectId>,
}

struct WlrOfferData(Arc<Mutex<WlrLog>>);
impl ObjectData for WlrOfferData {
    fn event(
        self: Arc<Self>,
        _: &Backend,
        msg: Message<ObjectId, OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        if msg.opcode != 0 {
            return None;
        }
        let Some(Argument::Str(Some(cstr))) = msg.args.first() else {
            return None;
        };
        if let Ok(mime) = cstr.to_str() {
            let mut log = self.0.lock().unwrap_or_else(|e| e.into_inner());
            log.offers
                .entry(msg.sender_id)
                .or_default()
                .push(mime.to_owned());
        }
        None
    }

    fn destroyed(&self, _: ObjectId) {}
}

struct WlrDeviceData(Arc<Mutex<WlrLog>>);
impl ObjectData for WlrDeviceData {
    fn event(
        self: Arc<Self>,
        _: &Backend,
        msg: Message<ObjectId, OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        match msg.opcode {
            0 => self.on_data_offer(&msg),
            1 => {
                self.on_selection(&msg, false);
                None
            }
            3 => {
                self.on_selection(&msg, true);
                None
            }
            _ => None,
        }
    }

    fn destroyed(&self, _: ObjectId) {}
}

impl WlrDeviceData {
    fn on_data_offer(&self, msg: &Message<ObjectId, OwnedFd>) -> Option<Arc<dyn ObjectData>> {
        let Some(Argument::NewId(offer_id)) = msg.args.first() else {
            return None;
        };
        let mut log = self.0.lock().unwrap_or_else(|e| e.into_inner());
        log.offers.insert(offer_id.clone(), Vec::new());
        Some(Arc::new(WlrOfferData(Arc::clone(&self.0))))
    }

    fn on_selection(&self, msg: &Message<ObjectId, OwnedFd>, primary: bool) {
        let Some(Argument::Object(obj_id)) = msg.args.first() else {
            return;
        };
        let value = (!obj_id.is_null()).then(|| obj_id.clone());
        let mut log = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if primary {
            log.current_primary = value;
        } else {
            log.current_selection = value;
        }
    }
}

struct WlrSourceData(Arc<Mutex<WlrLog>>);
impl ObjectData for WlrSourceData {
    fn event(
        self: Arc<Self>,
        _: &Backend,
        msg: Message<ObjectId, OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        match msg.opcode {
            0 => self.on_send(&msg),
            1 => {
                let mut log = self.0.lock().unwrap_or_else(|e| e.into_inner());
                log.cancelled_sources.insert(msg.sender_id);
            }
            _ => {}
        }
        None
    }

    fn destroyed(&self, _: ObjectId) {}
}

impl WlrSourceData {
    fn on_send(&self, msg: &Message<ObjectId, OwnedFd>) {
        let [Argument::Str(Some(cstr)), Argument::Fd(fd)] = msg.args.as_slice() else {
            return;
        };
        let Ok(mime) = cstr.to_str() else {
            return;
        };
        let bytes = {
            let log = self.0.lock().unwrap_or_else(|e| e.into_inner());
            log.payloads.get(&msg.sender_id, mime).cloned()
        };
        if let Some(bytes) = bytes
            && let Ok(dup_fd) = fd.try_clone()
        {
            let mut file = File::from(dup_fd);
            let _ = file.write_all(&bytes);
        }
    }
}

struct WlrNoopData;
impl ObjectData for WlrNoopData {
    fn event(
        self: Arc<Self>,
        _: &Backend,
        _: Message<ObjectId, OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        None
    }

    fn destroyed(&self, _: ObjectId) {}
}

#[derive(Default)]
struct WlrRegState {
    seat: Option<WlSeat>,
    wlr_global: Option<(u32, u32)>,
}

wayland_client::delegate_noop!(WlrRegState: ignore WlSeat);
wayland_client::delegate_dispatch!(WlrRegState: [WlRegistry: ()] => DcDispatch);
impl OnDcEvent<WlRegistry> for WlrRegState {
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
            "zwlr_data_control_manager_v1" => self.wlr_global = Some((name, version.min(2))),
            _ => {}
        }
    }
}

pub struct WlrControlPeer {
    pub conn: Connection,
    queue: EventQueue<WlrRegState>,
    state: WlrRegState,
    _registry: WlRegistry,
    mgr_id: ObjectId,
    dev_id: ObjectId,
    pub log: Arc<Mutex<WlrLog>>,
}

impl WlrControlPeer {
    pub fn connect(comp: &mut IsolatedCompositor) -> Self {
        let (_server_client, cli) = comp.insert_client(ClientState::default());
        let conn = Connection::from_socket(cli).expect("wlr conn");
        let mut queue = conn.new_event_queue::<WlrRegState>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let mut state = WlrRegState::default();
        pump_event_queue(&conn, &mut queue, &mut state, comp);

        let (gname, gver) = state
            .wlr_global
            .expect("zwlr_data_control_manager_v1 advertised");
        let seat = state.seat.clone().expect("wl_seat");
        let log = Arc::new(Mutex::new(WlrLog::default()));
        let mgr_id = bind_wlr_manager(&conn, &registry, (gname, gver));
        let dev_id = create_wlr_device(&conn, (&mgr_id, gver), &seat, Arc::clone(&log));
        pump_event_queue(&conn, &mut queue, &mut state, comp);

        Self {
            conn,
            queue,
            state,
            _registry: registry,
            mgr_id,
            dev_id,
            log,
        }
    }

    pub fn pump(&mut self, comp: &mut IsolatedCompositor) {
        pump_event_queue(&self.conn, &mut self.queue, &mut self.state, comp);
    }

    pub fn set_selection(&mut self, primary: bool, payloads: Vec<(String, Vec<u8>)>) -> ObjectId {
        let src_id = self
            .conn
            .backend()
            .send_request(
                Message {
                    sender_id: self.mgr_id.clone(),
                    opcode: 0,
                    args: vec![Argument::NewId(ObjectId::null())].into(),
                },
                Some(Arc::new(WlrSourceData(Arc::clone(&self.log)))),
                Some((ZwlrDataControlSourceV1::interface(), 2)),
            )
            .expect("wlr create_data_source");
        for (mime, _) in &payloads {
            let _ = self.conn.backend().send_request(
                Message {
                    sender_id: src_id.clone(),
                    opcode: 0,
                    args: vec![Argument::Str(Some(Box::new(
                        CString::new(mime.as_str()).expect("mime cstr"),
                    )))]
                    .into(),
                },
                None,
                None,
            );
        }
        {
            let mut log = self.log.lock().unwrap_or_else(|e| e.into_inner());
            log.payloads.insert(src_id.clone(), payloads);
        }
        let opcode = if primary { 2 } else { 0 };
        let _ = self.conn.backend().send_request(
            Message {
                sender_id: self.dev_id.clone(),
                opcode,
                args: vec![Argument::Object(src_id.clone())].into(),
            },
            None,
            None,
        );
        src_id
    }

    pub fn clear_selection(&mut self, primary: bool) {
        let opcode = if primary { 2 } else { 0 };
        let _ = self.conn.backend().send_request(
            Message {
                sender_id: self.dev_id.clone(),
                opcode,
                args: vec![Argument::Object(ObjectId::null())].into(),
            },
            None,
            None,
        );
    }

    pub fn start_receive(&self, offer_id: &ObjectId, mime: &str) -> OwnedFd {
        let (r_fd, w_fd) = pipe_with(PipeFlags::CLOEXEC | PipeFlags::NONBLOCK).expect("pipe");
        let _ = self.conn.backend().send_request(
            Message {
                sender_id: offer_id.clone(),
                opcode: 0,
                args: vec![
                    Argument::Str(Some(Box::new(CString::new(mime).expect("cstr")))),
                    Argument::Fd(w_fd.as_raw_fd()),
                ]
                .into(),
            },
            None,
            None,
        );
        drop(w_fd);
        r_fd
    }

    pub fn destroy_source(&self, id: &ObjectId) {
        let _ = self.conn.backend().send_request(
            Message {
                sender_id: id.clone(),
                opcode: 1,
                args: Vec::new().into(),
            },
            None,
            None,
        );
    }

    pub fn is_source_cancelled(&self, id: &ObjectId) -> bool {
        self.log
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cancelled_sources
            .contains(id)
    }

    pub fn current_selection_id(&self, primary: bool) -> Option<ObjectId> {
        let log = self.log.lock().unwrap_or_else(|e| e.into_inner());
        if primary {
            log.current_primary.clone()
        } else {
            log.current_selection.clone()
        }
    }
}

fn bind_wlr_manager(
    conn: &Connection,
    registry: &WlRegistry,
    (gname, gver): (u32, u32),
) -> ObjectId {
    conn.backend()
        .send_request(
            Message {
                sender_id: registry.id(),
                opcode: 0,
                args: vec![
                    Argument::Uint(gname),
                    Argument::Str(Some(Box::new(
                        CString::new("zwlr_data_control_manager_v1").expect("cstr"),
                    ))),
                    Argument::Uint(gver),
                    Argument::NewId(ObjectId::null()),
                ]
                .into(),
            },
            Some(Arc::new(WlrNoopData)),
            Some((ZwlrDataControlManagerV1::interface(), gver)),
        )
        .expect("bind wlr mgr")
}

fn create_wlr_device(
    conn: &Connection,
    (mgr_id, gver): (&ObjectId, u32),
    seat: &WlSeat,
    log: Arc<Mutex<WlrLog>>,
) -> ObjectId {
    conn.backend()
        .send_request(
            Message {
                sender_id: mgr_id.clone(),
                opcode: 1,
                args: vec![
                    Argument::NewId(ObjectId::null()),
                    Argument::Object(seat.id()),
                ]
                .into(),
            },
            Some(Arc::new(WlrDeviceData(log))),
            Some((ZwlrDataControlDeviceV1::interface(), gver)),
        )
        .expect("wlr get_data_device")
}
