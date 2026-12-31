// SPDX-License-Identifier: MIT

use std::{
    collections::HashMap,
    fs,
    io::{BufRead, BufReader},
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    pin::Pin,
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use futures_util::StreamExt;
use kylver_portal::{
    GlobalShortcutsBackend, PORTAL_BUS_NAME, PORTAL_GLOBAL_SHORTCUTS_INTERFACE, PORTAL_INTERFACES,
    PORTAL_OBJECT_PATH, PORTAL_SCREENCAST_INTERFACE, PORTAL_SCREENSHOT_INTERFACE,
    PORTAL_SETTINGS_INTERFACE, RequestRegistry, ScreenCastBackend, ScreenshotBackend,
    SessionRegistry,
    global_shortcuts::{GlobalShortcutsBridge, ShortcutDescriptor},
    picker_client::{
        DbusPickerClient, OfferedCandidate, PORTAL_PICKER_BUS_NAME, PORTAL_PICKER_OBJECT_PATH,
        PortalCandidate, PortalPickerOptions, ThumbnailDirGuard,
        populate_thumbnails_with_budget_cancellable,
    },
    request::{
        PORTAL_REQUEST_INTERFACE, PORTAL_RESPONSE_CANCELLED, PORTAL_RESPONSE_SUCCESS,
        PORTAL_SESSION_INTERFACE, RequestCancelToken,
    },
    restore_tokens::{RestoreTokenStore, current_unix_ms},
    screencast::{
        AVAILABLE_CURSOR_MODES, AVAILABLE_SOURCE_TYPES, MediaFuture, ResolvedCaptureSource,
        SCREENCAST_VERSION, SOURCE_TYPE_MONITOR, ScreenCastError, ScreenCastMediaBackend,
        ScreenCastStreamInfo, StartedMediaStream,
    },
    screenshot::{ScreenshotError, ScreenshotFuture, ScreenshotProvider},
    settings::{
        ACCENT_COLOR_KEY, APPEARANCE_NAMESPACE, COLOR_SCHEME_KEY, COLOR_SCHEME_PREFER_DARK,
        COLOR_SCHEME_PREFER_LIGHT, COMPOSITOR_BUS_NAME, COMPOSITOR_OBJECT_PATH, CONTRAST_HIGHER,
        CONTRAST_KEY, CONTRAST_NO_PREFERENCE,
    },
    wayland_capture::{
        CaptureCatalog, CapturedImage, CursorMode, OutputCatalogEntry, ToplevelCatalogEntry,
    },
};
use rustix::process::{Pid, Signal, getuid, kill_process};
use tokio::{
    sync::{mpsc, oneshot},
    time::{Instant, sleep, timeout},
};
use wayland_client::protocol::wl_output;
use zbus::{
    Connection, Proxy,
    fdo::{DBusProxy, RequestNameFlags, RequestNameReply},
    names::{BusName, WellKnownName},
    proxy::CacheProperties,
    zvariant::{OwnedObjectPath, OwnedValue, Str, Value},
};

static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(1);

const RPC_TIMEOUT: Duration = Duration::from_secs(10);

struct IsolatedTempDir {
    root: PathBuf,
    runtime_dir: PathBuf,
    state_dir: PathBuf,
    config_dir: PathBuf,
    cache_dir: PathBuf,
}

impl IsolatedTempDir {
    fn new(label: &str) -> Self {
        let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "kylver-portal-e2e-{}-{}-{id}",
            label,
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&root)
            .expect("create isolated temp root");

        let runtime_dir = root.join("runtime");
        let state_dir = root.join("state");
        let config_dir = root.join("config");
        let cache_dir = root.join("cache");
        for dir in [&runtime_dir, &state_dir, &config_dir, &cache_dir] {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)
                .expect("create isolated XDG subdir");
        }

        Self {
            root,
            runtime_dir,
            state_dir,
            config_dir,
            cache_dir,
        }
    }
}

impl Drop for IsolatedTempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

struct ChildGuard {
    child: Option<Child>,
}

impl ChildGuard {
    fn new(child: Child) -> Self {
        Self { child: Some(child) }
    }

    fn pid(&self) -> Option<i32> {
        self.child.as_ref().and_then(|c| i32::try_from(c.id()).ok())
    }

    fn send_sigterm(&self) {
        if let Some(raw_pid) = self.pid()
            && let Some(pid) = Pid::from_raw(raw_pid)
        {
            let _ = kill_process(pid, Signal::TERM);
        }
    }

