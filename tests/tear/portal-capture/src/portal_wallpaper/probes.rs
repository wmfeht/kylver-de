// SPDX-License-Identifier: MIT

use std::{
    collections::HashMap,
    fs,
    io::{BufRead, BufReader},
    os::{
        fd::AsFd,
        unix::{
            fs::PermissionsExt,
            net::{UnixListener, UnixStream},
        },
    },
    path::Path,
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use kylver_compositor::{
    portal_bridge::MAX_CONCURRENT_WALLPAPER_REQUESTS, security_context::SecurityContextHost,
    state::ClientState,
};
use kylver_portal::{
    InhibitBackend, PORTAL_BUS_NAME, PORTAL_INHIBIT_INTERFACE, PORTAL_OBJECT_PATH,
    PORTAL_WALLPAPER_INTERFACE, PortalWaylandClient, SessionRegistry, WallpaperBackend,
    inhibit::INHIBIT_FLAG_IDLE,
    picker_client::{PORTAL_PICKER_BUS_NAME, PORTAL_PICKER_OBJECT_PATH},
    request::{
        PORTAL_REQUEST_INTERFACE, PORTAL_RESPONSE_CANCELLED, PORTAL_RESPONSE_OTHER,
        PORTAL_RESPONSE_SUCCESS, PortalCallContext, RequestRegistry,
    },
    wallpaper::{MAX_PREVIEW_HEIGHT, MAX_PREVIEW_WIDTH, WALLPAPER_VERSION},
};
use kylver_protocol::wayland::client::kylver_portal_bridge_manager_v1::WallpaperTarget as WireTarget;
use kylver_tokens::ThemeStore;
use tempfile::TempDir;
use tokio::sync::{mpsc, oneshot};
use wayland_client::{Connection, EventQueue};
use zbus::{
    Proxy as DbusProxy,
    zvariant::{OwnedObjectPath, OwnedValue, Str},
};

use super::{
    clients::{
        BridgePeer, CompositorServer, ControlledBehavior, ControlledBridgeServer,
        RegistryOnlyClient, WallpaperReply,
    },
    fixtures::{WallpaperFixtures, file_uri, verify_pinned_root},
};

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

fn make_opts(set_on: Option<&str>, show_preview: bool) -> HashMap<String, OwnedValue> {
    let mut opts = HashMap::new();
    if let Some(target) = set_on {
        opts.insert("set-on".to_owned(), OwnedValue::from(Str::from(target)));
    }
    opts.insert("show-preview".to_owned(), OwnedValue::from(show_preview));
    opts
}

fn png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 24 || &bytes[0..8] != b"\x89PNG\r\n\x1a\n" || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    Some((width, height))
}

