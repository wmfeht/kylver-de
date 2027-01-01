// SPDX-License-Identifier: MIT

use std::{
    collections::{HashMap, HashSet},
    io::{BufRead, BufReader},
    os::unix::net::{UnixListener, UnixStream},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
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
use reis::event::DeviceCapability;
use serde::{Deserialize, Serialize};
use smithay::{
    backend::input::{Axis, AxisSource, ButtonState, KeyState, Keycode},
    reexports::wayland_server::Display,
    utils::Point,
};
use std::{future::poll_fn, pin::Pin};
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

async fn next_signal(stream: &mut zbus::proxy::SignalStream<'static>) -> Option<zbus::Message> {
    poll_fn(|cx| Pin::new(&mut *stream).poll_next(cx)).await
}

use super::{
    actions::{BarrierKind, CAP_KEYBOARD, CAP_POINTER, InputCaptureAction},
    probes::{
        EisReceiver, RawImeGrabClient, SYNC_TIMEOUT, TrustedShellObserver, ZoneList,
        check_sandbox_hides_bridge_global, connect_eis_receiver, drain_eis_events, make_barrier,
        probe_bridge_limits_barriers_and_order, run_negative_dbus_and_sender_probes,
    },
};

const EV_ESC: u32 = 1;
const EV_A: u32 = 30;
const EV_LEFTCTRL: u32 = 29;
const EV_LEFTSHIFT: u32 = 42;
const EV_LEFTALT: u32 = 56;
const EV_F2: u32 = 60;
const EV_LEFTMETA: u32 = 125;
const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const SESSION_PATH: &str = "/org/freedesktop/portal/desktop/session/tear/ic1";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortalInputCaptureSnap {
    pub has_session: bool,
    pub enabled: bool,
    pub captured: bool,
    pub locked: bool,
    pub second_output: bool,
    pub resized_primary: bool,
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

struct CountingApprovePicker {
    calls: Arc<AtomicUsize>,
}

impl PortalPickerTransport for CountingApprovePicker {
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
        self.calls.fetch_add(1, Ordering::SeqCst);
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
    shell_osd: TrustedShellObserver,
    socket_path: PathBuf,
    second_output_id: Option<OutputId>,
    second_output_x: i32,
    resized_primary: bool,
}

impl LiveCompositor {
    fn spawn(tmp: &TempDir, socket_name: &str) -> Result<Self, String> {
        let socket_path = tmp.path().join(socket_name);
        let _ = std::fs::remove_file(&socket_path);
        let listener = UnixListener::bind(&socket_path).map_err(|e| format!("bind socket: {e}"))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("nonblocking: {e}"))?;
        let mut display: Display<KylverState> =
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
        state.configure_primary_output(OutputSummary {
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
        let shell_osd = TrustedShellObserver::connect(&mut display)?;
        let mut comp = Self {
            display,
            state,
            _client,
            _listener: listener,
            shell_osd,
            socket_path,
            second_output_id: None,
            second_output_x: 0,
            resized_primary: false,
        };
        for _ in 0..4 {
            comp.pump();
            let _ = comp.shell_osd.drain_osd();
        }
        Ok(comp)
    }

    fn pump(&mut self) {
        while let Ok((stream, _)) = self._listener.accept() {
            let _ = self
                .display
                .handle()
                .insert_client(stream, Arc::new(ClientState::trusted_portal()));
        }
        let _ = self.display.dispatch_clients(&mut self.state);
        let _ = self.display.flush_clients();
    }

    fn primary_dims(&self) -> (i32, i32) {
        if self.resized_primary {
            (1600, 900)
        } else {
            (1920, 1080)
        }
    }

    fn expected_zones(&self) -> ZoneList {
        let (pw, ph) = self.primary_dims();
        let mut list = vec![(pw as u32, ph as u32, 0, 0)];
        if self.second_output_id.is_some() {
            list.push((1920, 720, self.second_output_x, 0));
        }
        list
    }
}

type ActivatedSignal = (u32, Option<u32>, Option<(f64, f64)>);

#[derive(Default)]
struct SignalCounts {
    activated: Vec<ActivatedSignal>,
    deactivated: Vec<u32>,
    disabled: usize,
    zones_changed: Vec<u32>,
}

type SignalStreams = (
    zbus::proxy::SignalStream<'static>,
    zbus::proxy::SignalStream<'static>,
    zbus::proxy::SignalStream<'static>,
    zbus::proxy::SignalStream<'static>,
);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct DummyAxisDevice;
impl smithay::backend::input::Device for DummyAxisDevice {
    fn id(&self) -> String {
        "tear-axis".to_owned()
    }
    fn name(&self) -> String {
        "tear-axis".to_owned()
    }
    fn has_capability(&self, cap: smithay::backend::input::DeviceCapability) -> bool {
        cap == smithay::backend::input::DeviceCapability::Pointer
    }
    fn usb_id(&self) -> Option<(u32, u32)> {
        None
    }
    fn syspath(&self) -> Option<PathBuf> {
        None
    }
}

struct DummyAxisEvent;
impl smithay::backend::input::Event<DummyInputBackend> for DummyAxisEvent {
    fn time(&self) -> u64 {
        22_000
    }
    fn device(&self) -> DummyAxisDevice {
        DummyAxisDevice
    }
}
impl smithay::backend::input::PointerAxisEvent<DummyInputBackend> for DummyAxisEvent {
    fn amount(&self, _axis: Axis) -> Option<f64> {
        None
    }
    fn amount_v120(&self, axis: Axis) -> Option<f64> {
        match axis {
            Axis::Vertical => Some(120.0),
            Axis::Horizontal => None,
        }
    }
    fn source(&self) -> AxisSource {
        AxisSource::Wheel
    }
    fn relative_direction(&self, _axis: Axis) -> smithay::backend::input::AxisRelativeDirection {
        smithay::backend::input::AxisRelativeDirection::Identical
    }
}

struct DummyInputBackend;
impl smithay::backend::input::InputBackend for DummyInputBackend {
    type Device = DummyAxisDevice;
    type KeyboardKeyEvent = smithay::backend::input::UnusedEvent;
    type PointerAxisEvent = DummyAxisEvent;
    type PointerButtonEvent = smithay::backend::input::UnusedEvent;
    type PointerMotionEvent = smithay::backend::input::UnusedEvent;
    type PointerMotionAbsoluteEvent = smithay::backend::input::UnusedEvent;
    type GestureSwipeBeginEvent = smithay::backend::input::UnusedEvent;
    type GestureSwipeUpdateEvent = smithay::backend::input::UnusedEvent;
    type GestureSwipeEndEvent = smithay::backend::input::UnusedEvent;
    type GesturePinchBeginEvent = smithay::backend::input::UnusedEvent;
    type GesturePinchUpdateEvent = smithay::backend::input::UnusedEvent;
    type GesturePinchEndEvent = smithay::backend::input::UnusedEvent;
    type GestureHoldBeginEvent = smithay::backend::input::UnusedEvent;
    type GestureHoldEndEvent = smithay::backend::input::UnusedEvent;
    type TouchDownEvent = smithay::backend::input::UnusedEvent;
    type TouchUpEvent = smithay::backend::input::UnusedEvent;
    type TouchMotionEvent = smithay::backend::input::UnusedEvent;
    type TouchCancelEvent = smithay::backend::input::UnusedEvent;
    type TouchFrameEvent = smithay::backend::input::UnusedEvent;
    type TabletToolAxisEvent = smithay::backend::input::UnusedEvent;
    type TabletToolProximityEvent = smithay::backend::input::UnusedEvent;
    type TabletToolTipEvent = smithay::backend::input::UnusedEvent;
    type TabletToolButtonEvent = smithay::backend::input::UnusedEvent;
    type SwitchToggleEvent = smithay::backend::input::UnusedEvent;
    type SpecialEvent = smithay::backend::input::UnusedEvent;
}

fn expected_eis_caps(caps: u32) -> reis::enumflags2::BitFlags<DeviceCapability> {
    let mut out = reis::enumflags2::BitFlags::empty();
    if (caps & CAP_KEYBOARD) != 0 {
        out |= DeviceCapability::Keyboard;
    }
    if (caps & CAP_POINTER) != 0 {
        out |= DeviceCapability::Pointer | DeviceCapability::Button | DeviceCapability::Scroll;
    }
    out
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
    signals: Option<SignalStreams>,
    sig_counts: SignalCounts,
    picker_calls: Arc<AtomicUsize>,
    wayland: Arc<PortalWaylandClient>,
    sessions_registry: SessionRegistry,
    compositor: LiveCompositor,
    _backend: InputCaptureBackend,
    has_session: bool,
    granted_caps: u32,
    restore_token: Option<String>,
    zone_set: u32,
    prev_zone_set: u32,
    armed_barrier: Option<(u32, BarrierKind)>,
    barriers_zone_set: u32,
    enabled: bool,
    captured: bool,
    active_activation_id: Option<u32>,
    held_captured_keys: HashSet<u32>,
    held_captured_buttons: HashSet<u32>,
    locked: bool,
    eis: Option<EisReceiver>,
    req_seq: u64,
    hardening_probed: bool,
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
        let picker_calls = Arc::new(AtomicUsize::new(0));
        let picker_calls_bg = Arc::clone(&picker_calls);

        let (
            service_conn,
            client_conn,
            other_conn,
            proxy,
            other_proxy,
            signals,
            sessions_registry,
            backend,
        ) = rt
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
                let sess_bg = sess.clone();
                let store = RestoreTokenStore::load_from_path(
                    tmp.path().join("ic-tokens.json"),
                    current_unix_ms(),
                );
                let backend = InputCaptureBackend::with_components(
                    reqs,
                    sess,
                    store,
                    Arc::new(CountingApprovePicker {
                        calls: picker_calls_bg,
                    }),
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
                let sig_act = proxy.receive_signal("Activated").await?;
                let sig_deact = proxy.receive_signal("Deactivated").await?;
                let sig_dis = proxy.receive_signal("Disabled").await?;
                let sig_zones = proxy.receive_signal("ZonesChanged").await?;
                let ver: u32 = proxy.get_property("version").await?;
                let caps: u32 = proxy.get_property("SupportedCapabilities").await?;
                if ver != INPUT_CAPTURE_VERSION || caps != SUPPORTED_CAPABILITIES {
                    return Err(zbus::Error::Failure(format!(
                        "unexpected props version={ver} caps={caps}"
                    )));
                }
                Ok::<_, zbus::Error>((
                    svc,
                    cli,
                    oth,
                    proxy,
                    other_proxy,
                    (sig_act, sig_deact, sig_dis, sig_zones),
                    sess_bg,
                    backend,
                ))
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
            signals: Some(signals),
            sig_counts: SignalCounts::default(),
            picker_calls,
            wayland,
            sessions_registry,
            compositor,
            _backend: backend,
            has_session: false,
            granted_caps: 0,
            restore_token: None,
            zone_set: 0,
            prev_zone_set: 0,
            armed_barrier: None,
            barriers_zone_set: 0,
            enabled: false,
            captured: false,
            active_activation_id: None,
            held_captured_keys: HashSet::new(),
            held_captured_buttons: HashSet::new(),
            locked: false,
            eis: None,
            req_seq: 1,
            hardening_probed: false,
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
            resized_primary: self.compositor.resized_primary,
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
        self.drain_signals(8);
    }

    fn drain_signals(&mut self, wait_ms: u64) {
        let Some((sig_act, sig_deact, sig_dis, sig_zones)) = self.signals.as_mut() else {
            return;
        };
        let counts = &mut self.sig_counts;
        self.rt.block_on(async {
            let deadline = Instant::now() + Duration::from_millis(wait_ms);
            loop {
                let rem = deadline.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    break;
                }
                tokio::select! {
                    msg = next_signal(sig_act) => {
                        if let Some(m) = msg
                            && let Ok((_, opts)) = m.body().deserialize::<(OwnedObjectPath, HashMap<String, OwnedValue>)>()
                        {
                            let aid = opts.get("activation_id").and_then(|v| u32::try_from(v).ok()).unwrap_or(0);
                            let bid = opts.get("barrier_id").and_then(|v| u32::try_from(v).ok());
                            let pos = opts.get("cursor_position").and_then(|v| <(f64, f64)>::try_from(v.clone()).ok());
                            counts.activated.push((aid, bid, pos));
                        }
                    }
                    msg = next_signal(sig_deact) => {
                        if let Some(m) = msg
                            && let Ok((_, opts)) = m.body().deserialize::<(OwnedObjectPath, HashMap<String, OwnedValue>)>()
                        {
                            let aid = opts.get("activation_id").and_then(|v| u32::try_from(v).ok()).unwrap_or(0);
                            counts.deactivated.push(aid);
                        }
                    }
                    msg = next_signal(sig_dis) => {
                        if msg.is_some() {
                            counts.disabled += 1;
                        }
                    }
                    msg = next_signal(sig_zones) => {
                        if let Some(m) = msg
                            && let Ok((_, opts)) = m.body().deserialize::<(OwnedObjectPath, HashMap<String, OwnedValue>)>()
                        {
                            let zs = opts.get("zone_set").and_then(|v| u32::try_from(v).ok()).unwrap_or(0);
                            counts.zones_changed.push(zs);
                        }
                    }
                    () = tokio::time::sleep(rem) => break,
                }
            }
        });
    }

    fn sync_zones_from_dbus(&mut self) -> Result<(u32, ZoneList), String> {
        let req = self.next_req();
        let sess = Self::session_path();
        let proxy = self.proxy.clone();
        self.compositor.pump();
        let handle = self.rt.spawn(async move {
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
            let zones: ZoneList = res
                .get("zones")
                .ok_or_else(|| "missing zones".to_owned())?
                .clone()
                .try_into()
                .map_err(|_| "bad zones".to_owned())?;
            Ok((zs, zones))
        });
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

    fn assert_held_inputs_released_on_eis(&mut self, ctx: &str) {
        let held_keys: Vec<u32> = self.held_captured_keys.drain().collect();
        let held_btns: Vec<u32> = self.held_captured_buttons.drain().collect();
        let mut failures = Vec::new();
        if let Some(eis) = self.eis.as_mut() {
            drain_eis_events(eis, &self.rt, 25);
            for k in held_keys {
                if !eis.log.keys.contains(&(k, false)) {
                    failures.push((
                        "stuck_key_on_release",
                        format!("{ctx}: missing EIS key release for {k}"),
                    ));
                }
            }
            for b in held_btns {
                if !eis.log.buttons.contains(&(b, false)) {
                    failures.push((
                        "stuck_button_on_release",
                        format!("{ctx}: missing EIS button release for {b}"),
                    ));
                }
            }
        }
        for (name, msg) in failures {
            self.fail(name, msg);
        }
    }

    fn clear_eis_logs(&mut self) {
        if let Some(eis) = self.eis.as_mut() {
            eis.log.motions.clear();
            eis.log.buttons.clear();
            eis.log.keys.clear();
            eis.log.scrolls.clear();
            eis.log.scrolls_discrete.clear();
            eis.log.modifiers.clear();
        }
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

    fn handle_topology_change(&mut self, prev_zs: u32, label: &str) {
        self.sig_counts.zones_changed.clear();
        self.pump_for(Duration::from_millis(30));
        let cur_zs = self.compositor.state.portal_bridge.input_capture_zone_set();
        if cur_zs == prev_zs {
            self.fail(
                "zone_set_advances",
                format!("{label}: zone_set did not advance from {prev_zs}"),
            );
            return;
        }
        self.prev_zone_set = prev_zs;
        self.zone_set = cur_zs;
        if self.has_session {
            if !self.sig_counts.zones_changed.contains(&cur_zs) {
                self.fail(
                    "zones_changed_signal",
                    format!(
                        "{label}: missing ZonesChanged({cur_zs}) signal, got {:?}",
                        self.sig_counts.zones_changed
                    ),
                );
                return;
            }
            match self.sync_zones_from_dbus() {
                Ok((zs, zones)) => {
                    let expected = self.compositor.expected_zones();
                    let mut got_sorted = zones;
                    got_sorted.sort();
                    let mut exp_sorted = expected;
                    exp_sorted.sort();
                    if zs != cur_zs || got_sorted != exp_sorted {
                        self.fail(
                            "zones_match_outputs",
                            format!("{label}: expected zs={cur_zs} {exp_sorted:?}, got zs={zs} {got_sorted:?}"),
                        );
                    }
                }
                Err(e) => self.fail("get_zones_after_topology", e),
            }
        }
    }

    fn barrier_spec_for(&self, kind: BarrierKind) -> Option<(u32, (i32, i32, i32, i32))> {
        let (pw, ph) = self.compositor.primary_dims();
        let has_second = self.compositor.second_output_id.is_some();
        let adjacent_second = has_second && self.compositor.second_output_x == pw;
        match kind {
            BarrierKind::TopInclusive => Some((1, (0, 0, pw - 1, 0))),
            BarrierKind::RightHalfOpen if !adjacent_second => Some((2, (pw, 0, pw, ph))),
            BarrierKind::BottomHalfOpen => Some((3, (0, ph, pw, ph))),
            BarrierKind::LeftInclusive => Some((4, (0, 0, 0, ph - 1))),
            BarrierKind::SeamAdjacentRight if adjacent_second => Some((5, (pw, 720, pw, ph - 1))),
            _ => None,
        }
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
                    Ok((PORTAL_RESPONSE_SUCCESS, out)) => {
                        self.has_session = true;
                        self.granted_caps = caps.bits();
                        self.restore_token = out
                            .get("restore_token")
                            .and_then(|v| <&str>::try_from(v).ok())
                            .map(str::to_owned);
                        self.armed_barrier = None;
                        self.barriers_zone_set = 0;
                        self.enabled = false;
                        self.captured = false;
                        self.active_activation_id = None;
                        self.held_captured_keys.clear();
                        self.held_captured_buttons.clear();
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
                        let mut got = zones;
                        let mut exp = self.compositor.expected_zones();
                        got.sort();
                        exp.sort();
                        if got != exp {
                            self.fail(
                                "zones_match_outputs",
                                format!("GetZones expected {exp:?}, got {got:?}"),
                            );
                        }
                    }
                    Err(e) => self.fail("get_zones", e),
                }
            }
            InputCaptureAction::CommitValidBarrier { kind } => {
                if !self.has_session {
                    return;
                }
                let Some((bid, pos)) = self.barrier_spec_for(kind) else {
                    return;
                };
                let zs = self.compositor.state.portal_bridge.input_capture_zone_set();
                match self.commit_barriers(vec![make_barrier(bid, pos)], zs) {
                    Ok(failed) if failed.is_empty() => {
                        self.zone_set = zs;
                        self.barriers_zone_set = zs;
                        self.armed_barrier = Some((bid, kind));
                    }
                    Ok(failed) => self.fail(
                        "valid_barrier_accepted",
                        format!("valid barrier {kind:?} (id={bid}, {pos:?}) failed: {failed:?}"),
                    ),
                    Err(e) => self.fail("commit_valid_barrier", e),
                }
            }
            InputCaptureAction::CommitInvalidAndStaleBarriers => {
                if !self.has_session {
                    return;
                }
                let zs = self.compositor.state.portal_bridge.input_capture_zone_set();
                let (pw, ph) = self.compositor.primary_dims();
                let mut batch = vec![
                    make_barrier(0, (0, 0, 100, 0)),
                    make_barrier(1, (0, 0, 100, 0)),
                    make_barrier(1, (100, 0, 200, 0)),
                    make_barrier(5, (0, 0, 100, 100)),
                    make_barrier(6, (100, 0, 100, 0)),
                    make_barrier(7, (0, ph / 2, pw / 2, ph / 2)),
                ];
                let mut expected_fail = vec![0_u32, 1, 5, 6, 7];
                if self.compositor.second_output_id.is_some()
                    && self.compositor.second_output_x == pw
                {
                    batch.push(make_barrier(8, (0, 0, pw + 1919, 0)));
                    batch.push(make_barrier(9, (pw - 1, 0, pw - 1, 719)));
                    expected_fail.extend([8, 9]);
                }
                match self.commit_barriers(batch, zs) {
                    Ok(failed) => {
                        for id in expected_fail {
                            if !failed.contains(&id) {
                                self.fail(
                                    "invalid_barriers_rejected",
                                    format!("expected barrier {id} failed, got {failed:?}"),
                                );
                                return;
                            }
                        }
                    }
                    Err(e) => {
                        self.fail("commit_invalid", e);
                        return;
                    }
                }
                let stale_zs = if self.prev_zone_set != 0 && self.prev_zone_set != zs {
                    self.prev_zone_set
                } else {
                    zs.saturating_add(99)
                };
                match self.commit_barriers(vec![make_barrier(12, (0, 0, 100, 0))], stale_zs) {
                    Ok(failed) if failed == vec![12] => {}
                    Ok(failed) => {
                        self.fail(
                            "stale_zone_set_rejected",
                            format!(
                                "expected [12] rejected for stale_zs={stale_zs}, got {failed:?}"
                            ),
                        );
                        return;
                    }
                    Err(e) => {
                        self.fail("commit_stale", e);
                        return;
                    }
                }
                let over_limit: Vec<_> = (1..=65_u32)
                    .map(|i| make_barrier(i, (0, 0, 10, 0)))
                    .collect();
                match self.commit_barriers(over_limit, zs) {
                    Ok(failed) if failed.contains(&65) => {}
                    Ok(failed) => {
                        self.fail(
                            "barrier_limit_reports_overflow",
                            format!("barrier 65 past MAX_BARRIERS was silently dropped (failed={failed:?})"),
                        );
                        return;
                    }
                    Err(e) => {
                        self.fail("commit_overflow", e);
                        return;
                    }
                }
                self.armed_barrier = None;
                self.barriers_zone_set = 0;
            }
            InputCaptureAction::Enable => {
                if !self.has_session {
                    return;
                }
                self.sig_counts.disabled = 0;
                let sess = Self::session_path();
                let proxy = self.proxy.clone();
                if let Err(e) = self.rt.block_on(async move {
                    let empty: HashMap<String, OwnedValue> = HashMap::new();
                    proxy.call::<_, _, ()>("Enable", &(sess, &empty)).await
                }) {
                    self.fail("enable", e.to_string());
                    return;
                }
                self.pump_for(Duration::from_millis(20));
                if self.locked {
                    if self.sig_counts.disabled == 0 {
                        self.fail(
                            "locked_enable_disabled_signal",
                            "Enable while locked did not emit Disabled",
                        );
                    }
                } else {
                    self.enabled = true;
                }
            }
            InputCaptureAction::Disable => {
                if !self.has_session {
                    return;
                }
                self.clear_eis_logs();
                let sess = Self::session_path();
                let proxy = self.proxy.clone();
                if let Err(e) = self.rt.block_on(async move {
                    let empty: HashMap<String, OwnedValue> = HashMap::new();
                    proxy.call::<_, _, ()>("Disable", &(sess, &empty)).await
                }) {
                    self.fail("disable", e.to_string());
                    return;
                }
                self.pump_for(Duration::from_millis(20));
                self.assert_held_inputs_released_on_eis("Disable");
                self.enabled = false;
                self.captured = false;
                self.active_activation_id = None;
            }
            InputCaptureAction::ConnectEisReceiver => {
                if !self.has_session {
                    return;
                }
                let mut old_eis = self.eis.take();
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
                if let Some(prev) = old_eis.as_mut() {
                    drain_eis_events(prev, &self.rt, 30);
                    if !prev.log.disconnected {
                        self.fail(
                            "eis_replacement_disconnects_old",
                            "previous EIS receiver was not disconnected on ConnectToEIS replacement",
                        );
                        return;
                    }
                }
                let stream = UnixStream::from(std::os::fd::OwnedFd::from(fd));
                let _ = stream.set_nonblocking(true);
                let exp_caps = expected_eis_caps(self.granted_caps);
                match self.rt.block_on(connect_eis_receiver(stream, exp_caps)) {
                    Ok(recv) => self.eis = Some(recv),
                    Err(e) => self.fail("eis_receiver_handshake", e),
                }
            }
            InputCaptureAction::CrossBarrier { subpixel_right } => {
                if !self.has_session {
                    return;
                }
                let (pw, _ph) = self.compositor.primary_dims();
                let was_active = self.compositor.state.is_input_capture_active();
                let cur_zs = self.compositor.state.portal_bridge.input_capture_zone_set();
                let can_activate = !was_active
                    && self.enabled
                    && !self.locked
                    && self.barriers_zone_set == cur_zs
                    && self.armed_barrier.is_some();
                let expected_barrier = self.armed_barrier;
                self.sig_counts.activated.clear();
                let _ = self.compositor.shell_osd.drain_osd();

                if subpixel_right {
                    if !matches!(expected_barrier, Some((_, BarrierKind::RightHalfOpen))) {
                        return;
                    }
                    self.compositor.state.pointer_location =
                        Point::from((f64::from(pw - 1), 300.0));
                    let _ = self.compositor.state.apply_relative_pointer_motion(
                        (0.5, 0.0).into(),
                        (0.5, 0.0).into(),
                        10,
                        10_000,
                    );
                } else {
                    if !matches!(expected_barrier, Some((_, BarrierKind::TopInclusive))) {
                        return;
                    }
                    self.compositor.state.pointer_location = Point::from((500.0, 2.0));
                    let _ = self.compositor.state.apply_relative_pointer_motion(
                        (0.0, -6.0).into(),
                        (0.0, -6.0).into(),
                        10,
                        10_000,
                    );
                }
                self.pump_for(Duration::from_millis(25));
                let now_active = self.compositor.state.is_input_capture_active();
                if self.locked && now_active {
                    self.fail("locked_crossing_blocked", "activated capture while locked");
                } else if !self.enabled && !was_active && now_active {
                    self.fail(
                        "disabled_crossing_blocked",
                        "activated capture while disabled",
                    );
                } else if self.barriers_zone_set != cur_zs && !was_active && now_active {
                    self.fail(
                        "stale_barrier_blocked",
                        "activated with stale zone_set barriers",
                    );
                } else if can_activate && !now_active {
                    self.fail(
                        "barrier_cross_activates",
                        format!(
                            "crossing {expected_barrier:?} (subpixel_right={subpixel_right}) failed to activate"
                        ),
                    );
                } else if can_activate && now_active {
                    let Some((aid, bid, pos)) = self.sig_counts.activated.first().copied() else {
                        self.fail("activated_signal", "missing Activated D-Bus signal");
                        return;
                    };
                    if aid == 0 || bid != expected_barrier.map(|(id, _)| id) || pos.is_none() {
                        self.fail(
                            "activated_signal_fields",
                            format!("bad Activated payload aid={aid} bid={bid:?} pos={pos:?}"),
                        );
                        return;
                    }
                    let osd = self.compositor.shell_osd.drain_osd();
                    if !osd.iter().any(|s| s.contains("Input captured")) {
                        self.fail("osd_capture_active", format!("missing active OSD: {osd:?}"));
                        return;
                    }
                    self.active_activation_id = Some(aid);
                }
            }
            InputCaptureAction::SendPointerMotion => {
                if !self.compositor.state.is_input_capture_active() {
                    return;
                }
                self.clear_eis_logs();
                let before = self.compositor.state.pointer_location;
                let _ = self.compositor.state.apply_relative_pointer_motion(
                    (7.0, -2.0).into(),
                    (7.0, -2.0).into(),
                    20,
                    20_000,
                );
                self.pump_for(Duration::from_millis(15));
                let has_ptr = (self.granted_caps & CAP_POINTER) != 0;
                if !has_ptr {
                    let after = self.compositor.state.pointer_location;
                    if after == before {
                        self.fail(
                            "kbd_only_keeps_local_pointer",
                            "keyboard-only capture blocked local pointer motion",
                        );
                        return;
                    }
                }
                if let Some(eis) = self.eis.as_mut() {
                    drain_eis_events(eis, &self.rt, 20);
                    let saw = eis
                        .log
                        .motions
                        .iter()
                        .any(|(dx, dy)| (*dx - 7.0).abs() < 0.1 && (*dy + 2.0).abs() < 0.1);
                    if has_ptr && !saw {
                        self.fail("eis_receives_motion", "missing EIS PointerMotion");
                    } else if !has_ptr && !eis.log.motions.is_empty() {
                        self.fail(
                            "cap_gating_no_motion",
                            "keyboard-only session received EIS motion",
                        );
                    }
                }
            }
            InputCaptureAction::SendPointerButton { pressed } => {
                if !self.compositor.state.is_input_capture_active() {
                    return;
                }
                self.clear_eis_logs();
                let st = if pressed {
                    ButtonState::Pressed
                } else {
                    ButtonState::Released
                };
                self.compositor.state.apply_pointer_button(BTN_LEFT, st, 25);
                self.pump_for(Duration::from_millis(15));
                let has_ptr = (self.granted_caps & CAP_POINTER) != 0;
                if has_ptr {
                    if pressed {
                        self.held_captured_buttons.insert(BTN_LEFT);
                    } else {
                        self.held_captured_buttons.remove(&BTN_LEFT);
                    }
                }
                if let Some(eis) = self.eis.as_mut() {
                    drain_eis_events(eis, &self.rt, 20);
                    let saw = eis.log.buttons.contains(&(BTN_LEFT, pressed));
                    if has_ptr && !saw {
                        self.fail("eis_receives_button", "missing EIS button event");
                    } else if !has_ptr && !eis.log.buttons.is_empty() {
                        self.fail(
                            "cap_gating_no_button",
                            "keyboard-only session received EIS button",
                        );
                    }
                }
            }
            InputCaptureAction::SendPointerScroll => {
                if !self.compositor.state.is_input_capture_active() {
                    return;
                }
                self.clear_eis_logs();
                self.compositor
                    .state
                    .handle_input_event_with_device_context::<DummyInputBackend>(
                        smithay::backend::input::InputEvent::PointerAxis {
                            event: DummyAxisEvent,
                        },
                        None,
                    );
                self.pump_for(Duration::from_millis(15));
                let has_ptr = (self.granted_caps & CAP_POINTER) != 0;
                if let Some(eis) = self.eis.as_mut() {
                    drain_eis_events(eis, &self.rt, 20);
                    let saw = !eis.log.scrolls_discrete.is_empty() || !eis.log.scrolls.is_empty();
                    if has_ptr && !saw {
                        self.fail("eis_receives_scroll", "missing EIS scroll event");
                    } else if !has_ptr && saw {
                        self.fail(
                            "cap_gating_no_scroll",
                            "keyboard-only session received EIS scroll",
                        );
                    }
                }
            }
            InputCaptureAction::SendKeyboardKey { pressed } => {
                if !self.compositor.state.is_input_capture_active() {
                    return;
                }
                self.clear_eis_logs();
                let st = if pressed {
                    KeyState::Pressed
                } else {
                    KeyState::Released
                };
                self.compositor
                    .state
                    .handle_key_event(Keycode::new(EV_A + 8), st, 30);
                self.pump_for(Duration::from_millis(15));
                let has_kbd = (self.granted_caps & CAP_KEYBOARD) != 0;
                if has_kbd {
                    if pressed {
                        self.held_captured_keys.insert(EV_A);
                    } else {
                        self.held_captured_keys.remove(&EV_A);
                    }
                }
                if let Some(eis) = self.eis.as_mut() {
                    drain_eis_events(eis, &self.rt, 20);
                    let saw = eis.log.keys.contains(&(EV_A, pressed));
                    if has_kbd && !saw {
                        self.fail("eis_receives_key", "missing EIS KeyboardKey");
                    } else if !has_kbd && !eis.log.keys.is_empty() {
                        self.fail("cap_gating_no_key", "pointer-only session received EIS key");
                    }
                }
            }
            InputCaptureAction::SendShiftModifier => {
                if !self.compositor.state.is_input_capture_active()
                    || (self.granted_caps & CAP_KEYBOARD) == 0
                {
                    return;
                }
                self.clear_eis_logs();
                self.compositor.state.handle_key_event(
                    Keycode::new(EV_LEFTSHIFT + 8),
                    KeyState::Pressed,
                    32,
                );
                self.compositor.state.handle_key_event(
                    Keycode::new(EV_LEFTSHIFT + 8),
                    KeyState::Released,
                    33,
                );
                self.pump_for(Duration::from_millis(15));
                if let Some(eis) = self.eis.as_mut() {
                    drain_eis_events(eis, &self.rt, 20);
                    let saw_depressed_shift =
                        eis.log.modifiers.iter().any(|(dep, locked, latched, _)| {
                            *dep == 1 && *locked == 0 && *latched == 0
                        });
                    let mod_err = (!saw_depressed_shift).then(|| {
                        format!(
                            "expected (depressed=1, locked=0, latched=0) on Shift, got {:?}",
                            eis.log.modifiers
                        )
                    });
                    if let Some(msg) = mod_err {
                        self.fail("eis_modifiers_ordering", msg);
                    }
                }
            }
            InputCaptureAction::ProbePreCaptureButtonRelease => {
                if !self.has_session || self.locked || (self.granted_caps & CAP_POINTER) == 0 {
                    return;
                }
                if self.compositor.state.is_input_capture_active() {
                    if self.held_captured_buttons.contains(&BTN_RIGHT) {
                        return;
                    }
                    self.clear_eis_logs();
                    self.compositor.state.apply_pointer_button(
                        BTN_RIGHT,
                        ButtonState::Released,
                        36,
                    );
                    self.pump_for(Duration::from_millis(15));
                    let mut stolen = false;
                    if let Some(eis) = self.eis.as_mut() {
                        drain_eis_events(eis, &self.rt, 20);
                        stolen = eis.log.buttons.iter().any(|(b, _)| *b == BTN_RIGHT);
                    }
                    if stolen {
                        self.fail(
                            "pre_capture_button_not_stolen",
                            "uncaptured button release was wrongly forwarded to EIS",
                        );
                    }
                    return;
                }
                if !self.enabled
                    || !matches!(self.armed_barrier, Some((_, BarrierKind::TopInclusive)))
                    || self.barriers_zone_set
                        != self.compositor.state.portal_bridge.input_capture_zone_set()
                {
                    return;
                }
                self.compositor
                    .state
                    .apply_pointer_button(BTN_RIGHT, ButtonState::Pressed, 34);
                self.compositor.state.pointer_location = Point::from((500.0, 2.0));
                let _ = self.compositor.state.apply_relative_pointer_motion(
                    (0.0, -6.0).into(),
                    (0.0, -6.0).into(),
                    35,
                    35_000,
                );
                self.pump_for(Duration::from_millis(15));
                let blocked = !self.compositor.state.is_input_capture_active();
                self.compositor
                    .state
                    .apply_pointer_button(BTN_RIGHT, ButtonState::Released, 36);
                if !blocked {
                    self.fail(
                        "drag_blocks_activation",
                        "pointer button drag must block barrier activation",
                    );
                }
            }
            InputCaptureAction::Release {
                warp_cursor,
                stale_activation_id,
            } => {
                if !self.has_session {
                    return;
                }
                if stale_activation_id {
                    if !self.compositor.state.is_input_capture_active() {
                        return;
                    }
                    let sess = Self::session_path();
                    let proxy = self.proxy.clone();
                    let _ = self.rt.block_on(async move {
                        let mut opts = HashMap::new();
                        opts.insert("activation_id".to_owned(), OwnedValue::from(999_999_u32));
                        proxy.call::<_, _, ()>("Release", &(sess, &opts)).await
                    });
                    self.pump_for(Duration::from_millis(15));
                    if !self.compositor.state.is_input_capture_active() {
                        self.fail(
                            "stale_activation_id_ignored",
                            "Release with wrong activation_id deactivated capture",
                        );
                    }
                    return;
                }
                let was_active = self.compositor.state.is_input_capture_active();
                let prev_aid = self.active_activation_id;
                self.sig_counts.deactivated.clear();
                self.clear_eis_logs();
                let sess = Self::session_path();
                let proxy = self.proxy.clone();
                if let Err(e) = self.rt.block_on(async move {
                    let mut opts = HashMap::new();
                    if let Some(aid) = prev_aid {
                        opts.insert("activation_id".to_owned(), OwnedValue::from(aid));
                    }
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
                self.pump_for(Duration::from_millis(20));
                if self.compositor.state.is_input_capture_active() {
                    self.fail("release_deactivates", "still capturing after Release");
                    return;
                }
                if was_active {
                    self.assert_held_inputs_released_on_eis("Release");
                    if warp_cursor
                        && self.compositor.state.pointer_location != Point::from((600.0, 300.0))
                    {
                        self.fail(
                            "release_warps_cursor",
                            format!(
                                "expected warp to (600,300), got {:?}",
                                self.compositor.state.pointer_location
                            ),
                        );
                        return;
                    }
                    if let Some(aid) = prev_aid
                        && !self.sig_counts.deactivated.contains(&aid)
                    {
                        self.fail(
                            "deactivated_signal",
                            format!(
                                "expected Deactivated({aid}), got {:?}",
                                self.sig_counts.deactivated
                            ),
                        );
                        return;
                    }
                }
                self.active_activation_id = None;
            }
            InputCaptureAction::PressReleaseChord => {
                if !self.compositor.state.is_input_capture_active() {
                    return;
                }
                self.sig_counts.disabled = 0;
                self.sig_counts.deactivated.clear();
                self.clear_eis_logs();
                let _ = self.compositor.shell_osd.drain_osd();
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
                self.pump_for(Duration::from_millis(25));
                if self.compositor.state.is_input_capture_active() {
                    self.fail("release_chord", "Super+Esc did not release input capture");
                    return;
                }
                self.assert_held_inputs_released_on_eis("PressReleaseChord");
                if self.sig_counts.disabled != 1 {
                    self.fail(
                        "release_chord_disabled_once",
                        format!(
                            "expected 1 Disabled signal, got {}",
                            self.sig_counts.disabled
                        ),
                    );
                    return;
                }
                let osd = self.compositor.shell_osd.drain_osd();
                if !osd.iter().any(|s| s.contains("Input capture released")) {
                    self.fail(
                        "osd_capture_released",
                        format!("missing release OSD: {osd:?}"),
                    );
                    return;
                }
                self.enabled = false;
                self.active_activation_id = None;
            }
            InputCaptureAction::PressVtSwitch => {
                if !self.compositor.state.is_input_capture_active() {
                    return;
                }
                self.clear_eis_logs();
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
                    return;
                }
                self.compositor.state.reset_input_state_for_session_pause();
                self.pump_for(Duration::from_millis(20));
                if self.compositor.state.is_input_capture_active() {
                    self.fail(
                        "vt_switch_releases_capture",
                        "input capture remained active across session pause (VT switch)",
                    );
                    return;
                }
                self.assert_held_inputs_released_on_eis("VT switch pause");
                self.enabled = false;
                self.active_activation_id = None;
            }
            InputCaptureAction::HotplugSecondOutput => {
                if self.compositor.second_output_id.is_some() {
                    return;
                }
                let prev_zs = self.compositor.state.portal_bridge.input_capture_zone_set();
                let (pw, _) = self.compositor.primary_dims();
                let id = self.compositor.state.add_output(OutputSummary {
                    name: "HDMI-A-1".to_owned(),
                    width: 1920,
                    height: 720,
                    x: pw,
                    y: 0,
                    scale_120: 120,
                    refresh_mhz: 60_000,
                    enabled: true,
                    ..OutputSummary::default()
                });
                self.compositor.second_output_id = Some(id);
                self.compositor.second_output_x = pw;
                self.handle_topology_change(prev_zs, "HotplugSecondOutput");
            }
            InputCaptureAction::RemoveSecondOutput => {
                let Some(id) = self.compositor.second_output_id.take() else {
                    return;
                };
                let prev_zs = self.compositor.state.portal_bridge.input_capture_zone_set();
                let _ = self.compositor.state.remove_output(id);
                self.handle_topology_change(prev_zs, "RemoveSecondOutput");
            }
            InputCaptureAction::ResizePrimaryOutput => {
                let prev_zs = self.compositor.state.portal_bridge.input_capture_zone_set();
                self.compositor.resized_primary = !self.compositor.resized_primary;
                let (pw, ph) = self.compositor.primary_dims();
                self.compositor.state.resize_output(Size::new(pw, ph));
                self.handle_topology_change(prev_zs, "ResizePrimaryOutput");
            }
            InputCaptureAction::LockSession => {
                let was_enabled = self.enabled;
                self.sig_counts.disabled = 0;
                self.sig_counts.deactivated.clear();
                self.clear_eis_logs();
                self.locked = true;
                self.compositor.state.dispatch(Action::LockSession);
                self.pump_for(Duration::from_millis(35));
                if self.compositor.state.is_input_capture_active() {
                    self.fail("lock_aborts_capture", "capture still active after lock");
                    return;
                }
                self.assert_held_inputs_released_on_eis("LockSession");
                if was_enabled && self.sig_counts.disabled != 1 {
                    self.fail(
                        "lock_disabled_signal_once",
                        format!(
                            "expected exactly 1 Disabled signal on lock, got {}",
                            self.sig_counts.disabled
                        ),
                    );
                    return;
                }
                self.enabled = false;
                self.captured = false;
                self.active_activation_id = None;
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
                self.clear_eis_logs();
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
                self.pump_for(Duration::from_millis(25));
                self.assert_held_inputs_released_on_eis("CloseSession");
                if self
                    .compositor
                    .state
                    .portal_bridge
                    .input_capture_session_count()
                    != 0
                {
                    self.fail(
                        "close_cleans_bridge",
                        "compositor bridge session leaked after Session.Close()",
                    );
                    return;
                }
                self.has_session = false;
                self.granted_caps = 0;
                self.armed_barrier = None;
                self.barriers_zone_set = 0;
                self.enabled = false;
                self.captured = false;
                self.active_activation_id = None;
                self.eis = None;
            }
            InputCaptureAction::RestartCompositor => {
                let had_session = self.has_session;
                self.sig_counts.disabled = 0;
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
                self.pump_for(Duration::from_millis(30));
                self.enabled = false;
                self.captured = false;
                self.locked = false;
                self.armed_barrier = None;
                self.barriers_zone_set = 0;
                self.active_activation_id = None;
                self.held_captured_keys.clear();
                self.held_captured_buttons.clear();
                if had_session {
                    if self.sig_counts.disabled == 0 {
                        self.fail(
                            "restart_emits_disabled",
                            "missing Disabled signal when compositor disconnected",
                        );
                        return;
                    }
                    match self.sync_zones_from_dbus() {
                        Ok((zs, zones)) => {
                            self.zone_set = zs;
                            if zones != self.compositor.expected_zones() {
                                self.fail(
                                    "restart_resyncs_zones",
                                    format!("zones after restart mismatch: {zones:?}"),
                                );
                                return;
                            }
                        }
                        Err(e) => {
                            self.fail("restart_get_zones", e);
                            return;
                        }
                    }
                    self.compositor.state.pointer_location = Point::from((500.0, 2.0));
                    let _ = self.compositor.state.apply_relative_pointer_motion(
                        (0.0, -6.0).into(),
                        (0.0, -6.0).into(),
                        10,
                        10_000,
                    );
                    self.pump_for(Duration::from_millis(15));
                    if self.compositor.state.is_input_capture_active() {
                        self.fail(
                            "restart_fail_safe",
                            "fresh compositor auto-enabled capture after reconnect",
                        );
                    }
                }
            }
            InputCaptureAction::ProbeWrongCallerAndEisSender => {
                if !self.has_session {
                    return;
                }
                let sess = Self::session_path();
                let proxy = self.proxy.clone();
                let other = self.other_proxy.clone();
                let tok = self.restore_token.clone();
                let calls = Arc::clone(&self.picker_calls);
                let mut seq = self.req_seq;
                let mut next_req = || {
                    let id = seq;
                    seq += 1;
                    OwnedObjectPath::try_from(format!(
                        "/org/freedesktop/portal/desktop/request/tear/ic_{id}"
                    ))
                    .expect("req")
                };
                let res = self.rt.block_on(run_negative_dbus_and_sender_probes(
                    &proxy,
                    &other,
                    &sess,
                    tok.as_deref(),
                    &calls,
                    &mut next_req,
                ));
                self.req_seq = seq;
                match res {
                    Ok(rotated) => {
                        if tok.is_some() {
                            self.restore_token = rotated;
                        }
                    }
                    Err(e) => self.fail("negative_dbus_probe", e),
                }
                self.eis = None;
            }
            InputCaptureAction::ProbeSecurityContextSandbox => {
                if let Err(e) = check_sandbox_hides_bridge_global(
                    &mut self.compositor.display,
                    &mut self.compositor.state,
                ) {
                    self.fail("security_context_sandbox", e);
                }
            }
            InputCaptureAction::ProbeCustomChordAndIme => {
                if !self.has_session
                    || self.locked
                    || !self.enabled
                    || (self.granted_caps & CAP_KEYBOARD) == 0
                    || !matches!(self.armed_barrier, Some((_, BarrierKind::TopInclusive)))
                    || self.barriers_zone_set
                        != self.compositor.state.portal_bridge.input_capture_zone_set()
                {
                    return;
                }
                let mut ime = match RawImeGrabClient::install(
                    &mut self.compositor.display,
                    &mut self.compositor.state,
                ) {
                    Ok(c) => c,
                    Err(e) => {
                        self.fail("ime_grab_setup", e);
                        return;
                    }
                };
                let _ = self.compositor.state.update_input_override(|ov| {
                    ov.shortcuts.get_or_insert_default().release_chord =
                        Some("Ctrl+Alt+Escape".to_owned());
                });
                if !self.compositor.state.is_input_capture_active() {
                    self.compositor.state.pointer_location = Point::from((500.0, 2.0));
                    let _ = self.compositor.state.apply_relative_pointer_motion(
                        (0.0, -6.0).into(),
                        (0.0, -6.0).into(),
                        60,
                        60_000,
                    );
                    self.pump_for(Duration::from_millis(20));
                }
                let mut failure = None;
                if self.compositor.state.is_input_capture_active() {
                    self.clear_eis_logs();
                    self.compositor.state.handle_key_event(
                        Keycode::new(EV_A + 8),
                        KeyState::Pressed,
                        61,
                    );
                    self.compositor.state.handle_key_event(
                        Keycode::new(EV_A + 8),
                        KeyState::Released,
                        62,
                    );
                    self.pump_for(Duration::from_millis(15));
                    let ime_keys = ime.received_key_events();
                    if ime_keys.iter().any(|(k, _)| *k == EV_A + 8 || *k == EV_A) {
                        failure = Some((
                            "ime_bypass_regular_key",
                            format!("IME grab intercepted captured key EV_A: {ime_keys:?}"),
                        ));
                    }
                    if failure.is_none() {
                        // Default Super+Escape must NOT release while custom Ctrl+Alt+Escape is active.
                        self.compositor.state.handle_key_event(
                            Keycode::new(EV_LEFTMETA + 8),
                            KeyState::Pressed,
                            63,
                        );
                        self.compositor.state.handle_key_event(
                            Keycode::new(EV_ESC + 8),
                            KeyState::Pressed,
                            64,
                        );
                        self.compositor.state.handle_key_event(
                            Keycode::new(EV_ESC + 8),
                            KeyState::Released,
                            65,
                        );
                        self.compositor.state.handle_key_event(
                            Keycode::new(EV_LEFTMETA + 8),
                            KeyState::Released,
                            66,
                        );
                        self.pump_for(Duration::from_millis(15));
                        if !self.compositor.state.is_input_capture_active() {
                            failure = Some((
                                "custom_chord_ignores_default",
                                "default Super+Esc released capture when custom chord set"
                                    .to_owned(),
                            ));
                        }
                    }
                    if failure.is_none() {
                        let _ = self.compositor.shell_osd.drain_osd();
                        self.compositor.state.handle_key_event(
                            Keycode::new(EV_LEFTCTRL + 8),
                            KeyState::Pressed,
                            67,
                        );
                        self.compositor.state.handle_key_event(
                            Keycode::new(EV_LEFTALT + 8),
                            KeyState::Pressed,
                            68,
                        );
                        self.compositor.state.handle_key_event(
                            Keycode::new(EV_ESC + 8),
                            KeyState::Pressed,
                            69,
                        );
                        self.compositor.state.handle_key_event(
                            Keycode::new(EV_ESC + 8),
                            KeyState::Released,
                            70,
                        );
                        self.compositor.state.handle_key_event(
                            Keycode::new(EV_LEFTALT + 8),
                            KeyState::Released,
                            71,
                        );
                        self.compositor.state.handle_key_event(
                            Keycode::new(EV_LEFTCTRL + 8),
                            KeyState::Released,
                            72,
                        );
                        self.pump_for(Duration::from_millis(20));
                        if self.compositor.state.is_input_capture_active() {
                            failure = Some((
                                "custom_chord_releases_ime",
                                "custom Ctrl+Alt+Esc did not release capture under IME grab"
                                    .to_owned(),
                            ));
                        } else {
                            let osd = self.compositor.shell_osd.drain_osd();
                            if !osd.iter().any(|s| s.contains("Input capture released")) {
                                failure = Some((
                                    "custom_chord_osd",
                                    format!("missing OSD on custom chord release: {osd:?}"),
                                ));
                            }
                            self.enabled = false;
                            self.active_activation_id = None;
                            self.held_captured_keys.clear();
                            self.held_captured_buttons.clear();
                        }
                    }
                }
                let _ = self.compositor.state.update_input_override(|ov| {
                    ov.shortcuts = None;
                });
                drop(ime);
                if let Some((name, msg)) = failure {
                    self.fail(name, msg);
                }
            }
            InputCaptureAction::ProbeHardeningAndLimits => {
                if !self.hardening_probed {
                    self.hardening_probed = true;
                    if let Err((name, msg)) = probe_bridge_limits_barriers_and_order() {
                        self.fail(&name, msg);
                    } else if let Err((name, msg)) = self.run_dbus_shared_store_and_cap_probe() {
                        self.fail(&name, msg);
                    }
                }
            }
        }
        if let Some(eis) = self.eis.as_mut() {
            drain_eis_events(eis, &self.rt, 2);
        }
        self.drain_signals(2);
        self.check_invariants();
    }

    fn run_dbus_shared_store_and_cap_probe(&mut self) -> Result<(), (String, String)> {
        use kylver_portal::{
            RemoteDesktopBackend, ScreenCastBackend,
            input_capture::MAX_INPUT_CAPTURE_SESSIONS,
            picker_client::PortalPickerTransport,
            remote_desktop::DEVICE_TYPE_POINTER,
            restore_tokens::{PersistMode, RestoreTokenRecord},
            screencast::{
                MediaFuture, ScreenCastError, ScreenCastMediaBackend, StartedMediaStream,
            },
            wayland_capture::CaptureCatalog,
        };
        struct DummyMedia;
        impl ScreenCastMediaBackend for DummyMedia {
            fn catalog(&self) -> Result<CaptureCatalog, ScreenCastError> {
                Ok(CaptureCatalog::new())
            }
            fn populate_thumbnails<'a>(
                &'a self,
                _offered: &'a mut [kylver_portal::picker_client::OfferedCandidate],
                _thumb_dir: &'a kylver_portal::picker_client::ThumbnailDirGuard,
                _cancel_token: &'a kylver_portal::request::RequestCancelToken,
            ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
                Box::pin(async {})
            }
            fn start_stream<'a>(
                &'a self,
                _label: String,
                _idx: usize,
                _source: kylver_portal::screencast::ResolvedCaptureSource,
                _cursor: kylver_portal::wayland_capture::CursorMode,
                _cancel: kylver_portal::request::RequestCancelToken,
                _closed: Arc<dyn Fn() + Send + Sync>,
            ) -> MediaFuture<'a, StartedMediaStream> {
                Box::pin(async { Err(ScreenCastError::Cancelled) })
            }
        }

        if SUPPORTED_CAPABILITIES != (CAP_KEYBOARD | CAP_POINTER) {
            return Err((
                "ic-caps-not-3".to_owned(),
                format!("expected SUPPORTED_CAPABILITIES == 3, got {SUPPORTED_CAPABILITIES}"),
            ));
        }
        let dir = TempDir::new().map_err(|e| ("ic-sc-tmp".to_owned(), e.to_string()))?;
        let token_path = dir.path().join("shared-tokens.json");
        let shared_store = Arc::new(std::sync::Mutex::new(RestoreTokenStore::load_from_path(
            token_path.clone(),
            current_unix_ms(),
        )));
        let sc = ScreenCastBackend::with_components(
            RequestRegistry::new(),
            SessionRegistry::new(),
            RestoreTokenStore::load_from_path(token_path.clone(), current_unix_ms()),
            Arc::new(DummyMedia),
            Arc::new(CountingApprovePicker {
                calls: Arc::new(AtomicUsize::new(0)),
            }) as Arc<dyn PortalPickerTransport>,
        );
        let shared_from_sc = Arc::clone(&shared_store);
        let _rd = RemoteDesktopBackend::from_screencast(
            &sc,
            RequestRegistry::new(),
            SessionRegistry::new(),
            Arc::clone(&self.wayland),
        );
        let dbus = DbusDaemon::spawn().map_err(|e| ("ic-cap-dbus".to_owned(), e))?;
        let mut comp = LiveCompositor::spawn(&dir, "ic-cap-16.sock")
            .map_err(|e| ("ic-cap-comp".to_owned(), e))?;
        let wl = Arc::new(
            PortalWaylandClient::connect_socket(comp.socket_path.clone())
                .map_err(|e| ("ic-cap-wl".to_owned(), e.to_string()))?,
        );
        wait_wayland(&mut comp, &wl, 4).map_err(|e| ("ic-cap-wait".to_owned(), e))?;

        let picker_calls = Arc::new(AtomicUsize::new(0));
        let ic = InputCaptureBackend::with_shared_store(
            RequestRegistry::new(),
            SessionRegistry::new(),
            Arc::clone(&shared_from_sc),
            Arc::new(CountingApprovePicker {
                calls: Arc::clone(&picker_calls),
            }),
            Arc::clone(&wl),
        );
        // Verify shared RestoreTokenStore persists both ScreenCast/RD and InputCapture tokens (H-14).
        let now = current_unix_ms();
        let sc_tok = shared_from_sc
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .issue(
                "com.shared.App",
                RestoreTokenRecord::for_remote_desktop(
                    DEVICE_TYPE_POINTER,
                    &[],
                    1,
                    PersistMode::Persistent,
                    now,
                ),
                now,
            )
            .map_err(|e| ("ic-sc-tok".to_owned(), e.to_string()))?
            .ok_or_else(|| ("ic-sc-tok-none".to_owned(), "missing sc tok".to_owned()))?;
        let ic_tok = shared_from_sc
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .issue(
                "com.shared.Ic",
                RestoreTokenRecord::for_input_capture(CAP_POINTER, PersistMode::Persistent, now),
                now,
            )
            .map_err(|e| ("ic-ic-tok".to_owned(), e.to_string()))?
            .ok_or_else(|| ("ic-ic-tok-none".to_owned(), "missing ic tok".to_owned()))?;
        drop(shared_store);
        let mut reloaded = RestoreTokenStore::load_from_path(token_path, now);
        if reloaded.redeem("com.shared.App", &sc_tok, now).is_none()
            || reloaded.redeem("com.shared.Ic", &ic_tok, now).is_none()
        {
            return Err((
                "ic-shared-store-lost".to_owned(),
                "shared RestoreTokenStore dropped token from sibling portal".to_owned(),
            ));
        }

        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let done_bg = Arc::clone(&done);
        let addr = dbus.address.clone();
        let ic_bg = ic.clone();
        let shared_bg = Arc::clone(&shared_from_sc);
        let calls_bg = Arc::clone(&picker_calls);
        let rt_mt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|e| ("ic-cap-rt".to_owned(), e.to_string()))?;
        let worker = std::thread::spawn(move || {
            let res = rt_mt.block_on(async move {
                let svc = zbus::connection::Builder::address(addr.as_str())
                    .map_err(|e| e.to_string())?
                    .name(PORTAL_BUS_NAME)
                    .map_err(|e| e.to_string())?
                    .build()
                    .await
                    .map_err(|e| e.to_string())?;
                ic_bg.register(&svc).await.map_err(|e| e.to_string())?;
                let cli = zbus::connection::Builder::address(addr.as_str())
                    .map_err(|e| e.to_string())?
                    .build()
                    .await
                    .map_err(|e| e.to_string())?;
                let proxy = zbus::proxy::Builder::<DbusProxy<'static>>::new(&cli)
                    .destination(PORTAL_BUS_NAME)
                    .map_err(|e| e.to_string())?
                    .path(PORTAL_OBJECT_PATH)
                    .map_err(|e| e.to_string())?
                    .interface(PORTAL_INPUT_CAPTURE_INTERFACE)
                    .map_err(|e| e.to_string())?
                    .cache_properties(CacheProperties::No)
                    .build()
                    .await
                    .map_err(|e| e.to_string())?;
                let empty: HashMap<String, OwnedValue> = HashMap::new();
                // Touchscreen-only (4) must be rejected (#913 M3).
                let mut touch_opts = HashMap::new();
                touch_opts.insert("capabilities".to_owned(), OwnedValue::from(4_u32));
                let r_t =
                    OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/ic_cap/t")
                        .map_err(|e| e.to_string())?;
                let s_t =
                    OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/session/ic_cap/t")
                        .map_err(|e| e.to_string())?;
                let (tc, _): (u32, HashMap<String, OwnedValue>) = proxy
                    .call(
                        "CreateSession",
                        &(r_t, s_t, "com.cap.Touch", "", &touch_opts),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                if tc == 0 {
                    return Err("Touchscreen-only InputCapture session was accepted".to_owned());
                }

                // DoNotPersist restore token redeem must revoke the token.
                let mut rp_opts = HashMap::new();
                rp_opts.insert("capabilities".to_owned(), OwnedValue::from(CAP_POINTER));
                rp_opts.insert("persist_mode".to_owned(), OwnedValue::from(0_u32));
                rp_opts.insert(
                    "restore_token".to_owned(),
                    OwnedValue::from(zbus::zvariant::Str::from(ic_tok.clone())),
                );
                let before_calls = calls_bg.load(Ordering::SeqCst);
                let r_rp =
                    OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/ic_cap/rp")
                        .map_err(|e| e.to_string())?;
                let s_rp =
                    OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/session/ic_cap/rp")
                        .map_err(|e| e.to_string())?;
                let (rpc, _): (u32, HashMap<String, OwnedValue>) = proxy
                    .call(
                        "CreateSession",
                        &(r_rp, s_rp.clone(), "com.shared.Ic", "", &rp_opts),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                if rpc != 0 || calls_bg.load(Ordering::SeqCst) != before_calls {
                    return Err(format!(
                        "DoNotPersist restore failed or hit picker: code={rpc}"
                    ));
                }
                if shared_bg
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .redeem("com.shared.Ic", &ic_tok, current_unix_ms())
                    .is_some()
                {
                    return Err("InputCapture DoNotPersist redeem did not revoke token".to_owned());
                }
                let _: () = cli
                    .call_method(
                        Some(PORTAL_BUS_NAME),
                        s_rp,
                        Some("org.freedesktop.impl.portal.Session"),
                        "Close",
                        &(),
                    )
                    .await
                    .map_err(|e| e.to_string())?
                    .body()
                    .deserialize()
                    .map_err(|e| e.to_string())?;

                // Fill MAX_INPUT_CAPTURE_SESSIONS (16); session #17 must return OTHER (2) non-fatally (H-15).
                let mut open_sessions = Vec::with_capacity(MAX_INPUT_CAPTURE_SESSIONS);
                for idx in 0..MAX_INPUT_CAPTURE_SESSIONS {
                    let mut opts = HashMap::new();
                    opts.insert("capabilities".to_owned(), OwnedValue::from(CAP_POINTER));
                    let r = OwnedObjectPath::try_from(format!(
                        "/org/freedesktop/portal/desktop/request/ic_cap/r_{idx}"
                    ))
                    .map_err(|e| e.to_string())?;
                    let s = OwnedObjectPath::try_from(format!(
                        "/org/freedesktop/portal/desktop/session/ic_cap/s_{idx}"
                    ))
                    .map_err(|e| e.to_string())?;
                    let (code, _): (u32, HashMap<String, OwnedValue>) = proxy
                        .call("CreateSession", &(r, s.clone(), "com.cap.Fill", "", &opts))
                        .await
                        .map_err(|e| e.to_string())?;
                    if code != 0 {
                        return Err(format!("session {idx} failed with {code}"));
                    }
                    open_sessions.push(s);
                }
                let mut opts17 = HashMap::new();
                opts17.insert("capabilities".to_owned(), OwnedValue::from(CAP_POINTER));
                let r17 = OwnedObjectPath::try_from(
                    "/org/freedesktop/portal/desktop/request/ic_cap/r_17",
                )
                .map_err(|e| e.to_string())?;
                let s17 = OwnedObjectPath::try_from(
                    "/org/freedesktop/portal/desktop/session/ic_cap/s_17",
                )
                .map_err(|e| e.to_string())?;
                let (code17, _): (u32, HashMap<String, OwnedValue>) = proxy
                    .call(
                        "CreateSession",
                        &(r17, s17, "com.cap.Overflow", "", &opts17),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                if code17 == 0 {
                    return Err("session #17 exceeded MAX_INPUT_CAPTURE_SESSIONS (16)".to_owned());
                }
                for s in open_sessions {
                    let _ = cli
                        .call_method(
                            Some(PORTAL_BUS_NAME),
                            s,
                            Some("org.freedesktop.impl.portal.Session"),
                            "Close",
                            &(),
                        )
                        .await;
                }
                let _ = empty;
                ic_bg.clear_connection();
                ic_bg.unregister(&svc).await;
                if proxy.get_property::<u32>("version").await.is_ok() {
                    return Err("InputCapture interface remained after unregister()".to_owned());
                }
                Ok(())
            });
            done_bg.store(true, std::sync::atomic::Ordering::Release);
            res
        });
        while !done.load(std::sync::atomic::Ordering::Acquire) {
            comp.pump();
            std::thread::sleep(Duration::from_millis(2));
        }
        let res = worker.join().map_err(|_| {
            (
                "ic-cap-join".to_owned(),
                "ic cap worker panicked".to_owned(),
            )
        })?;
        let still_connected = wl.is_connected();
        wl.shutdown();
        res.map_err(|e| ("ic-cap-dbus".to_owned(), e))?;
        if !still_connected {
            return Err((
                "ic-cap-disconnected".to_owned(),
                "session #17 disconnected PortalWaylandClient".to_owned(),
            ));
        }
        Ok(())
    }
}

impl Drop for PortalInputCaptureApp {
    fn drop(&mut self) {
        let _guard = self.rt.enter();
        self.rt.block_on(self.sessions_registry.close_all());
        self.wayland.shutdown();
        let _ = self.signals.take();
        let _ = self.eis.take();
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
