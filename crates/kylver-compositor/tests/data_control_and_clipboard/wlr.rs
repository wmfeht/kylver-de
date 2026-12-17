// SPDX-License-Identifier: MIT

use super::*;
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
        if msg.opcode != 0 {
            return None;
        }
        if let Some(Argument::Str(Some(cstr))) = msg.args.first()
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
        if msg.opcode != 0 {
            return None;
        }
        if let [Argument::Str(Some(cstr)), Argument::Fd(fd)] = msg.args.as_slice()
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
pub(super) struct WlrClientState {
    seat: Option<wl_seat::WlSeat>,
    wlr_global: Option<(u32, u32)>,
}

delegate_dispatch!(WlrClientState: [wl_registry::WlRegistry: ()] => TestDispatch);
impl HandleEvent<wl_registry::WlRegistry> for WlrClientState {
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
                "wl_seat" => self.seat = Some(reg.bind(name, version.min(7), qh, ())),
                "zwlr_data_control_manager_v1" => {
                    self.wlr_global = Some((name, version.min(2)));
                }
                _ => {}
            }
        }
    }
}

wayland_client::delegate_noop!(WlrClientState: ignore wl_seat::WlSeat);

pub(super) struct WlrDataControlPeer {
    conn: Connection,
    queue: EventQueue<WlrClientState>,
    state: WlrClientState,
    _mgr_id: ClientObjectId,
    _dev_id: ClientObjectId,
    log: Arc<Mutex<WlrLog>>,
}

impl WlrDataControlPeer {
    pub(super) fn connect(stream: UnixStream) -> Self {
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

    pub(super) fn roundtrip(&mut self) {
        self.queue
            .roundtrip(&mut self.state)
            .expect("wlr roundtrip");
    }

    pub(super) fn current_offer_id_and_mimes(&self) -> Option<(ClientObjectId, Vec<String>)> {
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

    pub(super) fn request_receive(&mut self, offer_id: &ClientObjectId, mime: &str) -> OwnedFd {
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

    pub(super) fn set_selection(&mut self, mime: &str, payload: Vec<u8>) {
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

pub(super) struct InProcessWatcher {
    pub(super) peer: Peer<WlrClientState>,
    log: Arc<Mutex<WlrLog>>,
    _device: ClientObjectId,
}
impl InProcessWatcher {
    pub(super) fn bind(peer: Peer<WlrClientState>) -> Self {
        let (wlr_name, wlr_ver) = peer
            .client
            .wlr_global
            .expect("zwlr_data_control_manager_v1 advertised");
        let wlr_log = Arc::new(Mutex::new(WlrLog::default()));
        let wlr_mgr_iface =
        smithay::reexports::wayland_protocols_wlr::data_control::v1::server::zwlr_data_control_manager_v1::ZwlrDataControlManagerV1::interface();
        let wlr_dev_iface =
        smithay::reexports::wayland_protocols_wlr::data_control::v1::server::zwlr_data_control_device_v1::ZwlrDataControlDeviceV1::interface();
        let wlr_mgr_id = peer
            .conn
            .backend()
            .send_request(
                Message {
                    sender_id: peer.registry.id(),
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
        let _wlr_dev_id = peer
            .conn
            .backend()
            .send_request(
                Message {
                    sender_id: wlr_mgr_id,
                    opcode: 1,
                    args: vec![
                        Argument::NewId(ClientObjectId::null()),
                        Argument::Object(peer.client.seat.as_ref().expect("wlr seat").id()),
                    ]
                    .into(),
                },
                Some(Arc::new(WlrDeviceData(Arc::clone(&wlr_log)))),
                Some((wlr_dev_iface, wlr_ver)),
            )
            .expect("wlr get_data_device");

        Self {
            peer,
            log: wlr_log,
            _device: _wlr_dev_id,
        }
    }
    pub(super) fn assert_hint(&self) {
        let wlr_mimes = {
            let log = self
                .log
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
    }
    pub(super) fn assert_cleared(&self) {
        assert!(
            self.log
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .current_selection
                .is_none(),
            "zwlr_data_control must also observe cleared clipboard after password manager disconnects"
        );
    }
}
