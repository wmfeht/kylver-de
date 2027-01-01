// SPDX-License-Identifier: MIT

use std::{
    collections::HashMap,
    future::poll_fn,
    io::{BufRead, BufReader},
    os::{
        fd::AsFd,
        unix::net::{UnixListener, UnixStream},
    },
    pin::Pin,
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use kylver_compositor::{
    portal_bridge::{MAX_PORTAL_INHIBIT_HANDLES, MAX_PORTAL_SESSION_MONITORS},
    security_context::SecurityContextHost,
    state::ClientState,
};
use kylver_core::Action;
use kylver_portal::{
    InhibitBackend, PORTAL_BUS_NAME, PORTAL_INHIBIT_INTERFACE, PORTAL_OBJECT_PATH,
    PortalWaylandClient, SessionRegistry,
    inhibit::{
        INHIBIT_FLAG_IDLE, INHIBIT_FLAG_LOGOUT, INHIBIT_FLAG_SUSPEND, INHIBIT_FLAG_USER_SWITCH,
        INHIBIT_VERSION, SESSION_STATE_QUERY_END, SESSION_STATE_RUNNING,
    },
    request::{PORTAL_REQUEST_INTERFACE, PORTAL_RESPONSE_SUCCESS},
};
use kylver_protocol::wayland::client::{
    kylver_portal_bridge_manager_v1::InhibitFlag, kylver_portal_inhibit_v1::KylverPortalInhibitV1,
    kylver_portal_session_monitor_v1::KylverPortalSessionMonitorV1,
};
use tempfile::TempDir;
use wayland_client::{Connection, EventQueue, Proxy, backend::protocol::ProtocolError};
use zbus::{
    Proxy as DbusProxy,
    export::futures_core::Stream,
    zvariant::{OwnedObjectPath, OwnedValue, Str},
};

use super::clients::{BridgePeer, CompositorServer, RegistryOnlyClient};

const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

struct DbusDaemonGuard {
    child: Child,
    address: String,
}

impl DbusDaemonGuard {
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
            .map_err(|e| format!("spawn dbus-daemon failed: {e}"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "dbus-daemon missing stdout".to_owned())?;
        let mut address = String::new();
        BufReader::new(stdout)
            .read_line(&mut address)
            .map_err(|e| format!("read dbus-daemon address failed: {e}"))?;
        let address = address.trim().to_owned();
        if address.is_empty() {
            let _ = child.kill();
            let _ = child.wait();
            return Err("dbus-daemon returned empty address".to_owned());
        }
        Ok(Self { child, address })
    }
}

impl Drop for DbusDaemonGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn expect_protocol_error(
    peer: &mut BridgePeer,
    server: &mut CompositorServer,
    expected_code: u32,
    expected_iface: &str,
    label: &str,
) -> Result<(), (String, String)> {
    let _ = peer.conn.flush();
    for _ in 0..4 {
        let _ = server.pump_once();
        let _ = peer.queue.dispatch_pending(&mut peer.state);
        if let Some(guard) = peer.queue.prepare_read() {
            let _ = guard.read();
        }
        let _ = peer.queue.dispatch_pending(&mut peer.state);
        if let Some(ProtocolError {
            code,
            object_interface,
            ..
        }) = peer.conn.protocol_error()
        {
            if code != expected_code || object_interface != expected_iface {
                return Err((
                    "protocol-error-mismatch".to_owned(),
                    format!(
                        "{label}: expected code={expected_code} iface={expected_iface}, got code={code} iface={object_interface}"
                    ),
                ));
            }
            return Ok(());
        }
    }
    Err((
        "missing-protocol-error".to_owned(),
        format!("{label}: expected protocol error {expected_code} on {expected_iface}"),
    ))
}

pub fn probe_protocol_errors(
    server: &mut CompositorServer,
    base_inhibits: usize,
) -> Result<(), (String, String)> {
    for bad_flags in [0_u32, 16_u32, InhibitFlag::Idle as u32 | 32_u32] {
        let mut peer = BridgePeer::connect(server).map_err(|e| ("probe-connect".to_owned(), e))?;
        let mgr = peer
            .manager()
            .map_err(|e| ("probe-manager".to_owned(), e))?;
        let _handle = mgr.create_inhibit_handle(
            "bad.app".to_owned(),
            "invalid".to_owned(),
            bad_flags,
            &peer.qh,
            (),
        );
        expect_protocol_error(
            &mut peer,
            server,
            0,
            mgr.id().interface().name,
            &format!("invalid_flags={bad_flags}"),
        )?;
        drop(peer);
        server
            .pump_once()
            .map_err(|e| ("probe-cleanup".to_owned(), e))?;
        let count = server.state.idle_tracker.portal_inhibitor_count();
        if count != base_inhibits {
            return Err((
                "invalid-flags-leaked".to_owned(),
                format!(
                    "flags={bad_flags} left portal_inhibitor_count={count}, expected {base_inhibits}"
                ),
            ));
        }
    }
    Ok(())
}

pub fn probe_sandbox_gating(server: &mut CompositorServer) -> Result<(), (String, String)> {
    let dir = TempDir::new().map_err(|e| ("sandbox-tmp".to_owned(), e.to_string()))?;
    let sandbox_sock = dir.path().join("sandbox.sock");
    let listener = UnixListener::bind(&sandbox_sock)
        .map_err(|e| ("sandbox-bind".to_owned(), e.to_string()))?;
    let (close_read, close_write) =
        std::io::pipe().map_err(|e| ("sandbox-pipe".to_owned(), e.to_string()))?;
    let mut sec_host =
        SecurityContextHost::new().map_err(|e| ("sec-ctx-host".to_owned(), e.to_string()))?;
    let mut host = BridgePeer::connect(server).map_err(|e| ("sandbox-host".to_owned(), e))?;
    let sec_mgr = host.state.sec_ctx_mgr.clone().ok_or_else(|| {
        (
            "sandbox-no-mgr".to_owned(),
            "missing wp_security_context_manager_v1".to_owned(),
        )
    })?;
    let ctx = sec_mgr.create_listener(listener.as_fd(), close_read.as_fd(), &host.qh, ());
    ctx.set_sandbox_engine("flatpak".to_owned());
    ctx.set_app_id("org.example.Sandboxed".to_owned());
    ctx.set_instance_id("tear-01".to_owned());
    ctx.commit();
    ctx.destroy();
    drop(listener);
    drop(close_read);

    host.pump(server)
        .map_err(|e| ("sandbox-commit".to_owned(), e))?;
    let dh = server.display.handle();
    sec_host.poll(&mut server.state, &dh);

    let sbx_stream = UnixStream::connect(&sandbox_sock)
        .map_err(|e| ("sandbox-conn".to_owned(), e.to_string()))?;
    let sbx_conn = Connection::from_socket(sbx_stream)
        .map_err(|e| ("sandbox-wl".to_owned(), e.to_string()))?;
    let mut sbx_q: EventQueue<RegistryOnlyClient> = sbx_conn.new_event_queue();
    let sbx_qh = sbx_q.handle();
    let _sbx_reg = sbx_conn.display().get_registry(&sbx_qh, ());
    let mut sbx_state = RegistryOnlyClient::default();
    let _ = sbx_conn.flush();
    for _ in 0..8 {
        sec_host.poll(&mut server.state, &dh);
        let _ = server.pump_once();
        let _ = sbx_q.dispatch_pending(&mut sbx_state);
        if let Some(guard) = sbx_q.prepare_read() {
            let _ = guard.read();
        }
        let _ = sbx_q.dispatch_pending(&mut sbx_state);
    }

    if !sbx_state.globals.contains("wl_compositor") {
        return Err((
            "sandbox-missing-standard".to_owned(),
            format!(
                "sandboxed client missing wl_compositor: {:?}",
                sbx_state.globals
            ),
        ));
    }
    if sbx_state
        .globals
        .contains("kylver_portal_bridge_manager_v1")
    {
        return Err((
            "sandbox-bridge-exposed".to_owned(),
            "sandboxed client must not see kylver_portal_bridge_manager_v1".to_owned(),
        ));
    }
    drop(sbx_conn);
    drop(close_write);
    sec_host.poll(&mut server.state, &dh);
    host.pump(server)
        .map_err(|e| ("sandbox-teardown".to_owned(), e))?;
    let (global_name, global_version) =
        crate::wayland_util::find_portal_bridge_global(&mut server.display, &mut server.state)?;
    crate::wayland_util::assert_client_cannot_see_or_bind_portal_bridge(
        &mut server.display,
        &mut server.state,
        ClientState::default(),
        "unsandboxed-non-portal",
        global_name,
        global_version,
    )?;
    crate::wayland_util::assert_client_cannot_see_or_bind_portal_bridge(
        &mut server.display,
        &mut server.state,
        ClientState::trusted_shell(),
        "trusted-shell-non-portal",
        global_name,
        global_version,
    )?;
    Ok(())
}

pub fn probe_bridge_caps(
    server: &mut CompositorServer,
    base_inhibits: usize,
    base_monitors: usize,
) -> Result<(), (String, String)> {
    let mut peer = BridgePeer::connect(server).map_err(|e| ("caps-connect".to_owned(), e))?;
    let mgr = peer.manager().map_err(|e| ("caps-manager".to_owned(), e))?;
    let remaining_handles = MAX_PORTAL_INHIBIT_HANDLES.saturating_sub(base_inhibits);
    let mut handles: Vec<KylverPortalInhibitV1> = Vec::with_capacity(remaining_handles);
    for idx in 0..remaining_handles {
        handles.push(mgr.create_inhibit_handle(
            format!("app-{idx}"),
            "cap".to_owned(),
            InhibitFlag::Logout as u32,
            &peer.qh,
            (),
        ));
    }
    peer.pump(server)
        .map_err(|e| ("caps-fill-handles".to_owned(), e))?;
    if server.state.idle_tracker.portal_inhibitor_count() != MAX_PORTAL_INHIBIT_HANDLES {
        return Err((
            "caps-handle-count".to_owned(),
            format!(
                "expected {MAX_PORTAL_INHIBIT_HANDLES}, got {}",
                server.state.idle_tracker.portal_inhibitor_count()
            ),
        ));
    }
    let _overflow = mgr.create_inhibit_handle(
        "overflow".to_owned(),
        "cap".to_owned(),
        InhibitFlag::Logout as u32,
        &peer.qh,
        (),
    );
    expect_protocol_error(
        &mut peer,
        server,
        1,
        mgr.id().interface().name,
        "handle limit_exceeded",
    )?;
    drop(handles);
    drop(peer);
    server
        .pump_once()
        .map_err(|e| ("caps-cleanup-handles".to_owned(), e))?;
    if server.state.idle_tracker.portal_inhibitor_count() != base_inhibits {
        return Err((
            "caps-handle-leak".to_owned(),
            format!(
                "expected {base_inhibits} after disconnect, got {}",
                server.state.idle_tracker.portal_inhibitor_count()
            ),
        ));
    }

    let mut mon_peer =
        BridgePeer::connect(server).map_err(|e| ("caps-mon-connect".to_owned(), e))?;
    let mon_mgr = mon_peer
        .manager()
        .map_err(|e| ("caps-mon-manager".to_owned(), e))?;
    let remaining_monitors = MAX_PORTAL_SESSION_MONITORS.saturating_sub(base_monitors);
    let mut monitors: Vec<KylverPortalSessionMonitorV1> = Vec::with_capacity(remaining_monitors);
    for _ in 0..remaining_monitors {
        monitors.push(mon_mgr.create_session_monitor(&mon_peer.qh, ()));
    }
    mon_peer
        .pump(server)
        .map_err(|e| ("caps-fill-monitors".to_owned(), e))?;
    if server.state.portal_bridge.monitor_count() != MAX_PORTAL_SESSION_MONITORS {
        return Err((
            "caps-monitor-count".to_owned(),
            format!(
                "expected {MAX_PORTAL_SESSION_MONITORS}, got {}",
                server.state.portal_bridge.monitor_count()
            ),
        ));
    }
    let _overflow_mon = mon_mgr.create_session_monitor(&mon_peer.qh, ());
    expect_protocol_error(
        &mut mon_peer,
        server,
        1,
        mon_mgr.id().interface().name,
        "monitor limit_exceeded",
    )?;
    drop(monitors);
    drop(mon_peer);
    server
        .pump_once()
        .map_err(|e| ("caps-cleanup-monitors".to_owned(), e))?;
    if server.state.portal_bridge.monitor_count() != base_monitors {
        return Err((
            "caps-monitor-leak".to_owned(),
            format!(
                "expected {base_monitors} after disconnect, got {}",
                server.state.portal_bridge.monitor_count()
            ),
        ));
    }
    Ok(())
}

pub fn probe_monitor_create_close_race() -> Result<(), (String, String)> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|e| ("race-rt".to_owned(), e.to_string()))?;
    let dir = TempDir::new().map_err(|e| ("race-tmp".to_owned(), e.to_string()))?;
    let sock_path = dir.path().join("race.sock");
    let mut server = CompositorServer::start(sock_path.clone(), "tear-inhibit-race")
        .map_err(|e| ("race-server".to_owned(), e))?;
    let wayland = Arc::new(
        PortalWaylandClient::connect_socket(sock_path)
            .map_err(|e| ("race-wl".to_owned(), e.to_string()))?,
    );
    server
        .pump_until(PROBE_TIMEOUT, |_| {
            wayland.is_connected() && wayland.has_bridge_manager()
        })
        .map_err(|e| ("race-connect".to_owned(), e))?;
    let sessions = SessionRegistry::new();
    let backend = InhibitBackend::live(Arc::clone(&wayland), sessions.clone());

    let stop = Arc::new(AtomicBool::new(false));
    let stop_worker = Arc::clone(&stop);
    let backend_worker = backend.clone();
    let sessions_worker = sessions.clone();
    let worker = thread::spawn(move || {
        rt.block_on(async move {
            for idx in 0..24_u32 {
                let handle = OwnedObjectPath::try_from(format!(
                    "/org/freedesktop/portal/desktop/request/race{idx}"
                ))
                .expect("handle");
                let sess = OwnedObjectPath::try_from(format!(
                    "/org/freedesktop/portal/desktop/session/race{idx}"
                ))
                .expect("sess");
                let owner = format!(":1.{}", 500 + idx);
                let b = backend_worker.clone();
                let s = sessions_worker.clone();
                let o1 = owner.clone();
                let o2 = owner;
                let t1 = tokio::spawn(async move {
                    let _ = b
                        .create_monitor(
                            None,
                            Some(o1),
                            handle,
                            sess,
                            "race".to_owned(),
                            String::new(),
                        )
                        .await;
                });
                let t2 = tokio::spawn(async move {
                    let _ = s.close_sessions_for_owner(&o2).await;
                });
                let _ = tokio::join!(t1, t2);
                let _ = sessions_worker.close_all().await;
            }
            stop_worker.store(true, Ordering::Release);
        });
    });

    while !stop.load(Ordering::Acquire) {
        server
            .pump_once()
            .map_err(|e| ("race-pump".to_owned(), e))?;
        thread::sleep(Duration::from_millis(1));
    }
    worker
        .join()
        .map_err(|_| ("race-join".to_owned(), "race worker panicked".to_owned()))?;
    server
        .pump_ms(Duration::from_millis(40))
        .map_err(|e| ("race-settle".to_owned(), e))?;
    let leaked_monitors = server.state.portal_bridge.monitor_count();
    wayland.shutdown();
    if leaked_monitors != 0 {
        return Err((
            "monitor-create-close-leak".to_owned(),
            format!("leaked {leaked_monitors} compositor monitors after create/close race"),
        ));
    }
    Ok(())
}

