// SPDX-License-Identifier: MIT

use std::{
    os::unix::net::UnixListener,
    sync::atomic::{AtomicBool, Ordering},
};

use kylver_portal::{
    InhibitBackend, PORTAL_INHIBIT_INTERFACE, PortalWaylandClient,
    inhibit::{
        INHIBIT_FLAG_IDLE, INHIBIT_FLAG_LOGOUT, INHIBIT_FLAG_SUSPEND, INHIBIT_FLAG_USER_SWITCH,
        INHIBIT_VERSION, SESSION_STATE_ENDING, SESSION_STATE_QUERY_END, SESSION_STATE_RUNNING,
    },
};
use kylver_protocol::wayland::server::{
    kylver_portal_bridge_manager_v1::{self, InhibitFlag, KylverPortalBridgeManagerV1},
    kylver_portal_inhibit_v1::{self, KylverPortalInhibitV1},
    kylver_portal_session_monitor_v1::{self, KylverPortalSessionMonitorV1, SessionState},
};
use wayland_server::{
    Client, DataInit, Dispatch, Display, DisplayHandle, GlobalDispatch, New, Resource,
    backend::{ClientData, ClientId, DisconnectReason},
};

use super::*;

#[derive(Default)]
struct MockClientData;

impl ClientData for MockClientData {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RecordedInhibit {
    id: String,
    app_id: String,
    reason: String,
    flags: u32,
}

#[derive(Default)]
struct MockBridgeState {
    inhibits: Vec<RecordedInhibit>,
    monitors: Vec<KylverPortalSessionMonitorV1>,
    query_end_responses: usize,
    destroyed_inhibits: usize,
    destroyed_monitors: usize,
}

impl GlobalDispatch<KylverPortalBridgeManagerV1, ()> for MockBridgeState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<KylverPortalBridgeManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let _ = data_init.init(resource, ());
    }
}

impl Dispatch<KylverPortalBridgeManagerV1, ()> for MockBridgeState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &KylverPortalBridgeManagerV1,
        request: kylver_portal_bridge_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            kylver_portal_bridge_manager_v1::Request::CreateInhibitHandle {
                id,
                app_id,
                reason,
                flags,
            } => {
                let res = data_init.init(id, ());
                state.inhibits.push(RecordedInhibit {
                    id: format!("{:?}", res.id()),
                    app_id,
                    reason,
                    flags,
                });
            }
            kylver_portal_bridge_manager_v1::Request::CreateSessionMonitor { id } => {
                let res = data_init.init(id, ());
                res.state_changed(SessionState::Running);
                res.screensaver_active_changed(0);
                state.monitors.push(res);
            }
            kylver_portal_bridge_manager_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch<KylverPortalInhibitV1, ()> for MockBridgeState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &KylverPortalInhibitV1,
        request: kylver_portal_inhibit_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if matches!(request, kylver_portal_inhibit_v1::Request::Destroy) {
            let key = format!("{:?}", resource.id());
            state.inhibits.retain(|entry| entry.id != key);
            state.destroyed_inhibits += 1;
        }
    }

    fn destroyed(
        state: &mut Self,
        _client_id: ClientId,
        resource: &KylverPortalInhibitV1,
        _data: &(),
    ) {
        let key = format!("{:?}", resource.id());
        let before = state.inhibits.len();
        state.inhibits.retain(|entry| entry.id != key);
        if state.inhibits.len() < before {
            state.destroyed_inhibits += 1;
        }
    }
}

impl Dispatch<KylverPortalSessionMonitorV1, ()> for MockBridgeState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &KylverPortalSessionMonitorV1,
        request: kylver_portal_session_monitor_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            kylver_portal_session_monitor_v1::Request::QueryEndResponse => {
                state.query_end_responses += 1;
            }
            kylver_portal_session_monitor_v1::Request::Destroy => {
                let target = resource.id();
                state.monitors.retain(|m| m.id() != target);
                state.destroyed_monitors += 1;
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client_id: ClientId,
        resource: &KylverPortalSessionMonitorV1,
        _data: &(),
    ) {
        let target = resource.id();
        let before = state.monitors.len();
        state.monitors.retain(|m| m.id() != target);
        if state.monitors.len() < before {
            state.destroyed_monitors += 1;
        }
    }
}

