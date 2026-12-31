// SPDX-License-Identifier: MIT

use std::{
    os::unix::net::{UnixListener, UnixStream},
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};

use kylver_portal::{
    PORTAL_INPUT_CAPTURE_INTERFACE, PortalWaylandClient,
    input_capture::{INPUT_CAPTURE_VERSION, InputCaptureBackend, SUPPORTED_CAPABILITIES},
    remote_desktop::{DEVICE_TYPE_KEYBOARD, DEVICE_TYPE_POINTER},
    restore_tokens::PERSIST_MODE_PERSISTENT,
};
use kylver_protocol::wayland::server::{
    kylver_portal_bridge_manager_v1::{self, KylverPortalBridgeManagerV1},
    kylver_portal_input_capture_v1::{
        self, ButtonState as CaptureButtonState, KeyState as CaptureKeyState,
        KylverPortalInputCaptureV1,
    },
    kylver_portal_session_monitor_v1::{self, KylverPortalSessionMonitorV1, SessionState},
};
use reis::{
    ei,
    event::{DeviceCapability, EiEvent},
};
use wayland_server::{
    Client, DataInit, Dispatch, Display, DisplayHandle, GlobalDispatch, New, Resource,
    backend::{ClientData, ClientId, DisconnectReason},
};

use super::*;

#[derive(Default)]
struct IcClientData;

impl ClientData for IcClientData {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}

#[derive(Debug, Default)]
struct RecordedIcServer {
    sessions: Vec<KylverPortalInputCaptureV1>,
    monitors: Vec<KylverPortalSessionMonitorV1>,
    pending_barriers: Vec<(u32, i32, i32, i32, i32)>,
    enabled: bool,
    disabled_count: usize,
    released_count: usize,
    destroyed_count: usize,
    zone_set: u32,
}

struct MockIcCompositor {
    recorded: Arc<Mutex<RecordedIcServer>>,
}

impl GlobalDispatch<KylverPortalBridgeManagerV1, ()> for MockIcCompositor {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<KylverPortalBridgeManagerV1>,
        _data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let _ = data_init.init(resource, ());
    }
}

impl Dispatch<KylverPortalBridgeManagerV1, ()> for MockIcCompositor {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &KylverPortalBridgeManagerV1,
        request: kylver_portal_bridge_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            kylver_portal_bridge_manager_v1::Request::CreateSessionMonitor { id } => {
                let mon = data_init.init(id, ());
                mon.state_changed(SessionState::Running);
                mon.screensaver_active_changed(0);
                state
                    .recorded
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .monitors
                    .push(mon);
            }
            kylver_portal_bridge_manager_v1::Request::CreateInputCaptureSession { id, .. } => {
                let ic = data_init.init(id, ());
                let mut rec = state
                    .recorded
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if rec.zone_set == 0 {
                    rec.zone_set = 1;
                }
                let zs = rec.zone_set;
                ic.zone(zs, 0, 0, 1920, 1080);
                ic.zones_changed(zs);
                rec.sessions.push(ic);
            }
            _ => {}
        }
    }
}