async fn next_state_changed(
    stream: &mut zbus::proxy::SignalStream<'_>,
    expected_sess: &OwnedObjectPath,
) -> Result<(u32, bool), String> {
    let deadline = Instant::now() + PROBE_TIMEOUT;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let item = tokio::time::timeout(
            remaining,
            poll_fn(|cx| Pin::new(&mut *stream).poll_next(cx)),
        )
        .await
        .map_err(|_| "StateChanged signal timed out".to_owned())?
        .ok_or_else(|| "StateChanged stream ended".to_owned())?;
        let (sess, map): (OwnedObjectPath, HashMap<String, OwnedValue>) = item
            .body()
            .deserialize()
            .map_err(|e| format!("decode StateChanged failed: {e}"))?;
        if &sess != expected_sess {
            continue;
        }
        let st: u32 = map
            .get("session-state")
            .ok_or_else(|| "missing session-state".to_owned())?
            .try_into()
            .map_err(|e| format!("session-state decode failed: {e}"))?;
        let ss: bool = map
            .get("screensaver-active")
            .ok_or_else(|| "missing screensaver-active".to_owned())?
            .try_into()
            .map_err(|e| format!("screensaver-active decode failed: {e}"))?;
        return Ok((st, ss));
    }
}

async fn run_dbus_wire_client(
    address: &str,
    wayland: Arc<PortalWaylandClient>,
    trigger_query_end: Arc<AtomicBool>,
    trigger_lock: Arc<AtomicBool>,
    saw_initial_sync: Arc<AtomicBool>,
    saw_disconnect_ready: Arc<AtomicBool>,
) -> Result<(), String> {
    let portal_conn = zbus::connection::Builder::address(address)
        .map_err(|e| e.to_string())?
        .build()
        .await
        .map_err(|e| e.to_string())?;
    let sessions = SessionRegistry::new();
    let backend = InhibitBackend::live(Arc::clone(&wayland), sessions.clone());
    backend
        .register(&portal_conn)
        .await
        .map_err(|e| e.to_string())?;
    let dbus_proxy = zbus::fdo::DBusProxy::new(&portal_conn)
        .await
        .map_err(|e| e.to_string())?;
    let wkn = zbus::names::WellKnownName::try_from(PORTAL_BUS_NAME).map_err(|e| e.to_string())?;
    let _ = dbus_proxy
        .request_name(wkn, zbus::fdo::RequestNameFlags::DoNotQueue.into())
        .await
        .map_err(|e| e.to_string())?;
    let inhibit_watcher = backend.spawn_owner_disconnect_watcher(portal_conn.clone());
    let sess_watcher = sessions.spawn_owner_disconnect_watcher(portal_conn.clone());

    let client_a = zbus::connection::Builder::address(address)
        .map_err(|e| e.to_string())?
        .build()
        .await
        .map_err(|e| e.to_string())?;
    let proxy_a = DbusProxy::new(
        &client_a,
        PORTAL_BUS_NAME,
        PORTAL_OBJECT_PATH,
        PORTAL_INHIBIT_INTERFACE,
    )
    .await
    .map_err(|e| e.to_string())?;
    let version: u32 = proxy_a
        .get_property("version")
        .await
        .map_err(|e| e.to_string())?;
    if version != INHIBIT_VERSION {
        return Err(format!("expected version {INHIBIT_VERSION}, got {version}"));
    }
    let empty_opts: HashMap<String, OwnedValue> = HashMap::new();
    let bad_h = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/dw_bad")
        .map_err(|e| e.to_string())?;
    if proxy_a
        .call::<_, _, ()>("Inhibit", &(bad_h, "bad", "", 0_u32, &empty_opts))
        .await
        .is_ok()
    {
        return Err("D-Bus Inhibit accepted flags=0".to_owned());
    }
    let mut stream = proxy_a
        .receive_signal("StateChanged")
        .await
        .map_err(|e| e.to_string())?;

    let handle_a = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/dw_a")
        .map_err(|e| e.to_string())?;
    let mut opts = HashMap::new();
    opts.insert("reason".to_owned(), OwnedValue::from(Str::from("video")));
    proxy_a
        .call::<_, _, ()>(
            "Inhibit",
            &(
                handle_a.clone(),
                "org.tear.Player",
                "",
                INHIBIT_FLAG_IDLE | INHIBIT_FLAG_SUSPEND,
                &opts,
            ),
        )
        .await
        .map_err(|e| e.to_string())?;
    let mon_req = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/dw_mr")
        .map_err(|e| e.to_string())?;
    let sess_a = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/session/dw_sa")
        .map_err(|e| e.to_string())?;
    let code: u32 = proxy_a
        .call(
            "CreateMonitor",
            &(mon_req, sess_a.clone(), "org.tear.Player", ""),
        )
        .await
        .map_err(|e| e.to_string())?;
    if code != PORTAL_RESPONSE_SUCCESS {
        return Err(format!("CreateMonitor returned {code}"));
    }
    let (init_st, init_ss) = next_state_changed(&mut stream, &sess_a).await?;
    if init_st != SESSION_STATE_RUNNING || init_ss {
        return Err(format!(
            "unexpected initial StateChanged ({init_st}, {init_ss})"
        ));
    }
    saw_initial_sync.store(true, Ordering::Release);

    trigger_query_end.store(true, Ordering::Release);
    loop {
        let (st, _) = next_state_changed(&mut stream, &sess_a).await?;
        if st == SESSION_STATE_QUERY_END {
            break;
        }
    }
    proxy_a
        .call::<_, _, ()>("QueryEndResponse", &(sess_a.clone(),))
        .await
        .map_err(|e| e.to_string())?;

    trigger_lock.store(true, Ordering::Release);
    loop {
        let (_, ss) = next_state_changed(&mut stream, &sess_a).await?;
        if ss {
            break;
        }
    }

    let client_b = zbus::connection::Builder::address(address)
        .map_err(|e| e.to_string())?
        .build()
        .await
        .map_err(|e| e.to_string())?;
    let req_a_from_b = DbusProxy::new(
        &client_b,
        PORTAL_BUS_NAME,
        handle_a.clone(),
        PORTAL_REQUEST_INTERFACE,
    )
    .await
    .map_err(|e| e.to_string())?;
    if req_a_from_b.call::<_, _, ()>("Close", &()).await.is_ok() {
        return Err("non-owner closed client A Request".to_owned());
    }
    let proxy_b = DbusProxy::new(
        &client_b,
        PORTAL_BUS_NAME,
        PORTAL_OBJECT_PATH,
        PORTAL_INHIBIT_INTERFACE,
    )
    .await
    .map_err(|e| e.to_string())?;
    if proxy_b
        .call::<_, _, ()>("QueryEndResponse", &(sess_a.clone(),))
        .await
        .is_ok()
    {
        return Err("non-owner answered client A QueryEndResponse".to_owned());
    }
    let handle_b = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/dw_b")
        .map_err(|e| e.to_string())?;
    let mon_b = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/dw_mb")
        .map_err(|e| e.to_string())?;
    let sess_b = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/session/dw_sb")
        .map_err(|e| e.to_string())?;
    proxy_b
        .call::<_, _, ()>(
            "Inhibit",
            &(
                handle_b,
                "org.tear.Game",
                "",
                INHIBIT_FLAG_LOGOUT | INHIBIT_FLAG_USER_SWITCH,
                &empty_opts,
            ),
        )
        .await
        .map_err(|e| e.to_string())?;
    let _: u32 = proxy_b
        .call("CreateMonitor", &(mon_b, sess_b, "org.tear.Game", ""))
        .await
        .map_err(|e| e.to_string())?;
    saw_disconnect_ready.store(true, Ordering::Release);
    drop(proxy_b);
    drop(req_a_from_b);
    drop(client_b);

    let deadline = Instant::now() + PROBE_TIMEOUT;
    while backend.active_inhibit_count() != 1 || sessions.active_count() != 1 {
        if Instant::now() >= deadline {
            return Err(format!(
                "disconnect cleanup timed out: inhibits={} sessions={}",
                backend.active_inhibit_count(),
                sessions.active_count()
            ));
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    let req_a = DbusProxy::new(
        &client_a,
        PORTAL_BUS_NAME,
        handle_a,
        PORTAL_REQUEST_INTERFACE,
    )
    .await
    .map_err(|e| e.to_string())?;
    req_a
        .call::<_, _, ()>("Close", &())
        .await
        .map_err(|e| e.to_string())?;
    if backend.active_inhibit_count() != 0 {
        return Err("Request.Close did not synchronously clear inhibit".to_owned());
    }
    backend.close_all().await;
    sessions.close_all().await;
    inhibit_watcher.shutdown().await;
    sess_watcher.shutdown().await;
    Ok(())
}

pub fn probe_dbus_wire() -> Result<(), (String, String)> {
    let dbus = DbusDaemonGuard::spawn().map_err(|e| ("dbus-spawn".to_owned(), e))?;
    let dir = TempDir::new().map_err(|e| ("dbus-tmp".to_owned(), e.to_string()))?;
    let sock_path = dir.path().join("dbus-wire.sock");
    let mut server = CompositorServer::start(sock_path.clone(), "tear-inhibit-dbus")
        .map_err(|e| ("dbus-server".to_owned(), e))?;
    let wayland = Arc::new(
        PortalWaylandClient::connect_socket(sock_path)
            .map_err(|e| ("dbus-wl".to_owned(), e.to_string()))?,
    );
    server
        .pump_until(PROBE_TIMEOUT, |_| {
            wayland.is_connected() && wayland.has_bridge_manager()
        })
        .map_err(|e| ("dbus-wl-connect".to_owned(), e))?;

    let done = Arc::new(AtomicBool::new(false));
    let trigger_qe = Arc::new(AtomicBool::new(false));
    let trigger_lock = Arc::new(AtomicBool::new(false));
    let saw_init = Arc::new(AtomicBool::new(false));
    let saw_dc_ready = Arc::new(AtomicBool::new(false));

    let done_t = Arc::clone(&done);
    let wl_t = Arc::clone(&wayland);
    let qe_t = Arc::clone(&trigger_qe);
    let lock_t = Arc::clone(&trigger_lock);
    let init_t = Arc::clone(&saw_init);
    let dc_t = Arc::clone(&saw_dc_ready);
    let addr = dbus.address.clone();

    let worker = thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        let res = rt.block_on(run_dbus_wire_client(
            &addr, wl_t, qe_t, lock_t, init_t, dc_t,
        ));
        done_t.store(true, Ordering::Release);
        res
    });

    let mut sent_qe = false;
    let mut sent_lock = false;
    let deadline = Instant::now() + PROBE_TIMEOUT + Duration::from_secs(2);
    while !done.load(Ordering::Acquire) {
        server
            .pump_once()
            .map_err(|e| ("dbus-pump".to_owned(), e))?;
        if !sent_qe && trigger_qe.load(Ordering::Acquire) {
            sent_qe = true;
            let _ = server.state.begin_portal_query_end();
        }
        if !sent_lock && trigger_lock.load(Ordering::Acquire) {
            sent_lock = true;
            server.state.dispatch(Action::LockSession);
        }
        if Instant::now() >= deadline {
            wayland.shutdown();
            return Err((
                "dbus-timeout".to_owned(),
                "dbus wire probe timed out".to_owned(),
            ));
        }
        thread::sleep(Duration::from_millis(2));
    }
    let res = worker.join().map_err(|_| {
        (
            "dbus-join".to_owned(),
            "dbus probe thread panicked".to_owned(),
        )
    })?;
    server
        .pump_ms(Duration::from_millis(30))
        .map_err(|e| ("dbus-settle".to_owned(), e))?;
    let remaining_inhibits = server.state.idle_tracker.portal_inhibitor_count();
    let remaining_monitors = server.state.portal_bridge.monitor_count();
    wayland.shutdown();
    res.map_err(|e| ("dbus-wire".to_owned(), e))?;
    if !saw_init.load(Ordering::Acquire) || !saw_dc_ready.load(Ordering::Acquire) {
        return Err(("dbus-incomplete".to_owned(), "probe ended early".to_owned()));
    }
    if remaining_inhibits != 0 || remaining_monitors != 0 {
        return Err((
            "dbus-cleanup-leak".to_owned(),
            format!("leaked inhibits={remaining_inhibits} monitors={remaining_monitors}"),
        ));
    }
    Ok(())
}