    async fn wait_for_exit(&mut self, max_wait: Duration) -> std::process::ExitStatus {
        let deadline = Instant::now() + max_wait;
        loop {
            if let Some(child) = self.child.as_mut()
                && let Some(status) = child.try_wait().expect("poll child status")
            {
                self.child = None;
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for child process to exit"
            );
            sleep(Duration::from_millis(25)).await;
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

struct PrivateDbusDaemon {
    address: String,
    _daemon: ChildGuard,
}

impl PrivateDbusDaemon {
    fn spawn(tmp: &IsolatedTempDir) -> Option<Self> {
        let sock_path = tmp.runtime_dir.join("session-bus.sock");
        let cfg_path = tmp.runtime_dir.join("dbus-session.conf");
        let bus_config = format!(
            concat!(
                "<!DOCTYPE busconfig PUBLIC \"-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN\"\n",
                " \"http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd\">\n",
                "<busconfig>\n",
                "  <type>session</type>\n",
                "  <listen>unix:path={}</listen>\n",
                "  <auth>EXTERNAL</auth>\n",
                "  <policy context=\"default\">\n",
                "    <allow send_destination=\"*\" eavesdrop=\"true\"/>\n",
                "    <allow eavesdrop=\"true\"/>\n",
                "    <allow own=\"*\"/>\n",
                "  </policy>\n",
                "</busconfig>\n",
            ),
            sock_path.display()
        );
        fs::write(&cfg_path, bus_config).expect("write private dbus-daemon config");

        let mut child = match Command::new("dbus-daemon")
            .arg("--config-file")
            .arg(&cfg_path)
            .arg("--nofork")
            .arg("--print-address=1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => child,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
            Err(err) => panic!("failed to spawn dbus-daemon: {err}"),
        };

        let stdout = child
            .stdout
            .take()
            .expect("dbus-daemon stdout pipe must be available");
        let mut guard = ChildGuard::new(child);

        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        let bytes = reader
            .read_line(&mut line)
            .expect("read private bus address from dbus-daemon");
        if bytes == 0 {
            let status = guard
                .child
                .as_mut()
                .and_then(|c| c.wait().ok())
                .map(|s| s.to_string());
            panic!("dbus-daemon exited before printing address (status={status:?})");
        }
        let address = line.trim().to_owned();
        assert!(
            address.starts_with("unix:"),
            "unexpected private bus address: {address}"
        );

        Some(Self {
            address,
            _daemon: guard,
        })
    }

    fn address(&self) -> &str {
        &self.address
    }

    async fn connect(&self) -> Connection {
        zbus::connection::Builder::address(self.address.as_str())
            .expect("parse private bus address")
            .build()
            .await
            .expect("connect to private dbus-daemon")
    }
}

async fn claim_name(conn: &Connection, name: &str) {
    let dbus = DBusProxy::new(conn).await.expect("create DBusProxy");
    let well_known = WellKnownName::try_from(name).expect("valid well-known bus name");
    let reply = dbus
        .request_name(
            well_known,
            RequestNameFlags::ReplaceExisting | RequestNameFlags::DoNotQueue,
        )
        .await
        .expect("RequestName RPC");
    assert!(
        matches!(
            reply,
            RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner
        ),
        "failed to claim {name}: {reply:?}"
    );
}

async fn wait_for_bus_name(conn: &Connection, name: &str, max_wait: Duration) -> String {
    let dbus = DBusProxy::new(conn).await.expect("create DBusProxy");
    let bus_name = BusName::try_from(name).expect("valid bus name");
    let deadline = Instant::now() + max_wait;
    loop {
        if let Ok(owner) = dbus.get_name_owner(bus_name.clone()).await {
            return owner.to_string();
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for bus name {name} to be claimed"
        );
        sleep(Duration::from_millis(25)).await;
    }
}

async fn build_proxy(
    conn: &Connection,
    destination: &'static str,
    path: &'static str,
    interface: &'static str,
) -> Proxy<'static> {
    zbus::proxy::Builder::<Proxy<'static>>::new(conn)
        .destination(destination)
        .expect("proxy destination")
        .path(path)
        .expect("proxy path")
        .interface(interface)
        .expect("proxy interface")
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .expect("build zbus proxy")
}

async fn session_proxy(conn: &Connection, session: &OwnedObjectPath) -> Proxy<'static> {
    zbus::proxy::Builder::<Proxy<'static>>::new(conn)
        .destination(PORTAL_BUS_NAME)
        .expect("dest")
        .path(session.clone())
        .expect("session path")
        .interface(PORTAL_SESSION_INTERFACE)
        .expect("session iface")
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .expect("session proxy")
}

async fn request_proxy(conn: &Connection, handle: OwnedObjectPath) -> zbus::Result<Proxy<'static>> {
    zbus::proxy::Builder::<Proxy<'static>>::new(conn)
        .destination(PORTAL_BUS_NAME)
        .expect("dest")
        .path(handle)
        .expect("req path")
        .interface(PORTAL_REQUEST_INTERFACE)
        .expect("req iface")
        .cache_properties(CacheProperties::No)
        .build()
        .await
}