fn wait_for_manager(
    wayland: &PortalWaylandClient,
    min_version: u32,
) -> Result<(), (String, String)> {
    let deadline = Instant::now() + PROBE_TIMEOUT;
    while !wayland.has_bridge_manager() || wayland.bridge_manager_version() < min_version {
        if Instant::now() >= deadline {
            return Err((
                "wait-manager-timeout".to_owned(),
                format!(
                    "timed out waiting for bridge manager v>={min_version} (has={} ver={})",
                    wayland.has_bridge_manager(),
                    wayland.bridge_manager_version()
                ),
            ));
        }
        thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

fn wait_until(label: &str, mut pred: impl FnMut() -> bool) -> Result<(), (String, String)> {
    let deadline = Instant::now() + PROBE_TIMEOUT;
    while !pred() {
        if Instant::now() >= deadline {
            return Err((
                "probe-timeout".to_owned(),
                format!("timed out waiting for {label}"),
            ));
        }
        thread::sleep(Duration::from_millis(5));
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
    ctx.set_app_id("org.example.SandboxedWallpaper".to_owned());
    ctx.set_instance_id("tear-wp-01".to_owned());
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
            "sandbox-missing-wl".to_owned(),
            format!("sandbox missing wl_compositor: {:?}", sbx_state.globals),
        ));
    }
    if sbx_state
        .globals
        .contains("kylver_portal_bridge_manager_v1")
    {
        return Err((
            "sandbox-bridge-exposed".to_owned(),
            "sandboxed client must not see kylver_portal_bridge_manager_v1 v2".to_owned(),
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

pub fn probe_bridge_v1(fixtures: &WallpaperFixtures) -> Result<(), (String, String)> {
    let dir = TempDir::new().map_err(|e| ("v1-tmp".to_owned(), e.to_string()))?;
    let sock = dir.path().join("bridge-v1.sock");
    let srv = ControlledBridgeServer::spawn(&sock, 1, ControlledBehavior::Done)
        .map_err(|e| ("v1-srv".to_owned(), e))?;
    let wayland = Arc::new(
        PortalWaylandClient::connect_socket(sock)
            .map_err(|e| ("v1-wl".to_owned(), e.to_string()))?,
    );
    wait_for_manager(&wayland, 1)?;
    if wayland.bridge_manager_version() != 1 {
        let ver = wayland.bridge_manager_version();
        wayland.shutdown();
        return Err((
            "v1-version-mismatch".to_owned(),
            format!("expected manager v1, got {ver}"),
        ));
    }

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| ("v1-rt".to_owned(), e.to_string()))?;
    let dummy_dbus = DbusDaemonGuard::spawn().map_err(|e| ("v1-dbus".to_owned(), e))?;
    let res = rt.block_on(async {
        let conn = zbus::connection::Builder::address(dummy_dbus.address.as_str())
            .map_err(|e| e.to_string())?
            .build()
            .await
            .map_err(|e| e.to_string())?;
        let sessions = SessionRegistry::new();
        let inhibit = InhibitBackend::live(Arc::clone(&wayland), sessions.clone());
        let inhibit_h =
            OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/v1_inhibit")
                .map_err(|e| e.to_string())?;
        inhibit
            .inhibit(
                PortalCallContext::local_caller(":1.901"),
                inhibit_h,
                "org.tear.V1Sibling".to_owned(),
                String::new(),
                INHIBIT_FLAG_IDLE,
                HashMap::new(),
            )
            .await
            .map_err(|e| e.to_string())?;
        let requests = RequestRegistry::new();
        let wp = WallpaperBackend::live(conn, requests.clone(), Arc::clone(&wayland))
            .with_preview_root(dir.path().join("previews"));
        let wp_h = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/v1_wp")
            .map_err(|e| e.to_string())?;
        let code = wp
            .set_wallpaper_uri(
                PortalCallContext::local(),
                wp_h,
                "org.tear.App".to_owned(),
                String::new(),
                file_uri(&fixtures.valid_png_small),
                make_opts(Some("background"), false),
            )
            .await;
        if code != PORTAL_RESPONSE_OTHER {
            return Err(format!("expected OTHER (2) for bridge v1, got {code}"));
        }
        if !srv.calls().is_empty() {
            return Err("bridge v1 server received set_wallpaper call".to_owned());
        }
        if requests.active_count() != 0 {
            return Err("leaked active request after v1 rejection".to_owned());
        }
        inhibit.close_all().await;
        sessions.close_all().await;
        Ok(())
    });
    wayland.shutdown();
    res.map_err(|e| ("bridge-v1".to_owned(), e))
}

pub fn probe_controlled_bridge(fixtures: &WallpaperFixtures) -> Result<(), (String, String)> {
    let dir = TempDir::new().map_err(|e| ("ctrl-tmp".to_owned(), e.to_string()))?;
    let sock = dir.path().join("bridge-v2.sock");
    let srv = ControlledBridgeServer::spawn(&sock, 2, ControlledBehavior::Done)
        .map_err(|e| ("ctrl-srv".to_owned(), e))?;
    let wayland = Arc::new(
        PortalWaylandClient::connect_socket(sock)
            .map_err(|e| ("ctrl-wl".to_owned(), e.to_string()))?,
    );
    wait_for_manager(&wayland, 2)?;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|e| ("ctrl-rt".to_owned(), e.to_string()))?;
    let dummy_dbus = DbusDaemonGuard::spawn().map_err(|e| ("ctrl-dbus".to_owned(), e))?;
    let uri = file_uri(&fixtures.valid_png_small);

    let res = rt.block_on(async {
        let conn = zbus::connection::Builder::address(dummy_dbus.address.as_str())
            .map_err(|e| e.to_string())?
            .build()
            .await
            .map_err(|e| e.to_string())?;
        let sessions = SessionRegistry::new();
        let inhibit = InhibitBackend::live(Arc::clone(&wayland), sessions.clone());
        let inhibit_h =
            OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/ctrl_inhibit")
                .map_err(|e| e.to_string())?;
        inhibit
            .inhibit(
                PortalCallContext::local_caller(":1.910"),
                inhibit_h,
                "org.tear.Sibling".to_owned(),
                String::new(),
                INHIBIT_FLAG_IDLE,
                HashMap::new(),
            )
            .await
            .map_err(|e| e.to_string())?;
        wait_until("sibling inhibit", || srv.inhibit_count() == 1).map_err(|(_, m)| m)?;

        let requests = RequestRegistry::new();
        let wp = WallpaperBackend::live(conn, requests.clone(), Arc::clone(&wayland))
            .with_preview_root(dir.path().join("previews"));

        let h_ok = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/ctrl_ok")
            .map_err(|e| e.to_string())?;
        let code = wp
            .set_wallpaper_uri(
                PortalCallContext::local(),
                h_ok,
                "org.tear.Ok".to_owned(),
                String::new(),
                uri.clone(),
                make_opts(Some("both"), false),
            )
            .await;
        if code != PORTAL_RESPONSE_SUCCESS {
            return Err(format!("expected SUCCESS on done, got {code}"));
        }
        wait_until("destroyed request", || srv.destroyed_count() >= 1).map_err(|(_, m)| m)?;

        for err_code in 0..=5_u32 {
            srv.set_behavior(ControlledBehavior::Failed(
                err_code,
                format!("non-fatal-{err_code}"),
            ));
            let h = OwnedObjectPath::try_from(format!(
                "/org/freedesktop/portal/desktop/request/ctrl_fail_{err_code}"
            ))
            .map_err(|e| e.to_string())?;
            let code = wp
                .set_wallpaper_uri(
                    PortalCallContext::local(),
                    h,
                    "org.tear.Fail".to_owned(),
                    String::new(),
                    uri.clone(),
                    make_opts(Some("background"), false),
                )
                .await;
            if code != PORTAL_RESPONSE_OTHER {
                return Err(format!(
                    "err_code={err_code} expected OTHER (2), got {code}"
                ));
            }
            if !wayland.is_connected() || srv.inhibit_count() != 1 {
                return Err(format!(
                    "err_code={err_code} broke sibling inhibit: connected={} inhibits={}",
                    wayland.is_connected(),
                    srv.inhibit_count()
                ));
            }
        }

        srv.set_behavior(ControlledBehavior::Hold);
        let h_cancel =
            OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/ctrl_cancel")
                .map_err(|e| e.to_string())?;
        let h_cancel_str = h_cancel.to_string();
        let wp_cancel = wp.clone();
        let uri_cancel = uri.clone();
        let task = tokio::spawn(async move {
            wp_cancel
                .set_wallpaper_uri(
                    PortalCallContext::local(),
                    h_cancel,
                    "org.tear.CancelApply".to_owned(),
                    String::new(),
                    uri_cancel,
                    make_opts(Some("lockscreen"), false),
                )
                .await
        });
        wait_until("held apply request", || srv.held_count() == 1).map_err(|(_, m)| m)?;
        let _ = requests.cancel_by_path(&h_cancel_str);
        let code = tokio::time::timeout(PROBE_TIMEOUT, task)
            .await
            .map_err(|_| "cancel at apply timed out".to_owned())?
            .map_err(|e| e.to_string())?;
        if code != PORTAL_RESPONSE_CANCELLED {
            return Err(format!("expected CANCELLED at apply stage, got {code}"));
        }
        srv.resolve_held_done();
        tokio::time::sleep(Duration::from_millis(20)).await;
        if !wayland.is_connected() || srv.inhibit_count() != 1 || srv.protocol_error_count() != 0 {
            return Err(format!(
                "cancel-vs-done broke connection: connected={} inhibits={} proto_errs={}",
                wayland.is_connected(),
                srv.inhibit_count(),
                srv.protocol_error_count()
            ));
        }

        for iter in 0..6_u32 {
            let h_race = OwnedObjectPath::try_from(format!(
                "/org/freedesktop/portal/desktop/request/ctrl_race_{iter}"
            ))
            .map_err(|e| e.to_string())?;
            let h_race_str = h_race.to_string();
            let wp_race = wp.clone();
            let uri_race = uri.clone();
            let task = tokio::spawn(async move {
                wp_race
                    .set_wallpaper_uri(
                        PortalCallContext::local(),
                        h_race,
                        "org.tear.Race".to_owned(),
                        String::new(),
                        uri_race,
                        make_opts(Some("both"), false),
                    )
                    .await
            });
            wait_until("held race request", || srv.held_count() >= 1).map_err(|(_, m)| m)?;
            let _ = requests.cancel_by_path(&h_race_str);
            if iter % 2 == 0 {
                srv.resolve_held_done();
            } else {
                srv.resolve_held_failed(4, "race-fail");
            }
            let code = tokio::time::timeout(PROBE_TIMEOUT, task)
                .await
                .map_err(|_| format!("race iter {iter} timed out"))?
                .map_err(|e| e.to_string())?;
            if !matches!(
                code,
                PORTAL_RESPONSE_SUCCESS | PORTAL_RESPONSE_CANCELLED | PORTAL_RESPONSE_OTHER
            ) {
                return Err(format!("race iter {iter} unexpected code {code}"));
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
            if !wayland.is_connected()
                || srv.inhibit_count() != 1
                || srv.protocol_error_count() != 0
            {
                return Err(format!(
                    "race iter {iter} broke bridge: connected={} inhibits={} proto_errs={}",
                    wayland.is_connected(),
                    srv.inhibit_count(),
                    srv.protocol_error_count()
                ));
            }
        }

        srv.set_behavior(ControlledBehavior::RemoveGlobal);
        let h_rem = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/ctrl_rem")
            .map_err(|e| e.to_string())?;
        let code = tokio::time::timeout(
            PROBE_TIMEOUT,
            wp.set_wallpaper_uri(
                PortalCallContext::local(),
                h_rem,
                "org.tear.GlobalRemove".to_owned(),
                String::new(),
                uri.clone(),
                make_opts(Some("both"), false),
            ),
        )
        .await
        .map_err(|_| "in-flight global remove hung".to_owned())?;
        if code != PORTAL_RESPONSE_OTHER {
            return Err(format!("expected OTHER on global remove, got {code}"));
        }
        wait_until("manager removed status", || !wayland.has_bridge_manager())
            .map_err(|(_, m)| m)?;

        inhibit.close_all().await;
        sessions.close_all().await;
        Ok(())
    });
    wayland.shutdown();
    drop(srv);
    res.map_err(|e| ("controlled-bridge".to_owned(), e))?;

    let dc_sock = dir.path().join("bridge-dc.sock");
    let _dc_srv = ControlledBridgeServer::spawn(&dc_sock, 2, ControlledBehavior::DisconnectClient)
        .map_err(|e| ("dc-srv".to_owned(), e))?;
    let dc_wl = Arc::new(
        PortalWaylandClient::connect_socket(dc_sock)
            .map_err(|e| ("dc-wl".to_owned(), e.to_string()))?,
    );
    wait_for_manager(&dc_wl, 2)?;
    let dc_res = rt.block_on(async {
        let conn = zbus::connection::Builder::address(dummy_dbus.address.as_str())
            .map_err(|e| e.to_string())?
            .build()
            .await
            .map_err(|e| e.to_string())?;
        let wp = WallpaperBackend::live(conn, RequestRegistry::new(), Arc::clone(&dc_wl));
        let h_dc = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/ctrl_dc")
            .map_err(|e| e.to_string())?;
        let code = tokio::time::timeout(
            PROBE_TIMEOUT,
            wp.set_wallpaper_uri(
                PortalCallContext::local(),
                h_dc,
                "org.tear.Disconnect".to_owned(),
                String::new(),
                uri,
                make_opts(Some("both"), false),
            ),
        )
        .await
        .map_err(|_| "in-flight disconnect hung".to_owned())?;
        if code != PORTAL_RESPONSE_OTHER {
            return Err(format!("expected OTHER on disconnect, got {code}"));
        }
        Ok(())
    });
    dc_wl.shutdown();
    dc_res.map_err(|e| ("disconnect-inflight".to_owned(), e))
}

pub fn probe_persisted_targets(fixtures: &WallpaperFixtures) -> Result<(), (String, String)> {
    let dir = TempDir::new().map_err(|e| ("persist-tmp".to_owned(), e.to_string()))?;
    let wp_state = dir.path().join("wallpapers.toml");
    let user_theme = dir.path().join("theme.toml");
    let sock = dir.path().join("persist.sock");
    let store = ThemeStore::load_from_paths_full(
        None,
        Some(user_theme),
        Vec::new(),
        Some(wp_state.clone()),
        Vec::new(),
    );
    let mut server = CompositorServer::start_with_theme_store(sock, "tear-wp-persist", store)
        .map_err(|e| ("persist-srv".to_owned(), e))?;
    let mut peer = BridgePeer::connect(&mut server).map_err(|e| ("persist-peer".to_owned(), e))?;
    let mgr = peer.manager().map_err(|e| ("persist-mgr".to_owned(), e))?;

    let bg = fs::canonicalize(&fixtures.valid_png_small)
        .map_err(|e| ("persist-canon-bg".to_owned(), e.to_string()))?
        .to_string_lossy()
        .into_owned();
    let lock = fs::canonicalize(&fixtures.valid_jpeg)
        .map_err(|e| ("persist-canon-lock".to_owned(), e.to_string()))?
        .to_string_lossy()
        .into_owned();
    let both = fs::canonicalize(&fixtures.valid_webp)
        .map_err(|e| ("persist-canon-both".to_owned(), e.to_string()))?
        .to_string_lossy()
        .into_owned();

    let active_preset = server.state.theme_store.snapshot().active_preset.clone();
    server
        .state
        .theme_store
        .persist_user_wallpaper_update(&active_preset, false, |entry| {
            entry.mode = kylver_tokens::WallpaperMode::PerMonitor;
            entry.outputs.push(kylver_tokens::OutputWallpaperEntry {
                monitor: kylver_tokens::MonitorSelector::by_connector("DP-1"),
                path: "/tmp/stale-dp1.png".to_owned(),
                fit: kylver_tokens::WallpaperFit::Cover,
            });
            entry.lockscreen = Some(kylver_tokens::WallpaperImage {
                path: "/tmp/stale-lock.png".to_owned(),
                fit: kylver_tokens::WallpaperFit::Cover,
            });
        })
        .map_err(|e| ("persist-seed".to_owned(), e.to_string()))?;
    let _ = server.state.theme_store.reload();

    let send_and_expect_done = |peer: &mut BridgePeer,
                                server: &mut CompositorServer,
                                tag: u64,
                                path: &str,
                                target: WireTarget|
     -> Result<(), (String, String)> {
        let req = mgr.set_wallpaper(
            "org.tear.Persist".to_owned(),
            path.to_owned(),
            target,
            &peer.qh,
            tag,
        );
        let deadline = Instant::now() + PROBE_TIMEOUT;
        while peer.state.wallpaper_replies.is_empty() {
            peer.pump(server)
                .map_err(|e| ("persist-pump".to_owned(), e))?;
            if Instant::now() >= deadline {
                return Err((
                    "persist-timeout".to_owned(),
                    format!("timed out waiting for Done({tag})"),
                ));
            }
            thread::sleep(Duration::from_millis(2));
        }
        req.destroy();
        match peer.state.wallpaper_replies.pop() {
            Some((t, WallpaperReply::Done)) if t == tag => Ok(()),
            other => Err((
                "persist-reply".to_owned(),
                format!("expected Done({tag}), got {other:?}"),
            )),
        }
    };

    send_and_expect_done(&mut peer, &mut server, 1, &bg, WireTarget::Background)?;
    if server
        .state
        .theme_store
        .snapshot()
        .tokens
        .wallpaper
        .as_deref()
        != Some(bg.as_str())
    {
        return Err(("persist-bg".to_owned(), "background not applied".to_owned()));
    }
    let after_bg_toml =
        fs::read_to_string(&wp_state).map_err(|e| ("persist-bg-read".to_owned(), e.to_string()))?;
    if after_bg_toml.contains("/tmp/stale-dp1.png") || !after_bg_toml.contains("mode = \"same\"") {
        return Err((
            "persist-per-monitor-switch".to_owned(),
            format!("PerMonitor->Same did not clear outputs: {after_bg_toml}"),
        ));
    }
    send_and_expect_done(&mut peer, &mut server, 2, &lock, WireTarget::Lockscreen)?;
    if server.state.lockscreen_wallpaper_path().as_deref() != Some(lock.as_str())
        || server
            .state
            .theme_store
            .snapshot()
            .tokens
            .wallpaper
            .as_deref()
            != Some(bg.as_str())
    {
        return Err((
            "persist-lock".to_owned(),
            "lockscreen override broke background".to_owned(),
        ));
    }
    let toml_text =
        fs::read_to_string(&wp_state).map_err(|e| ("persist-read".to_owned(), e.to_string()))?;
    if !toml_text.contains(&lock) || !toml_text.contains(&bg) {
        return Err((
            "persist-toml".to_owned(),
            format!("wallpapers.toml missing expected paths: {toml_text}"),
        ));
    }
    send_and_expect_done(&mut peer, &mut server, 3, &both, WireTarget::Both)?;
    if server
        .state
        .theme_store
        .snapshot()
        .tokens
        .wallpaper
        .as_deref()
        != Some(both.as_str())
        || server.state.lockscreen_wallpaper_path().as_deref() != Some(both.as_str())
        || !server.state.wallpaper_status_json()["lockscreen"].is_null()
    {
        return Err((
            "persist-both".to_owned(),
            "both target did not replace bg and clear separate lockscreen".to_owned(),
        ));
    }
    Ok(())
}

struct IncomingPreview {
    request_id: String,
    app_id: String,
    target: String,
    options: serde_json::Value,
    reply_tx: oneshot::Sender<bool>,
}

struct MockPickerDbus {
    incoming_tx: mpsc::UnboundedSender<IncomingPreview>,
    cancelled_tx: mpsc::UnboundedSender<String>,
    pending: Arc<Mutex<HashMap<String, oneshot::Sender<()>>>>,
}

#[zbus::interface(name = "org.kylver.Shell.PortalPicker")]
impl MockPickerDbus {
    #[zbus(name = "PreviewWallpaper")]
    async fn preview_wallpaper(
        &self,
        request_id: String,
        app_id: String,
        target: String,
        options_json: String,
    ) -> zbus::fdo::Result<bool> {
        let options: serde_json::Value = serde_json::from_str(&options_json)
            .map_err(|e| zbus::fdo::Error::InvalidArgs(e.to_string()))?;
        let (cancel_tx, cancel_rx) = oneshot::channel();
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(request_id.clone(), cancel_tx);
        let (reply_tx, reply_rx) = oneshot::channel();
        let _ = self.incoming_tx.send(IncomingPreview {
            request_id: request_id.clone(),
            app_id,
            target,
            options,
            reply_tx,
        });
        let accepted = tokio::select! {
            res = reply_rx => res.unwrap_or(false),
            _ = cancel_rx => false,
        };
        let _ = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&request_id);
        Ok(accepted)
    }

    #[zbus(name = "CancelPick")]
    async fn cancel_pick(&self, request_id: String) -> zbus::fdo::Result<()> {
        let _ = self.cancelled_tx.send(request_id.clone());
        if let Some(tx) = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&request_id)
        {
            let _ = tx.send(());
        }
        Ok(())
    }
}

fn verify_preview_file_perms(path: &str, expect_resized: bool) -> Result<(), String> {
    let p = Path::new(path);
    let file_mode = fs::metadata(p)
        .map_err(|e| e.to_string())?
        .permissions()
        .mode()
        & 0o777;
    if file_mode != 0o600 {
        return Err(format!("expected preview PNG mode 0600, got {file_mode:o}"));
    }
    let dir = p
        .parent()
        .ok_or_else(|| "preview missing parent".to_owned())?;
    let dir_mode = fs::metadata(dir)
        .map_err(|e| e.to_string())?
        .permissions()
        .mode()
        & 0o777;
    if dir_mode != 0o700 {
        return Err(format!("expected preview dir mode 0700, got {dir_mode:o}"));
    }
    let bytes = fs::read(p).map_err(|e| e.to_string())?;
    let (w, h) = png_dimensions(&bytes).ok_or_else(|| "preview is not a valid PNG".to_owned())?;
    if expect_resized && (w > MAX_PREVIEW_WIDTH || h > MAX_PREVIEW_HEIGHT) {
        return Err(format!(
            "preview PNG {w}x{h} exceeded {MAX_PREVIEW_WIDTH}x{MAX_PREVIEW_HEIGHT}"
        ));
    }
    Ok(())
}

async fn run_dbus_wire_client(
    address: &str,
    wayland: Arc<PortalWaylandClient>,
    preview_root: &Path,
    small_uri: String,
    large_uri: String,
    corrupt_uri: String,
    saw_done: Arc<AtomicBool>,
) -> Result<(), String> {
    let portal_conn = zbus::connection::Builder::address(address)
        .map_err(|e| e.to_string())?
        .build()
        .await
        .map_err(|e| e.to_string())?;
    let sessions = SessionRegistry::new();
    let requests = RequestRegistry::new();
    let inhibit = InhibitBackend::live(Arc::clone(&wayland), sessions.clone());
    inhibit
        .register(&portal_conn)
        .await
        .map_err(|e| e.to_string())?;
    let wallpaper =
        WallpaperBackend::live(portal_conn.clone(), requests.clone(), Arc::clone(&wayland))
            .with_preview_root(preview_root.to_path_buf());
    wallpaper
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

    let client_a = zbus::connection::Builder::address(address)
        .map_err(|e| e.to_string())?
        .build()
        .await
        .map_err(|e| e.to_string())?;
    let inhibit_proxy = DbusProxy::new(
        &client_a,
        PORTAL_BUS_NAME,
        PORTAL_OBJECT_PATH,
        PORTAL_INHIBIT_INTERFACE,
    )
    .await
    .map_err(|e| e.to_string())?;
    let inhibit_h =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/dw_wp_inhibit")
            .map_err(|e| e.to_string())?;
    let empty_opts: HashMap<String, OwnedValue> = HashMap::new();
    inhibit_proxy
        .call::<_, _, ()>(
            "Inhibit",
            &(
                inhibit_h.clone(),
                "org.tear.Sibling",
                "",
                INHIBIT_FLAG_IDLE,
                &empty_opts,
            ),
        )
        .await
        .map_err(|e| e.to_string())?;

    let wp_proxy = DbusProxy::new(
        &client_a,
        PORTAL_BUS_NAME,
        PORTAL_OBJECT_PATH,
        PORTAL_WALLPAPER_INTERFACE,
    )
    .await
    .map_err(|e| e.to_string())?;
    let ver: u32 = wp_proxy
        .get_property("version")
        .await
        .map_err(|e| e.to_string())?;
    if ver != WALLPAPER_VERSION {
        return Err(format!(
            "expected Wallpaper version {WALLPAPER_VERSION}, got {ver}"
        ));
    }

    let missing_picker_h =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/dw_wp_nopicker")
            .map_err(|e| e.to_string())?;
    let code: u32 = wp_proxy
        .call(
            "SetWallpaperURI",
            &(
                missing_picker_h,
                "org.tear.App",
                "",
                &small_uri,
                make_opts(Some("background"), true),
            ),
        )
        .await
        .map_err(|e| e.to_string())?;
    if code != PORTAL_RESPONSE_OTHER {
        return Err(format!("missing PortalPicker expected 2, got {code}"));
    }
    verify_pinned_root(preview_root)?;

    let picker_conn = zbus::connection::Builder::address(address)
        .map_err(|e| e.to_string())?
        .build()
        .await
        .map_err(|e| e.to_string())?;
    let (incoming_tx, mut incoming_rx) = mpsc::unbounded_channel();
    let (cancelled_tx, mut cancelled_rx) = mpsc::unbounded_channel();
    picker_conn
        .object_server()
        .at(
            PORTAL_PICKER_OBJECT_PATH,
            MockPickerDbus {
                incoming_tx,
                cancelled_tx,
                pending: Arc::new(Mutex::new(HashMap::new())),
            },
        )
        .await
        .map_err(|e| e.to_string())?;
    let picker_dbus = zbus::fdo::DBusProxy::new(&picker_conn)
        .await
        .map_err(|e| e.to_string())?;
    let picker_wkn =
        zbus::names::WellKnownName::try_from(PORTAL_PICKER_BUS_NAME).map_err(|e| e.to_string())?;
    let _ = picker_dbus
        .request_name(picker_wkn, zbus::fdo::RequestNameFlags::DoNotQueue.into())
        .await
        .map_err(|e| e.to_string())?;

    for (idx, bad_uri) in ["https://evil/a.png", corrupt_uri.as_str()]
        .iter()
        .enumerate()
    {
        let h = OwnedObjectPath::try_from(format!(
            "/org/freedesktop/portal/desktop/request/dw_wp_bad_{idx}"
        ))
        .map_err(|e| e.to_string())?;
        let code: u32 = wp_proxy
            .call(
                "SetWallpaperURI",
                &(h, "org.tear.App", "", *bad_uri, make_opts(None, false)),
            )
            .await
            .map_err(|e| e.to_string())?;
        if code != PORTAL_RESPONSE_OTHER {
            return Err(format!("bad uri {bad_uri} expected 2, got {code}"));
        }
    }

    let direct_h = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/dw_wp_dir")
        .map_err(|e| e.to_string())?;
    let code: u32 = wp_proxy
        .call(
            "SetWallpaperURI",
            &(
                direct_h,
                "org.tear.Browser",
                "",
                &small_uri,
                make_opts(Some("background"), false),
            ),
        )
        .await
        .map_err(|e| e.to_string())?;
    if code != PORTAL_RESPONSE_SUCCESS {
        return Err(format!("direct SetWallpaperURI expected 0, got {code}"));
    }

    let approve_h = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/dw_wp_app")
        .map_err(|e| e.to_string())?;
    let wp_approve = wp_proxy.clone();
    let large_clone = large_uri.clone();
    let approve_task = tokio::spawn(async move {
        wp_approve
            .call::<_, _, u32>(
                "SetWallpaperURI",
                &(
                    approve_h,
                    "org.tear.Viewer",
                    "",
                    large_clone,
                    make_opts(Some("lockscreen"), true),
                ),
            )
            .await
    });
    let inc = tokio::time::timeout(PROBE_TIMEOUT, incoming_rx.recv())
        .await
        .map_err(|_| "approve preview recv timeout".to_owned())?
        .ok_or_else(|| "preview channel closed".to_owned())?;
    if inc.app_id != "org.tear.Viewer" || inc.target != "lockscreen" {
        return Err(format!(
            "unexpected preview args: {} {}",
            inc.app_id, inc.target
        ));
    }
    let ppath = inc.options["preview_path"]
        .as_str()
        .ok_or_else(|| "missing preview_path".to_owned())?
        .to_owned();
    verify_preview_file_perms(&ppath, true)?;
    let _ = inc.reply_tx.send(true);
    let code = tokio::time::timeout(PROBE_TIMEOUT, approve_task)
        .await
        .map_err(|_| "approve rpc timeout".to_owned())?
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    if code != PORTAL_RESPONSE_SUCCESS {
        return Err(format!("preview approve expected 0, got {code}"));
    }
    if Path::new(&ppath).exists() {
        return Err("preview approve leaked temp file or dir".to_owned());
    }
    verify_pinned_root(preview_root)?;

    let cancel_h = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/dw_wp_can")
        .map_err(|e| e.to_string())?;
    let wp_cancel = wp_proxy.clone();
    let small_clone = small_uri.clone();
    let cancel_task = tokio::spawn(async move {
        wp_cancel
            .call::<_, _, u32>(
                "SetWallpaperURI",
                &(
                    cancel_h,
                    "org.tear.Viewer",
                    "",
                    small_clone,
                    make_opts(Some("both"), true),
                ),
            )
            .await
    });
    let inc = tokio::time::timeout(PROBE_TIMEOUT, incoming_rx.recv())
        .await
        .map_err(|_| "cancel preview recv timeout".to_owned())?
        .ok_or_else(|| "cancel preview channel closed".to_owned())?;
    let ppath = inc.options["preview_path"]
        .as_str()
        .ok_or_else(|| "missing cancel preview_path".to_owned())?
        .to_owned();
    verify_preview_file_perms(&ppath, false)?;
    let _ = inc.reply_tx.send(false);
    let code = tokio::time::timeout(PROBE_TIMEOUT, cancel_task)
        .await
        .map_err(|_| "cancel rpc timeout".to_owned())?
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    if code != PORTAL_RESPONSE_CANCELLED {
        return Err(format!("preview cancel expected 1, got {code}"));
    }
    if Path::new(&ppath).exists() {
        return Err("preview cancel leaked temp file or dir".to_owned());
    }
    verify_pinned_root(preview_root)?;

    let client_b = zbus::connection::Builder::address(address)
        .map_err(|e| e.to_string())?
        .build()
        .await
        .map_err(|e| e.to_string())?;
    let close_h = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/dw_wp_cls")
        .map_err(|e| e.to_string())?;
    let close_h_a = close_h.clone();
    let close_h_b = close_h.clone();
    let wp_close = wp_proxy.clone();
    let close_task = tokio::spawn(async move {
        wp_close
            .call::<_, _, u32>(
                "SetWallpaperURI",
                &(
                    close_h,
                    "org.tear.Viewer",
                    "",
                    small_uri,
                    make_opts(Some("both"), true),
                ),
            )
            .await
    });
    let inc = tokio::time::timeout(PROBE_TIMEOUT, incoming_rx.recv())
        .await
        .map_err(|_| "close preview recv timeout".to_owned())?
        .ok_or_else(|| "close preview channel closed".to_owned())?;
    let ppath = inc.options["preview_path"]
        .as_str()
        .ok_or_else(|| "missing close preview_path".to_owned())?
        .to_owned();
    let req_b = DbusProxy::new(
        &client_b,
        PORTAL_BUS_NAME,
        close_h_b,
        PORTAL_REQUEST_INTERFACE,
    )
    .await
    .map_err(|e| e.to_string())?;
    if req_b.call::<_, _, ()>("Close", &()).await.is_ok() {
        return Err("non-owner closed SetWallpaperURI Request".to_owned());
    }
    let req_a = DbusProxy::new(
        &client_a,
        PORTAL_BUS_NAME,
        close_h_a,
        PORTAL_REQUEST_INTERFACE,
    )
    .await
    .map_err(|e| e.to_string())?;
    req_a
        .call::<_, _, ()>("Close", &())
        .await
        .map_err(|e| e.to_string())?;
    let cancelled_id = tokio::time::timeout(PROBE_TIMEOUT, cancelled_rx.recv())
        .await
        .map_err(|_| "CancelPick timeout".to_owned())?
        .ok_or_else(|| "CancelPick channel closed".to_owned())?;
    if cancelled_id != inc.request_id {
        return Err(format!(
            "CancelPick id mismatch: got {cancelled_id}, want {}",
            inc.request_id
        ));
    }
    let code = tokio::time::timeout(PROBE_TIMEOUT, close_task)
        .await
        .map_err(|_| "close rpc timeout".to_owned())?
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    if code != PORTAL_RESPONSE_CANCELLED {
        return Err(format!("Request.Close expected 1, got {code}"));
    }
    if Path::new(&ppath).exists() {
        return Err("Request.Close leaked temp preview file or dir".to_owned());
    }
    verify_pinned_root(preview_root)?;
    if inhibit.active_inhibit_count() != 1 || requests.active_count() != 0 {
        return Err(format!(
            "unexpected counts after dbus wire: inhibits={} requests={}",
            inhibit.active_inhibit_count(),
            requests.active_count()
        ));
    }

    let req_inhibit = DbusProxy::new(
        &client_a,
        PORTAL_BUS_NAME,
        inhibit_h,
        PORTAL_REQUEST_INTERFACE,
    )
    .await
    .map_err(|e| e.to_string())?;
    req_inhibit
        .call::<_, _, ()>("Close", &())
        .await
        .map_err(|e| e.to_string())?;
    inhibit.close_all().await;
    sessions.close_all().await;
    saw_done.store(true, Ordering::Release);
    Ok(())
}

pub fn probe_dbus_wire(fixtures: &WallpaperFixtures) -> Result<(), (String, String)> {
    let dbus = DbusDaemonGuard::spawn().map_err(|e| ("dbus-spawn".to_owned(), e))?;
    let dir = TempDir::new().map_err(|e| ("dbus-tmp".to_owned(), e.to_string()))?;
    let sock_path = dir.path().join("dbus-wp.sock");
    let preview_root = dir.path().join("previews");
    let mut server = CompositorServer::start(sock_path.clone(), "tear-wp-dbus")
        .map_err(|e| ("dbus-srv".to_owned(), e))?;
    let wayland = Arc::new(
        PortalWaylandClient::connect_socket(sock_path)
            .map_err(|e| ("dbus-wl".to_owned(), e.to_string()))?,
    );
    server
        .pump_until(PROBE_TIMEOUT, |_| {
            wayland.is_connected() && wayland.bridge_manager_version() >= 2
        })
        .map_err(|e| ("dbus-wl-connect".to_owned(), e))?;

    let done = Arc::new(AtomicBool::new(false));
    let saw_done = Arc::new(AtomicBool::new(false));
    let done_t = Arc::clone(&done);
    let saw_t = Arc::clone(&saw_done);
    let wl_t = Arc::clone(&wayland);
    let addr = dbus.address.clone();
    let small_uri = file_uri(&fixtures.valid_png_small);
    let large_uri = file_uri(&fixtures.valid_png_large);
    let corrupt_uri = file_uri(&fixtures.corrupt_magic_png);

    let worker = thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        let res = rt.block_on(run_dbus_wire_client(
            &addr,
            wl_t,
            &preview_root,
            small_uri,
            large_uri,
            corrupt_uri,
            saw_t,
        ));
        done_t.store(true, Ordering::Release);
        res
    });

    let deadline = Instant::now() + PROBE_TIMEOUT + Duration::from_secs(3);
    while !done.load(Ordering::Acquire) {
        server
            .pump_once()
            .map_err(|e| ("dbus-pump".to_owned(), e))?;
        if Instant::now() >= deadline {
            wayland.shutdown();
            return Err((
                "dbus-timeout".to_owned(),
                "wallpaper dbus probe timed out".to_owned(),
            ));
        }
        thread::sleep(Duration::from_millis(2));
    }
    let res = worker
        .join()
        .map_err(|_| ("dbus-join".to_owned(), "dbus probe panicked".to_owned()))?;
    server
        .pump_ms(Duration::from_millis(30))
        .map_err(|e| ("dbus-settle".to_owned(), e))?;
    let remaining_inhibits = server.state.idle_tracker.portal_inhibitor_count();
    let lock_path = server.state.lockscreen_wallpaper_path();
    let bg_path = server.state.theme_store.snapshot().tokens.wallpaper.clone();
    wayland.shutdown();
    res.map_err(|e| ("dbus-wire".to_owned(), e))?;
    if !saw_done.load(Ordering::Acquire) {
        return Err(("dbus-incomplete".to_owned(), "probe ended early".to_owned()));
    }
    if remaining_inhibits != 0 {
        return Err((
            "dbus-inhibit-leak".to_owned(),
            format!("leaked {remaining_inhibits} inhibits"),
        ));
    }
    let want_bg_bytes = fs::read(&fixtures.valid_png_small)
        .map_err(|e| ("dbus-src-bg".to_owned(), e.to_string()))?;
    let want_lock_bytes = fs::read(&fixtures.valid_png_large)
        .map_err(|e| ("dbus-src-lk".to_owned(), e.to_string()))?;
    let (Some(got_bg), Some(got_lock)) = (bg_path, lock_path) else {
        return Err((
            "dbus-target-missing".to_owned(),
            "missing bg or lockscreen path after dbus wire probe".to_owned(),
        ));
    };
    let got_bg_bytes = fs::read(&got_bg).map_err(|e| ("dbus-read-bg".to_owned(), e.to_string()))?;
    let got_lock_bytes =
        fs::read(&got_lock).map_err(|e| ("dbus-read-lk".to_owned(), e.to_string()))?;
    let bg_mode = fs::metadata(&got_bg)
        .map_err(|e| ("dbus-stat-bg".to_owned(), e.to_string()))?
        .permissions()
        .mode()
        & 0o777;
    let lock_mode = fs::metadata(&got_lock)
        .map_err(|e| ("dbus-stat-lk".to_owned(), e.to_string()))?
        .permissions()
        .mode()
        & 0o777;
    if got_bg
        == fs::canonicalize(&fixtures.valid_png_small)
            .unwrap_or_default()
            .to_string_lossy()
        || got_lock
            == fs::canonicalize(&fixtures.valid_png_large)
                .unwrap_or_default()
                .to_string_lossy()
        || bg_mode != 0o600
        || lock_mode != 0o600
        || got_bg_bytes != want_bg_bytes
        || got_lock_bytes != want_lock_bytes
    {
        return Err((
            "dbus-target-mismatch".to_owned(),
            format!(
                "unexpected pinned bg={got_bg} (mode {bg_mode:o}) lock={got_lock} (mode {lock_mode:o})"
            ),
        ));
    }
    Ok(())
}

