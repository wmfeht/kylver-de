// SPDX-License-Identifier: MIT

//! In-process wire client and event records for output-management protocol tests.
use std::{
    collections::HashMap,
    ffi::CString,
    os::{fd::OwnedFd, unix::net::UnixStream},
    sync::{Arc, Mutex},
};

use smithay::reexports::{
    wayland_protocols_wlr::output_management::v1::server::{
        zwlr_output_configuration_head_v1::ZwlrOutputConfigurationHeadV1 as ServerCfgHead,
        zwlr_output_configuration_v1::ZwlrOutputConfigurationV1 as ServerCfg,
        zwlr_output_head_v1::ZwlrOutputHeadV1 as ServerHead,
        zwlr_output_manager_v1::ZwlrOutputManagerV1 as ServerMgr,
        zwlr_output_mode_v1::ZwlrOutputModeV1 as ServerMode,
    },
    wayland_server::{Display, Resource},
};
use wayland_client::{
    Connection, Proxy,
    backend::{
        Backend, ObjectData, ObjectId as ClientObjectId,
        protocol::{Argument, Message},
    },
    protocol::{wl_display, wl_registry},
};

use crate::state::{ClientState, KylverState};

#[derive(Clone, Debug, Default)]
pub(super) struct ClientModeRecord {
    pub(super) id: Option<ClientObjectId>,
    width: i32,
    height: i32,
    pub(super) refresh: i32,
    preferred: bool,
    pub(super) finished: bool,
}

#[derive(Clone, Debug, Default)]
pub(super) struct ClientHeadRecord {
    pub(super) id: Option<ClientObjectId>,
    pub(super) name: String,
    description: String,
    pub(super) physical_size: Option<(i32, i32)>,
    pub(super) make: String,
    pub(super) model: String,
    pub(super) serial_number: String,
    enabled: bool,
    pub(super) position: (i32, i32),
    pub(super) transform: i32,
    pub(super) scale_fixed: i32,
    current_mode: Option<ClientObjectId>,
    pub(super) modes: Vec<ClientObjectId>,
    pub(super) finished: bool,
}

#[derive(Default)]
pub(super) struct ManagerLog {
    pub(super) heads: HashMap<ClientObjectId, ClientHeadRecord>,
    pub(super) modes: HashMap<ClientObjectId, ClientModeRecord>,
    pub(super) done_serials: Vec<u32>,
    pub(super) finished: bool,
}

#[derive(Default)]
pub(super) struct ConfigResultLog {
    pub(super) succeeded: bool,
    pub(super) failed: bool,
    pub(super) cancelled: bool,
}

struct ModeObjData {
    log: Arc<Mutex<ManagerLog>>,
    mode_id: ClientObjectId,
}

impl ObjectData for ModeObjData {
    fn event(
        self: Arc<Self>,
        _backend: &Backend,
        msg: Message<ClientObjectId, OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        let mut log = self.log.lock().expect("lock manager log");
        let entry = log.modes.entry(self.mode_id.clone()).or_default();
        entry.id = Some(self.mode_id.clone());
        match msg.opcode {
            0 => {
                if let [Argument::Int(w), Argument::Int(h)] = msg.args.as_slice() {
                    entry.width = *w;
                    entry.height = *h;
                }
            }
            1 => {
                if let [Argument::Int(r)] = msg.args.as_slice() {
                    entry.refresh = *r;
                }
            }
            2 => entry.preferred = true,
            3 => entry.finished = true,
            _ => {}
        }
        None
    }
    fn destroyed(&self, _: ClientObjectId) {}
}

struct HeadObjData {
    log: Arc<Mutex<ManagerLog>>,
    head_id: ClientObjectId,
}

impl ClientHeadRecord {
    fn record_identity(&mut self, msg: &Message<ClientObjectId, OwnedFd>) {
        match (msg.opcode, msg.args.as_slice()) {
            (0, [Argument::Str(Some(s))]) => self.name = s.to_string_lossy().into_owned(),
            (1, [Argument::Str(Some(s))]) => self.description = s.to_string_lossy().into_owned(),
            (2, [Argument::Int(w), Argument::Int(h)]) => self.physical_size = Some((*w, *h)),
            (10, [Argument::Str(Some(s))]) => self.make = s.to_string_lossy().into_owned(),
            (11, [Argument::Str(Some(s))]) => self.model = s.to_string_lossy().into_owned(),
            (12, [Argument::Str(Some(s))]) => self.serial_number = s.to_string_lossy().into_owned(),
            _ => {}
        }
    }
}