impl Dispatch<KylverPortalSessionMonitorV1, ()> for MockIcCompositor {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &KylverPortalSessionMonitorV1,
        _request: kylver_portal_session_monitor_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl Dispatch<KylverPortalInputCaptureV1, ()> for MockIcCompositor {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &KylverPortalInputCaptureV1,
        request: kylver_portal_input_capture_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let mut rec = state
            .recorded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match request {
            kylver_portal_input_capture_v1::Request::ClearPendingBarriers => {
                rec.pending_barriers.clear();
            }
            kylver_portal_input_capture_v1::Request::AddBarrier {
                barrier_id,
                x1,
                y1,
                x2,
                y2,
            } => {
                rec.pending_barriers.push((barrier_id, x1, y1, x2, y2));
            }
            kylver_portal_input_capture_v1::Request::CommitBarriers {
                zone_set,
                commit_id,
            } => {
                let staged = std::mem::take(&mut rec.pending_barriers);
                for (bid, _x1, y1, _x2, y2) in staged {
                    if zone_set != rec.zone_set || bid == 0 || y1 != y2 {
                        resource.barrier_failed(commit_id, bid);
                    }
                }
                resource.barriers_committed(commit_id);
            }
            kylver_portal_input_capture_v1::Request::Enable => {
                rec.enabled = true;
            }
            kylver_portal_input_capture_v1::Request::Disable => {
                rec.enabled = false;
                rec.disabled_count += 1;
                resource.disabled();
            }
            kylver_portal_input_capture_v1::Request::Release { activation_id, .. } => {
                rec.released_count += 1;
                resource.deactivated(activation_id);
            }
            kylver_portal_input_capture_v1::Request::Destroy => {
                rec.destroyed_count += 1;
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        _resource: &KylverPortalInputCaptureV1,
        _data: &(),
    ) {
        state
            .recorded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .destroyed_count += 1;
    }
}

struct MockIcWaylandServer {
    socket_path: PathBuf,
    recorded: Arc<Mutex<RecordedIcServer>>,
    stop: Arc<AtomicBool>,
    activate_requested: Arc<AtomicBool>,
    lock_requested: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl MockIcWaylandServer {
    fn spawn(tmp: &IsolatedTempDir) -> Self {
        let socket_path = tmp.runtime_dir.join("mock-ic-wayland.sock");
        let _ = std::fs::remove_file(&socket_path);
        let listener = UnixListener::bind(&socket_path).expect("bind mock ic socket");
        listener.set_nonblocking(true).expect("nonblocking");
        let recorded = Arc::new(Mutex::new(RecordedIcServer {
            zone_set: 1,
            ..RecordedIcServer::default()
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let activate_requested = Arc::new(AtomicBool::new(false));
        let lock_requested = Arc::new(AtomicBool::new(false));

        let rec_bg = Arc::clone(&recorded);
        let stop_bg = Arc::clone(&stop);
        let act_bg = Arc::clone(&activate_requested);
        let lock_bg = Arc::clone(&lock_requested);
        let thread = std::thread::spawn(move || {
            let mut display: Display<MockIcCompositor> = Display::new().expect("display");
            let dh = display.handle();
            let _ = dh.create_global::<MockIcCompositor, KylverPortalBridgeManagerV1, ()>(4, ());
            let mut state = MockIcCompositor { recorded: rec_bg };

            while !stop_bg.load(Ordering::Acquire) {
                while let Ok((stream, _)) = listener.accept() {
                    let _ = display
                        .handle()
                        .insert_client(stream, Arc::new(IcClientData));
                }
                if act_bg.swap(false, Ordering::AcqRel) {
                    let sessions = state
                        .recorded
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .sessions
                        .clone();
                    for s in sessions {
                        if s.is_alive() {
                            s.activated(42, 1, 512.0, 0.0);
                            s.pointer_motion(10, 15.0, -4.0);
                            s.pointer_button(11, 0x110, CaptureButtonState::Pressed);
                            s.pointer_frame();
                            s.keyboard_key(12, 30, CaptureKeyState::Pressed);
                        }
                    }
                }
                if lock_bg.swap(false, Ordering::AcqRel) {
                    let monitors = state
                        .recorded
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .monitors
                        .clone();
                    for mon in monitors {
                        if mon.is_alive() {
                            mon.screensaver_active_changed(1);
                        }
                    }
                }
                let _ = display.dispatch_clients(&mut state);
                let _ = display.flush_clients();
                std::thread::sleep(Duration::from_millis(5));
            }
        });

        Self {
            socket_path,
            recorded,
            stop,
            activate_requested,
            lock_requested,
            thread: Some(thread),
        }
    }

    fn trigger_activation_and_input(&self) {
        self.activate_requested.store(true, Ordering::Release);
    }

    fn trigger_lock(&self) {
        self.lock_requested.store(true, Ordering::Release);
    }
}

impl Drop for MockIcWaylandServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

struct IcMockPicker {
    calls: Arc<AtomicUsize>,
    next_caps: Arc<Mutex<u32>>,
    next_persist: Arc<AtomicBool>,
}

#[zbus::interface(name = "org.kylver.Shell.PortalPicker")]
impl IcMockPicker {
    #[zbus(name = "PickInputCapture")]
    fn pick_input_capture(
        &self,
        _request_id: String,
        _app_id: String,
        _options_json: String,
    ) -> (bool, u32, bool) {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let caps = *self
            .next_caps
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let persist = self.next_persist.load(Ordering::SeqCst);
        (true, caps, persist)
    }
}

async fn wait_for_ic_global(wayland: &PortalWaylandClient) {
    let deadline = Instant::now() + RPC_TIMEOUT;
    loop {
        if wayland.is_connected() && wayland.bridge_manager_version() >= 4 {
            break;
        }
        assert!(Instant::now() < deadline, "timed out waiting for bridge v4");
        sleep(Duration::from_millis(15)).await;
    }
}

async fn verify_non_receiver_rejected(eis_fd: zbus::zvariant::OwnedFd) {
    let std_fd: std::os::fd::OwnedFd = eis_fd.into();
    let stream = UnixStream::from(std_fd);
    stream.set_nonblocking(true).expect("nonblocking");
    let ctx = ei::Context::new(stream).expect("ei context");
    let (_conn, mut events) = ctx
        .handshake_tokio("wrong-ctx", ei::handshake::ContextType::Sender)
        .await
        .expect("handshake completes before disconnect");
    let next = timeout(RPC_TIMEOUT, events.next())
        .await
        .expect("disconnect timeout");
    assert!(
        matches!(
            next,
            None | Some(Ok(EiEvent::Disconnected(_))) | Some(Err(_))
        ),
        "expected non-receiver EIS client to be disconnected, got {next:?}"
    );
}

pub(super) async fn run(tmp: &IsolatedTempDir, bus: &PrivateDbusDaemon) {
    let wl = MockIcWaylandServer::spawn(tmp);
    let wayland = Arc::new(
        PortalWaylandClient::connect_socket(wl.socket_path.clone()).expect("portal wl client"),
    );
    wait_for_ic_global(&wayland).await;

    let picker_calls = Arc::new(AtomicUsize::new(0));
    let next_caps = Arc::new(Mutex::new(DEVICE_TYPE_KEYBOARD | DEVICE_TYPE_POINTER));
    let next_persist = Arc::new(AtomicBool::new(true));

    let picker_conn = bus.connect().await;
    picker_conn
        .object_server()
        .at(
            PORTAL_PICKER_OBJECT_PATH,
            IcMockPicker {
                calls: Arc::clone(&picker_calls),
                next_caps: Arc::clone(&next_caps),
                next_persist: Arc::clone(&next_persist),
            },
        )
        .await
        .expect("export ic picker");
    claim_name(&picker_conn, PORTAL_PICKER_BUS_NAME).await;

    let service_conn = bus.connect().await;
    let requests = RequestRegistry::new();
    let sessions = SessionRegistry::new();
    let store = RestoreTokenStore::load_from_path(
        tmp.state_dir.join("ic-restore-tokens.json"),
        current_unix_ms(),
    );
    let backend = InputCaptureBackend::with_components(
        requests,
        sessions,
        store,
        Arc::new(DbusPickerClient::new(service_conn.clone())),
        Arc::clone(&wayland),
    );
    backend.register(&service_conn).await.expect("reg ic");
    claim_name(&service_conn, PORTAL_BUS_NAME).await;

    let client_conn = bus.connect().await;
    let ic = build_proxy(
        &client_conn,
        PORTAL_BUS_NAME,
        PORTAL_OBJECT_PATH,
        PORTAL_INPUT_CAPTURE_INTERFACE,
    )
    .await;
    assert_eq!(
        ic.get_property::<u32>("version").await.expect("version"),
        INPUT_CAPTURE_VERSION
    );
    assert_eq!(
        ic.get_property::<u32>("SupportedCapabilities")
            .await
            .expect("SupportedCapabilities"),
        SUPPORTED_CAPABILITIES
    );

    let mut activated_stream = ic.receive_signal("Activated").await.expect("Activated sig");
    let mut deactivated_stream = ic
        .receive_signal("Deactivated")
        .await
        .expect("Deactivated sig");
    let mut disabled_stream = ic.receive_signal("Disabled").await.expect("Disabled sig");

    let s1 =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/session/ic/s1").expect("s1");
    let mut create_opts = HashMap::new();
    create_opts.insert(
        "capabilities".to_owned(),
        OwnedValue::from(DEVICE_TYPE_KEYBOARD | DEVICE_TYPE_POINTER),
    );
    create_opts.insert(
        "persist_mode".to_owned(),
        OwnedValue::from(PERSIST_MODE_PERSISTENT),
    );
    let (code, create_res): (u32, HashMap<String, OwnedValue>) = ic
        .call(
            "CreateSession",
            &(
                OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/ic/c1")
                    .expect("c1"),
                s1.clone(),
                "com.deskflow.Deskflow",
                "",
                &create_opts,
            ),
        )
        .await
        .expect("CreateSession");
    assert_eq!(code, PORTAL_RESPONSE_SUCCESS);
    assert_eq!(picker_calls.load(Ordering::SeqCst), 1);
    let restore_token: String =
        <&str>::try_from(create_res.get("restore_token").expect("restore_token"))
            .expect("str")
            .to_owned();

    let empty: HashMap<String, OwnedValue> = HashMap::new();
    let (z_code, z_res): (u32, HashMap<String, OwnedValue>) = ic
        .call(
            "GetZones",
            &(
                OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/ic/z1")
                    .expect("z1"),
                s1.clone(),
                &empty,
            ),
        )
        .await
        .expect("GetZones");
    assert_eq!(z_code, PORTAL_RESPONSE_SUCCESS);
    let zone_set: u32 = z_res
        .get("zone_set")
        .expect("zone_set")
        .try_into()
        .expect("u32");
    let zones: Vec<(u32, u32, i32, i32)> = z_res
        .get("zones")
        .expect("zones")
        .clone()
        .try_into()
        .expect("a(uuii)");
    assert_eq!(zones, vec![(1920, 1080, 0, 0)]);

    let mut b_ok = HashMap::new();
    b_ok.insert("barrier_id".to_owned(), OwnedValue::from(1_u32));
    b_ok.insert(
        "position".to_owned(),
        OwnedValue::try_from(Value::from((0_i32, 0_i32, 1919_i32, 0_i32))).expect("(iiii)"),
    );
    let mut b_bad = HashMap::new();
    b_bad.insert("barrier_id".to_owned(), OwnedValue::from(2_u32));
    b_bad.insert(
        "position".to_owned(),
        OwnedValue::try_from(Value::from((0_i32, 0_i32, 100_i32, 100_i32))).expect("(iiii)"),
    );
    let (b_code, b_res): (u32, HashMap<String, OwnedValue>) = ic
        .call(
            "SetPointerBarriers",
            &(
                OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/ic/b1")
                    .expect("b1"),
                s1.clone(),
                &empty,
                vec![b_ok, b_bad],
                zone_set,
            ),
        )
        .await
        .expect("SetPointerBarriers");
    assert_eq!(b_code, PORTAL_RESPONSE_SUCCESS);
    let failed: Vec<u32> = b_res
        .get("failed_barriers")
        .expect("failed_barriers")
        .clone()
        .try_into()
        .expect("au");
    assert_eq!(failed, vec![2]);

    ic.call::<_, _, ()>("Enable", &(s1.clone(), &empty))
        .await
        .expect("Enable");

    // Non-receiver EIS client is rejected.
    let bad_fd: zbus::zvariant::OwnedFd = ic
        .call(
            "ConnectToEIS",
            &(s1.clone(), "com.deskflow.Deskflow", &empty),
        )
        .await
        .expect("ConnectToEIS bad");
    verify_non_receiver_rejected(bad_fd).await;

    // Real Receiver EIS client binds capabilities and receives captured events.
    let eis_fd: zbus::zvariant::OwnedFd = ic
        .call(
            "ConnectToEIS",
            &(s1.clone(), "com.deskflow.Deskflow", &empty),
        )
        .await
        .expect("ConnectToEIS good");
    let stream = UnixStream::from(std::os::fd::OwnedFd::from(eis_fd));
    stream.set_nonblocking(true).expect("nonblocking");
    let ctx = ei::Context::new(stream).expect("ei context");
    let (_conn, mut eis_events) = ctx
        .handshake_tokio("deskflow-test", ei::handshake::ContextType::Receiver)
        .await
        .expect("receiver handshake");

    let mut bound = false;
    while !bound {
        let ev = timeout(RPC_TIMEOUT, eis_events.next())
            .await
            .expect("eis event")
            .expect("stream open")
            .expect("ok");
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
    }
    let mut resumed_count = 0;
    while resumed_count < 2 {
        let ev = timeout(RPC_TIMEOUT, eis_events.next())
            .await
            .expect("device resumed timeout")
            .expect("stream open")
            .expect("ok");
        if matches!(ev, EiEvent::DeviceResumed(_)) {
            resumed_count += 1;
        }
    }

    wl.trigger_activation_and_input();
    let act_sig = timeout(RPC_TIMEOUT, activated_stream.next())
        .await
        .expect("Activated signal timeout")
        .expect("Activated signal");
    let (act_path, act_opts): (OwnedObjectPath, HashMap<String, OwnedValue>) =
        act_sig.body().deserialize().expect("decode Activated");
    assert_eq!(act_path, s1);
    assert_eq!(
        u32::try_from(act_opts.get("activation_id").expect("act id")).expect("u32"),
        42
    );

    let (mut saw_motion, mut saw_btn, mut saw_key) = (false, false, false);
    let deadline = Instant::now() + RPC_TIMEOUT;
    while !(saw_motion && saw_btn && saw_key) {
        let ev = timeout(RPC_TIMEOUT, eis_events.next())
            .await
            .expect("captured eis event timeout")
            .expect("stream open")
            .expect("ok");
        match ev {
            EiEvent::PointerMotion(m) if (m.dx - 15.0).abs() < 0.1 => saw_motion = true,
            EiEvent::Button(b) if b.button == 0x110 => saw_btn = true,
            EiEvent::KeyboardKey(k) if k.key == 30 => saw_key = true,
            _ => {}
        }
        assert!(Instant::now() < deadline, "missing forwarded EIS events");
    }

    // Release emits Deactivated signal.
    let mut rel_opts = HashMap::new();
    rel_opts.insert("activation_id".to_owned(), OwnedValue::from(42_u32));
    ic.call::<_, _, ()>("Release", &(s1.clone(), &rel_opts))
        .await
        .expect("Release");
    let deact_sig = timeout(RPC_TIMEOUT, deactivated_stream.next())
        .await
        .expect("Deactivated timeout")
        .expect("Deactivated signal");
    let (deact_path, _): (OwnedObjectPath, HashMap<String, OwnedValue>) =
        deact_sig.body().deserialize().expect("decode Deactivated");
    assert_eq!(deact_path, s1);

    // Lock abort triggers Disable -> Disabled signal.
    wl.trigger_lock();
    let dis_sig = timeout(RPC_TIMEOUT, disabled_stream.next())
        .await
        .expect("Disabled timeout")
        .expect("Disabled signal");
    let (dis_path, _): (OwnedObjectPath, HashMap<String, OwnedValue>) =
        dis_sig.body().deserialize().expect("decode Disabled");
    assert_eq!(dis_path, s1);

    // Close s1 and verify restore token skips re-prompting on s2.
    let sp1 = session_proxy(&client_conn, &s1).await;
    sp1.call::<_, _, ()>("Close", &()).await.expect("Close s1");

    let s2 =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/session/ic/s2").expect("s2");
    create_opts.insert(
        "restore_token".to_owned(),
        OwnedValue::from(Str::from(restore_token)),
    );
    let (code2, _): (u32, HashMap<String, OwnedValue>) = ic
        .call(
            "CreateSession",
            &(
                OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/ic/c2")
                    .expect("c2"),
                s2.clone(),
                "com.deskflow.Deskflow",
                "",
                &create_opts,
            ),
        )
        .await
        .expect("CreateSession s2");
    assert_eq!(code2, PORTAL_RESPONSE_SUCCESS);
    assert_eq!(picker_calls.load(Ordering::SeqCst), 1);

    let sp2 = session_proxy(&client_conn, &s2).await;
    sp2.call::<_, _, ()>("Close", &()).await.expect("Close s2");
    let deadline = Instant::now() + RPC_TIMEOUT;
    while wl
        .recorded
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .destroyed_count
        < 2
    {
        assert!(Instant::now() < deadline, "bridge sessions not destroyed");
        sleep(Duration::from_millis(10)).await;
    }
}
