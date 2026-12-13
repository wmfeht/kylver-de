//! Isolated private-bus end-to-end integration tests for `kylver-portal`.
//!
//! Spawns an ephemeral `dbus-daemon` bound to a temporary Unix domain socket inside a `0o700`
//! temp directory with zero host D-Bus, PipeWire, Wayland, or home-directory side effects.
//! Every spawned child process (`dbus-daemon`, `kylver-portal`) and temporary directory is torn
//! down deterministically via RAII `Drop` guards even on test panic.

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

// ---------------------------------------------------------------------------
// Mock org.kylver.Compositor (matching crates/kylver-compositor/src/dbus.rs)
// ---------------------------------------------------------------------------

mod mock_compositor {
    use std::sync::{Arc, Mutex};
    use zbus::object_server::SignalEmitter;

    pub(super) type AppearanceTuple = (u32, (f64, f64, f64), u32);

    pub(super) struct MockCompositorInterface {
        pub(super) appearance: Arc<Mutex<AppearanceTuple>>,
    }

    #[zbus::interface(name = "org.kylver.Compositor")]
    impl MockCompositorInterface {
        #[zbus(name = "GetAppearanceSettings")]
        pub(super) fn get_appearance_settings(&self) -> AppearanceTuple {
            *self
                .appearance
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        }

        #[zbus(signal, name = "AppearanceChanged")]
        pub(super) async fn appearance_changed(
            emitter: &SignalEmitter<'_>,
            color_scheme: u32,
            accent_color: (f64, f64, f64),
            contrast: u32,
        ) -> zbus::Result<()>;
    }
}

use mock_compositor::MockCompositorInterface;

// ---------------------------------------------------------------------------
// Authentic org.kylver.Shell.PortalPicker D-Bus service for private-bus E2E
// ---------------------------------------------------------------------------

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

// ---------------------------------------------------------------------------
// Deterministic mock media / screenshot / shortcuts providers
// ---------------------------------------------------------------------------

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

struct MockScreenshotProvider {
    interactive_started_tx: Arc<Mutex<Option<oneshot::Sender<()>>>>,
    pick_started_tx: Arc<Mutex<Option<oneshot::Sender<()>>>>,
    block_pick_until_cancel: Arc<std::sync::atomic::AtomicBool>,
}

impl MockScreenshotProvider {
    fn new() -> Self {
        Self {
            interactive_started_tx: Arc::new(Mutex::new(None)),
            pick_started_tx: Arc::new(Mutex::new(None)),
            block_pick_until_cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    fn arm_interactive_started(&self) -> oneshot::Receiver<()> {
        let (tx, rx) = oneshot::channel();
        *self
            .interactive_started_tx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(tx);
        rx
    }

    fn arm_pick_started(&self) -> oneshot::Receiver<()> {
        let (tx, rx) = oneshot::channel();
        *self
            .pick_started_tx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(tx);
        rx
    }
}

impl ScreenshotProvider for MockScreenshotProvider {
    fn capture_noninteractive<'a>(
        &'a self,
        cancel_token: RequestCancelToken,
    ) -> ScreenshotFuture<'a, CapturedImage> {
        Box::pin(async move {
            if cancel_token.is_cancelled() {
                return Err(ScreenshotError::Cancelled);
            }
            // 2x2 solid RGBA8 image (#3399FF).
            let rgba = vec![
                51, 153, 255, 255, 51, 153, 255, 255, 51, 153, 255, 255, 51, 153, 255, 255,
            ];
            CapturedImage::new(2, 2, rgba).map_err(|err| ScreenshotError::Capture(err.to_string()))
        })
    }

    fn capture_interactive<'a>(
        &'a self,
        cancel_token: RequestCancelToken,
    ) -> ScreenshotFuture<'a, PathBuf> {
        let started_tx = Arc::clone(&self.interactive_started_tx);
        Box::pin(async move {
            if let Some(tx) = started_tx
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
            {
                let _ = tx.send(());
            }
            cancel_token.cancelled().await;
            Err(ScreenshotError::Cancelled)
        })
    }

    fn pick_color_rgb8<'a>(
        &'a self,
        cancel_token: RequestCancelToken,
    ) -> ScreenshotFuture<'a, (u8, u8, u8)> {
        let started_tx = Arc::clone(&self.pick_started_tx);
        let block = self.block_pick_until_cancel.load(Ordering::SeqCst);
        Box::pin(async move {
            if let Some(tx) = started_tx
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
            {
                let _ = tx.send(());
            }
            if block {
                cancel_token.cancelled().await;
                return Err(ScreenshotError::Cancelled);
            }
            if cancel_token.is_cancelled() {
                return Err(ScreenshotError::Cancelled);
            }
            Ok((51, 153, 255))
        })
    }
}

struct RecordingShortcutsBridge {
    events: Arc<Mutex<Vec<String>>>,
}

impl GlobalShortcutsBridge for RecordingShortcutsBridge {
    fn on_shortcuts_bound(
        &self,
        session_handle: &str,
        app_id: &str,
        shortcuts: &[ShortcutDescriptor],
    ) {
        let ids: Vec<&str> = shortcuts.iter().map(|s| s.id.as_str()).collect();
        self.events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(format!("bind:{session_handle}:{app_id}:{}", ids.join(",")));
    }

    fn on_session_closed(&self, session_handle: &str, app_id: &str) {
        self.events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(format!("unbind:{session_handle}:{app_id}"));
    }
}

fn spawn_kylver_portal_binary(
    tmp: &IsolatedTempDir,
    bus_address: &str,
    extra_args: &[&str],
) -> ChildGuard {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_kylver-portal"));
    cmd.args(extra_args)
        .env("DBUS_SESSION_BUS_ADDRESS", bus_address)
        .env("XDG_RUNTIME_DIR", &tmp.runtime_dir)
        .env("XDG_STATE_HOME", &tmp.state_dir)
        .env("XDG_CONFIG_HOME", &tmp.config_dir)
        .env("XDG_CACHE_HOME", &tmp.cache_dir)
        .env("HOME", &tmp.root)
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("PIPEWIRE_REMOTE")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    ChildGuard::new(cmd.spawn().expect("spawn kylver-portal binary"))
}

// ---------------------------------------------------------------------------
// Test 1: Unconditional offline CLI verification (no dbus-daemon required)
// ---------------------------------------------------------------------------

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

// ---------------------------------------------------------------------------
// Test 2: Real kylver-portal binary on private D-Bus + mock org.kylver.Compositor
// ---------------------------------------------------------------------------