pub fn probe_concurrency_and_pinning(fixtures: &WallpaperFixtures) -> Result<(), (String, String)> {
    let dir = TempDir::new().map_err(|e| ("conc-tmp".to_owned(), e.to_string()))?;
    let sock_path = dir.path().join("conc.sock");
    let mut server = CompositorServer::start(sock_path.clone(), "tear-wp-conc")
        .map_err(|e| ("conc-srv".to_owned(), e))?;
    let mut peer = BridgePeer::connect(&mut server).map_err(|e| ("conc-peer".to_owned(), e))?;
    let mgr = peer.manager().map_err(|e| ("conc-mgr".to_owned(), e))?;
    let _inhibit = mgr.create_inhibit_handle(
        "org.tear.Sibling".to_owned(),
        "conc".to_owned(),
        kylver_portal::inhibit::INHIBIT_FLAG_IDLE,
        &peer.qh,
        (),
    );
    let src = fs::canonicalize(&fixtures.valid_png_large)
        .map_err(|e| ("conc-canon".to_owned(), e.to_string()))?
        .to_string_lossy()
        .into_owned();
    let total_reqs = MAX_CONCURRENT_WALLPAPER_REQUESTS + 4;
    let mut reqs = Vec::with_capacity(total_reqs);
    for idx in 0..total_reqs {
        reqs.push(mgr.set_wallpaper(
            "org.tear.Burst".to_owned(),
            src.clone(),
            WireTarget::Background,
            &peer.qh,
            u64::try_from(idx + 1).unwrap_or(1),
        ));
    }
    let deadline = Instant::now() + PROBE_TIMEOUT;
    while peer.state.wallpaper_replies.len() < total_reqs {
        peer.pump(&mut server)
            .map_err(|e| ("conc-pump".to_owned(), e))?;
        if Instant::now() >= deadline {
            return Err((
                "conc-timeout".to_owned(),
                format!(
                    "only got {}/{} replies in burst",
                    peer.state.wallpaper_replies.len(),
                    total_reqs
                ),
            ));
        }
        thread::sleep(Duration::from_millis(2));
    }
    let limit_exceeded_count = peer
        .state
        .wallpaper_replies
        .iter()
        .filter(|(_, r)| matches!(r, WallpaperReply::Failed(5, _)))
        .count();
    if limit_exceeded_count == 0 {
        return Err((
            "conc-missing-limit-exceeded".to_owned(),
            format!(
                "expected ErrorCode::LimitExceeded (5) on burst of {total_reqs} (> {MAX_CONCURRENT_WALLPAPER_REQUESTS}), got {:?}",
                peer.state.wallpaper_replies
            ),
        ));
    }
    if server.state.idle_tracker.portal_inhibitor_count() != 1 {
        return Err((
            "conc-sibling-inhibit-lost".to_owned(),
            "burst LimitExceeded broke sibling inhibit handle".to_owned(),
        ));
    }
    drop(reqs);
    drop(peer);
    let _ = server.pump_once();

    let wayland = Arc::new(
        PortalWaylandClient::connect_socket(sock_path)
            .map_err(|e| ("conc-wl".to_owned(), e.to_string()))?,
    );
    server
        .pump_until(PROBE_TIMEOUT, |_| {
            wayland.is_connected() && wayland.bridge_manager_version() >= 2
        })
        .map_err(|e| ("conc-wl-wait".to_owned(), e))?;
    let dbus = DbusDaemonGuard::spawn().map_err(|e| ("conc-dbus".to_owned(), e))?;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .map_err(|e| ("conc-rt".to_owned(), e.to_string()))?;
    let preview_root = dir.path().join("pin-root");
    let small_uri = file_uri(&fixtures.valid_png_small);
    let large_uri = file_uri(&fixtures.valid_png_large);
    let done = Arc::new(AtomicBool::new(false));
    let done_bg = Arc::clone(&done);
    let wl_bg = Arc::clone(&wayland);
    let addr = dbus.address.clone();
    let worker = thread::spawn(move || {
        let res = rt.block_on(async move {
            let conn = zbus::connection::Builder::address(addr.as_str())
                .map_err(|e| e.to_string())?
                .name(PORTAL_BUS_NAME)
                .map_err(|e| e.to_string())?
                .build()
                .await
                .map_err(|e| e.to_string())?;
            let requests = RequestRegistry::new();
            let wp = WallpaperBackend::live(conn.clone(), requests.clone(), wl_bg)
                .with_preview_root(preview_root.clone());
            wp.register(&conn).await.map_err(|e| e.to_string())?;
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
                .interface(PORTAL_WALLPAPER_INTERFACE)
                .map_err(|e| e.to_string())?
                .cache_properties(zbus::proxy::CacheProperties::No)
                .build()
                .await
                .map_err(|e| e.to_string())?;
            let _: u32 = proxy
                .get_property("version")
                .await
                .map_err(|e| e.to_string())?;

            let mut tasks = Vec::new();
            for idx in 0..6_u32 {
                let wp_c = wp.clone();
                let uri = if idx % 2 == 0 {
                    small_uri.clone()
                } else {
                    large_uri.clone()
                };
                let h = OwnedObjectPath::try_from(format!(
                    "/org/freedesktop/portal/desktop/request/conc_sem_{idx}"
                ))
                .map_err(|e| e.to_string())?;
                tasks.push(tokio::spawn(async move {
                    wp_c.set_wallpaper_uri(
                        PortalCallContext::local(),
                        h,
                        "org.tear.Sem".to_owned(),
                        String::new(),
                        uri,
                        make_opts(Some("background"), false),
                    )
                    .await
                }));
            }
            for task in tasks {
                let code = task.await.map_err(|e| e.to_string())?;
                if code != PORTAL_RESPONSE_SUCCESS {
                    return Err(format!(
                        "concurrent same-image set_wallpaper_uri returned {code}"
                    ));
                }
            }
            if requests.active_count() != 0 {
                return Err("concurrent wallpaper calls leaked requests".to_owned());
            }
            verify_pinned_root(&preview_root)?;
            wp.clear_connection();
            wp.unregister(&conn).await;
            if proxy.get_property::<u32>("version").await.is_ok() {
                return Err("Wallpaper interface remained after unregister()".to_owned());
            }
            Ok(())
        });
        done_bg.store(true, Ordering::Release);
        res
    });
    while !done.load(Ordering::Acquire) {
        server
            .pump_once()
            .map_err(|e| ("conc-srv-pump".to_owned(), e))?;
        thread::sleep(Duration::from_millis(2));
    }
    let res = worker
        .join()
        .map_err(|_| ("conc-join".to_owned(), "conc worker panicked".to_owned()))?;
    wayland.shutdown();
    res.map_err(|e| ("conc-sem-pin".to_owned(), e))
}
