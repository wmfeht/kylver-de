// SPDX-License-Identifier: MIT

use super::*;

// Raw `wayland-client` object data for testing `zwlr_data_control_manager_v1` wire protocol
// without adding a `wayland-protocols-wlr` client dev-dependency.
#[derive(Default)]
struct WlrOfferLog {
    offers: Vec<(ClientObjectId, Vec<String>)>,
    data_offer_events: usize,
    selection_events: usize,
    cancelled_sources: usize,
    current_selection: Option<ClientObjectId>,
}

struct RawWlrOfferData {
    log: Arc<Mutex<WlrOfferLog>>,
}

impl ObjectData for RawWlrOfferData {
    fn event(
        self: Arc<Self>,
        _backend: &Backend,
        msg: Message<ClientObjectId, OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        // zwlr_data_control_offer_v1::offer is opcode 0 with 1 string arg.
        if msg.opcode != 0 {
            return None;
        }
        if let Some(Argument::Str(Some(cstr))) = msg.args.first()
            && let Ok(mime) = cstr.to_str()
        {
            let mut guard = self
                .log
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some((_, mimes)) = guard.offers.iter_mut().find(|(id, _)| *id == msg.sender_id) {
                mimes.push(mime.to_owned());
            }
        }
        None
    }

    fn destroyed(&self, _object_id: ClientObjectId) {}
}

struct RawWlrSourceData {
    log: Arc<Mutex<WlrOfferLog>>,
}

impl ObjectData for RawWlrSourceData {
    fn event(
        self: Arc<Self>,
        _backend: &Backend,
        msg: Message<ClientObjectId, OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        // zwlr_data_control_source_v1::cancelled is opcode 1.
        if msg.opcode == 1 {
            let mut guard = self
                .log
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.cancelled_sources += 1;
        }
        None
    }

    fn destroyed(&self, _object_id: ClientObjectId) {}
}

struct RawWlrDeviceData {
    log: Arc<Mutex<WlrOfferLog>>,
}

impl ObjectData for RawWlrDeviceData {
    fn event(
        self: Arc<Self>,
        _backend: &Backend,
        msg: Message<ClientObjectId, OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        match msg.opcode {
            // data_offer(new_id) = opcode 0
            0 => {
                if let Some(Argument::NewId(offer_id)) = msg.args.first() {
                    let mut guard = self
                        .log
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard.data_offer_events += 1;
                    guard.offers.push((offer_id.clone(), Vec::new()));
                    return Some(Arc::new(RawWlrOfferData {
                        log: Arc::clone(&self.log),
                    }));
                }
                None
            }
            // selection(object?) = opcode 1
            1 => {
                if let Some(Argument::Object(obj_id)) = msg.args.first() {
                    let mut guard = self
                        .log
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard.selection_events += 1;
                    guard.current_selection = (!obj_id.is_null()).then(|| obj_id.clone());
                }
                None
            }
            _ => None,
        }
    }

    fn destroyed(&self, _object_id: ClientObjectId) {}
}

struct RawNoopObjectData;

impl ObjectData for RawNoopObjectData {
    fn event(
        self: Arc<Self>,
        _backend: &Backend,
        _msg: Message<ClientObjectId, OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        None
    }

    fn destroyed(&self, _object_id: ClientObjectId) {}
}

struct WlrHarness {
    conn: Connection,
    queue: EventQueue<WlrWireClient>,
    cstate: WlrWireClient,
}

impl WlrHarness {
    fn pump(&mut self, display: &mut Display<KylverState>, state: &mut KylverState, rounds: usize) {
        let Self {
            conn,
            queue,
            cstate,
        } = self;
        for _ in 0..rounds {
            let _ = conn.flush();
            if let Some(guard) = conn.prepare_read() {
                let _ = guard.read();
            }
            let _ = queue.dispatch_pending(cstate);
            pump_server(display, state);
        }
    }

    fn bind(&self, registry: &WlRegistry) -> WlrDevice {
        let Self { conn, cstate, .. } = self;
        let (wlr_name, wlr_ver) = cstate
            .wlr_mgr_global
            .expect("zwlr_data_control_manager_v1 advertised");
        let seat = cstate.seat.as_ref().expect("wl_seat bound");

        // Bind zwlr_data_control_manager_v1 via raw registry.bind (opcode 0).
        let wlr_mgr_id = conn
            .backend()
            .send_request(
                Message {
                    sender_id: registry.id(),
                    opcode: 0,
                    args: vec![
                        Argument::Uint(wlr_name),
                        Argument::Str(Some(Box::new(
                            std::ffi::CString::new("zwlr_data_control_manager_v1").expect("cstr"),
                        ))),
                        Argument::Uint(wlr_ver),
                        Argument::NewId(ClientObjectId::null()),
                    ]
                    .into(),
                },
                Some(Arc::new(RawNoopObjectData)),
                Some((ServerWlrManager::interface(), wlr_ver)),
            )
            .expect("bind zwlr_data_control_manager_v1");

        // Call get_data_device(id, seat) (opcode 1).
        let wlr_log = Arc::new(Mutex::new(WlrOfferLog::default()));
        let wlr_dev_id = conn
            .backend()
            .send_request(
                Message {
                    sender_id: wlr_mgr_id.clone(),
                    opcode: 1,
                    args: vec![
                        Argument::NewId(ClientObjectId::null()),
                        Argument::Object(seat.id()),
                    ]
                    .into(),
                },
                Some(Arc::new(RawWlrDeviceData {
                    log: Arc::clone(&wlr_log),
                })),
                Some((ServerWlrDevice::interface(), wlr_ver)),
            )
            .expect("get_data_device");

        WlrDevice {
            wlr_mgr_id,
            wlr_dev_id,
            wlr_log,
            wlr_ver,
        }
    }
}