#[tokio::test]
async fn kylver_portal_binary_settings_sync_global_shortcuts_and_replace_on_private_bus() {
    let tmp = IsolatedTempDir::new("binary-e2e");
    let Some(bus) = PrivateDbusDaemon::spawn(&tmp) else {
        eprintln!("skipping private-bus test: dbus-daemon binary not installed");
        return;
    };

    // 1. Export mock org.kylver.Compositor on the private bus.
    let comp_conn = bus.connect().await;
    let initial_appearance = (
        COLOR_SCHEME_PREFER_DARK,
        (0.4, 0.6, 0.8),
        CONTRAST_NO_PREFERENCE,
    );
    let appearance_state = Arc::new(Mutex::new(initial_appearance));
    comp_conn
        .object_server()
        .at(
            COMPOSITOR_OBJECT_PATH,
            MockCompositorInterface {
                appearance: Arc::clone(&appearance_state),
            },
        )
        .await
        .expect("export mock org.kylver.Compositor");
    claim_name(&comp_conn, COMPOSITOR_BUS_NAME).await;

    // 2. Spawn the real kylver-portal binary connected to the private bus.
    let mut portal_proc = spawn_kylver_portal_binary(&tmp, bus.address(), &[]);

    let client_conn = bus.connect().await;
    let first_owner = wait_for_bus_name(&client_conn, PORTAL_BUS_NAME, RPC_TIMEOUT).await;
    assert!(
        first_owner.starts_with(':'),
        "expected unique bus name owner, got {first_owner}"
    );

    // 3. Introspect /org/freedesktop/portal/desktop to verify all 4 backend interfaces.
    let introspect_proxy = build_proxy(
        &client_conn,
        PORTAL_BUS_NAME,
        PORTAL_OBJECT_PATH,
        "org.freedesktop.DBus.Introspectable",
    )
    .await;
    let xml: String = timeout(RPC_TIMEOUT, introspect_proxy.call("Introspect", &()))
        .await
        .expect("Introspect timeout")
        .expect("Introspect RPC");
    for iface in PORTAL_INTERFACES {
        assert!(
            xml.contains(iface),
            "kylver-portal binary must export {iface} at {PORTAL_OBJECT_PATH}: {xml}"
        );
    }

    // 4. Verify org.freedesktop.impl.portal.Settings.{ReadAll, Read} synced from mock compositor.
    let settings_proxy = build_proxy(
        &client_conn,
        PORTAL_BUS_NAME,
        PORTAL_OBJECT_PATH,
        PORTAL_SETTINGS_INTERFACE,
    )
    .await;

    // Poll briefly until the background sync task has pulled initial settings from mock compositor.
    let sync_deadline = Instant::now() + RPC_TIMEOUT;
    loop {
        let accent: OwnedValue = timeout(
            RPC_TIMEOUT,
            settings_proxy.call("Read", &(APPEARANCE_NAMESPACE, ACCENT_COLOR_KEY)),
        )
        .await
        .expect("Settings.Read timeout")
        .expect("Settings.Read accent-color");
        let (r, g, b): (f64, f64, f64) = accent.try_into().expect("decode accent-color (ddd)");
        if (r - 0.4).abs() < 1e-6 && (g - 0.6).abs() < 1e-6 && (b - 0.8).abs() < 1e-6 {
            break;
        }
        assert!(
            Instant::now() < sync_deadline,
            "kylver-portal did not sync initial GetAppearanceSettings from mock compositor"
        );
        sleep(Duration::from_millis(25)).await;
    }

    let all: HashMap<String, HashMap<String, OwnedValue>> = timeout(
        RPC_TIMEOUT,
        settings_proxy.call("ReadAll", &(Vec::<String>::new(),)),
    )
    .await
    .expect("ReadAll timeout")
    .expect("ReadAll RPC");
    let appearance = all
        .get(APPEARANCE_NAMESPACE)
        .expect("org.freedesktop.appearance namespace");
    let scheme: u32 = appearance
        .get(COLOR_SCHEME_KEY)
        .expect("color-scheme key")
        .try_into()
        .expect("color-scheme u32");
    let contrast: u32 = appearance
        .get(CONTRAST_KEY)
        .expect("contrast key")
        .try_into()
        .expect("contrast u32");
    assert_eq!(scheme, COLOR_SCHEME_PREFER_DARK);
    assert_eq!(contrast, CONTRAST_NO_PREFERENCE);

    let missing_err = settings_proxy
        .call::<_, _, OwnedValue>("Read", &(APPEARANCE_NAMESPACE, "nonexistent-key"))
        .await
        .expect_err("unknown setting key must return NotFound error");
    assert!(
        missing_err.to_string().contains("NotFound"),
        "expected NotFound error, got {missing_err}"
    );

    // 5. Subscribe to SettingChanged, emit mock Compositor.AppearanceChanged, and assert live signals.
    let mut setting_changed_stream = settings_proxy
        .receive_signal("SettingChanged")
        .await
        .expect("subscribe SettingChanged");

    let updated_appearance = (
        COLOR_SCHEME_PREFER_LIGHT,
        (0.15, 0.55, 0.95),
        CONTRAST_HIGHER,
    );
    *appearance_state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = updated_appearance;

    let comp_iface = comp_conn
        .object_server()
        .interface::<_, MockCompositorInterface>(COMPOSITOR_OBJECT_PATH)
        .await
        .expect("lookup mock compositor interface");
    MockCompositorInterface::appearance_changed(
        comp_iface.signal_emitter(),
        updated_appearance.0,
        updated_appearance.1,
        updated_appearance.2,
    )
    .await
    .expect("emit AppearanceChanged");

    let mut received_keys = HashMap::new();
    for _ in 0..3 {
        let msg = timeout(RPC_TIMEOUT, setting_changed_stream.next())
            .await
            .expect("SettingChanged signal timeout")
            .expect("SettingChanged signal message");
        let (ns, key, val): (String, String, OwnedValue) = msg
            .body()
            .deserialize()
            .expect("deserialize SettingChanged body");
        assert_eq!(ns, APPEARANCE_NAMESPACE);
        received_keys.insert(key, val);
    }

    assert_eq!(
        u32::try_from(
            received_keys
                .get(COLOR_SCHEME_KEY)
                .expect("color-scheme signal")
        )
        .expect("u32"),
        COLOR_SCHEME_PREFER_LIGHT
    );
    assert_eq!(
        u32::try_from(received_keys.get(CONTRAST_KEY).expect("contrast signal")).expect("u32"),
        CONTRAST_HIGHER
    );
    let (ur, ug, ub): (f64, f64, f64) = received_keys
        .get(ACCENT_COLOR_KEY)
        .expect("accent-color signal")
        .clone()
        .try_into()
        .expect("(ddd)");
    assert!((ur - 0.15).abs() < 1e-6);
    assert!((ug - 0.55).abs() < 1e-6);
    assert!((ub - 0.95).abs() < 1e-6);

    // 6. Exercise GlobalShortcuts.{CreateSession, BindShortcuts, ListShortcuts} against live binary.
    let gs_proxy = build_proxy(
        &client_conn,
        PORTAL_BUS_NAME,
        PORTAL_OBJECT_PATH,
        PORTAL_GLOBAL_SHORTCUTS_INTERFACE,
    )
    .await;
    let req1 = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/bin/gs_create")
        .expect("req1");
    let sess1 = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/session/bin/gs_sess1")
        .expect("sess1");
    let empty_opts: HashMap<String, OwnedValue> = HashMap::new();
    let (create_code, _): (u32, HashMap<String, OwnedValue>) = timeout(
        RPC_TIMEOUT,
        gs_proxy.call(
            "CreateSession",
            &(req1, sess1.clone(), "com.obsproject.Studio", &empty_opts),
        ),
    )
    .await
    .expect("CreateSession timeout")
    .expect("CreateSession RPC");
    assert_eq!(create_code, PORTAL_RESPONSE_SUCCESS);

    let mut sc_props = HashMap::new();
    sc_props.insert(
        "description".to_owned(),
        OwnedValue::from(Str::from("Push to Talk")),
    );
    sc_props.insert(
        "preferred_trigger".to_owned(),
        OwnedValue::from(Str::from("CTRL+SHIFT+m")),
    );
    let req2 = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/bin/gs_bind")
        .expect("req2");
    let (bind_code, bind_res): (u32, HashMap<String, OwnedValue>) = timeout(
        RPC_TIMEOUT,
        gs_proxy.call(
            "BindShortcuts",
            &(
                req2,
                sess1.clone(),
                vec![("push-to-talk".to_owned(), sc_props)],
                "",
                &empty_opts,
            ),
        ),
    )
    .await
    .expect("BindShortcuts timeout")
    .expect("BindShortcuts RPC");
    assert_eq!(bind_code, PORTAL_RESPONSE_SUCCESS);
    let bound_list: Vec<(String, HashMap<String, OwnedValue>)> = bind_res
        .get("shortcuts")
        .expect("shortcuts key")
        .clone()
        .try_into()
        .expect("decode a(sa{sv})");
    assert_eq!(bound_list.len(), 1);
    assert_eq!(bound_list[0].0, "push-to-talk");

    let req3 = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/bin/gs_list")
        .expect("req3");
    let (list_code, list_res): (u32, HashMap<String, OwnedValue>) = timeout(
        RPC_TIMEOUT,
        gs_proxy.call("ListShortcuts", &(req3, sess1.clone())),
    )
    .await
    .expect("ListShortcuts timeout")
    .expect("ListShortcuts RPC");
    assert_eq!(list_code, PORTAL_RESPONSE_SUCCESS);
    let listed: Vec<(String, HashMap<String, OwnedValue>)> = list_res
        .get("shortcuts")
        .expect("listed shortcuts")
        .clone()
        .try_into()
        .expect("decode listed shortcuts");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].0, "push-to-talk");

    // 7. Verify --replace takes over cleanly and original process exits cleanly on NameLost.
    let mut replacement_proc = spawn_kylver_portal_binary(&tmp, bus.address(), &["--replace"]);
    let first_exit = portal_proc.wait_for_exit(RPC_TIMEOUT).await;
    assert!(
        first_exit.success(),
        "replaced kylver-portal instance must exit cleanly on NameLost (status={first_exit})"
    );

    let second_owner = wait_for_bus_name(&client_conn, PORTAL_BUS_NAME, RPC_TIMEOUT).await;
    assert_ne!(
        first_owner, second_owner,
        "replacement kylver-portal must own a new unique bus name"
    );

    // Poll until the replacement instance's async compositor sync task pulls COLOR_SCHEME_PREFER_LIGHT.
    let replace_sync_deadline = Instant::now() + RPC_TIMEOUT;
    loop {
        let latest_scheme: OwnedValue = timeout(
            RPC_TIMEOUT,
            settings_proxy.call("Read", &(APPEARANCE_NAMESPACE, COLOR_SCHEME_KEY)),
        )
        .await
        .expect("replacement Settings.Read timeout")
        .expect("replacement Settings.Read");
        if u32::try_from(latest_scheme).expect("scheme u32") == COLOR_SCHEME_PREFER_LIGHT {
            break;
        }
        assert!(
            Instant::now() < replace_sync_deadline,
            "replacement kylver-portal did not sync COLOR_SCHEME_PREFER_LIGHT from mock compositor"
        );
        sleep(Duration::from_millis(25)).await;
    }

    // 8. Verify SIGTERM triggers clean exit with status 0.
    replacement_proc.send_sigterm();
    let replacement_exit = replacement_proc.wait_for_exit(RPC_TIMEOUT).await;
    assert!(
        replacement_exit.success(),
        "kylver-portal must exit cleanly on SIGTERM (status={replacement_exit})"
    );
}