#[path = "portal_dbus_e2e/screencast.rs"]
mod screencast;

#[path = "portal_dbus_e2e/binary.rs"]
mod binary;

#[path = "portal_dbus_e2e/screenshots.rs"]
mod screenshots;

#[path = "portal_dbus_e2e/shortcuts.rs"]
mod shortcuts;

#[path = "portal_dbus_e2e/inhibit.rs"]
mod inhibit;

#[path = "portal_dbus_e2e/wallpaper.rs"]
mod wallpaper;

#[path = "portal_dbus_e2e/remote_desktop.rs"]
mod remote_desktop;

#[path = "portal_dbus_e2e/input_capture.rs"]
mod input_capture;

// Authentic org.kylver.Shell.PortalPicker D-Bus service for private-bus E2E

struct IncomingPickerCall {
    request_id: String,
    app_id: String,
    options: PortalPickerOptions,
    candidates: Vec<PortalCandidate>,
    reply_tx: oneshot::Sender<(bool, String, bool)>,
}

struct TestPortalPickerInterface {
    calls_count: Arc<AtomicUsize>,
    incoming_tx: mpsc::UnboundedSender<IncomingPickerCall>,
    cancelled_tx: mpsc::UnboundedSender<String>,
    pending_cancel: Arc<Mutex<HashMap<String, oneshot::Sender<()>>>>,
}

#[zbus::interface(name = "org.kylver.Shell.PortalPicker")]
impl TestPortalPickerInterface {
    #[zbus(name = "PickSources")]
    async fn pick_sources(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] header: zbus::message::Header<'_>,
        request_id: String,
        app_id: String,
        options_json: String,
        candidates_json: String,
    ) -> zbus::fdo::Result<(bool, String, bool)> {
        // Mirror kylver-services::portal_picker's strict same-UID caller authorization check.
        let sender = header
            .sender()
            .ok_or_else(|| zbus::fdo::Error::AccessDenied("missing sender".to_owned()))?;
        let dbus = DBusProxy::new(conn)
            .await
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        let caller_uid = dbus
            .get_connection_unix_user(BusName::from(sender.clone()))
            .await
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        let expected_uid = getuid().as_raw();
        if caller_uid != expected_uid {
            return Err(zbus::fdo::Error::AccessDenied(format!(
                "caller uid {caller_uid} != expected uid {expected_uid}"
            )));
        }

        let options: PortalPickerOptions = serde_json::from_str(&options_json)
            .map_err(|e| zbus::fdo::Error::InvalidArgs(e.to_string()))?;
        let candidates: Vec<PortalCandidate> = serde_json::from_str(&candidates_json)
            .map_err(|e| zbus::fdo::Error::InvalidArgs(e.to_string()))?;

        self.calls_count.fetch_add(1, Ordering::SeqCst);
        let (cancel_tx, cancel_rx) = oneshot::channel();
        self.pending_cancel
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(request_id.clone(), cancel_tx);

        let (reply_tx, reply_rx) = oneshot::channel();
        let _ = self.incoming_tx.send(IncomingPickerCall {
            request_id: request_id.clone(),
            app_id,
            options,
            candidates,
            reply_tx,
        });

        let result = tokio::select! {
            res = reply_rx => res.unwrap_or((false, "[]".to_owned(), false)),
            _ = cancel_rx => (false, "[]".to_owned(), false),
        };

        self.pending_cancel
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&request_id);
        Ok(result)
    }

    #[zbus(name = "CancelPick")]
    async fn cancel_pick(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] header: zbus::message::Header<'_>,
        request_id: String,
    ) -> zbus::fdo::Result<()> {
        let sender = header
            .sender()
            .ok_or_else(|| zbus::fdo::Error::AccessDenied("missing sender".to_owned()))?;
        let dbus = DBusProxy::new(conn)
            .await
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        let caller_uid = dbus
            .get_connection_unix_user(BusName::from(sender.clone()))
            .await
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        if caller_uid != getuid().as_raw() {
            return Err(zbus::fdo::Error::AccessDenied("uid mismatch".to_owned()));
        }

        let _ = self.cancelled_tx.send(request_id.clone());
        if let Some(cancel_tx) = self
            .pending_cancel
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&request_id)
        {
            let _ = cancel_tx.send(());
        }
        Ok(())
    }
}