struct EphemeralBridgeState;

impl smithay::reexports::wayland_server::GlobalDispatch<
    kylver_protocol::wayland::server::kylver_portal_bridge_manager_v1::KylverPortalBridgeManagerV1,
    (),
> for EphemeralBridgeState {
    fn bind(
        _state: &mut Self,
        _handle: &smithay::reexports::wayland_server::DisplayHandle,
        _client: &smithay::reexports::wayland_server::Client,
        resource: smithay::reexports::wayland_server::New<
            kylver_protocol::wayland::server::kylver_portal_bridge_manager_v1::KylverPortalBridgeManagerV1,
        >,
        _global_data: &(),
        data_init: &mut smithay::reexports::wayland_server::DataInit<'_, Self>,
    ) {
        let _ = data_init.init(resource, ());
    }
}

impl smithay::reexports::wayland_server::Dispatch<
    kylver_protocol::wayland::server::kylver_portal_bridge_manager_v1::KylverPortalBridgeManagerV1,
    (),
> for EphemeralBridgeState {
    fn request(
        _state: &mut Self,
        _client: &smithay::reexports::wayland_server::Client,
        _resource: &kylver_protocol::wayland::server::kylver_portal_bridge_manager_v1::KylverPortalBridgeManagerV1,
        _request: kylver_protocol::wayland::server::kylver_portal_bridge_manager_v1::Request,
        _data: &(),
        _dhandle: &smithay::reexports::wayland_server::DisplayHandle,
        _data_init: &mut smithay::reexports::wayland_server::DataInit<'_, Self>,
    ) {
    }
}