// ---------------------------------------------------------------------------
// Test 3: ScreenCast + PortalPicker + Restore Token Rotation + Request.Close()
// ---------------------------------------------------------------------------

#[tokio::test]
async fn screencast_picker_restore_token_rotation_and_request_close_on_private_bus() {
    let tmp = IsolatedTempDir::new("screencast-e2e");
    let Some(bus) = PrivateDbusDaemon::spawn(&tmp) else {
        eprintln!("skipping private-bus test: dbus-daemon binary not installed");
        return;
    };

    // 1. Export org.kylver.Shell.PortalPicker on a dedicated shell connection.
    let shell_conn = bus.connect().await;
    let picker_calls_count = Arc::new(AtomicUsize::new(0));
    let (picker_tx, mut picker_rx) = mpsc::unbounded_channel::<IncomingPickerCall>();
    let (cancel_pick_tx, mut cancel_pick_rx) = mpsc::unbounded_channel::<String>();
    shell_conn
        .object_server()
        .at(
            PORTAL_PICKER_OBJECT_PATH,
            TestPortalPickerInterface {
                calls_count: Arc::clone(&picker_calls_count),
                incoming_tx: picker_tx,
                cancelled_tx: cancel_pick_tx,
                pending_cancel: Arc::new(Mutex::new(HashMap::new())),
            },
        )
        .await
        .expect("export org.kylver.Shell.PortalPicker");
    claim_name(&shell_conn, PORTAL_PICKER_BUS_NAME).await;

    // 2. Register real ScreenCastBackend + real DbusPickerClient + on-disk RestoreTokenStore.
    let portal_conn = bus.connect().await;
    let requests = RequestRegistry::new();
    let sessions = SessionRegistry::new();
    let media = Arc::new(MockMediaBackend::sample());
    let restore_store_path = tmp
        .state_dir
        .join("kylver")
        .join("portal-restore-tokens.json");
    let restore_store =
        RestoreTokenStore::load_from_path(restore_store_path.clone(), current_unix_ms());
    let thumb_root = tmp.runtime_dir.join("kylver-portal-thumbs");

    let screencast = ScreenCastBackend::with_components(
        requests.clone(),
        sessions.clone(),
        restore_store,
        Arc::clone(&media) as Arc<dyn ScreenCastMediaBackend>,
        Arc::new(DbusPickerClient::new(portal_conn.clone())),
    )
    .with_thumbnail_root(thumb_root.clone());

    screencast
        .register(&portal_conn)
        .await
        .expect("register ScreenCastBackend");
    claim_name(&portal_conn, PORTAL_BUS_NAME).await;
    let session_watcher = sessions.spawn_owner_disconnect_watcher(portal_conn.clone());

    // 3. Connect portal client and verify ScreenCast v5 properties.
    let client_conn = bus.connect().await;
    let sc_proxy = build_proxy(
        &client_conn,
        PORTAL_BUS_NAME,
        PORTAL_OBJECT_PATH,
        PORTAL_SCREENCAST_INTERFACE,
    )
    .await;

    let version: u32 = sc_proxy.get_property("version").await.expect("version");
    let avail_types: u32 = sc_proxy
        .get_property("AvailableSourceTypes")
        .await
        .expect("AvailableSourceTypes");
    let avail_cursors: u32 = sc_proxy
        .get_property("AvailableCursorModes")
        .await
        .expect("AvailableCursorModes");
    assert_eq!(version, SCREENCAST_VERSION);
    assert_eq!(avail_types, AVAILABLE_SOURCE_TYPES);
    assert_eq!(avail_cursors, AVAILABLE_CURSOR_MODES);

    let app_id = "com.obsproject.Studio";
    let sess1 =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/session/sc/s1").expect("s1");
    let empty_opts: HashMap<String, OwnedValue> = HashMap::new();

    // 4. CreateSession + SelectSources (persist_mode = 2).
    let req_create =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/sc/create1")
            .expect("req_create");
    let (create_code, _): (u32, HashMap<String, OwnedValue>) = timeout(
        RPC_TIMEOUT,
        sc_proxy.call(
            "CreateSession",
            &(req_create, sess1.clone(), app_id, &empty_opts),
        ),
    )
    .await
    .expect("CreateSession timeout")
    .expect("CreateSession RPC");
    assert_eq!(create_code, PORTAL_RESPONSE_SUCCESS);

    let mut sel_opts = HashMap::new();
    sel_opts.insert("types".to_owned(), OwnedValue::from(3_u32));
    sel_opts.insert("multiple".to_owned(), OwnedValue::from(false));
    sel_opts.insert("cursor_mode".to_owned(), OwnedValue::from(2_u32));
    sel_opts.insert("persist_mode".to_owned(), OwnedValue::from(2_u32));
    let req_select =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/sc/select1")
            .expect("req_select");
    let (sel_code, _): (u32, HashMap<String, OwnedValue>) = timeout(
        RPC_TIMEOUT,
        sc_proxy.call(
            "SelectSources",
            &(req_select, sess1.clone(), app_id, &sel_opts),
        ),
    )
    .await
    .expect("SelectSources timeout")
    .expect("SelectSources RPC");
    assert_eq!(sel_code, PORTAL_RESPONSE_SUCCESS);

    // 5. First Start -> picker arrives with candidates + 0o600 thumbnails -> user CANCELS.
    let req_cancel =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/sc/start_cancel")
            .expect("req_cancel");
    let sc_proxy_cancel = sc_proxy.clone();
    let sess1_for_cancel = sess1.clone();
    let start_cancel_task = tokio::spawn(async move {
        sc_proxy_cancel
            .call::<_, _, (u32, HashMap<String, OwnedValue>)>(
                "Start",
                &(req_cancel, sess1_for_cancel, app_id, "", &empty_opts),
            )
            .await
    });

    let call1 = timeout(RPC_TIMEOUT, picker_rx.recv())
        .await
        .expect("picker call 1 timeout")
        .expect("picker call 1");
    assert_eq!(call1.app_id, app_id);
    assert!(call1.options.allow_monitors);
    assert!(call1.options.allow_windows);
    assert!(call1.options.allow_persist);
    assert_eq!(call1.candidates.len(), 3);
    let dp1_cand = call1
        .candidates
        .iter()
        .find(|c| c.id == "monitor:DP-1")
        .expect("monitor:DP-1 candidate");
    let thumb_path = PathBuf::from(
        dp1_cand
            .thumbnail_path
            .as_deref()
            .expect("thumbnail_path populated"),
    );
    assert!(
        thumb_path.exists(),
        "ephemeral thumbnail must exist while picker is open"
    );
    let thumb_mode = fs::metadata(&thumb_path)
        .expect("thumb metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(thumb_mode, 0o600, "thumbnail PNG must have mode 0o600");

    // User clicks Cancel.
    call1
        .reply_tx
        .send((false, "[]".to_owned(), false))
        .expect("send cancel reply");
    let (cancel_code, _) = timeout(RPC_TIMEOUT, start_cancel_task)
        .await
        .expect("start_cancel join timeout")
        .expect("start_cancel join")
        .expect("start_cancel RPC");
    assert_eq!(cancel_code, PORTAL_RESPONSE_CANCELLED);
    assert!(
        !thumb_path.exists(),
        "ephemeral thumbnail must be deleted immediately after picker settles"
    );

    // 6. Retry Start on same session -> user CONFIRMS monitor:DP-1 with persist = true.
    let sess1_proxy = zbus::proxy::Builder::<Proxy<'static>>::new(&client_conn)
        .destination(PORTAL_BUS_NAME)
        .expect("dest")
        .path(sess1.clone())
        .expect("session path")
        .interface(PORTAL_SESSION_INTERFACE)
        .expect("session iface")
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .expect("session proxy");
    let mut sess1_closed_stream = sess1_proxy
        .receive_signal("Closed")
        .await
        .expect("subscribe Session.Closed");

    let req_confirm =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/sc/start_confirm")
            .expect("req_confirm");
    let sc_proxy_confirm = sc_proxy.clone();
    let sess1_for_confirm = sess1.clone();
    let start_confirm_task = tokio::spawn(async move {
        let empty: HashMap<String, OwnedValue> = HashMap::new();
        sc_proxy_confirm
            .call::<_, _, (u32, HashMap<String, OwnedValue>)>(
                "Start",
                &(req_confirm, sess1_for_confirm, app_id, "", &empty),
            )
            .await
    });

    let call2 = timeout(RPC_TIMEOUT, picker_rx.recv())
        .await
        .expect("picker call 2 timeout")
        .expect("picker call 2");
    call2
        .reply_tx
        .send((true, "[\"monitor:DP-1\"]".to_owned(), true))
        .expect("send confirm reply");

    let (start_code, start_res) = timeout(RPC_TIMEOUT, start_confirm_task)
        .await
        .expect("start_confirm join timeout")
        .expect("start_confirm join")
        .expect("start_confirm RPC");
    assert_eq!(start_code, PORTAL_RESPONSE_SUCCESS);
    assert_eq!(picker_calls_count.load(Ordering::SeqCst), 2);

    let streams: Vec<(u32, HashMap<String, OwnedValue>)> = start_res
        .get("streams")
        .expect("streams key")
        .clone()
        .try_into()
        .expect("decode streams a(ua{sv})");
    assert_eq!(streams.len(), 1);
    assert_eq!(streams[0].0, 100);
    let stream_id: &str = streams[0]
        .1
        .get("id")
        .expect("stream id")
        .try_into()
        .expect("stream id str");
    assert_eq!(stream_id, "monitor:DP-1");
    let source_type: u32 = streams[0]
        .1
        .get("source_type")
        .expect("source_type")
        .try_into()
        .expect("source_type u32");
    assert_eq!(source_type, SOURCE_TYPE_MONITOR);

    let token_1: String = start_res
        .get("restore_token")
        .expect("restore_token persisted")
        .clone()
        .try_into()
        .expect("token_1 string");
    assert!(!token_1.is_empty());

    // Verify atomic 0o600 on-disk persistence inside isolated XDG_STATE_HOME.
    assert!(
        restore_store_path.exists(),
        "restore token file must exist at {}",
        restore_store_path.display()
    );
    let store_mode = fs::metadata(&restore_store_path)
        .expect("store metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(store_mode, 0o600, "restore token store must be mode 0o600");

    // 7. Trigger compositor target-closed -> Session.Closed signal emitted over private bus.
    media.trigger_last_target_closed();
    let closed_msg = timeout(RPC_TIMEOUT, sess1_closed_stream.next())
        .await
        .expect("Session.Closed signal timeout")
        .expect("Session.Closed message");
    let _closed_details: HashMap<String, OwnedValue> = closed_msg
        .body()
        .deserialize()
        .expect("deserialize Session.Closed");
    assert_eq!(media.stopped_count.load(Ordering::SeqCst), 1);

    // 8. Second session with token_1 -> auto-matches WITHOUT picker AND rotates token_1 -> token_2.
    let sess2 =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/session/sc/s2").expect("s2");
    let req_c2 =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/sc/c2").expect("c2");
    let (c2, _): (u32, HashMap<String, OwnedValue>) = timeout(
        RPC_TIMEOUT,
        sc_proxy.call(
            "CreateSession",
            &(
                req_c2,
                sess2.clone(),
                app_id,
                &HashMap::<String, OwnedValue>::new(),
            ),
        ),
    )
    .await
    .expect("CreateSession 2 timeout")
    .expect("CreateSession 2 RPC");
    assert_eq!(c2, PORTAL_RESPONSE_SUCCESS);

    let mut sel_opts_restore = HashMap::new();
    sel_opts_restore.insert("types".to_owned(), OwnedValue::from(3_u32));
    sel_opts_restore.insert("multiple".to_owned(), OwnedValue::from(false));
    sel_opts_restore.insert("cursor_mode".to_owned(), OwnedValue::from(2_u32));
    sel_opts_restore.insert("persist_mode".to_owned(), OwnedValue::from(2_u32));
    sel_opts_restore.insert(
        "restore_token".to_owned(),
        OwnedValue::from(Str::from(token_1.clone())),
    );
    let req_s2 =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/sc/s2").expect("s2");
    let (s2_code, _): (u32, HashMap<String, OwnedValue>) = timeout(
        RPC_TIMEOUT,
        sc_proxy.call(
            "SelectSources",
            &(req_s2, sess2.clone(), app_id, &sel_opts_restore),
        ),
    )
    .await
    .expect("SelectSources 2 timeout")
    .expect("SelectSources 2 RPC");
    assert_eq!(s2_code, PORTAL_RESPONSE_SUCCESS);

    let req_st2 =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/sc/st2").expect("st2");
    let (st2_code, st2_res): (u32, HashMap<String, OwnedValue>) = timeout(
        RPC_TIMEOUT,
        sc_proxy.call(
            "Start",
            &(
                req_st2,
                sess2.clone(),
                app_id,
                "",
                &HashMap::<String, OwnedValue>::new(),
            ),
        ),
    )
    .await
    .expect("Start 2 timeout")
    .expect("Start 2 RPC");
    assert_eq!(st2_code, PORTAL_RESPONSE_SUCCESS);
    assert_eq!(
        picker_calls_count.load(Ordering::SeqCst),
        2,
        "restore token auto-match must NOT open the interactive picker"
    );
    let token_2: String = st2_res
        .get("restore_token")
        .expect("rotated restore_token")
        .clone()
        .try_into()
        .expect("token_2 string");
    assert_ne!(
        token_1, token_2,
        "redeeming a restore token must rotate it to a fresh single-use token"
    );

    // 9. Replaying the old single-use token_1 MUST fall back to interactive picker, and
    //    invoking Request.Close() mid-flight MUST cancel Start and notify CancelPick.
    let sess3 =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/session/sc/s3").expect("s3");
    let req_c3 =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/sc/c3").expect("c3");
    let (c3, _): (u32, HashMap<String, OwnedValue>) = timeout(
        RPC_TIMEOUT,
        sc_proxy.call(
            "CreateSession",
            &(
                req_c3,
                sess3.clone(),
                app_id,
                &HashMap::<String, OwnedValue>::new(),
            ),
        ),
    )
    .await
    .expect("CreateSession 3 timeout")
    .expect("CreateSession 3 RPC");
    assert_eq!(c3, PORTAL_RESPONSE_SUCCESS);

    let req_s3 =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/sc/s3").expect("s3");
    let (s3_code, _): (u32, HashMap<String, OwnedValue>) = timeout(
        RPC_TIMEOUT,
        sc_proxy.call(
            "SelectSources",
            &(req_s3, sess3.clone(), app_id, &sel_opts_restore),
        ),
    )
    .await
    .expect("SelectSources 3 timeout")
    .expect("SelectSources 3 RPC");
    assert_eq!(s3_code, PORTAL_RESPONSE_SUCCESS);

    let req_close_handle =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/sc/st3_close")
            .expect("req_close_handle");
    let sc_proxy_3 = sc_proxy.clone();
    let req_for_start3 = req_close_handle.clone();
    let sess3_for_start = sess3.clone();
    let start3_task = tokio::spawn(async move {
        let empty: HashMap<String, OwnedValue> = HashMap::new();
        sc_proxy_3
            .call::<_, _, (u32, HashMap<String, OwnedValue>)>(
                "Start",
                &(req_for_start3, sess3_for_start, app_id, "", &empty),
            )
            .await
    });

    // Old single-use token_1 was rejected, so picker opens (call #3).
    let call3 = timeout(RPC_TIMEOUT, picker_rx.recv())
        .await
        .expect("picker call 3 timeout (old rotated token must fall back to picker)")
        .expect("picker call 3");
    assert_eq!(picker_calls_count.load(Ordering::SeqCst), 3);

    // Invoke org.freedesktop.impl.portal.Request.Close() mid-flight!
    let req_proxy = zbus::proxy::Builder::<Proxy<'static>>::new(&client_conn)
        .destination(PORTAL_BUS_NAME)
        .expect("dest")
        .path(req_close_handle.clone())
        .expect("req path")
        .interface(PORTAL_REQUEST_INTERFACE)
        .expect("req iface")
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .expect("Request proxy");
    let (): () = timeout(RPC_TIMEOUT, req_proxy.call("Close", &()))
        .await
        .expect("Request.Close timeout")
        .expect("Request.Close RPC");

    let cancelled_req_id = timeout(RPC_TIMEOUT, cancel_pick_rx.recv())
        .await
        .expect("CancelPick timeout")
        .expect("CancelPick req_id");
    assert_eq!(cancelled_req_id, call3.request_id);

    let (st3_code, _) = timeout(RPC_TIMEOUT, start3_task)
        .await
        .expect("start3 join timeout")
        .expect("start3 join")
        .expect("start3 RPC");
    assert_eq!(st3_code, PORTAL_RESPONSE_CANCELLED);

    // 10. Cross-app isolation: another app_id attempting to redeem token_2 MUST fall back to the
    //     picker without revoking the rightful owner's token.
    let other_app = "org.example.UntrustedApp";
    let sess4 =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/session/sc/s4").expect("s4");
    let req_c4 =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/sc/c4").expect("c4");
    let (c4, _): (u32, HashMap<String, OwnedValue>) = timeout(
        RPC_TIMEOUT,
        sc_proxy.call(
            "CreateSession",
            &(
                req_c4,
                sess4.clone(),
                other_app,
                &HashMap::<String, OwnedValue>::new(),
            ),
        ),
    )
    .await
    .expect("CreateSession 4 timeout")
    .expect("CreateSession 4 RPC");
    assert_eq!(c4, PORTAL_RESPONSE_SUCCESS);

    let mut sel_opts_token2 = HashMap::new();
    sel_opts_token2.insert("types".to_owned(), OwnedValue::from(3_u32));
    sel_opts_token2.insert("multiple".to_owned(), OwnedValue::from(false));
    sel_opts_token2.insert("cursor_mode".to_owned(), OwnedValue::from(2_u32));
    sel_opts_token2.insert("persist_mode".to_owned(), OwnedValue::from(2_u32));
    sel_opts_token2.insert(
        "restore_token".to_owned(),
        OwnedValue::from(Str::from(token_2.clone())),
    );
    let req_s4 =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/sc/s4").expect("s4");
    let (s4_code, _): (u32, HashMap<String, OwnedValue>) = timeout(
        RPC_TIMEOUT,
        sc_proxy.call(
            "SelectSources",
            &(req_s4, sess4.clone(), other_app, &sel_opts_token2),
        ),
    )
    .await
    .expect("SelectSources 4 timeout")
    .expect("SelectSources 4 RPC");
    assert_eq!(s4_code, PORTAL_RESPONSE_SUCCESS);

    let req_st4 =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/sc/st4").expect("st4");
    let sc_proxy_4 = sc_proxy.clone();
    let sess4_for_start = sess4.clone();
    let start4_task = tokio::spawn(async move {
        let empty: HashMap<String, OwnedValue> = HashMap::new();
        sc_proxy_4
            .call::<_, _, (u32, HashMap<String, OwnedValue>)>(
                "Start",
                &(req_st4, sess4_for_start, other_app, "", &empty),
            )
            .await
    });

    let call4 = timeout(RPC_TIMEOUT, picker_rx.recv())
        .await
        .expect("picker call 4 timeout (cross-app restore token must be rejected)")
        .expect("picker call 4");
    assert_eq!(call4.app_id, other_app);
    assert_eq!(picker_calls_count.load(Ordering::SeqCst), 4);
    call4
        .reply_tx
        .send((false, "[]".to_owned(), false))
        .expect("cancel cross-app picker");
    let (st4_code, _) = timeout(RPC_TIMEOUT, start4_task)
        .await
        .expect("start4 join timeout")
        .expect("start4 join")
        .expect("start4 RPC");
    assert_eq!(st4_code, PORTAL_RESPONSE_CANCELLED);

    // 11. Rightful owner (`com.obsproject.Studio`) MUST still be able to redeem token_2 without
    //     opening the picker, proving the cross-app rejection did not revoke the owner's grant.
    let sess5 =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/session/sc/s5").expect("s5");
    let req_c5 =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/sc/c5").expect("c5");
    let (c5, _): (u32, HashMap<String, OwnedValue>) = timeout(
        RPC_TIMEOUT,
        sc_proxy.call(
            "CreateSession",
            &(
                req_c5,
                sess5.clone(),
                app_id,
                &HashMap::<String, OwnedValue>::new(),
            ),
        ),
    )
    .await
    .expect("CreateSession 5 timeout")
    .expect("CreateSession 5 RPC");
    assert_eq!(c5, PORTAL_RESPONSE_SUCCESS);

    let req_s5 =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/sc/s5").expect("s5");
    let (s5_code, _): (u32, HashMap<String, OwnedValue>) = timeout(
        RPC_TIMEOUT,
        sc_proxy.call(
            "SelectSources",
            &(req_s5, sess5.clone(), app_id, &sel_opts_token2),
        ),
    )
    .await
    .expect("SelectSources 5 timeout")
    .expect("SelectSources 5 RPC");
    assert_eq!(s5_code, PORTAL_RESPONSE_SUCCESS);

    let req_st5 =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/sc/st5").expect("st5");
    let (st5_code, st5_res): (u32, HashMap<String, OwnedValue>) = timeout(
        RPC_TIMEOUT,
        sc_proxy.call(
            "Start",
            &(
                req_st5,
                sess5.clone(),
                app_id,
                "",
                &HashMap::<String, OwnedValue>::new(),
            ),
        ),
    )
    .await
    .expect("Start 5 timeout")
    .expect("Start 5 RPC");
    assert_eq!(st5_code, PORTAL_RESPONSE_SUCCESS);
    assert_eq!(
        picker_calls_count.load(Ordering::SeqCst),
        4,
        "rightful owner redemption of token_2 must auto-match without opening the picker"
    );
    let token_3: String = st5_res
        .get("restore_token")
        .expect("rotated token_3")
        .clone()
        .try_into()
        .expect("token_3 string");
    assert_ne!(
        token_2, token_3,
        "rightful owner redemption must rotate token_2 to a fresh token_3"
    );

    // Clean shutdown of sessions & watcher.
    sessions.close_all().await;
    session_watcher.shutdown().await;
    assert!(
        !thumb_root.exists() || fs::read_dir(&thumb_root).map_or(true, |mut d| d.next().is_none()),
        "no ephemeral thumbnail directories should remain after sessions settle"
    );
}

// ---------------------------------------------------------------------------
// Test 4: Screenshot.{Screenshot, PickColor} & Request.Close() cancellation
// ---------------------------------------------------------------------------

#[tokio::test]
async fn screenshot_pick_color_and_request_close_on_private_bus() {
    let tmp = IsolatedTempDir::new("screenshot-e2e");
    let Some(bus) = PrivateDbusDaemon::spawn(&tmp) else {
        eprintln!("skipping private-bus test: dbus-daemon binary not installed");
        return;
    };

    let portal_conn = bus.connect().await;
    let requests = RequestRegistry::new();
    let provider = Arc::new(MockScreenshotProvider::new());
    let screenshots_dir = tmp.cache_dir.join("kylver").join("portal-screenshots");
    let screenshot_backend = ScreenshotBackend::with_provider(
        requests.clone(),
        Arc::clone(&provider) as Arc<dyn ScreenshotProvider>,
    )
    .with_screenshots_dir(screenshots_dir.clone());

    screenshot_backend
        .register(&portal_conn)
        .await
        .expect("register ScreenshotBackend");
    claim_name(&portal_conn, PORTAL_BUS_NAME).await;

    let client_conn = bus.connect().await;
    let ss_proxy = build_proxy(
        &client_conn,
        PORTAL_BUS_NAME,
        PORTAL_OBJECT_PATH,
        PORTAL_SCREENSHOT_INTERFACE,
    )
    .await;

    // 1. Non-interactive Screenshot -> atomic 0o600 PNG + file:// URI.
    let req1 = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/ss/shot1")
        .expect("req1");
    let mut opts = HashMap::new();
    opts.insert("interactive".to_owned(), OwnedValue::from(false));
    let (shot_code, shot_res): (u32, HashMap<String, OwnedValue>) = timeout(
        RPC_TIMEOUT,
        ss_proxy.call("Screenshot", &(req1, "org.test.App", "", &opts)),
    )
    .await
    .expect("Screenshot timeout")
    .expect("Screenshot RPC");
    assert_eq!(shot_code, PORTAL_RESPONSE_SUCCESS);
    let uri: String = shot_res
        .get("uri")
        .expect("uri key")
        .clone()
        .try_into()
        .expect("uri string");
    let file_path = Path::new(
        uri.strip_prefix("file://")
            .expect("screenshot uri must start with file://"),
    );
    assert!(
        file_path.starts_with(&screenshots_dir),
        "screenshot must be written inside isolated temp dir: {}",
        file_path.display()
    );
    assert!(file_path.exists(), "screenshot PNG must exist on disk");
    let png_mode = fs::metadata(file_path)
        .expect("png metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(png_mode, 0o600, "screenshot PNG must be mode 0o600");
    let decoded = image::open(file_path).expect("decode saved PNG").to_rgba8();
    assert_eq!(decoded.dimensions(), (2, 2));
    assert_eq!(decoded.get_pixel(0, 0).0, [51, 153, 255, 255]);

    // 2. PickColor -> normalized sRGB (f64, f64, f64).
    let req2 = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/ss/pick1")
        .expect("req2");
    let (pick_code, pick_res): (u32, HashMap<String, OwnedValue>) = timeout(
        RPC_TIMEOUT,
        ss_proxy.call(
            "PickColor",
            &(
                req2,
                "org.test.App",
                "",
                &HashMap::<String, OwnedValue>::new(),
            ),
        ),
    )
    .await
    .expect("PickColor timeout")
    .expect("PickColor RPC");
    assert_eq!(pick_code, PORTAL_RESPONSE_SUCCESS);
    let (r, g, b): (f64, f64, f64) = pick_res
        .get("color")
        .expect("color key")
        .clone()
        .try_into()
        .expect("color (ddd)");
    assert!((r - 51.0 / 255.0).abs() < 1e-6);
    assert!((g - 153.0 / 255.0).abs() < 1e-6);
    assert!((b - 1.0).abs() < 1e-6);

    // 3. Mid-flight Request.Close() on interactive Screenshot cancels cleanly (code 1).
    let req_cancel =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/ss/cancel1")
            .expect("req_cancel");
    let started_rx = provider.arm_interactive_started();
    let ss_proxy_cancel = ss_proxy.clone();
    let req_for_call = req_cancel.clone();
    let interactive_task = tokio::spawn(async move {
        let mut iopts = HashMap::new();
        iopts.insert("interactive".to_owned(), OwnedValue::from(true));
        ss_proxy_cancel
            .call::<_, _, (u32, HashMap<String, OwnedValue>)>(
                "Screenshot",
                &(req_for_call, "org.test.App", "", &iopts),
            )
            .await
    });

    timeout(RPC_TIMEOUT, started_rx)
        .await
        .expect("interactive screenshot did not start")
        .expect("interactive started sender dropped");

    let req_proxy = zbus::proxy::Builder::<Proxy<'static>>::new(&client_conn)
        .destination(PORTAL_BUS_NAME)
        .expect("dest")
        .path(req_cancel.clone())
        .expect("req path")
        .interface(PORTAL_REQUEST_INTERFACE)
        .expect("req iface")
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .expect("Request proxy");
    let (): () = timeout(RPC_TIMEOUT, req_proxy.call("Close", &()))
        .await
        .expect("Request.Close timeout")
        .expect("Request.Close RPC");

    let (cancel_code, cancel_res) = timeout(RPC_TIMEOUT, interactive_task)
        .await
        .expect("interactive_task join timeout")
        .expect("interactive_task join")
        .expect("interactive_task RPC");
    assert_eq!(cancel_code, PORTAL_RESPONSE_CANCELLED);
    assert!(cancel_res.is_empty());

    // 4. Mid-flight Request.Close() on PickColor cancels cleanly (code 1).
    provider
        .block_pick_until_cancel
        .store(true, Ordering::SeqCst);
    let req_pick_cancel =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/ss/pick_cancel")
            .expect("req_pick_cancel");
    let pick_started_rx = provider.arm_pick_started();
    let ss_proxy_pick = ss_proxy.clone();
    let req_for_pick = req_pick_cancel.clone();
    let pick_task = tokio::spawn(async move {
        let empty: HashMap<String, OwnedValue> = HashMap::new();
        ss_proxy_pick
            .call::<_, _, (u32, HashMap<String, OwnedValue>)>(
                "PickColor",
                &(req_for_pick, "org.test.App", "", &empty),
            )
            .await
    });

    timeout(RPC_TIMEOUT, pick_started_rx)
        .await
        .expect("PickColor did not start")
        .expect("PickColor started sender dropped");

    let pick_req_proxy = zbus::proxy::Builder::<Proxy<'static>>::new(&client_conn)
        .destination(PORTAL_BUS_NAME)
        .expect("dest")
        .path(req_pick_cancel)
        .expect("req path")
        .interface(PORTAL_REQUEST_INTERFACE)
        .expect("req iface")
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .expect("PickColor Request proxy");
    let (): () = timeout(RPC_TIMEOUT, pick_req_proxy.call("Close", &()))
        .await
        .expect("PickColor Request.Close timeout")
        .expect("PickColor Request.Close RPC");

    let (pick_cancel_code, pick_cancel_res) = timeout(RPC_TIMEOUT, pick_task)
        .await
        .expect("pick_task join timeout")
        .expect("pick_task join")
        .expect("pick_task RPC");
    assert_eq!(pick_cancel_code, PORTAL_RESPONSE_CANCELLED);
    assert!(pick_cancel_res.is_empty());
}

// ---------------------------------------------------------------------------
// Test 5: GlobalShortcuts round-trip, signals & bridge cleanup on private bus
// ---------------------------------------------------------------------------

#[tokio::test]
async fn global_shortcuts_round_trip_and_signals_on_private_bus() {
    let tmp = IsolatedTempDir::new("shortcuts-e2e");
    let Some(bus) = PrivateDbusDaemon::spawn(&tmp) else {
        eprintln!("skipping private-bus test: dbus-daemon binary not installed");
        return;
    };

    let portal_conn = bus.connect().await;
    let requests = RequestRegistry::new();
    let sessions = SessionRegistry::new();
    let bridge_events = Arc::new(Mutex::new(Vec::new()));
    let gs_backend = GlobalShortcutsBackend::with_bridge(
        requests,
        sessions.clone(),
        Arc::new(RecordingShortcutsBridge {
            events: Arc::clone(&bridge_events),
        }),
    );

    gs_backend
        .register(&portal_conn)
        .await
        .expect("register GlobalShortcutsBackend");
    claim_name(&portal_conn, PORTAL_BUS_NAME).await;
    let session_watcher = sessions.spawn_owner_disconnect_watcher(portal_conn.clone());

    let client_conn = bus.connect().await;
    let gs_proxy = build_proxy(
        &client_conn,
        PORTAL_BUS_NAME,
        PORTAL_OBJECT_PATH,
        PORTAL_GLOBAL_SHORTCUTS_INTERFACE,
    )
    .await;

    let mut changed_stream = gs_proxy
        .receive_signal("ShortcutsChanged")
        .await
        .expect("subscribe ShortcutsChanged");
    let mut activated_stream = gs_proxy
        .receive_signal("Activated")
        .await
        .expect("subscribe Activated");
    let mut deactivated_stream = gs_proxy
        .receive_signal("Deactivated")
        .await
        .expect("subscribe Deactivated");

    let sess =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/session/gs/s1").expect("sess");
    let req_create =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/gs/c1").expect("c1");
    let empty_opts: HashMap<String, OwnedValue> = HashMap::new();
    let (create_code, _): (u32, HashMap<String, OwnedValue>) = timeout(
        RPC_TIMEOUT,
        gs_proxy.call(
            "CreateSession",
            &(
                req_create,
                sess.clone(),
                "com.discordapp.Discord",
                &empty_opts,
            ),
        ),
    )
    .await
    .expect("CreateSession timeout")
    .expect("CreateSession RPC");
    assert_eq!(create_code, PORTAL_RESPONSE_SUCCESS);

    let mut mute_props = HashMap::new();
    mute_props.insert(
        "description".to_owned(),
        OwnedValue::from(Str::from("Toggle Mute")),
    );
    mute_props.insert(
        "preferred_trigger".to_owned(),
        OwnedValue::from(Str::from("CTRL+ALT+m")),
    );
    let req_bind =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/gs/b1").expect("b1");
    let (bind_code, _): (u32, HashMap<String, OwnedValue>) = timeout(
        RPC_TIMEOUT,
        gs_proxy.call(
            "BindShortcuts",
            &(
                req_bind,
                sess.clone(),
                vec![("toggle-mute".to_owned(), mute_props)],
                "",
                &empty_opts,
            ),
        ),
    )
    .await
    .expect("BindShortcuts timeout")
    .expect("BindShortcuts RPC");
    assert_eq!(bind_code, PORTAL_RESPONSE_SUCCESS);

    let changed_msg = timeout(RPC_TIMEOUT, changed_stream.next())
        .await
        .expect("ShortcutsChanged timeout")
        .expect("ShortcutsChanged message");
    type WireShortcutList = Vec<(String, HashMap<String, OwnedValue>)>;
    let (sig_sess, sig_shortcuts): (OwnedObjectPath, WireShortcutList) = changed_msg
        .body()
        .deserialize()
        .expect("deserialize ShortcutsChanged");
    assert_eq!(sig_sess, sess);
    assert_eq!(sig_shortcuts.len(), 1);
    assert_eq!(sig_shortcuts[0].0, "toggle-mute");

    let req_list =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/gs/l1").expect("l1");
    let (list_code, list_res): (u32, HashMap<String, OwnedValue>) = timeout(
        RPC_TIMEOUT,
        gs_proxy.call("ListShortcuts", &(req_list, sess.clone())),
    )
    .await
    .expect("ListShortcuts timeout")
    .expect("ListShortcuts RPC");
    assert_eq!(list_code, PORTAL_RESPONSE_SUCCESS);
    let listed: Vec<(String, HashMap<String, OwnedValue>)> = list_res
        .get("shortcuts")
        .expect("shortcuts key")
        .clone()
        .try_into()
        .expect("decode listed shortcuts");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].0, "toggle-mute");

    // Verify Activated & Deactivated signals flow cleanly over D-Bus.
    gs_backend
        .emit_activated(
            &portal_conn,
            sess.clone(),
            "toggle-mute",
            12_345,
            HashMap::new(),
        )
        .await
        .expect("emit Activated");
    let act_msg = timeout(RPC_TIMEOUT, activated_stream.next())
        .await
        .expect("Activated timeout")
        .expect("Activated message");
    let (act_sess, act_id, act_ts, _): (OwnedObjectPath, String, u64, HashMap<String, Value<'_>>) =
        act_msg.body().deserialize().expect("deserialize Activated");
    assert_eq!(act_sess, sess);
    assert_eq!(act_id, "toggle-mute");
    assert_eq!(act_ts, 12_345);

    gs_backend
        .emit_deactivated(
            &portal_conn,
            sess.clone(),
            "toggle-mute",
            12_400,
            HashMap::new(),
        )
        .await
        .expect("emit Deactivated");
    let deact_msg = timeout(RPC_TIMEOUT, deactivated_stream.next())
        .await
        .expect("Deactivated timeout")
        .expect("Deactivated message");
    let (deact_sess, deact_id, deact_ts, _): (
        OwnedObjectPath,
        String,
        u64,
        HashMap<String, Value<'_>>,
    ) = deact_msg
        .body()
        .deserialize()
        .expect("deserialize Deactivated");
    assert_eq!(deact_sess, sess);
    assert_eq!(deact_id, "toggle-mute");
    assert_eq!(deact_ts, 12_400);

    // Close session via D-Bus Session.Close() and confirm bridge unbind fired.
    let sess_proxy = zbus::proxy::Builder::<Proxy<'static>>::new(&client_conn)
        .destination(PORTAL_BUS_NAME)
        .expect("dest")
        .path(sess.clone())
        .expect("session path")
        .interface(PORTAL_SESSION_INTERFACE)
        .expect("session iface")
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .expect("session proxy");
    let (): () = timeout(RPC_TIMEOUT, sess_proxy.call("Close", &()))
        .await
        .expect("Session.Close timeout")
        .expect("Session.Close RPC");

    assert_eq!(gs_backend.active_session_count(), 0);
    let recorded = bridge_events
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    assert_eq!(
        recorded,
        vec![
            format!("bind:{sess}:com.discordapp.Discord:toggle-mute"),
            format!("unbind:{sess}:com.discordapp.Discord"),
        ]
    );

    session_watcher.shutdown().await;
}
