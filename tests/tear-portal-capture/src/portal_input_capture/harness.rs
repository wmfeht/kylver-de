// SPDX-License-Identifier: MIT

use std::{
    collections::HashMap,
    future::poll_fn,
    io::{BufRead, BufReader},
    os::unix::net::{UnixListener, UnixStream},
    path::PathBuf,
    pin::Pin,
    process::{Child, Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

use kylver_compositor::state::{ClientState, KylverState};
use kylver_core::{Action, OutputId, Size};
use kylver_portal::{
    InputCaptureBackend, PORTAL_BUS_NAME, PORTAL_INPUT_CAPTURE_INTERFACE, PORTAL_OBJECT_PATH,
    PortalWaylandClient, RequestRegistry, SessionRegistry,
    input_capture::{INPUT_CAPTURE_VERSION, SUPPORTED_CAPABILITIES},
    picker_client::{PickerFuture, PortalPickerTransport},
    request::PORTAL_RESPONSE_SUCCESS,
    restore_tokens::{PERSIST_MODE_PERSISTENT, RestoreTokenStore, current_unix_ms},
};
use kylver_protocol::ipc::OutputSummary;
use reis::{
    ei,
    event::{DeviceCapability, EiEvent},
    tokio::EiConvertEventStream,
};
use serde::{Deserialize, Serialize};
use smithay::{
    backend::input::{ButtonState, KeyState, Keycode},
    reexports::wayland_server::Display,
    utils::Point,
};
use tempfile::TempDir;
use tokio::runtime::Runtime;
use zbus::{
    Connection as DbusConnection, Proxy as DbusProxy,
    export::futures_core::Stream,
    fdo::{DBusProxy, RequestNameFlags},
    names::WellKnownName,
    proxy::CacheProperties,
    zvariant::{OwnedFd, OwnedObjectPath, OwnedValue, Value},
};

async fn next_ei_event(stream: &mut EiConvertEventStream) -> Option<Result<EiEvent, reis::Error>> {
    poll_fn(|cx| Pin::new(&mut *stream).poll_next(cx)).await
}

use super::actions::InputCaptureAction;

const EV_ESC: u32 = 1;
const EV_A: u32 = 30;
const EV_LEFTCTRL: u32 = 29;
const EV_LEFTALT: u32 = 56;
const EV_F2: u32 = 60;
const EV_LEFTMETA: u32 = 125;
const SYNC_TIMEOUT: Duration = Duration::from_secs(5);
const SESSION_PATH: &str = "/org/freedesktop/portal/desktop/session/tear/ic1";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortalInputCaptureSnap {
    pub has_session: bool,
    pub enabled: bool,
    pub captured: bool,
    pub locked: bool,
    pub second_output: bool,
    pub zone_set: u32,
    pub has_eis: bool,
    pub has_error: bool,
}

struct DbusDaemon {
    child: Child,
    address: String,
}

impl DbusDaemon {
    fn spawn() -> Result<Self, String> {
        let mut child = Command::new("/usr/bin/dbus-daemon")
            .args([
                "--session",
                "--address=unix:tmpdir=/tmp",
                "--print-address=1",
                "--nofork",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("spawn dbus-daemon: {e}"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "missing stdout".to_owned())?;
        let mut address = String::new();
        BufReader::new(stdout)
            .read_line(&mut address)
            .map_err(|e| format!("read dbus address: {e}"))?;
        Ok(Self {
            child,
            address: address.trim().to_owned(),
        })
    }
}

impl Drop for DbusDaemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct ApproveAllPicker;

impl PortalPickerTransport for ApproveAllPicker {
    fn pick_sources<'a>(
        &'a self,
        _request_id: &'a str,
        _app_id: &'a str,
        _options_json: &'a str,
        _candidates_json: &'a str,
    ) -> PickerFuture<'a, (bool, String, bool)> {
        Box::pin(async { Ok((false, "[]".to_owned(), false)) })
    }

    fn cancel_pick<'a>(&'a self, _request_id: &'a str) -> PickerFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }

    fn pick_input_capture<'a>(
        &'a self,
        _request_id: &'a str,
        _app_id: &'a str,
        options_json: &'a str,
    ) -> PickerFuture<'a, (bool, u32, bool)> {
        let parsed: serde_json::Value =
            serde_json::from_str(options_json).unwrap_or(serde_json::Value::Null);
        let caps = parsed["capabilities"].as_u64().unwrap_or(0) as u32;
        let persist = parsed["allow_persist"].as_bool().unwrap_or(false);
        Box::pin(async move { Ok((caps != 0, caps, persist)) })
    }
}