impl ObjectData for HeadObjData {
    fn event(
        self: Arc<Self>,
        _backend: &Backend,
        msg: Message<ClientObjectId, OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        let mut log = self.log.lock().expect("lock manager log");
        let entry = log.heads.entry(self.head_id.clone()).or_default();
        entry.id = Some(self.head_id.clone());
        match (msg.opcode, msg.args.as_slice()) {
            (3, [Argument::NewId(mode_id)]) => {
                let mid = mode_id.clone();
                entry.modes.push(mid.clone());
                log.modes.entry(mid.clone()).or_default().id = Some(mid.clone());
                return Some(Arc::new(ModeObjData {
                    log: Arc::clone(&self.log),
                    mode_id: mid,
                }));
            }
            (4, [Argument::Int(en)]) => entry.enabled = *en != 0,
            (5, [Argument::Object(mid)]) => entry.current_mode = Some(mid.clone()),
            (6, [Argument::Int(x), Argument::Int(y)]) => entry.position = (*x, *y),
            (7, [Argument::Int(t)]) => entry.transform = *t,
            (8, [Argument::Fixed(s)]) => entry.scale_fixed = *s,
            (9, _) => entry.finished = true,
            _ => entry.record_identity(&msg),
        }
        None
    }
    fn destroyed(&self, _: ClientObjectId) {}
}

struct ManagerObjData(Arc<Mutex<ManagerLog>>);

impl ObjectData for ManagerObjData {
    fn event(
        self: Arc<Self>,
        _backend: &Backend,
        msg: Message<ClientObjectId, OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        let mut log = self.0.lock().expect("lock manager log");
        match msg.opcode {
            0 => {
                if let [Argument::NewId(head_id)] = msg.args.as_slice() {
                    let hid = head_id.clone();
                    log.heads.entry(hid.clone()).or_default().id = Some(hid.clone());
                    return Some(Arc::new(HeadObjData {
                        log: Arc::clone(&self.0),
                        head_id: hid,
                    }));
                }
            }
            1 => {
                if let [Argument::Uint(serial)] = msg.args.as_slice() {
                    log.done_serials.push(*serial);
                }
            }
            2 => log.finished = true,
            _ => {}
        }
        None
    }
    fn destroyed(&self, _: ClientObjectId) {}
}

struct ConfigObjData(Arc<Mutex<ConfigResultLog>>);

impl ObjectData for ConfigObjData {
    fn event(
        self: Arc<Self>,
        _backend: &Backend,
        msg: Message<ClientObjectId, OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        let mut log = self.0.lock().expect("lock config log");
        match msg.opcode {
            0 => log.succeeded = true,
            1 => log.failed = true,
            2 => log.cancelled = true,
            _ => {}
        }
        None
    }
    fn destroyed(&self, _: ClientObjectId) {}
}

struct NoopObjData;
impl ObjectData for NoopObjData {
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
struct RegistryData {
    om_global: Mutex<Option<(u32, u32)>>,
}

impl ObjectData for RegistryData {
    fn event(
        self: Arc<Self>,
        backend: &Backend,
        msg: Message<ClientObjectId, OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        let conn = Connection::from_backend(backend.clone());
        let (_, ev) = wl_registry::WlRegistry::parse_event(&conn, msg).expect("registry event");
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = ev
            && interface == "zwlr_output_manager_v1"
        {
            *self.om_global.lock().expect("registry lock") = Some((name, version.min(4)));
        }
        None
    }

    fn destroyed(&self, _: ClientObjectId) {}
}

pub(super) struct OmHarness {
    pub(super) conn: Connection,
    globals: Arc<RegistryData>,
    registry: wl_registry::WlRegistry,
}

impl OmHarness {
    pub(super) fn connect(display: &mut Display<KylverState>) -> Self {
        let (server_sock, client_sock) = UnixStream::pair().expect("pair");
        display
            .handle()
            .insert_client(server_sock, Arc::new(ClientState::default()))
            .expect("insert client");
        let conn = Connection::from_socket(client_sock).expect("conn");
        let globals = Arc::new(RegistryData::default());
        let registry = conn
            .display()
            .send_constructor(wl_display::Request::GetRegistry {}, globals.clone())
            .expect("get registry");
        Self {
            conn,
            globals,
            registry,
        }
    }

