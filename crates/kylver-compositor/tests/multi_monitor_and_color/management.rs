// SPDX-License-Identifier: MIT

use super::*;

#[derive(Clone, Debug, Default)]
struct WlrHeadRecord {
    id: Option<ClientObjectId>,
    name: String,
    enabled: bool,
    transform: i32,
    scale_fixed: i32,
}

#[derive(Default)]
pub(super) struct WlrManagerLog {
    heads: HashMap<ClientObjectId, WlrHeadRecord>,
    pub(super) done_serials: Vec<u32>,
}

#[derive(Default)]
pub(super) struct WlrConfigLog {
    pub(super) succeeded: bool,
    failed: bool,
    cancelled: bool,
}

pub(super) struct NoopObjData;
impl ObjectData for NoopObjData {
    fn event(
        self: Arc<Self>,
        _backend: &Backend,
        _msg: Message<ClientObjectId, OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        None
    }

    fn destroyed(&self, _object_id: ClientObjectId) {}
}

struct WlrHeadObjData {
    log: Arc<Mutex<WlrManagerLog>>,
}

impl ObjectData for WlrHeadObjData {
    fn event(
        self: Arc<Self>,
        _backend: &Backend,
        msg: Message<ClientObjectId, OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        let mut log = self.log.lock().expect("manager log lock");
        let rec = log.heads.entry(msg.sender_id.clone()).or_default();
        rec.id = Some(msg.sender_id);
        match msg.opcode {
            0 => {
                if let Some(Argument::Str(Some(bytes))) = msg.args.first() {
                    rec.name = bytes.to_string_lossy().into_owned();
                }
            }
            3 => {
                // zwlr_output_head_v1::mode -> child mode object
                return Some(Arc::new(NoopObjData));
            }
            4 => {
                if let Some(Argument::Int(v)) = msg.args.first() {
                    rec.enabled = *v != 0;
                }
            }
            7 => {
                if let Some(Argument::Int(v)) = msg.args.first() {
                    rec.transform = *v;
                }
            }
            8 => {
                if let Some(Argument::Fixed(v)) = msg.args.first() {
                    rec.scale_fixed = *v;
                }
            }
            _ => {}
        }
        None
    }

    fn destroyed(&self, _object_id: ClientObjectId) {}
}

struct WlrManagerObjData {
    log: Arc<Mutex<WlrManagerLog>>,
}

impl ObjectData for WlrManagerObjData {
    fn event(
        self: Arc<Self>,
        _backend: &Backend,
        msg: Message<ClientObjectId, OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        match msg.opcode {
            0 => {
                if let Some(Argument::NewId(head_id)) = msg.args.first() {
                    let mut log = self.log.lock().expect("manager log lock");
                    log.heads
                        .entry(head_id.clone())
                        .or_insert_with(|| WlrHeadRecord {
                            id: Some(head_id.clone()),
                            ..WlrHeadRecord::default()
                        });
                }
                Some(Arc::new(WlrHeadObjData {
                    log: Arc::clone(&self.log),
                }))
            }
            1 => {
                if let Some(Argument::Uint(serial)) = msg.args.first() {
                    self.log
                        .lock()
                        .expect("manager log lock")
                        .done_serials
                        .push(*serial);
                }
                None
            }
            _ => None,
        }
    }

    fn destroyed(&self, _object_id: ClientObjectId) {}
}

struct WlrConfigObjData {
    log: Arc<Mutex<WlrConfigLog>>,
}

impl ObjectData for WlrConfigObjData {
    fn event(
        self: Arc<Self>,
        _backend: &Backend,
        msg: Message<ClientObjectId, OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        let mut log = self.log.lock().expect("config log lock");
        match msg.opcode {
            0 => log.succeeded = true,
            1 => log.failed = true,
            2 => log.cancelled = true,
            _ => {}
        }
        None
    }

    fn destroyed(&self, _object_id: ClientObjectId) {}
}

#[derive(Default)]
pub(super) struct WlrMgmtRegistryClient {
    pub(super) mgr_global: Option<(u32, u32)>,
}

wayland_client::delegate_dispatch!(WlrMgmtRegistryClient: [WlRegistry: ()] => TestDispatch);
impl HandleEvent<WlRegistry> for WlrMgmtRegistryClient {
    fn handle(&mut self, event: wl_registry::Event, _: &(), _: (&WlRegistry, &QueueHandle<Self>)) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "zwlr_output_manager_v1"
        {
            self.mgr_global = Some((name, version));
        }
    }
}

