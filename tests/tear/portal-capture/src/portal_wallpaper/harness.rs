// SPDX-License-Identifier: MIT

use std::{
    collections::{BTreeSet, HashMap},
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use kylver_portal::{
    InhibitBackend, PortalWaylandClient, SessionRegistry, WallpaperBackend,
    inhibit::INHIBIT_FLAG_IDLE,
    request::{
        PORTAL_RESPONSE_CANCELLED, PORTAL_RESPONSE_OTHER, PORTAL_RESPONSE_SUCCESS,
        PortalCallContext, RequestCancelToken, RequestRegistry,
    },
    wallpaper::{
        MAX_PREVIEW_HEIGHT, MAX_PREVIEW_WIDTH, WallpaperBridge, WallpaperFuture,
        WallpaperPreviewClient, WallpaperPreviewError, WallpaperPreviewRequest,
        WaylandWallpaperBridge, parse_file_uri,
    },
};
use kylver_protocol::wayland::client::kylver_portal_bridge_manager_v1::WallpaperTarget as WireTarget;
use serde::Serialize;
use tear_host::Failure;
use tempfile::TempDir;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Str};

use kylver_tear_support::portal::{BridgePeer, CompositorServer, WallpaperReply};

use super::{
    actions::{FileCase, PreviewCase, TargetCase, UriCase, WallpaperAction},
    fixtures::{WallpaperFixtures, count_entries, file_uri, verify_pinned_root},
    probes::{
        probe_bridge_v1, probe_concurrency_and_pinning, probe_controlled_bridge, probe_dbus_wire,
        probe_persisted_targets, probe_sandbox_gating,
    },
};

const SYNC_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, Serialize)]
pub struct PortalWallpaperSnap {
    pub compositor_online: bool,
    pub bridge_version: u32,
    pub background: Option<String>,
    pub lockscreen_override: Option<String>,
    pub effective_lockscreen: Option<String>,
    pub backend_inhibits: usize,
    pub compositor_inhibits: usize,
    pub active_requests: usize,
}

#[derive(Clone)]
enum PreviewMode {
    Approve,
    Cancel,
    Unavailable,
    DbusError,
    WaitCancel,
}

struct ObservedPreviewCall {
    request_id: String,
    app_id: String,
    target: String,
    filename: String,
    preview_path: Option<String>,
    preview_perms_ok: bool,
    preview_dims_ok: bool,
}

struct ScriptedPreview {
    mode: PreviewMode,
    entered: Option<Arc<tokio::sync::Notify>>,
    calls: Arc<Mutex<Vec<ObservedPreviewCall>>>,
}

impl ScriptedPreview {
    fn new(
        mode: PreviewMode,
        entered: Option<Arc<tokio::sync::Notify>>,
        calls: Arc<Mutex<Vec<ObservedPreviewCall>>>,
    ) -> Self {
        Self {
            mode,
            entered,
            calls,
        }
    }
}

fn check_preview_file(path: Option<&str>) -> (bool, bool) {
    let Some(raw) = path else {
        return (true, true);
    };
    let p = Path::new(raw);
    let file_ok = fs::metadata(p).is_ok_and(|m| (m.permissions().mode() & 0o777) == 0o600);
    let dir_ok = p
        .parent()
        .and_then(|d| fs::metadata(d).ok())
        .is_some_and(|m| (m.permissions().mode() & 0o777) == 0o700);
    let dims_ok = fs::read(p).is_ok_and(|bytes| {
        if bytes.len() < 24 || &bytes[0..8] != b"\x89PNG\r\n\x1a\n" || &bytes[12..16] != b"IHDR" {
            return false;
        }
        let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        w >= 1 && h >= 1 && w <= MAX_PREVIEW_WIDTH && h <= MAX_PREVIEW_HEIGHT
    });
    (file_ok && dir_ok, dims_ok)
}

impl WallpaperPreviewClient for ScriptedPreview {
    fn confirm_wallpaper<'a>(
        &'a self,
        request_id: &'a str,
        app_id: &'a str,
        target: &'a str,
        preview: &'a WallpaperPreviewRequest,
        cancel_token: &'a RequestCancelToken,
    ) -> WallpaperFuture<'a, Result<bool, WallpaperPreviewError>> {
        let (preview_perms_ok, preview_dims_ok) =
            check_preview_file(preview.preview_path.as_deref());
        self.calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(ObservedPreviewCall {
                request_id: request_id.to_owned(),
                app_id: app_id.to_owned(),
                target: target.to_owned(),
                filename: preview.filename.clone(),
                preview_path: preview.preview_path.clone(),
                preview_perms_ok,
                preview_dims_ok,
            });
        let mode = self.mode.clone();
        let entered = self.entered.clone();
        Box::pin(async move {
            match mode {
                PreviewMode::Approve => Ok(true),
                PreviewMode::Cancel => Ok(false),
                PreviewMode::Unavailable => Err(WallpaperPreviewError::Unavailable),
                PreviewMode::DbusError => {
                    Err(WallpaperPreviewError::Dbus(zbus::Error::InvalidReply))
                }
                PreviewMode::WaitCancel => {
                    if let Some(notify) = entered {
                        notify.notify_one();
                    }
                    cancel_token.cancelled().await;
                    Ok(false)
                }
            }
        })
    }
}

struct BlockingBridge {
    entered: Arc<Mutex<bool>>,
}