struct LiveCompositor {
    display: Display<KylverState>,
    state: KylverState,
    _client: smithay::reexports::wayland_server::Client,
    _listener: UnixListener,
    socket_path: PathBuf,
    second_output_id: Option<OutputId>,
}

impl LiveCompositor {
    fn spawn(tmp: &TempDir, socket_name: &str) -> Result<Self, String> {
        let socket_path = tmp.path().join(socket_name);
        let _ = std::fs::remove_file(&socket_path);
        let listener = UnixListener::bind(&socket_path).map_err(|e| format!("bind socket: {e}"))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("nonblocking: {e}"))?;
        let display: Display<KylverState> =
            Display::new().map_err(|e| format!("Display::new: {e}"))?;
        let mut state = KylverState::new(
            display.handle(),
            socket_name.to_owned(),
            Size::new(1920, 1080),
            false,
            None,
            None,
            None,
        )
        .map_err(|e| format!("KylverState::new: {e}"))?;
        let _ = state.add_output(OutputSummary {
            name: "DP-1".to_owned(),
            width: 1920,
            height: 1080,
            x: 0,
            y: 0,
            scale_120: 120,
            refresh_mhz: 60_000,
            enabled: true,
            ..OutputSummary::default()
        });
        let (srv, _unused) = UnixStream::pair().map_err(|e| format!("pair: {e}"))?;
        let _client = display
            .handle()
            .insert_client(srv, Arc::new(ClientState::default()))
            .map_err(|e| format!("insert client: {e}"))?;
        Ok(Self {
            display,
            state,
            _client,
            _listener: listener,
            socket_path,
            second_output_id: None,
        })
    }

    fn pump(&mut self) {
        while let Ok((stream, _)) = self._listener.accept() {
            let _ = self
                .display
                .handle()
                .insert_client(stream, Arc::new(ClientState::default()));
        }
        let _ = self.display.dispatch_clients(&mut self.state);
        let _ = self.display.flush_clients();
    }
}

struct EisReceiver {
    _conn: reis::event::Connection,
    ctx: ei::Context,
    events: EiConvertEventStream,
}

pub struct PortalInputCaptureApp {
    rt: Runtime,
    _tmp: TempDir,
    _dbus: DbusDaemon,
    _service_conn: DbusConnection,
    client_conn: DbusConnection,
    _other_conn: DbusConnection,
    proxy: DbusProxy<'static>,
    other_proxy: DbusProxy<'static>,
    wayland: Arc<PortalWaylandClient>,
    compositor: LiveCompositor,
    _backend: InputCaptureBackend,
    has_session: bool,
    granted_caps: u32,
    zone_set: u32,
    enabled: bool,
    captured: bool,
    locked: bool,
    eis: Option<EisReceiver>,
    req_seq: u64,
    pub err: Option<(String, String)>,
}