struct EphemeralClientData;

impl smithay::reexports::wayland_server::backend::ClientData for EphemeralClientData {
    fn initialized(&self, _client_id: smithay::reexports::wayland_server::backend::ClientId) {}
    fn disconnected(
        &self,
        _client_id: smithay::reexports::wayland_server::backend::ClientId,
        _reason: smithay::reexports::wayland_server::backend::DisconnectReason,
    ) {
    }
}

fn probe_same_batch_global_add_remove() -> Result<(), (String, String)> {
    let dir = TempDir::new().map_err(|e| ("batch-tmp".to_owned(), e.to_string()))?;
    let sock_path = dir.path().join("batch.sock");
    let listener =
        UnixListener::bind(&sock_path).map_err(|e| ("batch-bind".to_owned(), e.to_string()))?;
    listener
        .set_nonblocking(true)
        .map_err(|e| ("batch-nb".to_owned(), e.to_string()))?;
    let mut display: smithay::reexports::wayland_server::Display<EphemeralBridgeState> =
        smithay::reexports::wayland_server::Display::new()
            .map_err(|e| ("batch-disp".to_owned(), e.to_string()))?;
    let mut dh = display.handle();
    let gid = dh.create_global::<
        EphemeralBridgeState,
        kylver_protocol::wayland::server::kylver_portal_bridge_manager_v1::KylverPortalBridgeManagerV1,
        (),
    >(4, ());
    let mut state = EphemeralBridgeState;
    let wayland = Arc::new(
        PortalWaylandClient::connect_socket(sock_path)
            .map_err(|e| ("batch-wl".to_owned(), e.to_string()))?,
    );
    let mut removed = false;
    let deadline = Instant::now() + PROBE_TIMEOUT;
    while !removed && Instant::now() < deadline {
        if let Ok((stream, _)) = listener.accept() {
            let _ = dh.insert_client(stream, Arc::new(EphemeralClientData));
            // Dispatch get_registry, then remove global in the same flush before client reads it.
            let _ = display.dispatch_clients(&mut state);
            dh.remove_global::<EphemeralBridgeState>(gid.clone());
            let _ = display.flush_clients();
            removed = true;
        }
        let _ = display.dispatch_clients(&mut state);
        let _ = display.flush_clients();
        thread::sleep(Duration::from_millis(2));
    }
    thread::sleep(Duration::from_millis(40));
    let has_mgr = wayland.has_bridge_manager();
    let ver = wayland.bridge_manager_version();
    wayland.shutdown();
    if has_mgr && ver == 0 {
        return Err((
            "batch-add-remove-wedged".to_owned(),
            "same-batch Global+GlobalRemove left has_bridge_manager=true with version=0".to_owned(),
        ));
    }
    Ok(())
}