enum MockServerCmd {
    SetSessionState(SessionState),
    SetScreensaverActive(bool),
    Stop,
}

#[derive(Default, Clone, Debug)]
struct MockSnapshot {
    inhibits: Vec<RecordedInhibit>,
    monitor_count: usize,
    query_end_responses: usize,
    destroyed_inhibits: usize,
    destroyed_monitors: usize,
}

struct MockBridgeServer {
    cmd_tx: std::sync::mpsc::Sender<MockServerCmd>,
    snapshot: Arc<Mutex<MockSnapshot>>,
    stop_flag: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl MockBridgeServer {
    fn spawn(sock_path: &Path) -> Self {
        let _ = fs::remove_file(sock_path);
        let listener = UnixListener::bind(sock_path).expect("bind mock Wayland socket");
        listener
            .set_nonblocking(true)
            .expect("nonblocking listener");

        let (cmd_tx, cmd_rx) = std::sync::mpsc::channel();
        let snapshot = Arc::new(Mutex::new(MockSnapshot::default()));
        let stop_flag = Arc::new(AtomicBool::new(false));
        let snap_for_thread = Arc::clone(&snapshot);
        let stop_for_thread = Arc::clone(&stop_flag);

        let thread = std::thread::spawn(move || {
            let mut display: Display<MockBridgeState> = Display::new().expect("mock display");
            let mut dh = display.handle();
            let _ = dh.create_global::<MockBridgeState, KylverPortalBridgeManagerV1, ()>(1, ());
            let mut state = MockBridgeState::default();

            while !stop_for_thread.load(Ordering::Acquire) {
                while let Ok((stream, _)) = listener.accept() {
                    let _ = dh.insert_client(stream, Arc::new(MockClientData));
                }
                while let Ok(cmd) = cmd_rx.try_recv() {
                    match cmd {
                        MockServerCmd::SetSessionState(next) => {
                            for monitor in &state.monitors {
                                if monitor.is_alive() {
                                    monitor.state_changed(next);
                                }
                            }
                        }
                        MockServerCmd::SetScreensaverActive(active) => {
                            for monitor in &state.monitors {
                                if monitor.is_alive() {
                                    monitor.screensaver_active_changed(u32::from(active));
                                }
                            }
                        }
                        MockServerCmd::Stop => {
                            stop_for_thread.store(true, Ordering::Release);
                        }
                    }
                }
                let _ = display.dispatch_clients(&mut state);
                let _ = display.flush_clients();
                *snap_for_thread
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = MockSnapshot {
                    inhibits: state.inhibits.clone(),
                    monitor_count: state.monitors.len(),
                    query_end_responses: state.query_end_responses,
                    destroyed_inhibits: state.destroyed_inhibits,
                    destroyed_monitors: state.destroyed_monitors,
                };
                std::thread::sleep(Duration::from_millis(10));
            }
        });

        Self {
            cmd_tx,
            snapshot,
            stop_flag,
            thread: Some(thread),
        }
    }

    fn snapshot(&self) -> MockSnapshot {
        self.snapshot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn set_session_state(&self, state: SessionState) {
        let _ = self.cmd_tx.send(MockServerCmd::SetSessionState(state));
    }

    fn set_screensaver_active(&self, active: bool) {
        let _ = self
            .cmd_tx
            .send(MockServerCmd::SetScreensaverActive(active));
    }

    fn stop(mut self) {
        self.stop_flag.store(true, Ordering::Release);
        let _ = self.cmd_tx.send(MockServerCmd::Stop);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for MockBridgeServer {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        let _ = self.cmd_tx.send(MockServerCmd::Stop);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

async fn wait_for<F>(desc: &str, mut cond: F)
where
    F: FnMut() -> bool,
{
    let deadline = Instant::now() + RPC_TIMEOUT;
    loop {
        if cond() {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for: {desc}");
        sleep(Duration::from_millis(20)).await;
    }
}

async fn recv_state_changed(
    stream: &mut zbus::proxy::SignalStream<'_>,
    expected_sess: &OwnedObjectPath,
) -> (u32, bool) {
    let deadline = Instant::now() + RPC_TIMEOUT;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let msg = timeout(remaining, stream.next())
            .await
            .expect("StateChanged timeout")
            .expect("StateChanged stream ended");
        let (sess, state): (OwnedObjectPath, HashMap<String, OwnedValue>) =
            msg.body().deserialize().expect("decode StateChanged");
        if &sess != expected_sess {
            continue;
        }
        let session_state: u32 = state
            .get("session-state")
            .expect("session-state key")
            .try_into()
            .expect("session-state u32");
        let screensaver_active: bool = state
            .get("screensaver-active")
            .expect("screensaver-active key")
            .try_into()
            .expect("screensaver-active bool");
        return (session_state, screensaver_active);
    }
}

pub(super) async fn run(tmp: &IsolatedTempDir, bus: &PrivateDbusDaemon) {
    let sock_path = tmp.runtime_dir.join("kylver-portal-bridge.sock");
    let server1 = MockBridgeServer::spawn(&sock_path);

    let wayland =
        Arc::new(PortalWaylandClient::connect_socket(sock_path.clone()).expect("spawn wl client"));
    let portal_conn = bus.connect().await;
    let sessions = SessionRegistry::new();
    let inhibit_backend = InhibitBackend::live(Arc::clone(&wayland), sessions.clone());
    inhibit_backend
        .register(&portal_conn)
        .await
        .expect("register InhibitBackend");
    claim_name(&portal_conn, PORTAL_BUS_NAME).await;
    let inhibit_watcher = inhibit_backend.spawn_owner_disconnect_watcher(portal_conn.clone());
    let session_watcher = sessions.spawn_owner_disconnect_watcher(portal_conn.clone());

    wait_for("initial bridge connect", || {
        wayland.is_connected() && wayland.has_bridge_manager()
    })
    .await;

    let client_a = bus.connect().await;
    let inhibit_a = build_proxy(
        &client_a,
        PORTAL_BUS_NAME,
        PORTAL_OBJECT_PATH,
        PORTAL_INHIBIT_INTERFACE,
    )
    .await;

    check_version_and_flag_validation(&inhibit_a).await;

    let mut state_stream = inhibit_a
        .receive_signal("StateChanged")
        .await
        .expect("subscribe StateChanged");

    let (handle_a, sess_a) = start_client_a_inhibit_and_monitor(&inhibit_a, &server1).await;
    let (init_state, init_ss) = recv_state_changed(&mut state_stream, &sess_a).await;
    assert!(init_state == SESSION_STATE_RUNNING && !init_ss);

    check_query_end_and_lock(&server1, &inhibit_a, &sess_a, &mut state_stream).await;
    check_owner_and_disconnect_cleanup(
        bus,
        &client_a,
        &inhibit_backend,
        &sessions,
        &handle_a,
        &sess_a,
        &server1,
    )
    .await;

    let server2 = restart_server_and_verify_resync(server1, &sock_path, &wayland).await;
    check_ending_and_final_close(
        &server2,
        &client_a,
        &inhibit_backend,
        &sessions,
        &handle_a,
        &sess_a,
        &mut state_stream,
    )
    .await;

    inhibit_watcher.shutdown().await;
    session_watcher.shutdown().await;
    wayland.shutdown();
    server2.stop();
}

async fn check_version_and_flag_validation(proxy: &Proxy<'static>) {
    let version: u32 = timeout(RPC_TIMEOUT, proxy.get_property("version"))
        .await
        .expect("version timeout")
        .expect("version property");
    assert_eq!(version, INHIBIT_VERSION);

    let empty_opts: HashMap<String, OwnedValue> = HashMap::new();
    let bad_zero =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/inh/bad0").expect("h");
    assert!(
        proxy
            .call::<_, _, ()>("Inhibit", &(bad_zero, "app", "", 0_u32, &empty_opts))
            .await
            .is_err(),
        "flags=0 must be rejected"
    );
    let bad_bit =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/inh/bad16").expect("h");
    assert!(
        proxy
            .call::<_, _, ()>("Inhibit", &(bad_bit, "app", "", 16_u32, &empty_opts))
            .await
            .is_err(),
        "unknown flag bit must be rejected"
    );
}

async fn start_client_a_inhibit_and_monitor(
    inhibit_a: &Proxy<'static>,
    server: &MockBridgeServer,
) -> (OwnedObjectPath, OwnedObjectPath) {
    let handle_a =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/inh/a1").expect("ha");
    let mut opts = HashMap::new();
    opts.insert(
        "reason".to_owned(),
        OwnedValue::from(Str::from("playing video")),
    );
    timeout(
        RPC_TIMEOUT,
        inhibit_a.call::<_, _, ()>(
            "Inhibit",
            &(
                handle_a.clone(),
                "org.mozilla.firefox",
                "",
                INHIBIT_FLAG_IDLE | INHIBIT_FLAG_SUSPEND,
                &opts,
            ),
        ),
    )
    .await
    .expect("Inhibit timeout")
    .expect("Inhibit RPC");

    let mon_req =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/inh/m1").expect("mr");
    let sess_a =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/session/inh/s1").expect("sa");
    let code: u32 = timeout(
        RPC_TIMEOUT,
        inhibit_a.call(
            "CreateMonitor",
            &(mon_req, sess_a.clone(), "org.mozilla.firefox", ""),
        ),
    )
    .await
    .expect("CreateMonitor timeout")
    .expect("CreateMonitor RPC");
    assert_eq!(code, PORTAL_RESPONSE_SUCCESS);

    wait_for("bridge received client A inhibit and monitor", || {
        let snap = server.snapshot();
        snap.inhibits.len() == 1
            && snap.inhibits[0].app_id == "org.mozilla.firefox"
            && snap.inhibits[0].reason == "playing video"
            && snap.inhibits[0].flags == (InhibitFlag::Idle as u32 | InhibitFlag::Suspend as u32)
            && snap.monitor_count == 1
    })
    .await;

    (handle_a, sess_a)
}

async fn check_query_end_and_lock(
    server: &MockBridgeServer,
    inhibit_a: &Proxy<'static>,
    sess_a: &OwnedObjectPath,
    stream: &mut zbus::proxy::SignalStream<'_>,
) {
    server.set_session_state(SessionState::QueryEnd);
    let mut seen_query_end = false;
    while !seen_query_end {
        let (st, _) = recv_state_changed(stream, sess_a).await;
        seen_query_end = st == SESSION_STATE_QUERY_END;
    }

    timeout(
        RPC_TIMEOUT,
        inhibit_a.call::<_, _, ()>("QueryEndResponse", &(sess_a.clone(),)),
    )
    .await
    .expect("QueryEndResponse timeout")
    .expect("QueryEndResponse RPC");
    wait_for("bridge received QueryEndResponse", || {
        server.snapshot().query_end_responses == 1
    })
    .await;

    server.set_screensaver_active(true);
    let (st, ss) = recv_state_changed(stream, sess_a).await;
    assert_eq!(st, SESSION_STATE_QUERY_END);
    assert!(ss);
}

async fn check_owner_and_disconnect_cleanup(
    bus: &PrivateDbusDaemon,
    _client_a: &Connection,
    inhibit_backend: &InhibitBackend,
    sessions: &SessionRegistry,
    handle_a: &OwnedObjectPath,
    sess_a: &OwnedObjectPath,
    server: &MockBridgeServer,
) {
    let client_b = bus.connect().await;
    let inhibit_b = build_proxy(
        &client_b,
        PORTAL_BUS_NAME,
        PORTAL_OBJECT_PATH,
        PORTAL_INHIBIT_INTERFACE,
    )
    .await;

    // Client B must not be able to close Client A's inhibit or answer A's monitor.
    let req_a_from_b = Proxy::new(
        &client_b,
        PORTAL_BUS_NAME,
        handle_a.clone(),
        PORTAL_REQUEST_INTERFACE,
    )
    .await
    .expect("build proxy for handle A");
    assert!(req_a_from_b.call::<_, _, ()>("Close", &()).await.is_err());
    assert!(
        inhibit_b
            .call::<_, _, ()>("QueryEndResponse", &(sess_a.clone(),))
            .await
            .is_err()
    );

    // Client B creates an inhibit + monitor and then disconnects abruptly.
    let handle_b =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/inh/b1").expect("hb");
    let mon_b_req =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/inh/mb").expect("mb");
    let sess_b =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/session/inh/sb").expect("sb");
    let empty_opts: HashMap<String, OwnedValue> = HashMap::new();
    inhibit_b
        .call::<_, _, ()>(
            "Inhibit",
            &(
                handle_b,
                "com.valvesoftware.Steam",
                "",
                INHIBIT_FLAG_LOGOUT | INHIBIT_FLAG_USER_SWITCH,
                &empty_opts,
            ),
        )
        .await
        .expect("client B Inhibit");
    let code: u32 = inhibit_b
        .call(
            "CreateMonitor",
            &(mon_b_req, sess_b, "com.valvesoftware.Steam", ""),
        )
        .await
        .expect("client B CreateMonitor");
    assert_eq!(code, PORTAL_RESPONSE_SUCCESS);

    wait_for("bridge has both clients", || {
        let snap = server.snapshot();
        snap.inhibits.len() == 2 && snap.monitor_count == 2
    })
    .await;

    drop(inhibit_b);
    drop(req_a_from_b);
    drop(client_b);

    wait_for("client B disconnect cleanup", || {
        let snap = server.snapshot();
        inhibit_backend.active_inhibit_count() == 1
            && sessions.active_count() == 1
            && snap.inhibits.len() == 1
            && snap.monitor_count == 1
            && snap.destroyed_inhibits >= 1
            && snap.destroyed_monitors >= 1
    })
    .await;
}

async fn restart_server_and_verify_resync(
    server1: MockBridgeServer,
    sock_path: &Path,
    wayland: &PortalWaylandClient,
) -> MockBridgeServer {
    let before = wayland.connect_count();
    server1.stop();

    let server2 = MockBridgeServer::spawn(sock_path);
    wait_for(
        "reconnect and full state resync on restarted compositor",
        || {
            let snap = server2.snapshot();
            wayland.connect_count() > before
                && wayland.has_bridge_manager()
                && snap.inhibits.len() == 1
                && snap.inhibits[0].app_id == "org.mozilla.firefox"
                && snap.inhibits[0].flags == (INHIBIT_FLAG_IDLE | INHIBIT_FLAG_SUSPEND)
                && snap.monitor_count == 1
        },
    )
    .await;
    server2
}

async fn check_ending_and_final_close(
    server: &MockBridgeServer,
    client_a: &Connection,
    inhibit_backend: &InhibitBackend,
    sessions: &SessionRegistry,
    handle_a: &OwnedObjectPath,
    sess_a: &OwnedObjectPath,
    stream: &mut zbus::proxy::SignalStream<'_>,
) {
    server.set_session_state(SessionState::Ending);
    let mut saw_ending = false;
    while !saw_ending {
        let (st, _) = recv_state_changed(stream, sess_a).await;
        saw_ending = st == SESSION_STATE_ENDING;
    }

    let req_a = Proxy::new(
        client_a,
        PORTAL_BUS_NAME,
        handle_a.clone(),
        PORTAL_REQUEST_INTERFACE,
    )
    .await
    .expect("build proxy for handle A");
    req_a
        .call::<_, _, ()>("Close", &())
        .await
        .expect("Request.Close on handle A");
    assert_eq!(inhibit_backend.active_inhibit_count(), 0);

    let sess_proxy = Proxy::new(
        client_a,
        PORTAL_BUS_NAME,
        sess_a.clone(),
        PORTAL_SESSION_INTERFACE,
    )
    .await
    .expect("build proxy for session A");
    sess_proxy
        .call::<_, _, ()>("Close", &())
        .await
        .expect("Session.Close on sess A");
    assert_eq!(sessions.active_count(), 0);

    wait_for("restarted bridge cleaned up remaining handles", || {
        let snap = server.snapshot();
        snap.inhibits.is_empty() && snap.monitor_count == 0
    })
    .await;
}