// Deterministic mock media provider

type TargetCloseHook = Arc<dyn Fn() + Send + Sync>;

struct MockMediaBackend {
    catalog: CaptureCatalog,
    next_node_id: AtomicU32,
    stopped_count: Arc<AtomicUsize>,
    target_close_hooks: Arc<Mutex<Vec<TargetCloseHook>>>,
}

impl MockMediaBackend {
    fn sample() -> Self {
        let mut catalog = CaptureCatalog::new();
        catalog.upsert_output(OutputCatalogEntry {
            global_id: 1,
            connector_name: "DP-1".to_owned(),
            description: "Primary 1440p Display".to_owned(),
            logical_x: 0,
            logical_y: 0,
            logical_width: 2560,
            logical_height: 1440,
            mode_width: 2560,
            mode_height: 1440,
            refresh_mhz: 144_000,
            scale: 1,
            transform: wl_output::Transform::Normal,
            wl_output: None,
        });
        catalog.upsert_output(OutputCatalogEntry {
            global_id: 2,
            connector_name: "HDMI-A-1".to_owned(),
            description: "Secondary 1080p Display".to_owned(),
            logical_x: 2560,
            logical_y: 0,
            logical_width: 1920,
            logical_height: 1080,
            mode_width: 1920,
            mode_height: 1080,
            refresh_mhz: 60_000,
            scale: 1,
            transform: wl_output::Transform::Normal,
            wl_output: None,
        });
        catalog.upsert_toplevel(ToplevelCatalogEntry {
            identifier: "win-firefox-1".to_owned(),
            app_id: "org.mozilla.firefox".to_owned(),
            title: "Kylver Portal Docs".to_owned(),
            handle: None,
        });

        Self {
            catalog,
            next_node_id: AtomicU32::new(100),
            stopped_count: Arc::new(AtomicUsize::new(0)),
            target_close_hooks: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn trigger_last_target_closed(&self) {
        let hook = self
            .target_close_hooks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pop();
        if let Some(cb) = hook {
            cb();
        }
    }
}

impl ScreenCastMediaBackend for MockMediaBackend {
    fn catalog(&self) -> Result<CaptureCatalog, ScreenCastError> {
        Ok(self.catalog.clone())
    }

    fn populate_thumbnails<'a>(
        &'a self,
        offered: &'a mut [OfferedCandidate],
        thumb_dir: &'a ThumbnailDirGuard,
        cancel_token: &'a RequestCancelToken,
    ) -> Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            populate_thumbnails_with_budget_cancellable(
                offered,
                thumb_dir,
                Duration::from_millis(250),
                Some(cancel_token),
                |_target, _budget| async {
                    let rgba = [0x33_u8, 0x99_u8, 0xff_u8, 0xff_u8].repeat(16);
                    CapturedImage::new(4, 4, rgba)
                },
            )
            .await;
        })
    }

    fn start_stream<'a>(
        &'a self,
        _session_label: String,
        _stream_index: usize,
        source: ResolvedCaptureSource,
        _cursor_mode: CursorMode,
        cancel_token: RequestCancelToken,
        on_target_closed: Arc<dyn Fn() + Send + Sync>,
    ) -> MediaFuture<'a, StartedMediaStream> {
        let node_id = self.next_node_id.fetch_add(1, Ordering::SeqCst);
        let stopped_count = Arc::clone(&self.stopped_count);
        let target_close_hooks = Arc::clone(&self.target_close_hooks);
        Box::pin(async move {
            if cancel_token.is_cancelled() {
                return Err(ScreenCastError::Cancelled);
            }
            target_close_hooks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(on_target_closed);

            let info = ScreenCastStreamInfo {
                node_id,
                id: source.id,
                position: source.position,
                size: (
                    i32::try_from(source.width).unwrap_or(i32::MAX),
                    i32::try_from(source.height).unwrap_or(i32::MAX),
                ),
                source_type: source.source_type,
                mapping_id: source.mapping_id,
            };
            Ok(StartedMediaStream::new(info, move || {
                stopped_count.fetch_add(1, Ordering::SeqCst);
            }))
        })
    }
}

// Test 1: Unconditional offline CLI verification (no dbus-daemon required)