pub(super) fn bind_output_manager<D>(
    client: &Session<D>,
    (mgr_name, mgr_ver): (u32, u32),
) -> (ClientObjectId, Arc<Mutex<WlrManagerLog>>) {
    let mgr_log = Arc::new(Mutex::new(WlrManagerLog::default()));
    let mgr_id = client
        .conn
        .backend()
        .send_request(
            Message {
                sender_id: client.registry.id(),
                opcode: 0, // wl_registry::bind
                args: vec![
                    Argument::Uint(mgr_name),
                    Argument::Str(Some(Box::new(
                        std::ffi::CString::new("zwlr_output_manager_v1").expect("cstring"),
                    ))),
                    Argument::Uint(mgr_ver.min(4)),
                    Argument::NewId(ClientObjectId::null()),
                ]
                .into(),
            },
            Some(Arc::new(WlrManagerObjData {
                log: Arc::clone(&mgr_log),
            })),
            Some((ServerMgr::interface(), mgr_ver.min(4))),
        )
        .expect("bind zwlr_output_manager_v1");

    (mgr_id, mgr_log)
}
impl WlrManagerLog {
    pub(super) fn assert_mirrored_heads(&self) {
        let mut head_names: Vec<String> = self.heads.values().map(|h| h.name.clone()).collect();
        head_names.sort();
        assert_eq!(
            head_names,
            vec!["DP-1".to_owned(), "HDMI-A-1".to_owned()],
            "zwlr_output_management_v1 must still list mirrored HDMI-A-1"
        );
    }
    pub(super) fn initial_heads(&self) -> OutputHeads {
        let serial = *self.done_serials.last().expect("initial done(serial)");
        let dp1_head = self
            .heads
            .values()
            .find(|h| h.name == "DP-1")
            .and_then(|h| h.id.clone())
            .expect("DP-1 head");
        let hdmi_head = self
            .heads
            .values()
            .find(|h| h.name == "HDMI-A-1")
            .and_then(|h| h.id.clone())
            .expect("HDMI-A-1 head");

        OutputHeads {
            serial,
            dp1_head,
            hdmi_head,
        }
    }
}
pub(super) struct OutputHeads {
    pub(super) serial: u32,
    dp1_head: ClientObjectId,
    hdmi_head: ClientObjectId,
}
fn enable_head(
    backend: &Backend,
    cfg_id: &ClientObjectId,
    head: &ClientObjectId,
    context: &str,
) -> ClientObjectId {
    backend
        .send_request(
            Message {
                sender_id: cfg_id.clone(),
                opcode: 0, // enable_head
                args: vec![
                    Argument::NewId(ClientObjectId::null()),
                    Argument::Object(head.clone()),
                ]
                .into(),
            },
            Some(Arc::new(NoopObjData)),
            Some((ServerCfgHead::interface(), 4)),
        )
        .expect(context)
}
fn rotate_and_scale_hdmi(backend: &Backend, hdmi_cfg_head: ClientObjectId) {
    // set_transform (opcode 3): wl_output::Transform::_90 = 1
    let _ = backend
        .send_request(
            Message {
                sender_id: hdmi_cfg_head.clone(),
                opcode: 3,
                args: vec![Argument::Int(1)].into(),
            },
            None,
            None,
        )
        .expect("set_transform 90");

    // set_scale (opcode 4): wl_fixed_from_double(1.5) = 384
    let _ = backend
        .send_request(
            Message {
                sender_id: hdmi_cfg_head,
                opcode: 4,
                args: vec![Argument::Fixed(384)].into(),
            },
            None,
            None,
        )
        .expect("set_scale 1.5x");
}
impl OutputHeads {
    pub(super) fn send_transaction(
        &self,
        conn: &Connection,
        mgr_id: &ClientObjectId,
        apply: bool,
    ) -> Arc<Mutex<WlrConfigLog>> {
        let backend = conn.backend();
        let cfg_log = Arc::new(Mutex::new(WlrConfigLog::default()));
        let cfg_id = backend
            .send_request(
                Message {
                    sender_id: mgr_id.clone(),
                    opcode: 0, // create_configuration
                    args: vec![
                        Argument::NewId(ClientObjectId::null()),
                        Argument::Uint(self.serial),
                    ]
                    .into(),
                },
                Some(Arc::new(WlrConfigObjData {
                    log: Arc::clone(&cfg_log),
                })),
                Some((ServerCfg::interface(), 4)),
            )
            .expect("create_configuration");

        let _dp1_cfg_head = enable_head(&backend, &cfg_id, &self.dp1_head, "enable DP-1 head");
        let hdmi_cfg_head = enable_head(&backend, &cfg_id, &self.hdmi_head, "enable HDMI-A-1 head");
        rotate_and_scale_hdmi(&backend, hdmi_cfg_head);
        // opcode 2 = apply, opcode 3 = test
        let _ = backend
            .send_request(
                Message {
                    sender_id: cfg_id,
                    opcode: if apply { 2 } else { 3 },
                    args: vec![].into(),
                },
                None,
                None,
            )
            .expect("commit configuration");

        cfg_log
    }
}
pub(super) fn assert_persisted(monitors_path: &std::path::Path) {
    let persisted = MonitorConfigStore::load_from_path(monitors_path);
    let saved_hdmi = persisted
        .get("HDMI-A-1")
        .expect("HDMI-A-1 must be persisted in monitors.toml");
    assert_eq!(saved_hdmi.transform, Some(1));
    assert_eq!(saved_hdmi.scale_120, Some(180));
}
pub(super) fn assert_ipc_parity(outputs: &[OutputSummary]) {
    let hdmi = outputs
        .iter()
        .find(|o| o.name == "HDMI-A-1")
        .expect("HDMI-A-1 in ControlRequest::Monitor List");
    assert_eq!(hdmi.transform, 1);
    assert_eq!(hdmi.scale_120, 180);
}
pub(super) fn ipc_list_monitors(
    ipc_server: &mut IpcServer,
    socket_path: &std::path::Path,
    state: &mut KylverState,
) -> Vec<OutputSummary> {
    let sock_for_thread = socket_path.to_path_buf();
    let client_thread = thread::spawn(move || {
        send_request(
            &sock_for_thread,
            &ControlRequest::Monitor {
                command: MonitorCommand::List,
            },
        )
    });
    let deadline = Instant::now() + Duration::from_secs(3);
    while !client_thread.is_finished() && Instant::now() < deadline {
        let _ = ipc_server.poll(state);
        thread::sleep(Duration::from_millis(5));
    }
    let response = client_thread
        .join()
        .expect("IPC client thread join")
        .expect("IPC monitor list response");
    match response {
        ControlResponse::Ok {
            data: Some(data), ..
        } => serde_json::from_value(data).expect("deserialize monitor list outputs"),
        other => panic!("unexpected ControlRequest::Monitor List response: {other:?}"),
    }
}