impl WallpaperBridge for BlockingBridge {
    fn apply_wallpaper<'a>(
        &'a self,
        _app_id: String,
        _path: String,
        _target: u32,
        cancel_token: RequestCancelToken,
    ) -> WallpaperFuture<'a, Result<(), kylver_portal::portal_wayland::PortalWallpaperApplyError>>
    {
        let entered = Arc::clone(&self.entered);
        Box::pin(async move {
            *entered
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
            cancel_token.cancelled().await;
            Err(kylver_portal::portal_wayland::PortalWallpaperApplyError::Cancelled)
        })
    }
}

pub struct PortalWallpaperApp {
    _tmp: TempDir,
    sock_path: PathBuf,
    rt: tokio::runtime::Runtime,
    fixtures: WallpaperFixtures,
    server: Option<CompositorServer>,
    wayland: Arc<PortalWaylandClient>,
    requests: RequestRegistry,
    sessions: SessionRegistry,
    inhibit: InhibitBackend,
    ghost_inhibits: BTreeSet<u8>,
    ghost_bg: Option<String>,
    ghost_lock_override: Option<String>,
    next_server_seq: u64,
    next_req_seq: u64,
    sandbox_probed: bool,
    v1_probed: bool,
    ctrl_probed: bool,
    persist_probed: bool,
    dbus_probed: bool,
    concurrency_probed: bool,
    pub err: Option<(String, String)>,
}