    pub(super) fn pump(&mut self, display: &mut Display<KylverState>, comp: &mut KylverState) {
        for _ in 0..8 {
            let _ = self.conn.flush();
            display.dispatch_clients(comp).expect("server dispatch");
            display.flush_clients().expect("server flush");
            if let Some(guard) = self.conn.prepare_read() {
                let _ = guard.read();
            }
            self.conn
                .backend()
                .dispatch_inner_queue()
                .expect("client dispatch");
        }
    }

    pub(super) fn bind_manager(&self) -> (ClientObjectId, Arc<Mutex<ManagerLog>>) {
        let (name, ver) = self
            .globals
            .om_global
            .lock()
            .expect("registry lock")
            .expect("zwlr_output_manager_v1 advertised");
        let log = Arc::new(Mutex::new(ManagerLog::default()));
        let mgr_id = self
            .conn
            .backend()
            .send_request(
                Message {
                    sender_id: self.registry.id(),
                    opcode: 0,
                    args: [
                        Argument::Uint(name),
                        Argument::Str(Some(Box::new(
                            CString::new("zwlr_output_manager_v1").expect("cstring"),
                        ))),
                        Argument::Uint(ver),
                        Argument::NewId(ClientObjectId::null()),
                    ]
                    .into_iter()
                    .collect(),
                },
                Some(Arc::new(ManagerObjData(Arc::clone(&log)))),
                Some((ServerMgr::interface(), ver)),
            )
            .expect("bind zwlr_output_manager_v1");
        // Keep reference to ServerHead/ServerMode so protocol interfaces are linked.
        let _ = (ServerHead::interface(), ServerMode::interface());
        (mgr_id, log)
    }

    pub(super) fn create_config(
        &self,
        mgr_id: &ClientObjectId,
        serial: u32,
    ) -> (ClientObjectId, Arc<Mutex<ConfigResultLog>>) {
        let log = Arc::new(Mutex::new(ConfigResultLog::default()));
        let cfg_id = self
            .conn
            .backend()
            .send_request(
                Message {
                    sender_id: mgr_id.clone(),
                    opcode: 0, // create_configuration(id, serial)
                    args: [
                        Argument::NewId(ClientObjectId::null()),
                        Argument::Uint(serial),
                    ]
                    .into_iter()
                    .collect(),
                },
                Some(Arc::new(ConfigObjData(Arc::clone(&log)))),
                Some((ServerCfg::interface(), 4)),
            )
            .expect("create_configuration");
        (cfg_id, log)
    }

    pub(super) fn enable_head(
        &self,
        cfg_id: &ClientObjectId,
        head_id: &ClientObjectId,
    ) -> ClientObjectId {
        self.conn
            .backend()
            .send_request(
                Message {
                    sender_id: cfg_id.clone(),
                    opcode: 0, // enable_head(id, head)
                    args: [
                        Argument::NewId(ClientObjectId::null()),
                        Argument::Object(head_id.clone()),
                    ]
                    .into_iter()
                    .collect(),
                },
                Some(Arc::new(NoopObjData)),
                Some((ServerCfgHead::interface(), 4)),
            )
            .expect("enable_head")
    }

    pub(super) fn disable_head(&self, cfg_id: &ClientObjectId, head_id: &ClientObjectId) {
        let _ = self
            .conn
            .backend()
            .send_request(
                Message {
                    sender_id: cfg_id.clone(),
                    opcode: 1, // disable_head(head)
                    args: [Argument::Object(head_id.clone())].into_iter().collect(),
                },
                None,
                None,
            )
            .expect("disable_head");
    }
}

pub(super) fn send<const N: usize>(
    backend: &Backend,
    sender_id: ClientObjectId,
    (opcode, label): (u16, &str),
    args: [Argument<ClientObjectId, std::os::fd::RawFd>; N],
) {
    let _ = backend
        .send_request(
            Message {
                sender_id,
                opcode,
                args: args.into_iter().collect(),
            },
            None,
            None,
        )
        .expect(label);
}