struct WlrDevice {
    wlr_mgr_id: ClientObjectId,
    wlr_dev_id: ClientObjectId,
    wlr_log: Arc<Mutex<WlrOfferLog>>,
    wlr_ver: u32,
}

impl WlrDevice {
    fn png_offer(&self) -> ClientObjectId {
        let guard = self
            .wlr_log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let sel = guard
            .current_selection
            .clone()
            .expect("wlr device must receive selection offer");
        let mimes = guard
            .offers
            .iter()
            .find(|(id, _)| *id == sel)
            .map(|(_, m)| m.clone())
            .unwrap_or_default();
        assert!(
            mimes.iter().any(|m| m == "image/png"),
            "zwlr_data_control_offer_v1 must advertise image/png, got {mimes:?}"
        );
        sel
    }

    fn set_locked_selection(self, conn: &Connection) -> Arc<Mutex<WlrOfferLog>> {
        let Self {
            wlr_mgr_id,
            wlr_dev_id,
            wlr_log,
            wlr_ver,
        } = self;
        // create_data_source(new_id) = opcode 0 on zwlr_data_control_manager_v1
        let wlr_src_id = conn
            .backend()
            .send_request(
                Message {
                    sender_id: wlr_mgr_id,
                    opcode: 0,
                    args: vec![Argument::NewId(ClientObjectId::null())].into(),
                },
                Some(Arc::new(RawWlrSourceData {
                    log: Arc::clone(&wlr_log),
                })),
                Some((ServerWlrSource::interface(), wlr_ver)),
            )
            .expect("create wlr data source");
        // offer("text/plain") = opcode 0 on zwlr_data_control_source_v1
        let _ = conn
            .backend()
            .send_request(
                Message {
                    sender_id: wlr_src_id.clone(),
                    opcode: 0,
                    args: vec![Argument::Str(Some(Box::new(
                        std::ffi::CString::new("text/plain").expect("cstr"),
                    )))]
                    .into(),
                },
                None,
                None,
            )
            .expect("offer text/plain");
        // set_selection(source) = opcode 0 on zwlr_data_control_device_v1
        let _ = conn
            .backend()
            .send_request(
                Message {
                    sender_id: wlr_dev_id,
                    opcode: 0,
                    args: vec![Argument::Object(wlr_src_id)].into(),
                },
                None,
                None,
            )
            .expect("set_selection while locked");
        wlr_log
    }
}

fn receive_png(
    conn: &Connection,
    offer_id: ClientObjectId,
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) -> Vec<u8> {
    // Request image/png via zwlr_data_control_offer_v1::receive(mime_type, fd) (opcode 0).
    let (read_fd, write_fd) = pipe_with(PipeFlags::CLOEXEC).expect("pipe");
    conn.backend()
        .send_request(
            Message {
                sender_id: offer_id,
                opcode: 0,
                args: vec![
                    Argument::Str(Some(Box::new(
                        std::ffi::CString::new("image/png").expect("cstr"),
                    ))),
                    Argument::Fd(write_fd.as_raw_fd()),
                ]
                .into(),
            },
            None,
            None,
        )
        .expect("zwlr_data_control_offer_v1.receive");
    drop(write_fd);
    let _ = conn.flush();
    pump_server(display, state);

    let mut file = std::fs::File::from(read_fd);
    let mut received = Vec::new();
    file.read_to_end(&mut received)
        .expect("read PNG from zwlr_data_control_offer_v1");
    received
}
#[test]
fn zwlr_data_control_v1_receives_published_png_and_blocks_locked_set_selection() {
    let (mut display, mut state) = new_test_compositor();

    let (server_sock, client_sock) = UnixStream::pair().expect("socketpair");
    display
        .handle()
        .insert_client(server_sock, Arc::new(ClientState::default()))
        .expect("insert wlr client");
    let conn = Connection::from_socket(client_sock).expect("wlr client conn");
    let queue = conn.new_event_queue::<WlrWireClient>();
    let qh = queue.handle();
    let registry = conn.display().get_registry(&qh, ());
    let cstate = WlrWireClient::default();
    let mut client = WlrHarness {
        conn,
        queue,
        cstate,
    };
    client.pump(&mut display, &mut state, 4);
    let device = client.bind(&registry);
    // Publish native PNG directly from compositor.
    let png = b"\x89PNG\r\n\x1a\nwlr-test-image".to_vec();
    assert!(state.publish_compositor_clipboard(vec![("image/png".to_owned(), png.clone())]));

    client.pump(&mut display, &mut state, 5);
    let received = receive_png(&client.conn, device.png_offer(), &mut display, &mut state);
    assert_eq!(received, png);

    // Lock session and verify zwlr_data_control_device_v1::set_selection emits ZERO
    // data_offer/selection events and immediately cancels the requester's source.
    state.dispatch(Action::LockSession);
    client.pump(&mut display, &mut state, 3);
    let (offers_before, selections_before, cancels_before) = {
        let guard = device
            .wlr_log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(guard.current_selection.is_none());
        (
            guard.data_offer_events,
            guard.selection_events,
            guard.cancelled_sources,
        )
    };

    let wlr_log = device.set_locked_selection(&client.conn);
    client.pump(&mut display, &mut state, 4);
    let guard = wlr_log
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!(
        guard.data_offer_events, offers_before,
        "locked zwlr_data_control.set_selection must emit ZERO data_offer events"
    );
    assert_eq!(
        guard.selection_events, selections_before,
        "locked zwlr_data_control.set_selection must emit ZERO selection events"
    );
    assert_eq!(
        guard.cancelled_sources,
        cancels_before + 1,
        "locked zwlr_data_control.set_selection must immediately cancel requester source"
    );
}