impl PortalWallpaperApp {
    pub fn open() -> Result<Self, Failure> {
        let tmp =
            TempDir::new().map_err(|e| Failure::assert("tempdir", format!("tempdir: {e}")))?;
        let fixtures =
            WallpaperFixtures::create(&tmp).map_err(|e| Failure::assert("fixtures-init", e))?;
        let sock_path = tmp.path().join("kylver-portal-wp.sock");
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|e| Failure::assert("tokio-rt", format!("tokio rt: {e}")))?;
        let mut server =
            CompositorServer::start_with_default_theme(sock_path.clone(), "tear-portal-wp-0")
                .map_err(|e| Failure::assert("compositor-init", e))?;
        let wayland = Arc::new(
            PortalWaylandClient::connect_socket(sock_path.clone())
                .map_err(|e| Failure::assert("portal-wl-init", e.to_string()))?,
        );
        server
            .pump_until(SYNC_TIMEOUT, |_| {
                wayland.is_connected() && wayland.bridge_manager_version() >= 2
            })
            .map_err(|e| Failure::assert("portal-wl-connect", e))?;
        let requests = RequestRegistry::new();
        let sessions = SessionRegistry::new();
        let inhibit = InhibitBackend::live(Arc::clone(&wayland), sessions.clone());
        Ok(Self {
            _tmp: tmp,
            sock_path,
            rt,
            fixtures,
            server: Some(server),
            wayland,
            requests,
            sessions,
            inhibit,
            ghost_inhibits: BTreeSet::new(),
            ghost_bg: None,
            ghost_lock_override: None,
            next_server_seq: 1,
            next_req_seq: 1,
            sandbox_probed: false,
            v1_probed: false,
            ctrl_probed: false,
            persist_probed: false,
            dbus_probed: false,
            concurrency_probed: false,
            err: None,
        })
    }

    pub fn snapshot(&self) -> PortalWallpaperSnap {
        let (bg, lock_ovr, eff_lock, comp_inhibits) = match self.server.as_ref() {
            Some(srv) => (
                srv.state.theme_store.snapshot().tokens.wallpaper.clone(),
                srv.state
                    .portal_bridge
                    .lockscreen_wallpaper_override()
                    .map(str::to_owned),
                srv.state.lockscreen_wallpaper_path(),
                srv.state.idle_tracker.portal_inhibitor_count(),
            ),
            None => (None, None, None, 0),
        };
        PortalWallpaperSnap {
            compositor_online: self.server.is_some(),
            bridge_version: self.wayland.bridge_manager_version(),
            background: bg,
            lockscreen_override: lock_ovr,
            effective_lockscreen: eff_lock,
            backend_inhibits: self.inhibit.active_inhibit_count(),
            compositor_inhibits: comp_inhibits,
            active_requests: self.requests.active_count(),
        }
    }

    pub fn step(&mut self, action: WallpaperAction) {
        self.err = None;
        if let Err(err) = self.run_action(action) {
            self.err = Some(err);
            return;
        }
        if let Err(err) = self.verify_invariants() {
            self.err = Some(err);
        }
    }

    fn next_handle(&mut self, prefix: &str) -> OwnedObjectPath {
        let seq = self.next_req_seq;
        self.next_req_seq += 1;
        OwnedObjectPath::try_from(format!(
            "/org/freedesktop/portal/desktop/request/{prefix}_{seq}"
        ))
        .expect("valid request path")
    }

    fn make_backend(
        &self,
        preview_mode: PreviewMode,
        preview_root: PathBuf,
        entered: Option<Arc<tokio::sync::Notify>>,
    ) -> (WallpaperBackend, Arc<Mutex<Vec<ObservedPreviewCall>>>) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let bridge = Arc::new(WaylandWallpaperBridge::new(Arc::clone(&self.wayland)));
        let preview = Arc::new(ScriptedPreview::new(
            preview_mode,
            entered,
            Arc::clone(&calls),
        ));
        let backend = WallpaperBackend::with_deps(self.requests.clone(), bridge, preview)
            .with_preview_root(preview_root);
        (backend, calls)
    }

    fn build_options(target: TargetCase, show_preview: bool) -> HashMap<String, OwnedValue> {
        let mut opts = HashMap::new();
        match target {
            TargetCase::Default => {}
            TargetCase::Background
            | TargetCase::Lockscreen
            | TargetCase::Both
            | TargetCase::InvalidString => {
                if let Some(s) = target.option_str() {
                    opts.insert("set-on".to_owned(), OwnedValue::from(Str::from(s)));
                }
            }
            TargetCase::InvalidType => {
                opts.insert("set-on".to_owned(), OwnedValue::from(true));
            }
            TargetCase::InvalidPreviewType => {
                opts.insert(
                    "show-preview".to_owned(),
                    OwnedValue::from(Str::from("yes")),
                );
                return opts;
            }
        }
        opts.insert("show-preview".to_owned(), OwnedValue::from(show_preview));
        opts
    }

    fn run_wallpaper_blocking(
        &mut self,
        backend: WallpaperBackend,
        handle: OwnedObjectPath,
        app_id: String,
        uri: String,
        opts: HashMap<String, OwnedValue>,
        cancel_on_preview: Option<(String, Arc<tokio::sync::Notify>)>,
    ) -> Result<u32, (String, String)> {
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let requests = self.requests.clone();
        let rt_handle = self.rt.handle().clone();
        let task = rt_handle.spawn(async move {
            if let Some((cancel_path, entered)) = cancel_on_preview {
                let reqs = requests.clone();
                tokio::spawn(async move {
                    entered.notified().await;
                    let _ = reqs.cancel_by_path(&cancel_path);
                });
            }
            let code = backend
                .set_wallpaper_uri(
                    PortalCallContext::local(),
                    handle,
                    app_id,
                    String::new(),
                    uri,
                    opts,
                )
                .await;
            let _ = done_tx.send(code);
        });
        let deadline = Instant::now() + SYNC_TIMEOUT;
        loop {
            if let Some(server) = self.server.as_mut() {
                server.pump_once().map_err(|e| ("wp-pump".to_owned(), e))?;
            }
            match done_rx.try_recv() {
                Ok(code) => {
                    let _ = self.rt.block_on(task);
                    return Ok(code);
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    return Err((
                        "wp-task-dropped".to_owned(),
                        "wallpaper task dropped".to_owned(),
                    ));
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    if Instant::now() >= deadline {
                        return Err((
                            "wp-timeout".to_owned(),
                            "wallpaper call timed out".to_owned(),
                        ));
                    }
                    thread::sleep(Duration::from_millis(2));
                }
            }
        }
    }

    fn apply_ghost_target(&mut self, target: TargetCase, canon_path: String) {
        match target {
            TargetCase::Background => {
                self.ghost_bg = Some(canon_path);
            }
            TargetCase::Lockscreen => {
                self.ghost_lock_override = Some(canon_path);
            }
            TargetCase::Default | TargetCase::Both => {
                self.ghost_bg = Some(canon_path);
                self.ghost_lock_override = None;
            }
            TargetCase::InvalidString
            | TargetCase::InvalidType
            | TargetCase::InvalidPreviewType => {}
        }
    }

    fn run_action(&mut self, action: WallpaperAction) -> Result<(), (String, String)> {
        match action {
            WallpaperAction::SetWallpaper {
                slot,
                target,
                preview,
                file,
            } => self.act_set_wallpaper(slot, target, preview, file),
            WallpaperAction::UriCheck { case } => self.act_uri_check(case),
            WallpaperAction::InvalidOption { target } => self.act_invalid_option(target),
            WallpaperAction::InvalidHandle { oversized } => self.act_invalid_handle(oversized),
            WallpaperAction::DuplicateHandle => self.act_duplicate_handle(),
            WallpaperAction::SetInhibit { slot } => self.act_set_inhibit(slot),
            WallpaperAction::CloseInhibit { slot } => self.act_close_inhibit(slot),
            WallpaperAction::DirectBridgeCall {
                file,
                destroy_immediately,
                unknown_target,
            } => self.act_direct_bridge_call(file, destroy_immediately, unknown_target),
            WallpaperAction::StopCompositor => self.act_stop_compositor(),
            WallpaperAction::StartCompositor => self.act_start_compositor(),
            WallpaperAction::RestartCompositor => self.act_restart_compositor(),
            WallpaperAction::ProbeSandboxGating => self.act_probe_sandbox(),
            WallpaperAction::ProbeBridgeV1 => self.act_probe_v1(),
            WallpaperAction::ProbeControlledBridge => self.act_probe_controlled(),
            WallpaperAction::ProbePersistedTargets => self.act_probe_persisted(),
            WallpaperAction::ProbeDbusWire => self.act_probe_dbus(),
            WallpaperAction::ProbeConcurrencyAndPinning => self.act_probe_concurrency(),
        }
    }

    fn act_set_wallpaper(
        &mut self,
        slot: u8,
        target: TargetCase,
        preview: PreviewCase,
        file: FileCase,
    ) -> Result<(), (String, String)> {
        let path = self.fixtures.path_for(file).to_path_buf();
        let uri = file_uri(&path);
        let show_preview = !matches!(preview, PreviewCase::NoPreview);
        let (preview_mode, preview_root) = match preview {
            PreviewCase::NoPreview | PreviewCase::Approve => {
                (PreviewMode::Approve, self.fixtures.preview_root.clone())
            }
            PreviewCase::Cancel => (PreviewMode::Cancel, self.fixtures.preview_root.clone()),
            PreviewCase::Unavailable => {
                (PreviewMode::Unavailable, self.fixtures.preview_root.clone())
            }
            PreviewCase::DbusError => (PreviewMode::DbusError, self.fixtures.preview_root.clone()),
            PreviewCase::CloseDuringPreview => {
                (PreviewMode::WaitCancel, self.fixtures.preview_root.clone())
            }
            PreviewCase::SymlinkPreviewRoot => (
                PreviewMode::Approve,
                self.fixtures.symlink_preview_root.clone(),
            ),
        };
        let handle = self.next_handle(&format!("wp{slot}"));
        let entered = matches!(preview, PreviewCase::CloseDuringPreview)
            .then(|| Arc::new(tokio::sync::Notify::new()));
        let cancel_on_preview = entered
            .as_ref()
            .map(|n| (handle.to_string(), Arc::clone(n)));
        let (backend, calls) = self.make_backend(preview_mode, preview_root, entered);
        let opts = Self::build_options(target, show_preview);
        let code = self.run_wallpaper_blocking(
            backend,
            handle,
            format!("org.tear.Wallpaper{slot}"),
            uri,
            opts,
            cancel_on_preview,
        )?;
        let observed = calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain(..)
            .collect::<Vec<_>>();

        if !target.is_valid() || !file.portal_valid() {
            if code != PORTAL_RESPONSE_OTHER {
                return Err((
                    "wp-invalid-accepted".to_owned(),
                    format!("file={file:?} target={target:?}: expected 2, got {code}"),
                ));
            }
            if !observed.is_empty() {
                return Err((
                    "wp-preview-on-invalid".to_owned(),
                    format!("preview called for invalid file={file:?} target={target:?}"),
                ));
            }
            return Ok(());
        }

        if !show_preview || matches!(preview, PreviewCase::SymlinkPreviewRoot) {
            if !observed.is_empty() {
                let (tag, msg) = if matches!(preview, PreviewCase::SymlinkPreviewRoot) {
                    (
                        "wp-preview-symlink-followed",
                        "preview called despite symlink staging root",
                    )
                } else {
                    (
                        "wp-unexpected-preview",
                        "preview called when show-preview=false",
                    )
                };
                return Err((tag.to_owned(), msg.to_owned()));
            }
        } else {
            if observed.len() != 1 {
                return Err((
                    "wp-missing-preview".to_owned(),
                    format!("expected 1 preview call, got {}", observed.len()),
                ));
            }
            let call = &observed[0];
            if call.target != target.expected_wire_target()
                || call.app_id != format!("org.tear.Wallpaper{slot}")
                || call.request_id.is_empty()
            {
                return Err((
                    "wp-preview-args".to_owned(),
                    format!(
                        "unexpected preview args: target={} app={}",
                        call.target, call.app_id
                    ),
                ));
            }
            if !call.preview_perms_ok || !call.preview_dims_ok {
                return Err((
                    "wp-preview-file".to_owned(),
                    format!(
                        "preview file check failed: perms={} dims={}",
                        call.preview_perms_ok, call.preview_dims_ok
                    ),
                ));
            }
            if call.filename.contains('\u{202e}') || call.filename.contains('\u{200f}') {
                return Err((
                    "wp-bidi-filename".to_owned(),
                    format!("unsafe bidi char leaked in filename: {:?}", call.filename),
                ));
            }
            if let Some(ref ppath) = call.preview_path
                && Path::new(ppath).exists()
            {
                return Err((
                    "wp-preview-leaked".to_owned(),
                    format!("preview PNG survived call: {ppath}"),
                ));
            }
        }

        let expected_code = match preview {
            PreviewCase::Cancel | PreviewCase::CloseDuringPreview => PORTAL_RESPONSE_CANCELLED,
            PreviewCase::Unavailable | PreviewCase::DbusError | PreviewCase::SymlinkPreviewRoot => {
                PORTAL_RESPONSE_OTHER
            }
            PreviewCase::NoPreview | PreviewCase::Approve => {
                if self.server.is_some() {
                    PORTAL_RESPONSE_SUCCESS
                } else {
                    PORTAL_RESPONSE_OTHER
                }
            }
        };
        if code != expected_code {
            return Err((
                "wp-response-mismatch".to_owned(),
                format!(
                    "file={file:?} target={target:?} preview={preview:?} online={}: expected {expected_code}, got {code}",
                    self.server.is_some()
                ),
            ));
        }
        if matches!(file, FileCase::ValidBidiFilename) {
            let validated = kylver_portal::wallpaper::validate_wallpaper_file(&path, false)
                .map_err(|e| ("wp-bidi-validate".to_owned(), e.to_string()))?;
            if validated.filename.contains('\u{202e}') {
                return Err((
                    "wp-bidi-filename-validate".to_owned(),
                    format!(
                        "validate_wallpaper_file kept bidi char: {:?}",
                        validated.filename
                    ),
                ));
            }
        }
        if expected_code == PORTAL_RESPONSE_SUCCESS {
            let applied = self.verify_and_read_applied_pinned_path(target, &path)?;
            self.apply_ghost_target(target, applied);
        }
        Ok(())
    }

    fn verify_and_read_applied_pinned_path(
        &self,
        target: TargetCase,
        src_path: &Path,
    ) -> Result<String, (String, String)> {
        let Some(server) = self.server.as_ref() else {
            return Err(("wp-missing-server".to_owned(), "server offline".to_owned()));
        };
        let applied = match target {
            TargetCase::Lockscreen => server
                .state
                .portal_bridge
                .lockscreen_wallpaper_override()
                .map(str::to_owned),
            TargetCase::Default | TargetCase::Background | TargetCase::Both => {
                server.state.theme_store.snapshot().tokens.wallpaper.clone()
            }
            TargetCase::InvalidString
            | TargetCase::InvalidType
            | TargetCase::InvalidPreviewType => None,
        }
        .ok_or_else(|| {
            (
                "wp-missing-applied-path".to_owned(),
                format!("expected applied path for target={target:?}"),
            )
        })?;
        let pinned = Path::new(&applied);
        if !pinned.starts_with(&self.fixtures.preview_root) {
            return Err((
                "wp-not-pinned".to_owned(),
                format!(
                    "expected pinned path under {}, got {}",
                    self.fixtures.preview_root.display(),
                    pinned.display()
                ),
            ));
        }
        let canon_src =
            fs::canonicalize(src_path).map_err(|e| ("wp-canon".to_owned(), e.to_string()))?;
        if pinned == canon_src {
            return Err((
                "wp-unpinned-source-path".to_owned(),
                "compositor received raw source path instead of pinned copy".to_owned(),
            ));
        }
        let mode = fs::metadata(pinned)
            .map_err(|e| ("wp-pinned-stat".to_owned(), e.to_string()))?
            .permissions()
            .mode()
            & 0o777;
        if mode != 0o600 {
            return Err((
                "wp-pinned-mode".to_owned(),
                format!("expected pinned mode 0600, got {mode:o}"),
            ));
        }
        let pinned_bytes =
            fs::read(pinned).map_err(|e| ("wp-pinned-read".to_owned(), e.to_string()))?;
        let src_bytes =
            fs::read(src_path).map_err(|e| ("wp-src-read".to_owned(), e.to_string()))?;
        if pinned_bytes != src_bytes {
            return Err((
                "wp-pinned-bytes".to_owned(),
                "pinned wallpaper bytes differ from source file".to_owned(),
            ));
        }
        Ok(applied)
    }

    fn act_uri_check(&mut self, case: UriCase) -> Result<(), (String, String)> {
        let uri = self.fixtures.uri_for(case);
        let parsed = parse_file_uri(&uri);
        if parsed.is_ok() != case.is_valid() {
            return Err((
                "uri-parse-mismatch".to_owned(),
                format!("case={case:?} uri={uri:?}: parsed={parsed:?}"),
            ));
        }
        let handle = self.next_handle("uri");
        let (backend, calls) = self.make_backend(
            PreviewMode::Approve,
            self.fixtures.preview_root.clone(),
            None,
        );
        let code = self.run_wallpaper_blocking(
            backend,
            handle,
            "org.tear.Uri".to_owned(),
            uri,
            Self::build_options(TargetCase::Background, false),
            None,
        )?;
        if !calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty()
        {
            return Err((
                "uri-unexpected-preview".to_owned(),
                "preview called".to_owned(),
            ));
        }
        if !case.is_valid() {
            if code != PORTAL_RESPONSE_OTHER {
                return Err((
                    "uri-invalid-accepted".to_owned(),
                    format!("case={case:?}: expected 2, got {code}"),
                ));
            }
            return Ok(());
        }
        let expected = if self.server.is_some() {
            PORTAL_RESPONSE_SUCCESS
        } else {
            PORTAL_RESPONSE_OTHER
        };
        if code != expected {
            return Err((
                "uri-valid-failed".to_owned(),
                format!("case={case:?}: expected {expected}, got {code}"),
            ));
        }
        if expected == PORTAL_RESPONSE_SUCCESS {
            let p = parsed.expect("validated ok");
            let applied = self.verify_and_read_applied_pinned_path(TargetCase::Background, &p)?;
            self.apply_ghost_target(TargetCase::Background, applied);
        }
        Ok(())
    }

    fn act_invalid_option(&mut self, target: TargetCase) -> Result<(), (String, String)> {
        let handle = self.next_handle("opt");
        let (backend, _) = self.make_backend(
            PreviewMode::Approve,
            self.fixtures.preview_root.clone(),
            None,
        );
        let opts = Self::build_options(target, false);
        let code = self.run_wallpaper_blocking(
            backend,
            handle,
            "org.tear.Opt".to_owned(),
            file_uri(&self.fixtures.valid_png_small),
            opts,
            None,
        )?;
        if code != PORTAL_RESPONSE_OTHER {
            return Err((
                "invalid-opt-accepted".to_owned(),
                format!("target={target:?}: expected 2, got {code}"),
            ));
        }
        Ok(())
    }

    fn act_invalid_handle(&mut self, oversized: bool) -> Result<(), (String, String)> {
        let raw = if oversized {
            format!(
                "/org/freedesktop/portal/desktop/request/{}",
                "x".repeat(520)
            )
        } else {
            "/org/freedesktop/portal/desktop/request/ok".to_owned()
        };
        let handle = OwnedObjectPath::try_from(raw).expect("valid zvariant");
        let (backend, _) = self.make_backend(
            PreviewMode::Approve,
            self.fixtures.preview_root.clone(),
            None,
        );
        let uri = if oversized {
            file_uri(&self.fixtures.valid_png_small)
        } else {
            "not-a-uri".to_owned()
        };
        let code = self.run_wallpaper_blocking(
            backend,
            handle,
            "org.tear.BadHandle".to_owned(),
            uri,
            Self::build_options(TargetCase::Both, false),
            None,
        )?;
        if code != PORTAL_RESPONSE_OTHER {
            return Err((
                "invalid-handle-accepted".to_owned(),
                format!("oversized={oversized}: expected 2, got {code}"),
            ));
        }
        Ok(())
    }

    fn act_duplicate_handle(&mut self) -> Result<(), (String, String)> {
        let entered = Arc::new(Mutex::new(false));
        let bridge = Arc::new(BlockingBridge {
            entered: Arc::clone(&entered),
        });
        let preview = Arc::new(ScriptedPreview::new(
            PreviewMode::Approve,
            None,
            Arc::new(Mutex::new(Vec::new())),
        ));
        let backend = WallpaperBackend::with_deps(self.requests.clone(), bridge, preview);
        let handle = self.next_handle("dup");
        let h1 = handle.clone();
        let h2 = handle.clone();
        let h_cancel = handle.to_string();
        let uri = file_uri(&self.fixtures.valid_png_small);
        let uri1 = uri.clone();
        let b1 = backend.clone();
        let b2 = backend;
        let t1 = self.rt.spawn(async move {
            b1.set_wallpaper_uri(
                PortalCallContext::local(),
                h1,
                "org.tear.Dup1".to_owned(),
                String::new(),
                uri1,
                Self::build_options(TargetCase::Background, false),
            )
            .await
        });
        let deadline = Instant::now() + SYNC_TIMEOUT;
        while !*entered
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
        {
            if Instant::now() >= deadline {
                return Err((
                    "dup-timeout".to_owned(),
                    "first call never entered bridge".to_owned(),
                ));
            }
            thread::sleep(Duration::from_millis(2));
        }
        let dup_code = self.rt.block_on(b2.set_wallpaper_uri(
            PortalCallContext::local(),
            h2,
            "org.tear.Dup2".to_owned(),
            String::new(),
            uri,
            Self::build_options(TargetCase::Background, false),
        ));
        let _ = self.requests.cancel_by_path(&h_cancel);
        let first_code = self
            .rt
            .block_on(t1)
            .map_err(|e| ("dup-join".to_owned(), e.to_string()))?;
        if dup_code != PORTAL_RESPONSE_OTHER || first_code != PORTAL_RESPONSE_CANCELLED {
            return Err((
                "dup-response".to_owned(),
                format!("dup={dup_code} (want 2) first={first_code} (want 1)"),
            ));
        }
        Ok(())
    }

    fn sync_inhibits(&mut self) -> Result<(), (String, String)> {
        let want = self.ghost_inhibits.len();
        let Some(server) = self.server.as_mut() else {
            return Ok(());
        };
        server
            .pump_until(SYNC_TIMEOUT, |srv| {
                srv.state.idle_tracker.portal_inhibitor_count() == want
            })
            .map_err(|e| ("sync-inhibit".to_owned(), e))
    }

    fn inhibit_handle(slot: u8) -> OwnedObjectPath {
        OwnedObjectPath::try_from(format!(
            "/org/freedesktop/portal/desktop/request/wp_inhibit_{slot}"
        ))
        .expect("inhibit path")
    }

    fn act_set_inhibit(&mut self, slot: u8) -> Result<(), (String, String)> {
        let s = slot % 2;
        if self.ghost_inhibits.contains(&s) {
            return Ok(());
        }
        self.rt
            .block_on(self.inhibit.inhibit(
                PortalCallContext::local_caller(":1.500"),
                Self::inhibit_handle(s),
                format!("org.tear.Sibling{s}"),
                String::new(),
                INHIBIT_FLAG_IDLE,
                HashMap::new(),
            ))
            .map_err(|e| ("set-inhibit".to_owned(), e.to_string()))?;
        self.ghost_inhibits.insert(s);
        self.sync_inhibits()
    }

    fn act_close_inhibit(&mut self, slot: u8) -> Result<(), (String, String)> {
        let s = slot % 2;
        if !self.ghost_inhibits.contains(&s) {
            return Ok(());
        }
        self.rt
            .block_on(
                self.inhibit
                    .close_inhibit_for_caller(Self::inhibit_handle(s).as_str(), Some(":1.500")),
            )
            .map_err(|e| ("close-inhibit".to_owned(), e.to_string()))?;
        self.ghost_inhibits.remove(&s);
        self.sync_inhibits()
    }

    fn act_direct_bridge_call(
        &mut self,
        file: FileCase,
        destroy_immediately: bool,
        unknown_target: bool,
    ) -> Result<(), (String, String)> {
        let path = self.fixtures.path_for(file).to_path_buf();
        let path_str = path.to_string_lossy().into_owned();
        let want_err = if unknown_target {
            Some(0)
        } else {
            file.compositor_expected_error()
        };
        let want_bg = if want_err.is_none() {
            Some(
                fs::canonicalize(&path)
                    .map_err(|e| ("direct-canon".to_owned(), e.to_string()))?
                    .to_string_lossy()
                    .into_owned(),
            )
        } else {
            None
        };
        let base_inhibits = self.ghost_inhibits.len();
        let Some(server) = self.server.as_mut() else {
            return Ok(());
        };
        let mut peer = BridgePeer::connect_with_version(server, 2)
            .map_err(|e| ("direct-conn".to_owned(), e))?;
        let mgr = peer.manager().map_err(|e| ("direct-mgr".to_owned(), e))?;
        let target_arg = if unknown_target {
            wayland_client::WEnum::Unknown(99)
        } else {
            wayland_client::WEnum::Value(WireTarget::Background)
        };
        let raw_target = match target_arg {
            wayland_client::WEnum::Value(v) => v,
            wayland_client::WEnum::Unknown(_) => WireTarget::Background,
        };
        let req = if unknown_target {
            use wayland_client::Proxy;
            let got = Arc::new(Mutex::new(None));
            let raw_req = mgr.send_constructor::<kylver_protocol::wayland::client::kylver_portal_wallpaper_request_v1::KylverPortalWallpaperRequestV1>(
                kylver_protocol::wayland::client::kylver_portal_bridge_manager_v1::Request::SetWallpaper {
                    app_id: "org.tear.Direct".to_owned(),
                    path: path_str,
                    target: wayland_client::WEnum::Unknown(99),
                },
                Arc::new(UnknownTargetData {
                    reply: Arc::clone(&got),
                }),
            );
            let raw_req = raw_req.map_err(|e| ("direct-unk-send".to_owned(), e.to_string()))?;
            peer.pump(server)
                .map_err(|e| ("direct-unk-pump".to_owned(), e))?;
            raw_req.destroy();
            let got_reply = *got
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if got_reply != Some((1, Some(0))) {
                return Err((
                    "direct-unk-reply".to_owned(),
                    format!("expected failed(InvalidTarget=0) opcode=1, got {got_reply:?}"),
                ));
            }
            if server.state.idle_tracker.portal_inhibitor_count() != base_inhibits {
                return Err((
                    "direct-unk-inhibit-lost".to_owned(),
                    "unknown target affected sibling inhibits".to_owned(),
                ));
            }
            return Ok(());
        } else {
            mgr.set_wallpaper(
                "org.tear.Direct".to_owned(),
                path_str,
                raw_target,
                &peer.qh,
                7,
            )
        };
        if destroy_immediately {
            req.destroy();
            let deadline = Instant::now() + SYNC_TIMEOUT;
            loop {
                peer.pump(server)
                    .map_err(|e| ("direct-destroy-pump".to_owned(), e))?;
                if !server.state.has_pending_portal_wallpaper_jobs() {
                    peer.pump(server)
                        .map_err(|e| ("direct-destroy-pump".to_owned(), e))?;
                    break;
                }
                if Instant::now() >= deadline {
                    return Err((
                        "direct-destroy-timeout".to_owned(),
                        "timed out waiting for async wallpaper job after destroy".to_owned(),
                    ));
                }
                thread::sleep(Duration::from_millis(2));
            }
            let current_bg = server.state.theme_store.snapshot().tokens.wallpaper.clone();
            if current_bg != self.ghost_bg && current_bg != want_bg {
                return Err((
                    "direct-destroy-unexpected-bg".to_owned(),
                    format!(
                        "unexpected wallpaper after destroy: got={current_bg:?} prev={:?} want={want_bg:?}",
                        self.ghost_bg
                    ),
                ));
            }
            self.ghost_bg = current_bg;
            if server.state.idle_tracker.portal_inhibitor_count() != base_inhibits {
                return Err((
                    "direct-destroy-lost".to_owned(),
                    "destroy_immediately affected inhibits".to_owned(),
                ));
            }
            return Ok(());
        }
        let deadline = Instant::now() + SYNC_TIMEOUT;
        while peer.state.wallpaper_replies.is_empty() {
            peer.pump(server)
                .map_err(|e| ("direct-pump".to_owned(), e))?;
            if Instant::now() >= deadline {
                return Err((
                    "direct-reply-timeout".to_owned(),
                    format!("timed out waiting for set_wallpaper reply for file={file:?}"),
                ));
            }
            thread::sleep(Duration::from_millis(2));
        }
        req.destroy();
        match (peer.state.wallpaper_replies.pop(), want_err) {
            (Some((7, WallpaperReply::Done)), None) => {
                if let Some(canon) = want_bg {
                    self.ghost_bg = Some(canon);
                }
            }
            (Some((7, WallpaperReply::Failed(code, _))), Some(exp)) if code == exp => {}
            (other, exp) => {
                return Err((
                    "direct-reply-mismatch".to_owned(),
                    format!("file={file:?}: got {other:?}, expected err={exp:?}"),
                ));
            }
        }
        if server.state.idle_tracker.portal_inhibitor_count() != base_inhibits {
            return Err((
                "direct-inhibit-lost".to_owned(),
                "direct set_wallpaper affected sibling inhibits".to_owned(),
            ));
        }
        Ok(())
    }

    fn act_stop_compositor(&mut self) -> Result<(), (String, String)> {
        self.server = None;
        self.ghost_bg = None;
        self.ghost_lock_override = None;
        let deadline = Instant::now() + SYNC_TIMEOUT;
        while self.wayland.is_connected() {
            if Instant::now() >= deadline {
                return Err((
                    "stop-timeout".to_owned(),
                    "PortalWaylandClient did not notice disconnect".to_owned(),
                ));
            }
            thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    }

    fn act_start_compositor(&mut self) -> Result<(), (String, String)> {
        if self.server.is_some() {
            return Ok(());
        }
        let seq = self.next_server_seq;
        self.next_server_seq += 1;
        let before = self.wayland.connect_count();
        let mut server = CompositorServer::start_with_default_theme(
            self.sock_path.clone(),
            &format!("tear-portal-wp-{seq}"),
        )
        .map_err(|e| ("start-srv".to_owned(), e))?;
        server
            .pump_until(SYNC_TIMEOUT, |_| {
                self.wayland.connect_count() > before && self.wayland.bridge_manager_version() >= 2
            })
            .map_err(|e| ("reconnect-timeout".to_owned(), e))?;
        self.server = Some(server);
        self.ghost_bg = None;
        self.ghost_lock_override = None;
        self.sync_inhibits()
    }

    fn act_restart_compositor(&mut self) -> Result<(), (String, String)> {
        if self.server.is_some() {
            self.act_stop_compositor()?;
        }
        self.act_start_compositor()
    }

    fn act_probe_sandbox(&mut self) -> Result<(), (String, String)> {
        if self.sandbox_probed {
            return Ok(());
        }
        let Some(server) = self.server.as_mut() else {
            return Ok(());
        };
        probe_sandbox_gating(server)?;
        self.sandbox_probed = true;
        Ok(())
    }

    fn act_probe_v1(&mut self) -> Result<(), (String, String)> {
        if self.v1_probed {
            return Ok(());
        }
        probe_bridge_v1(&self.fixtures)?;
        self.v1_probed = true;
        Ok(())
    }

    fn act_probe_controlled(&mut self) -> Result<(), (String, String)> {
        if self.ctrl_probed {
            return Ok(());
        }
        probe_controlled_bridge(&self.fixtures)?;
        self.ctrl_probed = true;
        Ok(())
    }

    fn act_probe_persisted(&mut self) -> Result<(), (String, String)> {
        if self.persist_probed {
            return Ok(());
        }
        probe_persisted_targets(&self.fixtures)?;
        self.persist_probed = true;
        Ok(())
    }

    fn act_probe_dbus(&mut self) -> Result<(), (String, String)> {
        if self.dbus_probed {
            return Ok(());
        }
        probe_dbus_wire(&self.fixtures)?;
        self.dbus_probed = true;
        Ok(())
    }

    fn act_probe_concurrency(&mut self) -> Result<(), (String, String)> {
        if self.concurrency_probed {
            return Ok(());
        }
        probe_concurrency_and_pinning(&self.fixtures)?;
        self.concurrency_probed = true;
        Ok(())
    }

    fn verify_invariants(&self) -> Result<(), (String, String)> {
        if self.requests.active_count() != 0 {
            return Err((
                "inv-active-requests".to_owned(),
                format!(
                    "leaked {} active portal requests",
                    self.requests.active_count()
                ),
            ));
        }
        if let Err(msg) = verify_pinned_root(&self.fixtures.preview_root) {
            return Err(("inv-preview-cleanup".to_owned(), msg));
        }
        if count_entries(&self.fixtures.symlink_preview_target).unwrap_or(1) != 0 {
            return Err((
                "inv-preview-symlink-escape".to_owned(),
                "files written into symlink preview target".to_owned(),
            ));
        }
        if self.inhibit.active_inhibit_count() != self.ghost_inhibits.len() {
            return Err((
                "inv-backend-inhibits".to_owned(),
                format!(
                    "backend={} want={}",
                    self.inhibit.active_inhibit_count(),
                    self.ghost_inhibits.len()
                ),
            ));
        }
        let Some(server) = self.server.as_ref() else {
            return Ok(());
        };
        let comp_inhibits = server.state.idle_tracker.portal_inhibitor_count();
        if comp_inhibits != self.ghost_inhibits.len() {
            return Err((
                "inv-compositor-inhibits".to_owned(),
                format!("comp={comp_inhibits} want={}", self.ghost_inhibits.len()),
            ));
        }
        let got_bg = server.state.theme_store.snapshot().tokens.wallpaper.clone();
        if got_bg != self.ghost_bg {
            return Err((
                "inv-background".to_owned(),
                format!("got={got_bg:?} want={:?}", self.ghost_bg),
            ));
        }
        let got_ovr = server
            .state
            .portal_bridge
            .lockscreen_wallpaper_override()
            .map(str::to_owned);
        if got_ovr != self.ghost_lock_override {
            return Err((
                "inv-lock-override".to_owned(),
                format!("got={got_ovr:?} want={:?}", self.ghost_lock_override),
            ));
        }
        let want_eff_lock = self
            .ghost_lock_override
            .clone()
            .or_else(|| self.ghost_bg.clone());
        let got_eff_lock = server.state.lockscreen_wallpaper_path();
        if got_eff_lock != want_eff_lock {
            return Err((
                "inv-effective-lockscreen".to_owned(),
                format!("got={got_eff_lock:?} want={want_eff_lock:?}"),
            ));
        }
        let status_lock = &server.state.wallpaper_status_json()["lockscreen"];
        if self.ghost_lock_override.is_none() != status_lock.is_null() {
            return Err((
                "inv-status-lockscreen".to_owned(),
                format!(
                    "status.lockscreen={status_lock} override={:?}",
                    self.ghost_lock_override
                ),
            ));
        }
        Ok(())
    }
}

impl Drop for PortalWallpaperApp {
    fn drop(&mut self) {
        self.rt.block_on(self.inhibit.close_all());
        self.rt.block_on(self.sessions.close_all());
        self.wayland.shutdown();
    }
}

type RawEventSlot = Arc<Mutex<Option<(u16, Option<u32>)>>>;

struct UnknownTargetData {
    reply: RawEventSlot,
}

impl wayland_client::backend::ObjectData for UnknownTargetData {
    fn event(
        self: Arc<Self>,
        _backend: &wayland_client::backend::Backend,
        msg: wayland_client::backend::protocol::Message<
            wayland_client::backend::ObjectId,
            std::os::fd::OwnedFd,
        >,
    ) -> Option<Arc<dyn wayland_client::backend::ObjectData>> {
        let code = msg.args.first().and_then(|arg| match arg {
            wayland_client::backend::protocol::Argument::Uint(val) => Some(*val),
            _ => None,
        });
        *self
            .reply
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((msg.opcode, code));
        None
    }

    fn destroyed(&self, _object_id: wayland_client::backend::ObjectId) {}
}