impl PortalInputCaptureApp {
    pub fn open() -> Result<Self, tear_host::Failure> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|e| tear_host::Failure::assert("runtime", e.to_string()))?;
        let tmp =
            TempDir::new().map_err(|e| tear_host::Failure::assert("tempdir", e.to_string()))?;
        let dbus = DbusDaemon::spawn().map_err(|e| tear_host::Failure::assert("dbus", e))?;
        let mut compositor = LiveCompositor::spawn(&tmp, "ic-comp-1.sock")
            .map_err(|e| tear_host::Failure::assert("compositor", e))?;
        let wayland = Arc::new(
            PortalWaylandClient::connect_socket(compositor.socket_path.clone())
                .map_err(|e| tear_host::Failure::assert("wayland", e.to_string()))?,
        );
        wait_wayland(&mut compositor, &wayland, 4)
            .map_err(|e| tear_host::Failure::assert("wayland_wait", e))?;

        let (service_conn, client_conn, other_conn, proxy, other_proxy, backend) = rt
            .block_on(async {
                let svc = zbus::connection::Builder::address(dbus.address.as_str())?
                    .build()
                    .await?;
                let cli = zbus::connection::Builder::address(dbus.address.as_str())?
                    .build()
                    .await?;
                let oth = zbus::connection::Builder::address(dbus.address.as_str())?
                    .build()
                    .await?;
                let reqs = RequestRegistry::new();
                let sess = SessionRegistry::new();
                let store = RestoreTokenStore::load_from_path(
                    tmp.path().join("ic-tokens.json"),
                    current_unix_ms(),
                );
                let backend = InputCaptureBackend::with_components(
                    reqs,
                    sess,
                    store,
                    Arc::new(ApproveAllPicker),
                    Arc::clone(&wayland),
                );
                backend.register(&svc).await?;
                let dbus_proxy = DBusProxy::new(&svc).await?;
                let well_known = WellKnownName::try_from(PORTAL_BUS_NAME)?;
                let _ = dbus_proxy
                    .request_name(
                        well_known,
                        RequestNameFlags::ReplaceExisting | RequestNameFlags::DoNotQueue,
                    )
                    .await?;
                let proxy = zbus::proxy::Builder::<DbusProxy<'static>>::new(&cli)
                    .destination(PORTAL_BUS_NAME)?
                    .path(PORTAL_OBJECT_PATH)?
                    .interface(PORTAL_INPUT_CAPTURE_INTERFACE)?
                    .cache_properties(CacheProperties::No)
                    .build()
                    .await?;
                let other_proxy = zbus::proxy::Builder::<DbusProxy<'static>>::new(&oth)
                    .destination(PORTAL_BUS_NAME)?
                    .path(PORTAL_OBJECT_PATH)?
                    .interface(PORTAL_INPUT_CAPTURE_INTERFACE)?
                    .cache_properties(CacheProperties::No)
                    .build()
                    .await?;
                let ver: u32 = proxy.get_property("version").await?;
                let caps: u32 = proxy.get_property("SupportedCapabilities").await?;
                if ver != INPUT_CAPTURE_VERSION || caps != SUPPORTED_CAPABILITIES {
                    return Err(zbus::Error::Failure(format!(
                        "unexpected props version={ver} caps={caps}"
                    )));
                }
                Ok::<_, zbus::Error>((svc, cli, oth, proxy, other_proxy, backend))
            })
            .map_err(|e| tear_host::Failure::assert("dbus_setup", e.to_string()))?;

        Ok(Self {
            rt,
            _tmp: tmp,
            _dbus: dbus,
            _service_conn: service_conn,
            client_conn,
            _other_conn: other_conn,
            proxy,
            other_proxy,
            wayland,
            compositor,
            _backend: backend,
            has_session: false,
            granted_caps: 0,
            zone_set: 0,
            enabled: false,
            captured: false,
            locked: false,
            eis: None,
            req_seq: 1,
            err: None,
        })
    }

    pub fn snapshot(&self) -> PortalInputCaptureSnap {
        PortalInputCaptureSnap {
            has_session: self.has_session,
            enabled: self.enabled,
            captured: self.captured,
            locked: self.locked,
            second_output: self.compositor.second_output_id.is_some(),
            zone_set: self.zone_set,
            has_eis: self.eis.is_some(),
            has_error: self.err.is_some(),
        }
    }

    fn next_req(&mut self) -> OwnedObjectPath {
        let id = self.req_seq;
        self.req_seq += 1;
        OwnedObjectPath::try_from(format!(
            "/org/freedesktop/portal/desktop/request/tear/ic_{id}"
        ))
        .expect("valid req path")
    }

    fn session_path() -> OwnedObjectPath {
        OwnedObjectPath::try_from(SESSION_PATH).expect("valid session path")
    }

    fn fail(&mut self, name: &str, msg: impl Into<String>) {
        if self.err.is_none() {
            self.err = Some((name.to_owned(), msg.into()));
        }
    }

    fn pump_for(&mut self, dur: Duration) {
        let deadline = Instant::now() + dur;
        while Instant::now() < deadline {
            self.compositor.pump();
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn sync_zones_from_dbus(&mut self) -> Result<(u32, Vec<(u32, u32, i32, i32)>), String> {
        let req = self.next_req();
        let sess = Self::session_path();
        let proxy = self.proxy.clone();
        self.compositor.pump();
        let fut = async move {
            let empty: HashMap<String, OwnedValue> = HashMap::new();
            let (code, res): (u32, HashMap<String, OwnedValue>) = proxy
                .call("GetZones", &(req, sess, &empty))
                .await
                .map_err(|e| e.to_string())?;
            if code != PORTAL_RESPONSE_SUCCESS {
                return Err(format!("GetZones returned {code}"));
            }
            let zs: u32 = res
                .get("zone_set")
                .ok_or_else(|| "missing zone_set".to_owned())?
                .try_into()
                .map_err(|_| "bad zone_set".to_owned())?;
            let zones: Vec<(u32, u32, i32, i32)> = res
                .get("zones")
                .ok_or_else(|| "missing zones".to_owned())?
                .clone()
                .try_into()
                .map_err(|_| "bad zones".to_owned())?;
            Ok((zs, zones))
        };
        let handle = self.rt.spawn(fut);
        let deadline = Instant::now() + SYNC_TIMEOUT;
        while !handle.is_finished() {
            self.compositor.pump();
            if Instant::now() >= deadline {
                handle.abort();
                return Err("GetZones timed out".to_owned());
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        self.rt.block_on(handle).map_err(|e| e.to_string())?
    }

    fn commit_barriers(
        &mut self,
        barriers: Vec<HashMap<String, OwnedValue>>,
        zone_set: u32,
    ) -> Result<Vec<u32>, String> {
        let req = self.next_req();
        let sess = Self::session_path();
        let proxy = self.proxy.clone();
        let handle = self.rt.spawn(async move {
            let empty: HashMap<String, OwnedValue> = HashMap::new();
            let (code, res): (u32, HashMap<String, OwnedValue>) = proxy
                .call(
                    "SetPointerBarriers",
                    &(req, sess, &empty, barriers, zone_set),
                )
                .await
                .map_err(|e| e.to_string())?;
            if code != PORTAL_RESPONSE_SUCCESS {
                return Err(format!("SetPointerBarriers returned {code}"));
            }
            res.get("failed_barriers")
                .ok_or_else(|| "missing failed_barriers".to_owned())?
                .clone()
                .try_into()
                .map_err(|_| "bad failed_barriers".to_owned())
        });
        let deadline = Instant::now() + SYNC_TIMEOUT;
        while !handle.is_finished() {
            self.compositor.pump();
            if Instant::now() >= deadline {
                handle.abort();
                return Err("SetPointerBarriers timed out".to_owned());
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        self.rt.block_on(handle).map_err(|e| e.to_string())?
    }

    fn check_invariants(&mut self) {
        let actual_captured = self.compositor.state.is_input_capture_active();
        if self.locked && actual_captured {
            self.fail(
                "lock_forbids_capture",
                "capture remained active while locked",
            );
        }
        self.captured = actual_captured;
    }

    pub fn step(&mut self, action: InputCaptureAction) {
        if self.err.is_some() {
            return;
        }
        match action {
            InputCaptureAction::CreateSession { caps, persist } => {
                if self.has_session {
                    return;
                }
                let req = self.next_req();
                let sess = Self::session_path();
                let proxy = self.proxy.clone();
                let res = self.rt.block_on(async move {
                    let mut opts = HashMap::new();
                    opts.insert("capabilities".to_owned(), OwnedValue::from(caps.bits()));
                    if persist {
                        opts.insert(
                            "persist_mode".to_owned(),
                            OwnedValue::from(PERSIST_MODE_PERSISTENT),
                        );
                    }
                    proxy
                        .call::<_, _, (u32, HashMap<String, OwnedValue>)>(
                            "CreateSession",
                            &(req, sess, "com.deskflow.Tear", "", &opts),
                        )
                        .await
                });
                match res {
                    Ok((PORTAL_RESPONSE_SUCCESS, _)) => {
                        self.has_session = true;
                        self.granted_caps = caps.bits();
                        self.enabled = false;
                        self.captured = false;
                        self.pump_for(Duration::from_millis(25));
                        if let Ok((zs, _)) = self.sync_zones_from_dbus() {
                            self.zone_set = zs;
                        }
                    }
                    Ok((code, _)) => self.fail("create_session", format!("unexpected code {code}")),
                    Err(e) => self.fail("create_session", e.to_string()),
                }
            }
            InputCaptureAction::GetZones => {
                if !self.has_session {
                    return;
                }
                match self.sync_zones_from_dbus() {
                    Ok((zs, zones)) => {
                        self.zone_set = zs;
                        if zones.is_empty() {
                            self.fail("zones_nonempty", "GetZones returned empty zones");
                        }
                    }
                    Err(e) => self.fail("get_zones", e),
                }
            }
            InputCaptureAction::CommitValidBarrier => {
                if !self.has_session {
                    return;
                }
                let zs = self.compositor.state.portal_bridge.input_capture_zone_set();
                let mut b = HashMap::new();
                b.insert("barrier_id".to_owned(), OwnedValue::from(1_u32));
                b.insert(
                    "position".to_owned(),
                    OwnedValue::try_from(Value::from((0_i32, 0_i32, 1919_i32, 0_i32)))
                        .expect("pos"),
                );
                match self.commit_barriers(vec![b], zs) {
                    Ok(failed) if failed.is_empty() => {
                        self.zone_set = zs;
                    }
                    Ok(failed) => self.fail(
                        "valid_barrier_accepted",
                        format!("valid top barrier failed: {failed:?} (zs={zs})"),
                    ),
                    Err(e) => self.fail("commit_valid_barrier", e),
                }
            }
            InputCaptureAction::CommitInvalidAndStaleBarriers => {
                if !self.has_session {
                    return;
                }
                let zs = self.compositor.state.portal_bridge.input_capture_zone_set();
                let mut b_diag = HashMap::new();
                b_diag.insert("barrier_id".to_owned(), OwnedValue::from(5_u32));
                b_diag.insert(
                    "position".to_owned(),
                    OwnedValue::try_from(Value::from((0_i32, 0_i32, 100_i32, 100_i32)))
                        .expect("pos"),
                );
                let mut b_zero = HashMap::new();
                b_zero.insert("barrier_id".to_owned(), OwnedValue::from(0_u32));
                b_zero.insert(
                    "position".to_owned(),
                    OwnedValue::try_from(Value::from((0_i32, 0_i32, 100_i32, 0_i32))).expect("pos"),
                );
                match self.commit_barriers(vec![b_diag, b_zero], zs) {
                    Ok(failed) if failed.contains(&5) && failed.contains(&0) => {}
                    Ok(failed) => self.fail(
                        "invalid_barriers_rejected",
                        format!("expected [5,0] rejected, got {failed:?}"),
                    ),
                    Err(e) => self.fail("commit_invalid", e),
                }
                let mut b_stale = HashMap::new();
                b_stale.insert("barrier_id".to_owned(), OwnedValue::from(9_u32));
                b_stale.insert(
                    "position".to_owned(),
                    OwnedValue::try_from(Value::from((0_i32, 0_i32, 100_i32, 0_i32))).expect("pos"),
                );
                match self.commit_barriers(vec![b_stale], zs.saturating_add(99)) {
                    Ok(failed) if failed == vec![9] => {}
                    Ok(failed) => self.fail(
                        "stale_zone_set_rejected",
                        format!("expected [9] rejected on stale zone_set, got {failed:?}"),
                    ),
                    Err(e) => self.fail("commit_stale", e),
                }
            }
            InputCaptureAction::Enable => {
                if !self.has_session {
                    return;
                }
                let sess = Self::session_path();
                let proxy = self.proxy.clone();
                if let Err(e) = self.rt.block_on(async move {
                    let empty: HashMap<String, OwnedValue> = HashMap::new();
                    proxy.call::<_, _, ()>("Enable", &(sess, &empty)).await
                }) {
                    self.fail("enable", e.to_string());
                    return;
                }
                self.pump_for(Duration::from_millis(15));
                if !self.locked {
                    self.enabled = true;
                }
            }
            InputCaptureAction::Disable => {
                if !self.has_session {
                    return;
                }
                let sess = Self::session_path();
                let proxy = self.proxy.clone();
                if let Err(e) = self.rt.block_on(async move {
                    let empty: HashMap<String, OwnedValue> = HashMap::new();
                    proxy.call::<_, _, ()>("Disable", &(sess, &empty)).await
                }) {
                    self.fail("disable", e.to_string());
                    return;
                }
                self.pump_for(Duration::from_millis(15));
                self.enabled = false;
                self.captured = false;
            }
            InputCaptureAction::ConnectEisReceiver => {
                if !self.has_session {
                    return;
                }
                let sess = Self::session_path();
                let proxy = self.proxy.clone();
                let fd_res = self.rt.block_on(async move {
                    let empty: HashMap<String, OwnedValue> = HashMap::new();
                    proxy
                        .call::<_, _, OwnedFd>("ConnectToEIS", &(sess, "com.deskflow.Tear", &empty))
                        .await
                });
                let fd = match fd_res {
                    Ok(fd) => fd,
                    Err(e) => {
                        self.fail("connect_eis", e.to_string());
                        return;
                    }
                };
                let std_fd: std::os::fd::OwnedFd = fd.into();
                let stream = UnixStream::from(std_fd);
                let _ = stream.set_nonblocking(true);
                let res = self.rt.block_on(async move {
                    let ctx = ei::Context::new(stream).map_err(|e| e.to_string())?;
                    let (conn, mut events) = ctx
                        .handshake_tokio("tear-ic-recv", ei::handshake::ContextType::Receiver)
                        .await
                        .map_err(|e| e.to_string())?;
                    let mut bound = false;
                    let deadline = Instant::now() + SYNC_TIMEOUT;
                    while !bound {
                        let ev = tokio::time::timeout(SYNC_TIMEOUT, next_ei_event(&mut events))
                            .await
                            .map_err(|_| "EIS SeatAdded timeout".to_owned())?
                            .ok_or_else(|| "EIS closed".to_owned())?
                            .map_err(|e| e.to_string())?;
                        if let EiEvent::SeatAdded(seat_ev) = ev {
                            seat_ev.seat.bind_capabilities(
                                DeviceCapability::Keyboard
                                    | DeviceCapability::Pointer
                                    | DeviceCapability::Button
                                    | DeviceCapability::Scroll,
                            );
                            let _ = ctx.flush();
                            bound = true;
                        }
                        if Instant::now() >= deadline {
                            return Err("EIS bind timed out".to_owned());
                        }
                    }
                    Ok::<_, String>(EisReceiver {
                        _conn: conn,
                        ctx,
                        events,
                    })
                });
                match res {
                    Ok(recv) => self.eis = Some(recv),
                    Err(e) => self.fail("eis_receiver_handshake", e),
                }
            }
            InputCaptureAction::CrossTopBarrier => {
                if !self.has_session {
                    return;
                }
                self.compositor.state.pointer_location = Point::from((500.0, 2.0));
                let _ = self.compositor.state.apply_relative_pointer_motion(
                    (0.0, -6.0).into(),
                    (0.0, -6.0).into(),
                    10,
                    10_000,
                );
                self.pump_for(Duration::from_millis(15));
                if self.locked && self.compositor.state.is_input_capture_active() {
                    self.fail("locked_crossing_blocked", "activated capture while locked");
                }
            }
            InputCaptureAction::SendPointerMotion => {
                if self.compositor.state.is_input_capture_active() {
                    let _ = self.compositor.state.apply_relative_pointer_motion(
                        (7.0, -2.0).into(),
                        (7.0, -2.0).into(),
                        20,
                        20_000,
                    );
                    self.pump_for(Duration::from_millis(10));
                }
            }
            InputCaptureAction::SendPointerButton { pressed } => {
                if self.compositor.state.is_input_capture_active() {
                    let st = if pressed {
                        ButtonState::Pressed
                    } else {
                        ButtonState::Released
                    };
                    self.compositor.state.apply_pointer_button(0x110, st, 25);
                    self.pump_for(Duration::from_millis(10));
                }
            }
            InputCaptureAction::SendKeyboardKey { pressed } => {
                if self.compositor.state.is_input_capture_active() {
                    let st = if pressed {
                        KeyState::Pressed
                    } else {
                        KeyState::Released
                    };
                    self.compositor
                        .state
                        .handle_key_event(Keycode::new(EV_A + 8), st, 30);
                    self.pump_for(Duration::from_millis(10));
                }
            }
            InputCaptureAction::Release { warp_cursor } => {
                if !self.has_session {
                    return;
                }
                let sess = Self::session_path();
                let proxy = self.proxy.clone();
                if let Err(e) = self.rt.block_on(async move {
                    let mut opts = HashMap::new();
                    if warp_cursor {
                        let pos =
                            OwnedValue::try_from(Value::from((600.0_f64, 300.0_f64))).expect("pos");
                        opts.insert("cursor_position".to_owned(), pos);
                    }
                    proxy.call::<_, _, ()>("Release", &(sess, &opts)).await
                }) {
                    self.fail("release", e.to_string());
                    return;
                }
                self.pump_for(Duration::from_millis(15));
                if self.compositor.state.is_input_capture_active() {
                    self.fail("release_deactivates", "still capturing after Release");
                }
            }
            InputCaptureAction::PressReleaseChord => {
                if self.compositor.state.is_input_capture_active() {
                    self.compositor.state.handle_key_event(
                        Keycode::new(EV_LEFTMETA + 8),
                        KeyState::Pressed,
                        40,
                    );
                    self.compositor.state.handle_key_event(
                        Keycode::new(EV_ESC + 8),
                        KeyState::Pressed,
                        41,
                    );
                    self.compositor.state.handle_key_event(
                        Keycode::new(EV_ESC + 8),
                        KeyState::Released,
                        42,
                    );
                    self.compositor.state.handle_key_event(
                        Keycode::new(EV_LEFTMETA + 8),
                        KeyState::Released,
                        43,
                    );
                    self.pump_for(Duration::from_millis(15));
                    if self.compositor.state.is_input_capture_active() {
                        self.fail("release_chord", "Super+Esc did not release input capture");
                    }
                    self.enabled = false;
                }
            }
            InputCaptureAction::PressVtSwitch => {
                if self.compositor.state.is_input_capture_active() {
                    self.compositor.state.pending_vt_switch = None;
                    self.compositor.state.handle_key_event(
                        Keycode::new(EV_LEFTCTRL + 8),
                        KeyState::Pressed,
                        50,
                    );
                    self.compositor.state.handle_key_event(
                        Keycode::new(EV_LEFTALT + 8),
                        KeyState::Pressed,
                        51,
                    );
                    self.compositor.state.handle_key_event(
                        Keycode::new(EV_F2 + 8),
                        KeyState::Pressed,
                        52,
                    );
                    if self.compositor.state.pending_vt_switch != Some(2) {
                        self.fail(
                            "vt_switch_compositor_owned",
                            "Ctrl+Alt+F2 did not request VT switch during capture",
                        );
                    }
                    self.compositor.state.handle_key_event(
                        Keycode::new(EV_F2 + 8),
                        KeyState::Released,
                        53,
                    );
                    self.compositor.state.handle_key_event(
                        Keycode::new(EV_LEFTALT + 8),
                        KeyState::Released,
                        54,
                    );
                    self.compositor.state.handle_key_event(
                        Keycode::new(EV_LEFTCTRL + 8),
                        KeyState::Released,
                        55,
                    );
                }
            }
            InputCaptureAction::HotplugSecondOutput => {
                if self.compositor.second_output_id.is_none() {
                    let id = self.compositor.state.add_output(OutputSummary {
                        name: "HDMI-A-1".to_owned(),
                        width: 1920,
                        height: 1080,
                        x: 1920,
                        y: 0,
                        scale_120: 120,
                        refresh_mhz: 60_000,
                        enabled: true,
                        ..OutputSummary::default()
                    });
                    self.compositor.second_output_id = Some(id);
                    self.pump_for(Duration::from_millis(15));
                }
            }
            InputCaptureAction::RemoveSecondOutput => {
                if let Some(id) = self.compositor.second_output_id.take() {
                    let _ = self.compositor.state.remove_output(id);
                    self.pump_for(Duration::from_millis(15));
                }
            }
            InputCaptureAction::LockSession => {
                self.locked = true;
                self.compositor.state.dispatch(Action::LockSession);
                self.pump_for(Duration::from_millis(15));
                self.enabled = false;
                self.captured = false;
            }
            InputCaptureAction::UnlockSession => {
                self.locked = false;
                self.compositor.state.dispatch(Action::SessionUnlocked);
                self.pump_for(Duration::from_millis(10));
            }
            InputCaptureAction::CloseSession => {
                if !self.has_session {
                    return;
                }
                let cli = self.client_conn.clone();
                let _ = self.rt.block_on(async move {
                    let sp = zbus::proxy::Builder::<DbusProxy<'static>>::new(&cli)
                        .destination(PORTAL_BUS_NAME)?
                        .path(Self::session_path())?
                        .interface("org.freedesktop.impl.portal.Session")?
                        .cache_properties(CacheProperties::No)
                        .build()
                        .await?;
                    sp.call::<_, _, ()>("Close", &()).await
                });
                self.has_session = false;
                self.granted_caps = 0;
                self.enabled = false;
                self.captured = false;
                self.eis = None;
                self.pump_for(Duration::from_millis(20));
            }
            InputCaptureAction::RestartCompositor => {
                let sock_path = self.compositor.socket_path.clone();
                let sock_name = sock_path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("ic-comp-1.sock")
                    .to_owned();
                let prev_connects = self.wayland.connect_count();
                let _ = std::fs::remove_file(&sock_path);
                let fresh = match LiveCompositor::spawn(&self._tmp, &sock_name) {
                    Ok(c) => c,
                    Err(e) => {
                        self.fail("restart_compositor", e);
                        return;
                    }
                };
                self.compositor = fresh;
                let deadline = Instant::now() + SYNC_TIMEOUT;
                while !(self.wayland.connect_count() > prev_connects
                    && self.wayland.is_connected()
                    && self.wayland.bridge_manager_version() >= 4)
                {
                    self.compositor.pump();
                    if Instant::now() >= deadline {
                        self.fail("reconnect_wait", "PortalWaylandClient did not reconnect");
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                self.pump_for(Duration::from_millis(20));
                self.enabled = false;
                self.captured = false;
                self.locked = false;
                if self.compositor.state.is_input_capture_active() {
                    self.fail("restart_fail_safe", "fresh compositor must start disarmed");
                }
            }
            InputCaptureAction::ProbeWrongCallerAndEisSender => {
                if !self.has_session {
                    return;
                }
                let sess = Self::session_path();
                let other = self.other_proxy.clone();
                let wrong_res = self.rt.block_on(async move {
                    let empty: HashMap<String, OwnedValue> = HashMap::new();
                    other.call::<_, _, ()>("Enable", &(sess, &empty)).await
                });
                if wrong_res.is_ok() {
                    self.fail("wrong_caller_rejected", "other bus caller enabled session");
                    return;
                }
                let sess2 = Self::session_path();
                let proxy = self.proxy.clone();
                let sender_ok = self.rt.block_on(async move {
                    let empty: HashMap<String, OwnedValue> = HashMap::new();
                    let fd: OwnedFd = proxy
                        .call("ConnectToEIS", &(sess2, "com.deskflow.Tear", &empty))
                        .await
                        .map_err(|e| e.to_string())?;
                    let std_fd: std::os::fd::OwnedFd = fd.into();
                    let stream = UnixStream::from(std_fd);
                    let _ = stream.set_nonblocking(true);
                    let ctx = ei::Context::new(stream).map_err(|e| e.to_string())?;
                    let (_conn, mut evs) = ctx
                        .handshake_tokio("bad-sender", ei::handshake::ContextType::Sender)
                        .await
                        .map_err(|e| e.to_string())?;
                    let next = tokio::time::timeout(SYNC_TIMEOUT, next_ei_event(&mut evs))
                        .await
                        .map_err(|_| "sender disconnect timeout".to_owned())?;
                    Ok::<_, String>(matches!(
                        next,
                        None | Some(Ok(EiEvent::Disconnected(_))) | Some(Err(_))
                    ))
                });
                match sender_ok {
                    Ok(true) => {}
                    Ok(false) => self.fail("eis_rejects_sender", "Sender client was not rejected"),
                    Err(e) => self.fail("eis_sender_probe", e),
                }
                self.eis = None;
            }
        }
        // Keep EIS stream drained if present to prevent backpressure.
        if let Some(eis) = self.eis.as_mut() {
            let _ = eis.ctx.flush();
            let _ = self.rt.block_on(async {
                while let Ok(Some(_)) =
                    tokio::time::timeout(Duration::from_millis(1), next_ei_event(&mut eis.events))
                        .await
                {}
                Ok::<(), ()>(())
            });
        }
        let _ = self.granted_caps;
        self.check_invariants();
    }
}

fn wait_wayland(
    compositor: &mut LiveCompositor,
    wayland: &PortalWaylandClient,
    min_version: u32,
) -> Result<(), String> {
    let deadline = Instant::now() + SYNC_TIMEOUT;
    loop {
        compositor.pump();
        if wayland.is_connected() && wayland.bridge_manager_version() >= min_version {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(format!("timed out waiting for bridge v{min_version}"));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}