pub fn probe_stale_inhibit_and_monitor() -> Result<(), (String, String)> {
    probe_same_batch_global_add_remove()?;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|e| ("stale-rt".to_owned(), e.to_string()))?;
    let dir = TempDir::new().map_err(|e| ("stale-tmp".to_owned(), e.to_string()))?;
    let sock_path = dir.path().join("stale.sock");
    let mut server = CompositorServer::start(sock_path.clone(), "tear-inhibit-stale")
        .map_err(|e| ("stale-server".to_owned(), e))?;
    let wayland = Arc::new(
        PortalWaylandClient::connect_socket(sock_path)
            .map_err(|e| ("stale-wl".to_owned(), e.to_string()))?,
    );
    server
        .pump_until(PROBE_TIMEOUT, |_| {
            wayland.is_connected() && wayland.has_bridge_manager()
        })
        .map_err(|e| ("stale-connect".to_owned(), e))?;
    let sessions = SessionRegistry::new();
    let backend = InhibitBackend::live(Arc::clone(&wayland), sessions.clone());

    let stop = Arc::new(AtomicBool::new(false));
    let stop_worker = Arc::clone(&stop);
    let backend_worker = backend.clone();
    let worker = thread::spawn(move || {
        rt.block_on(async move {
            for idx in 0..32_u32 {
                let handle = OwnedObjectPath::try_from(format!(
                    "/org/freedesktop/portal/desktop/request/stale_inh_{idx}"
                ))
                .expect("handle");
                let owner = format!(":1.{}", 700 + (idx % 4));
                let b1 = backend_worker.clone();
                let b2 = backend_worker.clone();
                let h1 = handle.clone();
                let h2 = handle;
                let o1 = owner.clone();
                let o2 = owner;
                let t1 = tokio::spawn(async move {
                    let _ = b1
                        .inhibit(
                            kylver_portal::request::PortalCallContext::local_caller(&o1),
                            h1,
                            "org.tear.Stale".to_owned(),
                            String::new(),
                            INHIBIT_FLAG_IDLE,
                            HashMap::new(),
                        )
                        .await;
                });
                let t2 = tokio::spawn(async move {
                    if idx % 2 == 0 {
                        let _ = b2.close_inhibit_for_caller(h2.as_str(), Some(&o2)).await;
                    } else {
                        let _ = b2.release_inhibits_for_owner(&o2).await;
                    }
                });
                let _ = tokio::join!(t1, t2);
                backend_worker.close_all().await;
            }
            stop_worker.store(true, Ordering::Release);
        });
    });
    while !stop.load(Ordering::Acquire) {
        server
            .pump_once()
            .map_err(|e| ("stale-inh-pump".to_owned(), e))?;
        thread::sleep(Duration::from_millis(1));
    }
    worker.join().map_err(|_| {
        (
            "stale-join".to_owned(),
            "stale inhibit worker panicked".to_owned(),
        )
    })?;
    server
        .pump_ms(Duration::from_millis(40))
        .map_err(|e| ("stale-inh-settle".to_owned(), e))?;
    if backend.active_inhibit_count() != 0
        || server.state.idle_tracker.portal_inhibitor_count() != 0
    {
        return Err((
            "stale-inhibit-orphan".to_owned(),
            format!(
                "orphan inhibit left after race: backend={} comp={}",
                backend.active_inhibit_count(),
                server.state.idle_tracker.portal_inhibitor_count()
            ),
        ));
    }

    let dbus = DbusDaemonGuard::spawn().map_err(|e| ("stale-dbus".to_owned(), e))?;
    let rt2 = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|e| ("stale-rt2".to_owned(), e.to_string()))?;
    let done = Arc::new(AtomicBool::new(false));
    let done_bg = Arc::clone(&done);
    let backend_bg = backend.clone();
    let sessions_bg = sessions.clone();
    let addr = dbus.address.clone();
    let worker2 = thread::spawn(move || {
        let res = rt2.block_on(async move {
            let conn = zbus::connection::Builder::address(addr.as_str())
                .map_err(|e| e.to_string())?
                .name(PORTAL_BUS_NAME)
                .map_err(|e| e.to_string())?
                .build()
                .await
                .map_err(|e| e.to_string())?;
            backend_bg
                .register(&conn)
                .await
                .map_err(|e| e.to_string())?;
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
                .interface(PORTAL_INHIBIT_INTERFACE)
                .map_err(|e| e.to_string())?
                .cache_properties(zbus::proxy::CacheProperties::No)
                .build()
                .await
                .map_err(|e| e.to_string())?;
            let _: u32 = proxy
                .get_property("version")
                .await
                .map_err(|e| format!("version before unregister failed: {e}"))?;
            let req1 = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/re_m1")
                .map_err(|e| e.to_string())?;
            let req2 = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/re_m2")
                .map_err(|e| e.to_string())?;
            let sess = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/session/re_s")
                .map_err(|e| e.to_string())?;
            let code1 = backend_bg
                .create_monitor(
                    Some(&conn),
                    Some(":1.88".to_owned()),
                    req1,
                    sess.clone(),
                    "org.tear.Reuse".to_owned(),
                    String::new(),
                )
                .await;
            if code1 != PORTAL_RESPONSE_SUCCESS {
                return Err(format!("first create_monitor returned {code1}"));
            }
            sessions_bg
                .close_session_for_caller(sess.as_str(), Some(":1.88"))
                .await
                .map_err(|e| e.to_string())?;
            let code2 = backend_bg
                .create_monitor(
                    Some(&conn),
                    Some(":1.88".to_owned()),
                    req2,
                    sess,
                    "org.tear.Reuse".to_owned(),
                    String::new(),
                )
                .await;
            if code2 != PORTAL_RESPONSE_SUCCESS {
                return Err(format!("reused create_monitor returned {code2}"));
            }
            // close_all() must remove monitors directly without calling sessions.close_all().
            backend_bg.close_all().await;
            if backend_bg.active_monitor_count() != 0 {
                return Err("backend.close_all did not clear monitors".to_owned());
            }
            sessions_bg.close_all().await;
            backend_bg.unregister(&conn).await;
            if proxy.get_property::<u32>("version").await.is_ok() {
                return Err("Inhibit interface remained registered after unregister()".to_owned());
            }
            Ok(())
        });
        done_bg.store(true, Ordering::Release);
        res
    });
    while !done.load(Ordering::Acquire) {
        server
            .pump_once()
            .map_err(|e| ("stale-mon-pump".to_owned(), e))?;
        thread::sleep(Duration::from_millis(2));
    }
    let mon_res = worker2.join().map_err(|_| {
        (
            "stale-mon-join".to_owned(),
            "monitor worker panicked".to_owned(),
        )
    })?;
    server
        .pump_ms(Duration::from_millis(40))
        .map_err(|e| ("stale-mon-settle".to_owned(), e))?;
    let remaining_monitors = server.state.portal_bridge.monitor_count();
    wayland.shutdown();
    mon_res.map_err(|e| ("stale-monitor".to_owned(), e))?;
    if remaining_monitors != 0 {
        return Err((
            "close-all-monitor-leak".to_owned(),
            format!("backend.close_all left {remaining_monitors} compositor monitors"),
        ));
    }
    Ok(())
}