#[test]
fn kylver_portal_offline_binary_exits_cleanly_without_host_session() {
    let tmp = IsolatedTempDir::new("offline-bin");
    let status = Command::new(env!("CARGO_BIN_EXE_kylver-portal"))
        .arg("--offline")
        .env(
            "DBUS_SESSION_BUS_ADDRESS",
            "unix:path=/nonexistent/kylver-portal-offline-test.sock",
        )
        .env("XDG_RUNTIME_DIR", &tmp.runtime_dir)
        .env("XDG_STATE_HOME", &tmp.state_dir)
        .env("XDG_CONFIG_HOME", &tmp.config_dir)
        .env("XDG_CACHE_HOME", &tmp.cache_dir)
        .env("HOME", &tmp.root)
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("PIPEWIRE_REMOTE")
        .status()
        .expect("run kylver-portal --offline");
    assert!(
        status.success(),
        "kylver-portal --offline must exit cleanly without host D-Bus/Wayland/PipeWire (status={status})"
    );
}

// Test 2: Real kylver-portal binary on private D-Bus + mock org.kylver.Compositor

#[tokio::test]
async fn kylver_portal_binary_settings_sync_global_shortcuts_and_replace_on_private_bus() {
    let tmp = IsolatedTempDir::new("binary-e2e");
    let Some(bus) = PrivateDbusDaemon::spawn(&tmp) else {
        eprintln!("skipping private-bus test: dbus-daemon binary not installed");
        return;
    };

    binary::run(&tmp, &bus).await;
}

// Test 3: ScreenCast + PortalPicker + Restore Token Rotation + Request.Close()

#[tokio::test]
async fn screencast_picker_restore_token_rotation_and_request_close_on_private_bus() {
    let tmp = IsolatedTempDir::new("screencast-e2e");
    let Some(bus) = PrivateDbusDaemon::spawn(&tmp) else {
        eprintln!("skipping private-bus test: dbus-daemon binary not installed");
        return;
    };

    screencast::run(&tmp, &bus).await;
}

// Test 4: Screenshot.{Screenshot, PickColor} & Request.Close() cancellation

#[tokio::test]
async fn screenshot_pick_color_and_request_close_on_private_bus() {
    let tmp = IsolatedTempDir::new("screenshot-e2e");
    let Some(bus) = PrivateDbusDaemon::spawn(&tmp) else {
        eprintln!("skipping private-bus test: dbus-daemon binary not installed");
        return;
    };

    screenshots::run(&tmp, &bus).await;
}

// Test 5: GlobalShortcuts round-trip, signals & bridge cleanup on private bus

#[tokio::test]
async fn global_shortcuts_round_trip_and_signals_on_private_bus() {
    let tmp = IsolatedTempDir::new("shortcuts-e2e");
    let Some(bus) = PrivateDbusDaemon::spawn(&tmp) else {
        eprintln!("skipping private-bus test: dbus-daemon binary not installed");
        return;
    };

    shortcuts::run(&bus).await;
}

// Test 6: Inhibit lifecycle, disconnect cleanup, monitor signals & Wayland bridge reconnect

#[tokio::test]
async fn inhibit_lifecycle_disconnect_and_bridge_reconnect_on_private_bus() {
    let tmp = IsolatedTempDir::new("inhibit-e2e");
    let Some(bus) = PrivateDbusDaemon::spawn(&tmp) else {
        eprintln!("skipping private-bus test: dbus-daemon binary not installed");
        return;
    };

    inhibit::run(&tmp, &bus).await;
}

// Test 7: Wallpaper URI validation, preview cancel/approve, Request.Close() & bridge v2/v1

#[tokio::test]
async fn wallpaper_uri_validation_preview_close_and_bridge_on_private_bus() {
    let tmp = IsolatedTempDir::new("wallpaper-e2e");
    let Some(bus) = PrivateDbusDaemon::spawn(&tmp) else {
        eprintln!("skipping private-bus test: dbus-daemon binary not installed");
        return;
    };

    wallpaper::run(&tmp, &bus).await;
}

#[tokio::test]
async fn remote_desktop_combined_eis_restore_and_lock_abort_on_private_bus() {
    let tmp = IsolatedTempDir::new("remote-desktop-e2e");
    let Some(bus) = PrivateDbusDaemon::spawn(&tmp) else {
        eprintln!("skipping private-bus test: dbus-daemon binary not installed");
        return;
    };

    remote_desktop::run(&tmp, &bus).await;
}

#[tokio::test]
async fn input_capture_barriers_eis_restore_and_lock_abort_on_private_bus() {
    let tmp = IsolatedTempDir::new("input-capture-e2e");
    let Some(bus) = PrivateDbusDaemon::spawn(&tmp) else {
        eprintln!("skipping private-bus test: dbus-daemon binary not installed");
        return;
    };

    input_capture::run(&tmp, &bus).await;
}
