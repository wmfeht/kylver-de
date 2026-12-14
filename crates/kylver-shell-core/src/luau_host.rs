//! Real [`HostBridge`] implementation connecting sandboxed Luau shell extensions to Kylver's
//! [`ServiceHub`], [`ShellDispatcher`], [`PopupCoordinator`], [`ActiveModalState`], and OS I/O.
//!
//! Also provides extension directory discovery (`discover_bundled_extensions_dir`,
//! `discover_user_extensions_dir`) and RAII lifecycle guards ([`ExtensionEventGuard`],
//! [`ExtensionHotReloadGuard`]) wiring reactive service snapshots and filesystem hot-reloads into
//! an [`ExtensionManager`].

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::future::Future;
use std::io::Read;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kylver_luau::{
    BUILTIN_KEYBINDS, ExtensionKind, ExtensionManager, ExtensionStatus, ExtensionWatcher,
    HostBridge, HostError, HostResult, HttpRequest, HttpResponse, KeybindOverrides, LuauError,
    MAX_TIMERS_PER_EXT, ModalCtx, ModalSpec, OverlayInputMode, ProcessRunOutput, ProcessRunRequest,
    ProcessSpawnRequest, ServiceDomain, TimerSpec, UiCommand, XdgPaths,
};
use kylver_protocol::ipc::{
    CaptureAction, CaptureAudioMode, CaptureTarget, ControlRequest, ControlResponse,
    KeyboardLayoutSnapshot, MonitorCommand, NightLightSnapshot, default_socket_path, send_request,
    socket_path_for_display,
};
use kylver_services::idle::LockStatusSnapshot;
use kylver_services::io_host::{
    self, HttpHostRequest, ProcessRunSpec, ProcessSpawnSpec, TcpSocketManager, UnixSocketManager,
};
use kylver_services::notifications::{IncomingNotification, InvokeTarget, NotificationUrgency};
use kylver_services::polkit::SubmitOutcome;
use kylver_services::{
    ExtensionsConfig, ServiceError, ServiceHub, ServiceSlice, SessionPowerAction, ShellConfig,
    ShellSnapshot, SliceRevisions, ThemeService, tz,
};
use serde_json::{Value, json};
use tokio::task::JoinHandle as TokioJoinHandle;
use zeroize::Zeroize;

use crate::overlay_host::{
    BarAnchorRegistry, BarSection, LogicalRect, PopoutKind, PopoutTransition, PopupCardSpec,
    PopupCoordinator, fallback_anchor_for_section,
};
use crate::surface::{
    BarEdge, DEFAULT_OUTPUT_HEIGHT, DEFAULT_OUTPUT_WIDTH, ShellAction, ShellDispatcher,
};

/// Canonical panel surface ID for the Luau anchored popup panel overlay.
pub const LUAU_PANEL_SURFACE_ID: &str = "luau-panel";

/// Canonical panel surface ID for the Luau modal dialog overlay.
pub const LUAU_MODAL_SURFACE_ID: &str = "luau-modal";

/// Canonical panel surface ID for the Luau HUD / OSD overlay.
pub const LUAU_HUD_SURFACE_ID: &str = "luau-hud";

/// Canonical panel surface ID for the live notification toast overlay.
pub const NOTIFICATION_TOAST_SURFACE_ID: &str = "notifications-toast";

/// Every [`ServiceSlice`] forwarded to Luau extensions via [`wire_service_events_to_extensions`].
pub const EXTENSION_EVENT_SLICES: &[ServiceSlice] = &ServiceSlice::ALL;

/// Maximum UTF-8 or raw byte file size readable via `shell.fs.read*` (2 MiB).
const MAX_FS_READ_BYTES: u64 = 2 * 1024 * 1024;
/// Maximum payload size writable via `shell.fs.write_atomic` (2 MiB).
const MAX_FS_WRITE_BYTES: usize = 2 * 1024 * 1024;
/// Default anchored popup panel card size when an extension manifest omits explicit hints.
const DEFAULT_LUAU_PANEL_SIZE: (f32, f32) = (360.0, 420.0);
/// Tight upper bound for synchronous D-Bus/sysfs waits executed from the shell UI thread.
const FAST_BRIDGE_OP_TIMEOUT: Duration = Duration::from_millis(1_500);

/// Active standalone modal descriptor shared between [`RealHostBridge`], [`crate::ShellHost`],
/// and the modal overlay surface.
#[derive(Clone, Debug, PartialEq)]
pub struct ActiveModal {
    /// Extension ID owning the modal.
    pub ext_id: String,
    /// Structured JSON arguments passed to `on_open` / `render_modal`.
    pub args: Value,
    /// Optional target output connector name.
    pub monitor: Option<String>,
    /// Modal presentation specification from the extension manifest.
    pub spec: ModalSpec,
}

/// Thread-safe handle storing the single currently active Luau modal (if any).
#[derive(Clone, Debug, Default)]
pub struct ActiveModalState {
    inner: Arc<Mutex<Option<ActiveModal>>>,
}

impl ActiveModalState {
    /// Creates an empty [`ActiveModalState`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns a clone of the currently active modal, if any.
    #[must_use]
    pub fn get(&self) -> Option<ActiveModal> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Sets the currently active modal, returning the previously active one if replaced.
    pub fn set(&self, modal: ActiveModal) -> Option<ActiveModal> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .replace(modal)
    }

    /// Clears the active modal, returning it if one was open.
    pub fn clear(&self) -> Option<ActiveModal> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    }

    /// Clears the active modal only when owned by `ext_id`, returning `true` if cleared.
    pub fn clear_if_ext(&self, ext_id: &str) -> bool {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.as_ref().is_some_and(|m| m.ext_id == ext_id) {
            *guard = None;
            true
        } else {
            false
        }
    }

    /// Returns `true` if a modal is currently active.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
    }

    /// Returns `true` if `ext_id` owns the currently active modal.
    #[must_use]
    pub fn is_active(&self, ext_id: &str) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .is_some_and(|m| m.ext_id == ext_id)
    }
}

/// Discovers the bundled Kylver extensions directory using the canonical lookup order:
///
/// 1. `KYLVER_EXTENSIONS_DIR` environment variable
/// 2. `<exe_dir>/../share/kylver/extensions`
/// 3. `$XDG_DATA_HOME/kylver/extensions` (`~/.local/share/kylver/extensions`)
/// 4. `$XDG_DATA_DIRS` (`<dir>/kylver/extensions`, e.g. `/usr/local/share/kylver/extensions`,
///    `/usr/share/kylver/extensions`)
/// 5. `./extensions`
/// 6. `<exe_dir>/../../extensions`
#[must_use]
pub fn discover_bundled_extensions_dir() -> Option<PathBuf> {
    let env = kylver_tokens::XdgEnv::from_env();
    let env_override = std::env::var_os("KYLVER_EXTENSIONS_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    discover_bundled_extensions_dir_with(&env, env_override.as_deref())
}

/// Deterministic helper backing [`discover_bundled_extensions_dir`] for isolated unit tests.
#[must_use]
pub fn discover_bundled_extensions_dir_with(
    env: &kylver_tokens::XdgEnv,
    env_override: Option<&Path>,
) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(env_dir) = env_override.filter(|p| !p.as_os_str().is_empty()) {
        candidates.push(env_dir.to_path_buf());
    }
    if let Some(exe_dir) = env.exe_dir.as_deref().filter(|p| !p.as_os_str().is_empty()) {
        let prefix_ext = exe_dir.join("../share/kylver/extensions");
        if !candidates.contains(&prefix_ext) {
            candidates.push(prefix_ext);
        }
    }
    if let Some(data_home_ext) = env.kylver_data_home_dir().map(|dir| dir.join("extensions"))
        && !candidates.contains(&data_home_ext)
    {
        candidates.push(data_home_ext);
    }
    for data_root in env.data_dirs() {
        let dir = data_root
            .join(kylver_tokens::SYSTEM_DATA_SUBDIR)
            .join("extensions");
        if !candidates.contains(&dir) {
            candidates.push(dir);
        }
    }
    if let Some(cwd) = env.cwd.as_deref().filter(|p| !p.as_os_str().is_empty()) {
        let cwd_ext = cwd.join("extensions");
        if !candidates.contains(&cwd_ext) {
            candidates.push(cwd_ext);
        }
    }
    if let Some(exe_dir) = env.exe_dir.as_deref().filter(|p| !p.as_os_str().is_empty()) {
        let dev_ext = exe_dir.join("../../extensions");
        if !candidates.contains(&dev_ext) {
            candidates.push(dev_ext);
        }
    }
    candidates.into_iter().find(|path| path.is_dir())
}

/// Discovers the per-user Kylver extensions directory (`$XDG_CONFIG_HOME/kylver/extensions` or
/// `~/.config/kylver/extensions`).
#[must_use]
pub fn discover_user_extensions_dir() -> Option<PathBuf> {
    kylver_tokens::XdgEnv::from_env()
        .kylver_config_dir()
        .map(|dir| dir.join("extensions"))
}

/// Deterministic helper backing [`discover_user_extensions_dir`] for isolated unit tests.
#[must_use]
pub fn discover_user_extensions_dir_with(
    xdg_config_home: Option<&Path>,
    home: Option<&Path>,
) -> Option<PathBuf> {
    let env = kylver_tokens::XdgEnv {
        home: home.map(Path::to_path_buf),
        xdg_config_home: xdg_config_home.map(Path::to_path_buf),
        ..kylver_tokens::XdgEnv::default()
    };
    env.kylver_config_dir().map(|dir| dir.join("extensions"))
}

struct ActiveTimer {
    ext_id: String,
    handle: TokioJoinHandle<()>,
}

struct VirtualTimer {
    ext_id: String,
    topic: String,
    next_due_ms: u64,
    interval_ms: Option<u64>,
}

/// Cached modal extension specs and command aliases allowing [`RealHostBridge`] to resolve modal
/// commands without ever locking [`ExtensionManager`] synchronously during a re-entrant callback.
#[derive(Clone, Debug, Default)]
struct ModalRegistryCache {
    specs: HashMap<String, ModalSpec>,
    aliases: HashMap<String, String>,
    panel_extensions: HashSet<String>,
}

impl ModalRegistryCache {
    fn rebuild_from(&mut self, mgr: &ExtensionManager) {
        self.specs.clear();
        self.aliases.clear();
        self.panel_extensions.clear();
        for ext in mgr.list_extensions() {
            if ext.manifest.has_kind(ExtensionKind::Panel) {
                self.panel_extensions.insert(ext.id.clone());
            }
            if let Some(spec) = ext.manifest.effective_modal_spec() {
                for alias in &spec.commands {
                    let norm = alias.trim().to_ascii_lowercase();
                    if !norm.is_empty() {
                        self.aliases.insert(norm, ext.id.clone());
                    }
                }
                self.specs.insert(ext.id, spec);
            }
        }
    }

    fn is_panel_extension(&self, ext_id: &str) -> bool {
        self.panel_extensions.contains(ext_id)
    }

    fn resolve(&self, modal_id_or_alias: &str) -> (String, ModalSpec) {
        if let Some(spec) = self.specs.get(modal_id_or_alias) {
            return (modal_id_or_alias.to_owned(), spec.clone());
        }
        let norm = modal_id_or_alias.trim().to_ascii_lowercase();
        if let Some(resolved_id) = self.aliases.get(&norm) {
            let spec = self.specs.get(resolved_id).cloned().unwrap_or_default();
            return (resolved_id.clone(), spec);
        }
        (modal_id_or_alias.to_owned(), ModalSpec::default())
    }
}

/// Production [`HostBridge`] connecting [`ExtensionManager`] to [`ServiceHub`],
/// [`ShellDispatcher`], [`PopupCoordinator`], [`ActiveModalState`], and OS I/O helpers.
pub struct RealHostBridge {
    hub: ServiceHub,
    dispatcher: ShellDispatcher,
    popups: Arc<Mutex<PopupCoordinator>>,
    active_modal: ActiveModalState,
    bar_anchors: Arc<BarAnchorRegistry>,
    extensions: Mutex<Option<Weak<Mutex<ExtensionManager>>>>,
    modal_registry: Mutex<ModalRegistryCache>,
    ipc_owners: Mutex<HashMap<String, String>>,
    ext_configs: Mutex<HashMap<String, serde_json::Map<String, Value>>>,
    timers: Arc<Mutex<HashMap<String, ActiveTimer>>>,
    virtual_timers_enabled: bool,
    virtual_now_ms: AtomicU64,
    virtual_timers: Mutex<HashMap<String, VirtualTimer>>,
    next_timer_id: AtomicU64,
    hud_input_mode: Mutex<OverlayInputMode>,
    tcp_pool: TcpSocketManager,
    unix_pool: UnixSocketManager,
    xdg: XdgPaths,
    cache_dir: PathBuf,
    keybinds_path: Option<PathBuf>,
    offline_io_sandbox: bool,
}

impl std::fmt::Debug for RealHostBridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RealHostBridge")
            .field("offline_io_sandbox", &self.offline_io_sandbox)
            .field("cache_dir", &self.cache_dir)
            .finish_non_exhaustive()
    }
}

impl RealHostBridge {
    /// Creates a new [`RealHostBridge`] wired to `hub`, `dispatcher`, and `popups`.
    #[must_use]
    pub fn new(
        hub: ServiceHub,
        dispatcher: ShellDispatcher,
        popups: Arc<Mutex<PopupCoordinator>>,
    ) -> Self {
        let rt_handle = hub.runtime_handle();
        let xdg = resolve_host_xdg_paths();
        let cache_dir = if xdg.cache_home.is_empty() {
            std::env::temp_dir().join("kylver-luau-cache")
        } else {
            PathBuf::from(&xdg.cache_home).join("kylver/extensions")
        };
        Self {
            hub,
            dispatcher,
            popups,
            active_modal: ActiveModalState::new(),
            bar_anchors: Arc::new(BarAnchorRegistry::new()),
            extensions: Mutex::new(None),
            modal_registry: Mutex::new(ModalRegistryCache::default()),
            ipc_owners: Mutex::new(HashMap::new()),
            ext_configs: Mutex::new(HashMap::new()),
            timers: Arc::new(Mutex::new(HashMap::new())),
            virtual_timers_enabled: false,
            virtual_now_ms: AtomicU64::new(0),
            virtual_timers: Mutex::new(HashMap::new()),
            next_timer_id: AtomicU64::new(1),
            hud_input_mode: Mutex::new(OverlayInputMode::None),
            tcp_pool: TcpSocketManager::new(rt_handle.clone()),
            unix_pool: UnixSocketManager::new(rt_handle),
            xdg,
            cache_dir,
            keybinds_path: None,
            offline_io_sandbox: false,
        }
    }

    /// Shares an explicit [`ActiveModalState`] with [`crate::ShellHost`] and the modal surface.
    #[must_use]
    pub fn with_active_modal(mut self, active_modal: ActiveModalState) -> Self {
        self.active_modal = active_modal;
        self
    }

    /// Shares an explicit [`BarAnchorRegistry`] for anchored popup placement.
    #[must_use]
    pub fn with_bar_anchors(mut self, bar_anchors: Arc<BarAnchorRegistry>) -> Self {
        self.bar_anchors = bar_anchors;
        self
    }

    /// Overrides the `keybinds.toml` path read by `shell.compositor.keybinds()` (ideal for
    /// deterministic unit tests).
    #[must_use]
    pub fn with_keybinds_path(mut self, path: PathBuf) -> Self {
        self.keybinds_path = Some(path);
        self
    }

    /// Enables or disables offline I/O sandboxing (when `true`, outbound HTTP/process/socket I/O
    /// and host clipboard commands return clean errors instead of touching host processes).
    #[must_use]
    pub const fn with_offline_io_sandbox(mut self, offline: bool) -> Self {
        self.offline_io_sandbox = offline;
        self
    }

    /// Enables or disables deterministic virtual-clock timers for `shell.timer.*` (when `true`,
    /// timers are queued in-memory rather than spawned on Tokio wall-clock tasks and fired via
    /// [`Self::advance_virtual_timers`]).
    #[must_use]
    pub const fn with_virtual_timers(mut self, enabled: bool) -> Self {
        self.virtual_timers_enabled = enabled;
        self
    }

    /// Advances the deterministic virtual timer clock to `elapsed_ms`, firing every due timer
    /// scheduled through `shell.timer.*` on the attached [`ExtensionManager`].
    ///
    /// Returns the number of timer firings delivered.
    pub fn advance_virtual_timers(&self, elapsed_ms: u64) -> usize {
        if !self.virtual_timers_enabled {
            return 0;
        }
        let now_ms = self
            .virtual_now_ms
            .fetch_max(elapsed_ms, Ordering::SeqCst)
            .max(elapsed_ms);

        let Some(weak_mgr) = self
            .extensions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
        else {
            return 0;
        };

        let mut fired_total = 0usize;
        // Bounded loop prevents pathological zero-interval loops while allowing chained timers.
        for _ in 0..32 {
            let mut due: Vec<(String, String)> = Vec::new();
            {
                let mut vtimers = self
                    .virtual_timers
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let mut to_remove = Vec::new();
                for (timer_id, entry) in vtimers.iter_mut() {
                    if entry.next_due_ms <= now_ms {
                        due.push((timer_id.clone(), entry.topic.clone()));
                        if let Some(interval) = entry.interval_ms {
                            let step = interval.max(1);
                            entry.next_due_ms = now_ms.saturating_add(step);
                        } else {
                            to_remove.push(timer_id.clone());
                        }
                    }
                }
                for key in to_remove {
                    vtimers.remove(&key);
                }
            }

            if due.is_empty() {
                break;
            }
            due.sort_by(|a, b| a.0.cmp(&b.0));
            for (timer_id, topic) in due {
                if deliver_timer_topic(&weak_mgr, &topic, &timer_id, &self.dispatcher) {
                    fired_total += 1;
                }
            }
        }
        fired_total
    }

    /// Overrides the reported [`XdgPaths`] (ideal for isolated tests).
    #[must_use]
    pub fn with_xdg_paths(mut self, xdg: XdgPaths) -> Self {
        self.xdg = xdg;
        self
    }

    /// Overrides the HTTP download cache directory (ideal for isolated tests).
    #[must_use]
    pub fn with_cache_dir(mut self, cache_dir: PathBuf) -> Self {
        self.cache_dir = cache_dir;
        self
    }

    /// Attaches a weak reference to the owning [`ExtensionManager`] so async timers, IPC calls,
    /// and modal open/close hooks can re-enter extension scripts safely without reference cycles,
    /// and snapshots any already-loaded modal aliases/specs into the lock-free modal cache.
    pub fn attach_extensions(&self, manager: &Arc<Mutex<ExtensionManager>>) {
        *self
            .extensions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::downgrade(manager));
        if let Ok(mgr) = manager.try_lock() {
            self.refresh_modal_cache_from(&mgr);
        }
    }

    /// Rebuilds the cached modal command alias and [`ModalSpec`] registry from `mgr`.
    ///
    /// Call after [`ExtensionManager::discover_and_load`] or extension hot-reloads so
    /// [`Self::ui_command`] can resolve modals without ever locking [`ExtensionManager`]
    /// synchronously from inside a Luau callback.
    pub fn refresh_modal_cache_from(&self, mgr: &ExtensionManager) {
        self.modal_registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .rebuild_from(mgr);
    }

    /// Rebuilds the cached modal registry from the attached [`ExtensionManager`] when uncontended.
    pub fn refresh_modal_cache(&self) {
        if let Some(mgr_arc) = self.upgrade_extensions()
            && let Ok(mgr) = mgr_arc.try_lock()
        {
            self.refresh_modal_cache_from(&mgr);
        }
    }

    /// Returns the shared [`ServiceHub`] handle.
    #[must_use]
    pub const fn service_hub(&self) -> &ServiceHub {
        &self.hub
    }

    /// Returns the shared [`ShellDispatcher`].
    #[must_use]
    pub const fn dispatcher(&self) -> &ShellDispatcher {
        &self.dispatcher
    }

    /// Returns the shared [`PopupCoordinator`].
    #[must_use]
    pub const fn popups(&self) -> &Arc<Mutex<PopupCoordinator>> {
        &self.popups
    }

    /// Returns the shared [`ActiveModalState`].
    #[must_use]
    pub const fn active_modal(&self) -> &ActiveModalState {
        &self.active_modal
    }

    /// Returns the last requested HUD [`OverlayInputMode`].
    #[must_use]
    pub fn hud_input_mode(&self) -> OverlayInputMode {
        *self
            .hud_input_mode
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Returns a JSON snapshot for any [`ServiceDomain`].
    ///
    /// # Errors
    /// Returns [`HostError`] if serializing the requested service snapshot fails.
    pub fn service_read(&self, domain: ServiceDomain) -> HostResult<Value> {
        match domain {
            ServiceDomain::Idle => self.live_idle_status_json(),
            ServiceDomain::Lock => {
                let status = self.effective_lock_status();
                Ok(json!({
                    "locked": status.locked,
                    "secure": status.secure,
                    "dpms_on": status.dpms_on,
                }))
            }
            other => {
                let snap = self.hub.snapshot();
                snapshot_domain_to_json(&snap, other)
            }
        }
    }

    fn effective_lock_status(&self) -> LockStatusSnapshot {
        let (live, synced) = self.hub.idle().lock_status_with_sync();
        if synced {
            return live;
        }
        let raw = self.hub.snapshot().compositor;
        LockStatusSnapshot {
            locked: raw.raw().locked,
            secure: false,
            dpms_on: raw.raw().dpms_on,
        }
    }

    fn live_idle_status_json(&self) -> HostResult<Value> {
        let snap = self.hub.snapshot();
        let mut status = self.hub.idle().monitor_status();
        // Keep timeout/policy fields synced with live config even when running without IdleDaemon
        // (e.g. offline tests).
        if status.last_event == "service-ready" {
            status.screensaver = snap.config.idle.screensaver_secs;
            status.dpms_secs = snap.config.idle.dpms_secs;
            status.lock = snap.config.idle.lock_secs;
            status.suspend_secs = snap.config.idle.suspend_secs;
            status.dim_percent = snap.config.idle.dim_percent;
            status.suspend_on_battery_only = snap.config.idle.suspend_on_battery_only;
        }
        let active_inhibitors = self.hub.idle().snapshot().active_inhibitors;
        let mut val = serialize_json(&status)?;
        if let Some(obj) = val.as_object_mut() {
            obj.entry("stay_awake")
                .or_insert_with(|| json!(status.stay_awake));
            obj.entry("active_inhibitors")
                .or_insert_with(|| json!(active_inhibitors));
            obj.entry("app_inhibitors")
                .or_insert_with(|| json!(status.app_inhibitors));
            obj.entry("dpms_secs")
                .or_insert_with(|| json!(status.dpms_secs));
            obj.entry("suspend_secs")
                .or_insert_with(|| json!(status.suspend_secs));
            obj.entry("dpms_off")
                .or_insert_with(|| json!(status.dpms_off));
        }
        Ok(val)
    }

    fn upgrade_extensions(&self) -> Option<Arc<Mutex<ExtensionManager>>> {
        self.extensions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .and_then(Weak::upgrade)
    }

    fn try_block_on<F>(&self, fut: F) -> HostResult<F::Output>
    where
        F: Future + Send,
        F::Output: Send,
    {
        let handle = self.hub.runtime_handle();
        let outcome = if tokio::runtime::Handle::try_current().is_ok() {
            thread::scope(|scope| {
                scope
                    .spawn(move || catch_unwind(AssertUnwindSafe(|| handle.block_on(fut))))
                    .join()
                    .unwrap_or_else(Err)
            })
        } else {
            catch_unwind(AssertUnwindSafe(|| handle.block_on(fut)))
        };
        outcome.map_err(|payload| {
            let detail = panic_payload_message(payload.as_ref());
            tracing::error!(
                panic = %detail,
                "isolated panic inside async host bridge operation"
            );
            HostError::OperationFailed(format!("host operation panicked: {detail}"))
        })
    }

    fn try_block_on_timeout<F>(
        &self,
        timeout: Duration,
        op_name: &str,
        fut: F,
    ) -> HostResult<F::Output>
    where
        F: Future + Send,
        F::Output: Send,
    {
        let handle = self.hub.runtime_handle();
        let outcome = if tokio::runtime::Handle::try_current().is_ok() {
            thread::scope(|scope| {
                scope
                    .spawn(move || {
                        catch_unwind(AssertUnwindSafe(|| {
                            handle.block_on(async move { tokio::time::timeout(timeout, fut).await })
                        }))
                    })
                    .join()
                    .unwrap_or_else(Err)
            })
        } else {
            catch_unwind(AssertUnwindSafe(|| {
                handle.block_on(async move { tokio::time::timeout(timeout, fut).await })
            }))
        };
        match outcome {
            Ok(Ok(val)) => Ok(val),
            Ok(Err(_elapsed)) => {
                tracing::warn!(
                    operation = op_name,
                    timeout_ms = timeout.as_millis(),
                    "synchronous host bridge operation timed out"
                );
                Err(HostError::OperationFailed(format!(
                    "{op_name} timed out after {}ms",
                    timeout.as_millis()
                )))
            }
            Err(payload) => {
                let detail = panic_payload_message(payload.as_ref());
                tracing::error!(
                    operation = op_name,
                    panic = %detail,
                    "isolated panic inside async host bridge operation"
                );
                Err(HostError::OperationFailed(format!(
                    "host operation panicked: {detail}"
                )))
            }
        }
    }

    fn is_known_panel_extension(&self, id: &str) -> bool {
        self.modal_registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_panel_extension(id)
    }

    fn open_or_toggle_panel(
        &self,
        ext_id: &str,
        panel_id: Option<String>,
        monitor: Option<String>,
        toggle: bool,
        is_popup: bool,
    ) -> HostResult<Value> {
        let requested = panel_id
            .map(|id| id.trim().to_owned())
            .filter(|id| !id.is_empty());
        let (owner, content_panel_id) = match requested {
            None => (ext_id.to_owned(), None),
            Some(req) if req == ext_id => (ext_id.to_owned(), None),
            Some(req) if !is_popup && self.is_known_panel_extension(&req) => (req, None),
            Some(req) => (ext_id.to_owned(), Some(req)),
        };

        let (anchor_rect, monitor_size, monitor_global_id, section, bar_edge, bar_thickness) =
            self.resolve_panel_anchor(&owner, monitor.as_deref());

        let spec = PopupCardSpec {
            panel_id: LUAU_PANEL_SURFACE_ID.to_owned(),
            owner_id: owner.clone(),
            section,
            anchor_rect,
            size: DEFAULT_LUAU_PANEL_SIZE,
            max_height: None,
            bar_edge,
            bar_thickness,
            gaps_out: 8.0,
            monitor_size,
            monitor_global_id,
            outside_click_dismiss: true,
        };

        let transition = {
            let mut popups = self
                .popups
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            popups.request_popout_with_content_id(
                PopoutKind::Card(spec),
                content_panel_id.clone(),
                toggle,
                Instant::now(),
            )
        };

        let visible = !matches!(transition, PopoutTransition::ToggledOff { .. });
        if visible {
            self.dispatcher
                .dispatch(ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned()));
        } else {
            self.dispatcher
                .dispatch(ShellAction::HidePanel(LUAU_PANEL_SURFACE_ID.to_owned()));
        }
        self.dispatcher.dispatch(ShellAction::RequestRedraw);

        Ok(json!({
            "panel_id": content_panel_id.as_deref().unwrap_or(&owner),
            "owner_id": owner,
            "visible": visible,
        }))
    }

    fn resolve_panel_anchor(
        &self,
        owner: &str,
        monitor: Option<&str>,
    ) -> (
        LogicalRect,
        (f32, f32),
        Option<u32>,
        BarSection,
        BarEdge,
        f32,
    ) {
        let snap = self.hub.snapshot();
        let bar_edge = snap.config.bar.position;
        let bar_thickness =
            (snap.theme.tokens.space.bar_height * snap.config.bar.bar_height_scale).max(24.0);
        let default_monitor = snap
            .compositor
            .focused_output()
            .or_else(|| snap.compositor.outputs().first())
            .map(|o| {
                let scale = if o.scale_120 > 0 {
                    (o.scale_120 as f32) / 120.0
                } else {
                    1.0
                };
                (
                    (o.width as f32 / scale).max(320.0),
                    (o.height as f32 / scale).max(240.0),
                )
            })
            .unwrap_or((DEFAULT_OUTPUT_WIDTH, DEFAULT_OUTPUT_HEIGHT));

        let found_anchor = monitor
            .and_then(|m| self.bar_anchors.get(Some(m), None, owner))
            .or_else(|| self.bar_anchors.any_for_owner(owner));

        if let Some(anchor) = found_anchor {
            (
                anchor.rect,
                default_monitor,
                anchor.monitor_global_id,
                anchor.section,
                bar_edge,
                bar_thickness,
            )
        } else {
            let floating_margins = snap.config.bar.floating.then_some((
                snap.config.bar.floating_margin_x,
                snap.config.bar.floating_margin_y,
            ));
            let fallback = fallback_anchor_for_section(
                BarSection::Right,
                bar_edge,
                bar_thickness,
                floating_margins,
                8.0,
                default_monitor,
            );
            (
                fallback,
                default_monitor,
                None,
                BarSection::Right,
                bar_edge,
                bar_thickness,
            )
        }
    }

    fn close_panel_cmd(&self, ext_id: &str, panel_id: Option<&str>) -> HostResult<Value> {
        let closed = {
            let mut popups = self
                .popups
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            popups.dismiss_if_owner_or_content(ext_id, panel_id)
        };
        if closed {
            self.dispatcher
                .dispatch(ShellAction::HidePanel(LUAU_PANEL_SURFACE_ID.to_owned()));
            self.dispatcher.dispatch(ShellAction::RequestRedraw);
        }
        Ok(json!({ "closed": closed }))
    }

    fn open_or_toggle_modal(
        &self,
        modal_id: &str,
        args: Value,
        monitor: Option<String>,
        toggle: bool,
    ) -> HostResult<Value> {
        let (resolved_id, spec) = self
            .modal_registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .resolve(modal_id);

        if toggle && self.active_modal.is_active(&resolved_id) {
            return self.close_modal_cmd(Some(&resolved_id), Some("toggle"));
        }

        let previous = self.active_modal.set(ActiveModal {
            ext_id: resolved_id.clone(),
            args: args.clone(),
            monitor: monitor.clone(),
            spec,
        });

        if let Some(mgr_arc) = self.upgrade_extensions() {
            let snap = self.hub.snapshot();
            let modal_ctx = ModalCtx {
                monitor_name: monitor.unwrap_or_default(),
                monitor_width: DEFAULT_OUTPUT_WIDTH as u32,
                monitor_height: DEFAULT_OUTPUT_HEIGHT as u32,
                scale: 1.0,
                font_scale: 1.0,
                corner_radius: snap.theme.tokens.base_radius,
                reduce_motion: false,
                is_light: snap.theme.tokens.is_light,
                args: args.clone(),
                open_generation: 1,
            };
            let prev_id = previous
                .map(|p| p.ext_id)
                .filter(|prev| prev != &resolved_id);

            if let Ok(mut mgr) = mgr_arc.try_lock() {
                if let Some(prev) = prev_id {
                    mgr.on_modal_close(&prev, "replaced");
                }
                let _ = mgr.on_modal_open(&resolved_id, args, &modal_ctx);
            } else {
                // Re-entrant call from inside a Luau extension turn: defer lifecycle hooks until
                // the outer `ExtensionManager` lock releases to avoid self-deadlock.
                let deferred_id = resolved_id.clone();
                let dispatcher = self.dispatcher.clone();
                drop(self.hub.spawn_blocking(move || {
                    let mut mgr = mgr_arc
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(prev) = prev_id {
                        mgr.on_modal_close(&prev, "replaced");
                    }
                    let _ = mgr.on_modal_open(&deferred_id, args, &modal_ctx);
                    drop(mgr);
                    dispatcher.dispatch(ShellAction::RequestRedraw);
                }));
            }
        }

        self.dispatcher
            .dispatch(ShellAction::ShowPanel(LUAU_MODAL_SURFACE_ID.to_owned()));
        self.dispatcher.dispatch(ShellAction::RequestRedraw);

        Ok(json!({
            "modal_id": resolved_id,
            "visible": true,
        }))
    }

    fn close_modal_cmd(&self, modal_id: Option<&str>, reason: Option<&str>) -> HostResult<Value> {
        let closed_modal = match modal_id.filter(|id| !id.trim().is_empty()) {
            Some(id) => {
                let (resolved_id, _) = self
                    .modal_registry
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .resolve(id);
                if self.active_modal.clear_if_ext(&resolved_id)
                    || self.active_modal.clear_if_ext(id)
                {
                    Some(resolved_id)
                } else {
                    None
                }
            }
            None => self.active_modal.clear().map(|m| m.ext_id),
        };

        if let Some(closed_id) = &closed_modal {
            if let Some(mgr_arc) = self.upgrade_extensions() {
                let close_reason = reason.unwrap_or("closed").to_owned();
                if let Ok(mut mgr) = mgr_arc.try_lock() {
                    mgr.on_modal_close(closed_id, &close_reason);
                } else {
                    let deferred_id = closed_id.clone();
                    let dispatcher = self.dispatcher.clone();
                    drop(self.hub.spawn_blocking(move || {
                        let mut mgr = mgr_arc
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        mgr.on_modal_close(&deferred_id, &close_reason);
                        drop(mgr);
                        dispatcher.dispatch(ShellAction::RequestRedraw);
                    }));
                }
            }
            self.dispatcher
                .dispatch(ShellAction::HidePanel(LUAU_MODAL_SURFACE_ID.to_owned()));
            self.dispatcher.dispatch(ShellAction::RequestRedraw);
        }

        Ok(json!({
            "closed": closed_modal.is_some(),
            "modal_id": closed_modal,
        }))
    }

    fn handle_compositor_call(&self, method: &str, params: Value) -> HostResult<Value> {
        let snap = self.hub.snapshot();
        match method {
            "snapshot" | "status" | "read" => {
                snapshot_domain_to_json(&snap, ServiceDomain::Compositor)
            }
            "input_snapshot" => serialize_json(&snap.compositor.raw().input),
            "workspaces" => serialize_json(snap.compositor.workspaces()),
            "outputs" => serialize_json(snap.compositor.outputs()),
            "windows" => serialize_json(&snap.compositor.visible_windows()),
            "active_window" => serialize_json(&snap.compositor.focused_window()),
            "active_layout" => Ok(json!(snap.compositor.active_layout())),
            "switch_workspace" => {
                let ws_id = extract_u64(&params, &["workspace", "workspace_id", "id"])
                    .and_then(|v| u32::try_from(v).ok())
                    .ok_or_else(|| {
                        HostError::InvalidArgument(
                            "switch_workspace requires workspace id".to_owned(),
                        )
                    })?;
                self.dispatcher
                    .dispatch(ShellAction::SwitchWorkspace(ws_id));
                Ok(json!({ "ok": true, "workspace": ws_id }))
            }
            "cycle_layout" => {
                self.dispatcher.dispatch(ShellAction::CycleLayout);
                Ok(json!({ "ok": true }))
            }
            "set_layout" => {
                let layout = extract_str(&params, &["layout", "layout_id", "name", "id"])
                    .ok_or_else(|| {
                        HostError::InvalidArgument("set_layout requires layout name".to_owned())
                    })?;
                self.dispatcher
                    .dispatch(ShellAction::SetLayout(layout.to_owned()));
                Ok(json!({ "ok": true, "layout": layout }))
            }
            "switch_keyboard_layout" | "cycle_xkb_layout" => {
                let delta = parse_switch_keyboard_layout_delta(&params)?;
                self.dispatcher
                    .dispatch(ShellAction::SwitchKeyboardLayout(delta));
                Ok(json!({ "ok": true, "delta": delta }))
            }
            "set_keyboard_layout" | "set_xkb_layout" => {
                let index = parse_set_keyboard_layout_index(&params)?;
                self.dispatcher
                    .dispatch(ShellAction::SetKeyboardLayoutIndex(index));
                Ok(json!({ "ok": true, "index": index }))
            }
            "focus_window" => {
                let win_id = extract_u64(&params, &["window_id", "id"]).ok_or_else(|| {
                    HostError::InvalidArgument("focus_window requires window_id".to_owned())
                })?;
                self.dispatcher.dispatch(ShellAction::FocusWindow(win_id));
                Ok(json!({ "ok": true, "window_id": win_id }))
            }
            "close_window" => {
                let win_id = extract_u64(&params, &["window_id", "id"]).ok_or_else(|| {
                    HostError::InvalidArgument("close_window requires window_id".to_owned())
                })?;
                self.dispatcher.dispatch(ShellAction::CloseWindow(win_id));
                Ok(json!({ "ok": true, "window_id": win_id }))
            }
            "toggle_float" => {
                let win_id = extract_u64(&params, &["window_id", "id"]).ok_or_else(|| {
                    HostError::InvalidArgument("toggle_float requires window_id".to_owned())
                })?;
                self.dispatcher.dispatch(ShellAction::ToggleFloat(win_id));
                Ok(json!({ "ok": true, "window_id": win_id }))
            }
            "set_monitor" => {
                let name = extract_str(&params, &["name", "monitor"])
                    .or_else(|| snap.compositor.focused_output().map(|o| o.name.as_str()))
                    .ok_or_else(|| {
                        HostError::InvalidArgument("set_monitor requires monitor name".to_owned())
                    })?
                    .to_owned();
                let width = extract_u64(&params, &["width"]).and_then(|v| u32::try_from(v).ok());
                let height = extract_u64(&params, &["height"]).and_then(|v| u32::try_from(v).ok());
                let refresh_mhz = extract_u64(&params, &["refresh_mhz"])
                    .and_then(|v| u32::try_from(v).ok())
                    .or_else(|| {
                        extract_f64(&params, &["refresh", "hz"]).and_then(|hz| {
                            if hz.is_finite() && hz >= 1.0 {
                                Some((hz * 1000.0).round() as u32)
                            } else {
                                None
                            }
                        })
                    });
                let scale_120 = extract_u64(&params, &["scale_120"])
                    .and_then(|v| u32::try_from(v).ok())
                    .or_else(|| {
                        extract_f64(&params, &["scale"]).and_then(|s| {
                            if s.is_finite() && (0.5..=4.0).contains(&s) {
                                Some((s * 120.0).round() as u32)
                            } else {
                                None
                            }
                        })
                    });
                let transform = extract_u64(&params, &["transform"])
                    .and_then(|v| u8::try_from(v).ok())
                    .map(|t| t % 4);
                let x = extract_i64(&params, &["x"]).and_then(|v| i32::try_from(v).ok());
                let y = extract_i64(&params, &["y"]).and_then(|v| i32::try_from(v).ok());
                let mirror_of = params
                    .get("mirror_of")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let enabled = params.get("enabled").and_then(Value::as_bool);
                let vrr = params
                    .get("vrr")
                    .and_then(Value::as_str)
                    .and_then(kylver_protocol::ipc::VrrMode::parse);
                let tearing = match params.get("tearing").and_then(Value::as_str) {
                    Some(raw) => Some(
                        raw.parse::<kylver_protocol::ipc::TearingPolicy>()
                            .map_err(HostError::InvalidArgument)?,
                    ),
                    None => None,
                };

                let req = ControlRequest::Monitor {
                    command: MonitorCommand::Set {
                        name: name.clone(),
                        width,
                        height,
                        refresh_mhz,
                        scale_120,
                        transform,
                        x,
                        y,
                        mirror_of,
                        enabled,
                        vrr,
                        tearing,
                    },
                };
                let sock = resolve_compositor_control_socket(&snap);
                match send_request(&sock, &req) {
                    Ok(ControlResponse::Ok { message, data }) => Ok(json!({
                        "ok": true,
                        "message": message,
                        "monitor": data,
                    })),
                    Ok(ControlResponse::Err { message }) => {
                        Err(HostError::OperationFailed(message))
                    }
                    Err(err) => Err(HostError::OperationFailed(format!(
                        "failed to send monitor settings to compositor: {err}"
                    ))),
                }
            }
            "night_light_get" | "night_light_status" => {
                let current = current_night_light_snapshot(&snap);
                serialize_json(&current)
            }
            "night_light_set" | "set_night_light" => {
                let current = current_night_light_snapshot(&snap);
                let mode_opt = extract_str(&params, &["mode"])
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let enabled = extract_bool_at(&params, &["enabled"], 0).unwrap_or(
                    match mode_opt.as_deref() {
                        Some("off") => false,
                        Some("manual" | "schedule" | "solar" | "auto-solar") => true,
                        _ => current.enabled,
                    },
                );
                let raw_kelvin_opt = match &params {
                    Value::Array(arr) => arr.get(1).filter(|v| !v.is_null()),
                    Value::Object(map) => [
                        "temperature_k",
                        "temperature",
                        "temp",
                        "kelvin",
                        "target_night_kelvin",
                    ]
                    .iter()
                    .find_map(|key| map.get(*key).filter(|v| !v.is_null())),
                    _ => None,
                };
                let temperature_k = match raw_kelvin_opt {
                    None => 0,
                    Some(raw_k) => {
                        let parsed = parse_json_strict_u32(raw_k, "night_light_set kelvin")?;
                        if parsed == 0 {
                            0
                        } else {
                            parsed.clamp(1700, 6500)
                        }
                    }
                };
                let mode = mode_opt.unwrap_or_default();
                self.dispatcher.dispatch(ShellAction::SetNightLight {
                    enabled,
                    temperature_k,
                    mode: mode.clone(),
                });
                let monitor_snap = self.hub.set_night_light(enabled, temperature_k);
                let reported_temp = if temperature_k == 0 {
                    current.target_night_kelvin
                } else {
                    temperature_k
                };
                let reported_mode = if mode.is_empty() {
                    if enabled && (current.mode.is_empty() || current.mode == "off") {
                        "manual".to_owned()
                    } else {
                        current.mode
                    }
                } else {
                    mode
                };
                Ok(json!({
                    "ok": true,
                    "enabled": enabled,
                    "temperature_k": reported_temp,
                    "kelvin": monitor_snap.night_light_kelvin,
                    "mode": reported_mode,
                }))
            }
            "toggle_night_light" => {
                let current = current_night_light_snapshot(&snap);
                let next_enabled = !current.enabled;
                let mode = if next_enabled {
                    if current.mode.is_empty() || current.mode == "off" {
                        "manual".to_owned()
                    } else {
                        current.mode.clone()
                    }
                } else {
                    "off".to_owned()
                };
                self.dispatcher.dispatch(ShellAction::SetNightLight {
                    enabled: next_enabled,
                    temperature_k: 0,
                    mode: mode.clone(),
                });
                let monitor_snap = self.hub.set_night_light(next_enabled, 0);
                Ok(json!({
                    "ok": true,
                    "enabled": next_enabled,
                    "temperature_k": current.target_night_kelvin,
                    "kelvin": monitor_snap.night_light_kelvin,
                    "mode": mode,
                }))
            }
            "brightness_list" => {
                let _ = self.hub.monitors().request_refresh_if_stale();
                serialize_json(&self.hub.monitors().entries())
            }
            "brightness_get" => {
                let connector_opt =
                    extract_str(&params, &["connector", "monitor", "name", "output"])
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                if let Some(connector) = connector_opt {
                    let _ = self
                        .hub
                        .monitors()
                        .request_connector_refresh_if_stale(connector);
                    if let Some(info) = snap
                        .brightness_by_connector
                        .get(connector)
                        .cloned()
                        .or_else(|| self.hub.monitors().get_cached(connector))
                    {
                        return serialize_json(&info);
                    }
                    if kylver_services::is_internal_connector(connector)
                        && snap.monitor.display_backlight.available
                    {
                        let bl = &snap.monitor.display_backlight;
                        let backend = match &bl.device {
                            Some(device) => kylver_services::BrightnessBackend::Sysfs {
                                device: device.clone(),
                            },
                            None => kylver_services::BrightnessBackend::Unavailable,
                        };
                        return serialize_json(&kylver_services::DisplayBrightnessInfo {
                            connector: connector.to_owned(),
                            available: bl.available,
                            percent: bl.percent,
                            backend,
                        });
                    }
                    return serialize_json(&kylver_services::DisplayBrightnessInfo::unavailable(
                        connector,
                    ));
                }

                if let Some(focused) = snap.compositor.focused_output()
                    && let Some(info) = snap.brightness_by_connector.get(&focused.name)
                    && (info.available
                        || self.offline_io_sandbox
                        || self.hub.monitors().is_offline()
                        || !focused.internal)
                {
                    let _ = self
                        .hub
                        .monitors()
                        .request_connector_refresh_if_stale(&focused.name);
                    return serialize_json(info);
                }
                if let Some(any_avail) = snap
                    .brightness_by_connector
                    .values()
                    .find(|info| info.available)
                {
                    let _ = self
                        .hub
                        .monitors()
                        .request_connector_refresh_if_stale(&any_avail.connector);
                    return serialize_json(any_avail);
                }
                if snap.monitor.display_backlight.available {
                    return serialize_json(&snap.monitor.display_backlight);
                }

                serialize_json(&kylver_services::BacklightStatus {
                    available: false,
                    percent: 100,
                    device: None,
                })
            }
            "brightness_set" => {
                let pct = extract_u64(&params, &["percent", "value", "brightness"])
                    .and_then(|v| u32::try_from(v).ok())
                    .or_else(|| {
                        extract_f64(&params, &["percent", "value", "brightness"]).and_then(|v| {
                            if v.is_finite() && v >= 0.0 {
                                Some(v.round() as u32)
                            } else {
                                None
                            }
                        })
                    })
                    .ok_or_else(|| {
                        HostError::InvalidArgument(
                            "brightness_set requires percent (1..=100)".to_owned(),
                        )
                    })?;
                let connector_opt =
                    extract_str_at(&params, &["connector", "monitor", "name", "output"], 1)
                        .map(str::trim)
                        .filter(|s| !s.is_empty());

                let target_output = if let Some(connector) = connector_opt {
                    Some(connector)
                } else if let Some(focused) = snap.compositor.focused_output()
                    && snap
                        .brightness_by_connector
                        .get(&focused.name)
                        .is_some_and(|info| info.available)
                {
                    Some(focused.name.as_str())
                } else {
                    None
                };

                if self.offline_io_sandbox
                    && target_output.is_none()
                    && snap.brightness_by_connector.is_empty()
                {
                    return Err(HostError::OperationFailed(
                        "backlight control unavailable in offline sandbox".to_owned(),
                    ));
                }

                let entry = self
                    .hub
                    .monitors()
                    .set_monitor_brightness(target_output, pct)
                    .map_err(HostError::OperationFailed)?;
                Ok(monitor_brightness_entry_to_json(&entry))
            }
            "brightness_adjust" => {
                let delta = extract_i64(&params, &["delta", "step"])
                    .and_then(|v| i32::try_from(v).ok())
                    .or_else(|| {
                        extract_f64(&params, &["delta", "step"]).and_then(|v| {
                            if v.is_finite() {
                                Some(v.round() as i32)
                            } else {
                                None
                            }
                        })
                    })
                    .ok_or_else(|| {
                        HostError::InvalidArgument("brightness_adjust requires delta".to_owned())
                    })?;
                let connector_opt =
                    extract_str_at(&params, &["connector", "monitor", "name", "output"], 1)
                        .map(str::trim)
                        .filter(|s| !s.is_empty());

                if let Some(connector) = connector_opt {
                    let updated = self
                        .hub
                        .adjust_connector_brightness(connector, delta)
                        .map_err(HostError::OperationFailed)?;
                    return serialize_json(&updated);
                }

                if let Some(focused) = snap.compositor.focused_output()
                    && let Some(info) = snap.brightness_by_connector.get(&focused.name)
                    && info.available
                {
                    let updated = self
                        .hub
                        .adjust_connector_brightness(&focused.name, delta)
                        .map_err(HostError::OperationFailed)?;
                    return serialize_json(&updated);
                }
                if let Some(any_avail) = snap
                    .brightness_by_connector
                    .values()
                    .find(|info| info.available)
                {
                    let updated = self
                        .hub
                        .adjust_connector_brightness(&any_avail.connector, delta)
                        .map_err(HostError::OperationFailed)?;
                    return serialize_json(&updated);
                }

                if self.offline_io_sandbox || self.hub.monitors().is_offline() {
                    return Err(HostError::OperationFailed(
                        "backlight control unavailable in offline sandbox".to_owned(),
                    ));
                }
                let status = self
                    .hub
                    .adjust_display_brightness(delta)
                    .map_err(HostError::OperationFailed)?;
                serialize_json(&status)
            }
            "monitor_snapshot" => serialize_json(&snap.monitor),
            "kbd_brightness_get" => {
                if snap.monitor.kbd_backlight.available
                    || self.offline_io_sandbox
                    || self.hub.monitors().is_offline()
                {
                    return serialize_json(&snap.monitor.kbd_backlight);
                }
                let status = kylver_services::read_kbd_backlight_status();
                serialize_json(&status)
            }
            "kbd_brightness_set" => {
                let raw_pct = match &params {
                    Value::Object(map) => ["percent", "value", "brightness"]
                        .iter()
                        .find_map(|k| map.get(*k)),
                    Value::Array(arr) => arr.first(),
                    other if !other.is_null() => Some(other),
                    _ => None,
                }
                .ok_or_else(|| {
                    HostError::InvalidArgument(
                        "kbd_brightness_set requires percent (0..=100)".to_owned(),
                    )
                })?;
                let pct = parse_json_strict_u32(raw_pct, "kbd_brightness_set percent")?;
                if pct > 100 {
                    return Err(HostError::InvalidArgument(format!(
                        "kbd_brightness_set expects percent in 0..=100, got {pct}"
                    )));
                }
                if self.offline_io_sandbox && !snap.monitor.kbd_backlight.available {
                    return Err(HostError::OperationFailed(
                        "keyboard backlight control unavailable in offline sandbox".to_owned(),
                    ));
                }
                let status = self
                    .hub
                    .set_kbd_brightness(pct)
                    .map_err(HostError::OperationFailed)?;
                serialize_json(&status)
            }
            "kbd_brightness_adjust" => {
                let raw_delta = match &params {
                    Value::Object(map) => ["delta", "step"].iter().find_map(|k| map.get(*k)),
                    Value::Array(arr) => arr.first(),
                    other if !other.is_null() => Some(other),
                    _ => None,
                }
                .ok_or_else(|| {
                    HostError::InvalidArgument("kbd_brightness_adjust requires delta".to_owned())
                })?;
                let delta = parse_json_strict_i32(raw_delta, "kbd_brightness_adjust delta")?;
                if !(-100..=100).contains(&delta) {
                    return Err(HostError::InvalidArgument(format!(
                        "kbd_brightness_adjust expects delta in -100..=100, got {delta}"
                    )));
                }
                if self.offline_io_sandbox && !snap.monitor.kbd_backlight.available {
                    return Err(HostError::OperationFailed(
                        "keyboard backlight control unavailable in offline sandbox".to_owned(),
                    ));
                }
                let status = self
                    .hub
                    .adjust_kbd_brightness(delta)
                    .map_err(HostError::OperationFailed)?;
                serialize_json(&status)
            }
            "keybinds" => {
                let overrides = if let Some(ref path) = self.keybinds_path {
                    KeybindOverrides::load_from_path(path).unwrap_or_default()
                } else if self.offline_io_sandbox {
                    KeybindOverrides::default()
                } else {
                    KeybindOverrides::load_default()
                };
                let entries: Vec<Value> = BUILTIN_KEYBINDS
                    .iter()
                    .map(|spec| {
                        let chord = overrides.effective_chord(spec.id, spec.default_chord);
                        json!({
                            "id": spec.id,
                            "chord": chord,
                            "default_chord": spec.default_chord,
                            "label": spec.label,
                            "description": spec.description,
                            "category": spec.category.label(),
                            "overridden": chord != spec.default_chord,
                        })
                    })
                    .collect();
                Ok(Value::Array(entries))
            }
            other => Err(HostError::Unsupported(format!(
                "service.compositor.{other}"
            ))),
        }
    }

    fn handle_theme_call(&self, method: &str, params: Value) -> HostResult<Value> {
        let snap = self.hub.snapshot();
        match method {
            "snapshot" | "status" | "read" => {
                let mut value = snapshot_domain_to_json(&snap, ServiceDomain::Theme)?;
                if let Some(obj) = value.as_object_mut() {
                    obj.insert(
                        "available_presets".to_owned(),
                        json!(self.hub.available_themes()),
                    );
                }
                Ok(value)
            }
            "list" => serialize_json(&self.hub.list_theme_entries()),
            "current" => serialize_json(&self.hub.current_theme_info()),
            "reload" => {
                self.dispatcher.dispatch(ShellAction::ReloadTheme);
                let next = self.hub.reload_theme();
                Ok(json!({ "ok": true, "preset": next.active_preset }))
            }
            "apply" | "preset" => {
                let preset = extract_str(&params, &["slug", "preset", "name", "theme"])
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        HostError::InvalidArgument("theme.apply requires preset name".to_owned())
                    })?;
                let next = self
                    .hub
                    .apply_theme_preset(preset)
                    .map_err(service_err_to_host)?;
                self.dispatcher
                    .dispatch(ShellAction::ApplyThemePreset(preset.to_owned()));
                Ok(json!({ "ok": true, "preset": next.active_preset }))
            }
            "preview_colors" => {
                let slug = parse_theme_preview_slug(&params)?;
                let next = self
                    .hub
                    .preview_theme_preset(slug.as_deref())
                    .map_err(service_err_to_host)?;
                self.dispatcher.dispatch(ShellAction::RequestRedraw);
                Ok(json!({
                    "ok": true,
                    "preset": next.active_preset,
                    "previewing": slug.is_some(),
                    "revision": next.revision,
                    "tokens": next.tokens,
                }))
            }
            "remove" => {
                let slug = extract_str(&params, &["slug", "preset", "name", "theme"])
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        HostError::InvalidArgument("theme.remove requires theme slug".to_owned())
                    })?;
                self.hub
                    .remove_user_theme(slug)
                    .map_err(service_err_to_host)?;
                self.dispatcher.dispatch(ShellAction::RequestRedraw);
                Ok(json!({ "ok": true, "slug": slug }))
            }
            "backgrounds" => {
                let (theme_override, all_themes) = extract_background_query(&params);
                let entries = self.hub.list_wallpapers(theme_override, all_themes);
                serialize_json(&entries)
            }
            "current_background" => Ok(match self.hub.current_wallpaper() {
                Some(path) => json!(path),
                None => Value::Null,
            }),
            "set_background" => {
                let path =
                    extract_str(&params, &["path", "wallpaper", "file"]).ok_or_else(|| {
                        HostError::InvalidArgument(
                            "theme.set_background requires image path".to_owned(),
                        )
                    })?;
                let fit = extract_background_fit(&params);
                let next = self
                    .hub
                    .set_wallpaper(path, fit)
                    .map_err(service_err_to_host)?;
                self.dispatcher.dispatch(ShellAction::ReloadTheme);
                Ok(json!({
                    "ok": true,
                    "wallpaper": next.tokens.wallpaper,
                    "fit": next.tokens.wallpaper_fit.as_str(),
                    "preset": next.active_preset,
                }))
            }
            "next_background" => {
                let next = self.hub.cycle_wallpaper(1).map_err(service_err_to_host)?;
                self.dispatcher.dispatch(ShellAction::ReloadTheme);
                Ok(json!({
                    "ok": true,
                    "wallpaper": next.tokens.wallpaper,
                    "fit": next.tokens.wallpaper_fit.as_str(),
                    "preset": next.active_preset,
                }))
            }
            "prefetch_thumbnails" => {
                let (paths, max_px) = extract_prefetch_args(&params);
                let queued = paths.len();
                if queued > 0 {
                    let weak_ext = self
                        .extensions
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .clone();
                    let dispatcher = self.dispatcher.clone();
                    self.hub
                        .prefetch_wallpaper_thumbnails(paths, max_px, move |ready| {
                            if let Some(ext_arc) = weak_ext.as_ref().and_then(Weak::upgrade) {
                                let payload = json!({
                                    "source_path": ready.source_path.to_string_lossy(),
                                    "thumbnail_path": ready.thumbnail_path.to_string_lossy(),
                                });
                                let touched = match catch_unwind(AssertUnwindSafe(|| {
                                    let mut mgr = ext_arc
                                        .lock()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                                    mgr.deliver_event("theme.thumbnail_ready", payload)
                                })) {
                                    Ok(ids) => ids,
                                    Err(err_payload) => {
                                        tracing::error!(
                                            panic = %panic_payload_message(err_payload.as_ref()),
                                            "isolated panic delivering theme.thumbnail_ready event"
                                        );
                                        Vec::new()
                                    }
                                };
                                if !touched.is_empty() {
                                    dispatcher.dispatch(ShellAction::RequestRedraw);
                                }
                            }
                        });
                }
                Ok(json!({ "ok": true, "queued": queued }))
            }
            "text_size" => Ok(json!(snap.theme.tokens.typography.base_size)),
            "set_text_size" => {
                let px_f64 = extract_f64(&params, &["size", "px", "base_size", "value"])
                    .filter(|v| v.is_finite())
                    .ok_or_else(|| {
                        HostError::InvalidArgument(
                            "theme.set_text_size requires finite numeric px size".to_owned(),
                        )
                    })?;
                let next = self
                    .hub
                    .set_text_size(px_f64 as f32)
                    .map_err(service_err_to_host)?;
                self.dispatcher.dispatch(ShellAction::ReloadTheme);
                Ok(json!({
                    "ok": true,
                    "base_size": next.tokens.typography.base_size,
                    "revision": next.revision,
                }))
            }
            other => Err(HostError::Unsupported(format!("service.theme.{other}"))),
        }
    }

    fn handle_clock_call(&self, method: &str, params: Value) -> HostResult<Value> {
        let snap = self.hub.snapshot();
        match method {
            "snapshot" | "status" | "read" | "now" => {
                snapshot_domain_to_json(&snap, ServiceDomain::Clock)
            }
            "format" => {
                let fmt = extract_str(&params, &["format", "fmt"]).unwrap_or("%H:%M");
                let now = chrono::Local::now();
                Ok(json!(now.format(fmt).to_string()))
            }
            other => Err(HostError::Unsupported(format!("service.clock.{other}"))),
        }
    }

    fn handle_config_call(&self, method: &str, _params: Value) -> HostResult<Value> {
        let snap = self.hub.snapshot();
        match method {
            "snapshot" | "status" | "read" | "get" => {
                snapshot_domain_to_json(&snap, ServiceDomain::Config)
            }
            "reload" => {
                let cfg = self.hub.reload_config();
                serialize_json(&cfg)
            }
            other => Err(HostError::Unsupported(format!("service.config.{other}"))),
        }
    }

    fn handle_launcher_call(&self, method: &str, params: Value) -> HostResult<Value> {
        let snap = self.hub.snapshot();
        match method {
            "snapshot" | "status" | "read" => {
                snapshot_domain_to_json(&snap, ServiceDomain::Launcher)
            }
            "toggle" => {
                let route = extract_str(&params, &["route"]).map(str::to_owned);
                self.dispatcher.dispatch(ShellAction::ToggleLauncher(route));
                Ok(json!({ "ok": true }))
            }
            "show" | "summon" => {
                let route = extract_str(&params, &["route"]).map(str::to_owned);
                self.dispatcher.dispatch(ShellAction::ShowLauncher(route));
                Ok(json!({ "ok": true }))
            }
            "close" | "hide" => {
                self.dispatcher.dispatch(ShellAction::HideLauncher);
                Ok(json!({ "ok": true }))
            }
            "settings" => {
                let page = extract_str(&params, &["page"])
                    .map(str::trim)
                    .filter(|p| !p.is_empty())
                    .map(str::to_owned);
                self.dispatcher.dispatch(ShellAction::OpenSettings(page));
                Ok(json!({ "ok": true }))
            }
            "is_visible" => {
                let visible = self
                    .popups
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .active_popout_owner()
                    == Some(crate::host::DEFAULT_LAUNCHER_PANEL_ID);
                Ok(json!(visible))
            }
            other => Err(HostError::Unsupported(format!("service.launcher.{other}"))),
        }
    }

    fn handle_tray_call(&self, method: &str, params: Value) -> HostResult<Value> {
        let snap = self.hub.snapshot();
        match method {
            "snapshot" | "status" | "read" => snapshot_domain_to_json(&snap, ServiceDomain::Tray),
            "items" => Ok(snap.tray.items_json()),
            "activate" => {
                let id = extract_str_at(&params, &["id", "item_id"], 0).ok_or_else(|| {
                    HostError::InvalidArgument("tray.activate requires id".to_owned())
                })?;
                let x = extract_i64_at(&params, &["x"], 1).unwrap_or(0) as i32;
                let y = extract_i64_at(&params, &["y"], 2).unwrap_or(0) as i32;
                self.try_block_on(self.hub.tray().activate(id, x, y))?
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": true }))
            }
            "secondary_activate" => {
                let id = extract_str_at(&params, &["id", "item_id"], 0).ok_or_else(|| {
                    HostError::InvalidArgument("tray.secondary_activate requires id".to_owned())
                })?;
                let x = extract_i64_at(&params, &["x"], 1).unwrap_or(0) as i32;
                let y = extract_i64_at(&params, &["y"], 2).unwrap_or(0) as i32;
                self.try_block_on(self.hub.tray().secondary_activate(id, x, y))?
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": true }))
            }
            "scroll" => {
                let id = extract_str_at(&params, &["id", "item_id"], 0).ok_or_else(|| {
                    HostError::InvalidArgument("tray.scroll requires id".to_owned())
                })?;
                let delta = extract_i64_at(&params, &["delta"], 1).unwrap_or(0) as i32;
                let orientation =
                    extract_str_at(&params, &["orientation"], 2).unwrap_or("vertical");
                self.try_block_on(self.hub.tray().scroll(id, delta, orientation))?
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": true }))
            }
            "open_dbusmenu" => {
                let id = extract_str(&params, &["id", "item_id"]).ok_or_else(|| {
                    HostError::InvalidArgument("tray.open_dbusmenu requires id".to_owned())
                })?;
                let menu = self
                    .try_block_on(self.hub.tray().open_dbusmenu(id))?
                    .map_err(service_err_to_host)?;
                serialize_json(&menu)
            }
            "click_menu_item" => {
                let id = extract_str_at(&params, &["id", "item_id"], 0).ok_or_else(|| {
                    HostError::InvalidArgument("tray.click_menu_item requires id".to_owned())
                })?;
                let menu_id = extract_i64_at(&params, &["menu_id"], 1).ok_or_else(|| {
                    HostError::InvalidArgument("tray.click_menu_item requires menu_id".to_owned())
                })? as i32;
                self.try_block_on(self.hub.tray().click_menu_item(id, menu_id))?
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": true }))
            }
            "context_menu_fallback" => {
                let id = extract_str_at(&params, &["id", "item_id"], 0).ok_or_else(|| {
                    HostError::InvalidArgument("tray.context_menu_fallback requires id".to_owned())
                })?;
                let x = extract_i64_at(&params, &["x"], 1).unwrap_or(0) as i32;
                let y = extract_i64_at(&params, &["y"], 2).unwrap_or(0) as i32;
                self.try_block_on(self.hub.tray().context_menu_fallback(id, x, y))?
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": true }))
            }
            other => Err(HostError::Unsupported(format!("service.tray.{other}"))),
        }
    }

    fn handle_media_call(&self, method: &str, params: Value) -> HostResult<Value> {
        let snap = self.hub.snapshot();
        match method {
            "snapshot" | "status" | "read" => snapshot_domain_to_json(&snap, ServiceDomain::Media),
            "players" => serialize_json(&snap.media.players),
            "active" => serialize_json(&snap.media.active),
            "select" => {
                let key =
                    extract_str(&params, &["key", "bus_name", "name", "id"]).ok_or_else(|| {
                        HostError::InvalidArgument("media.select requires player key".to_owned())
                    })?;
                let next = self
                    .hub
                    .media()
                    .select_player(key)
                    .map_err(service_err_to_host)?;
                self.hub.sync_service_snapshots();
                serialize_json(&next)
            }
            "play_pause" => {
                self.try_block_on(self.hub.media().play_pause())?
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": true }))
            }
            "play" => {
                self.try_block_on(self.hub.media().play())?
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": true }))
            }
            "pause" => {
                self.try_block_on(self.hub.media().pause())?
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": true }))
            }
            "next" => {
                self.try_block_on(self.hub.media().next())?
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": true }))
            }
            "previous" => {
                self.try_block_on(self.hub.media().previous())?
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": true }))
            }
            "seek" => {
                let offset_us = parse_media_seek_offset_json(&params)?;
                if self.offline_io_sandbox {
                    let active = self.hub.media().snapshot().active.ok_or_else(|| {
                        HostError::OperationFailed("no active MPRIS player".to_owned())
                    })?;
                    if !active.can_seek {
                        return Err(HostError::InvalidArgument(format!(
                            "active MPRIS player `{}` does not support seeking",
                            active.key
                        )));
                    }
                    let next_pos = kylver_services::media::apply_relative_seek_us(
                        active.position_us,
                        offset_us,
                        active.length_us,
                    );
                    let now_ms = now_unix_epoch_ms();
                    let next_i64 = i64::try_from(next_pos).unwrap_or(i64::MAX);
                    let _ =
                        self.hub
                            .media()
                            .apply_seeked_signal(&active.bus_name, next_i64, now_ms);
                    self.hub.sync_service_snapshots();
                    return Ok(json!({
                        "ok": true,
                        "offset_us": offset_us,
                        "position_us": next_pos,
                    }));
                }
                self.try_block_on_timeout(
                    FAST_BRIDGE_OP_TIMEOUT,
                    "media.seek",
                    self.hub.media().seek(offset_us),
                )?
                .map_err(service_err_to_host)?;
                self.hub.sync_service_snapshots();
                let pos = self
                    .hub
                    .media()
                    .snapshot()
                    .active
                    .and_then(|p| p.position_us);
                Ok(json!({
                    "ok": true,
                    "offset_us": offset_us,
                    "position_us": pos,
                }))
            }
            "set_position" => {
                let position_us = parse_media_position_json(&params)?;
                if self.offline_io_sandbox {
                    let active = self.hub.media().snapshot().active.ok_or_else(|| {
                        HostError::OperationFailed("no active MPRIS player".to_owned())
                    })?;
                    if !active.can_seek {
                        return Err(HostError::InvalidArgument(format!(
                            "active MPRIS player `{}` does not support seeking",
                            active.key
                        )));
                    }
                    let clamped =
                        kylver_services::media::clamp_position_us(position_us, active.length_us);
                    let now_ms = now_unix_epoch_ms();
                    let clamped_i64 = i64::try_from(clamped).unwrap_or(i64::MAX);
                    let _ =
                        self.hub
                            .media()
                            .apply_seeked_signal(&active.bus_name, clamped_i64, now_ms);
                    self.hub.sync_service_snapshots();
                    return Ok(json!({
                        "ok": true,
                        "position_us": clamped,
                    }));
                }
                self.try_block_on_timeout(
                    FAST_BRIDGE_OP_TIMEOUT,
                    "media.set_position",
                    self.hub.media().set_position(position_us),
                )?
                .map_err(service_err_to_host)?;
                self.hub.sync_service_snapshots();
                let pos = self
                    .hub
                    .media()
                    .snapshot()
                    .active
                    .and_then(|p| p.position_us);
                Ok(json!({
                    "ok": true,
                    "position_us": pos,
                }))
            }
            "refresh_position" => {
                let pos = self
                    .try_block_on_timeout(
                        FAST_BRIDGE_OP_TIMEOUT,
                        "media.refresh_position",
                        self.hub.media().refresh_position(),
                    )?
                    .map_err(service_err_to_host)?;
                self.hub.sync_service_snapshots();
                Ok(json!({
                    "ok": true,
                    "position_us": pos,
                }))
            }
            other => Err(HostError::Unsupported(format!("service.media.{other}"))),
        }
    }

    fn handle_network_call(&self, method: &str, params: Value) -> HostResult<Value> {
        let snap = self.hub.snapshot();
        match method {
            "snapshot" | "status" | "read" => {
                snapshot_domain_to_json(&snap, ServiceDomain::Network)
            }
            "wifi_list" => serialize_json(&snap.network.access_points),
            "vpn_list" => serialize_json(&snap.network.vpns),
            "vpn_connect" => {
                let target = extract_str(&params, &["uuid", "name", "id", "vpn"])
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        HostError::InvalidArgument(
                            "network.vpn_connect requires VPN uuid or name".to_owned(),
                        )
                    })?;
                let resolved =
                    kylver_services::network::resolve_vpn_connection(&snap.network.vpns, target)
                        .map_err(service_err_to_host)?;
                if self.offline_io_sandbox || !snap.network.available {
                    return Err(HostError::OperationFailed(
                        "NetworkManager system D-Bus not connected".to_owned(),
                    ));
                }
                let uuid = resolved.uuid.clone();
                let spawn_uuid = uuid.clone();
                let hub = self.hub.clone();
                self.hub.runtime_handle().spawn(async move {
                    if let Err(err) = hub.network().vpn_connect(&spawn_uuid).await {
                        tracing::warn!(
                            uuid = %spawn_uuid,
                            error = %err,
                            "async network.vpn_connect failed"
                        );
                    }
                    hub.sync_service_snapshots();
                });
                Ok(json!({ "ok": true, "uuid": uuid, "pending": true }))
            }
            "vpn_disconnect" => {
                let target = extract_str(&params, &["uuid", "name", "id", "vpn"])
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        HostError::InvalidArgument(
                            "network.vpn_disconnect requires VPN uuid or name".to_owned(),
                        )
                    })?;
                let resolved =
                    kylver_services::network::resolve_vpn_connection(&snap.network.vpns, target)
                        .map_err(service_err_to_host)?;
                let disconnectable = resolved.active
                    || resolved.active_path.is_some()
                    || resolved.state
                        == kylver_services::network::NM_ACTIVE_CONNECTION_STATE_ACTIVATING
                    || resolved.state
                        == kylver_services::network::NM_ACTIVE_CONNECTION_STATE_DEACTIVATING;
                if !disconnectable {
                    return Err(HostError::InvalidArgument(format!(
                        "VPN connection `{}` is not active",
                        resolved.name
                    )));
                }
                if self.offline_io_sandbox || !snap.network.available {
                    return Err(HostError::OperationFailed(
                        "NetworkManager system D-Bus not connected".to_owned(),
                    ));
                }
                let uuid = resolved.uuid.clone();
                let spawn_uuid = uuid.clone();
                let hub = self.hub.clone();
                self.hub.runtime_handle().spawn(async move {
                    if let Err(err) = hub.network().vpn_disconnect(&spawn_uuid).await {
                        tracing::warn!(
                            uuid = %spawn_uuid,
                            error = %err,
                            "async network.vpn_disconnect failed"
                        );
                    }
                    hub.sync_service_snapshots();
                });
                Ok(json!({ "ok": true, "uuid": uuid, "pending": true }))
            }
            "stats" => {
                let iface = extract_str(&params, &["iface", "interface"]);
                let stats = self
                    .hub
                    .network()
                    .sample_stats(iface)
                    .map_err(service_err_to_host)?;
                serialize_json(&stats)
            }
            "scan" => {
                self.try_block_on(self.hub.network().request_scan())?
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": true }))
            }
            "set_radio" => {
                let enabled = extract_bool(&params, &["enabled", "value"]).ok_or_else(|| {
                    HostError::InvalidArgument("network.set_radio requires enabled bool".to_owned())
                })?;
                self.try_block_on(self.hub.network().set_wireless_enabled(enabled))?
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": true, "enabled": enabled }))
            }
            "connect" => {
                let ssid = extract_str_at(&params, &["ssid"], 0).ok_or_else(|| {
                    HostError::InvalidArgument("network.connect requires ssid".to_owned())
                })?;
                let password = extract_str_at(&params, &["password"], 1);
                self.try_block_on(self.hub.network().wifi_connect(ssid, password))?
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": true }))
            }
            "disconnect" => {
                let iface = extract_str(&params, &["iface", "interface"]);
                self.try_block_on(self.hub.network().disconnect(iface))?
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": true }))
            }
            "forget" => {
                let ssid = extract_str(&params, &["ssid"]).ok_or_else(|| {
                    HostError::InvalidArgument("network.forget requires ssid".to_owned())
                })?;
                let out = self
                    .try_block_on(self.hub.network().wifi_forget(ssid))?
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": true, "output": out }))
            }
            other => Err(HostError::Unsupported(format!("service.network.{other}"))),
        }
    }

    fn handle_power_call(&self, method: &str, params: Value) -> HostResult<Value> {
        let snap = self.hub.snapshot();
        match method {
            "snapshot" | "status" | "read" | "state" => {
                snapshot_domain_to_json(&snap, ServiceDomain::Power)
            }
            "capabilities" => serialize_json(&self.hub.power().capabilities()),
            "set_charge_limit" => {
                let (enabled, percent) = parse_power_charge_limit_params(&params)?;
                let power = self.hub.power().clone();
                let updated = self
                    .try_block_on_timeout(
                        FAST_BRIDGE_OP_TIMEOUT,
                        "power.set_charge_limit",
                        self.hub
                            .spawn_blocking(move || power.set_charge_limit(enabled, percent)),
                    )?
                    .map_err(|err| {
                        HostError::OperationFailed(format!("power charge limit task failed: {err}"))
                    })?
                    .map_err(service_err_to_host)?;
                self.hub.sync_service_snapshots();
                Ok(charge_limit_response_json(&updated))
            }
            "top_up_once" => {
                let power = self.hub.power().clone();
                let updated = self
                    .try_block_on_timeout(
                        FAST_BRIDGE_OP_TIMEOUT,
                        "power.top_up_once",
                        self.hub.spawn_blocking(move || power.top_up_once()),
                    )?
                    .map_err(|err| {
                        HostError::OperationFailed(format!("power top_up_once task failed: {err}"))
                    })?
                    .map_err(service_err_to_host)?;
                self.hub.sync_service_snapshots();
                Ok(charge_limit_response_json(&updated))
            }
            "cancel_top_up" => {
                let power = self.hub.power().clone();
                let updated = self
                    .try_block_on_timeout(
                        FAST_BRIDGE_OP_TIMEOUT,
                        "power.cancel_top_up",
                        self.hub.spawn_blocking(move || power.cancel_top_up()),
                    )?
                    .map_err(|err| {
                        HostError::OperationFailed(format!(
                            "power cancel_top_up task failed: {err}"
                        ))
                    })?
                    .map_err(service_err_to_host)?;
                self.hub.sync_service_snapshots();
                Ok(charge_limit_response_json(&updated))
            }
            "session_action" => {
                let raw_action = extract_str_at(&params, &["action", "kind", "name"], 0)
                    .ok_or_else(|| {
                        HostError::InvalidArgument(
                            "power.session_action requires action string".to_owned(),
                        )
                    })?;
                let action = SessionPowerAction::parse(raw_action).ok_or_else(|| {
                    HostError::InvalidArgument(format!(
                        "power.session_action unsupported action `{raw_action}` (expected lock, logout, suspend, reboot, or shutdown)"
                    ))
                })?;
                let raw_skip = match &params {
                    Value::Object(map) => map.get("skip_confirm"),
                    Value::Array(arr) => arr.get(1),
                    _ => None,
                };
                let skip_confirm = match raw_skip {
                    None | Some(Value::Null) => false,
                    Some(Value::Bool(b)) => *b,
                    Some(other) => {
                        return Err(HostError::InvalidArgument(format!(
                            "power.session_action expects optional boolean `skip_confirm`, got {other}"
                        )));
                    }
                };
                if skip_confirm {
                    self.dispatcher
                        .dispatch(ShellAction::ExecuteSessionAction(action));
                } else {
                    self.dispatcher.dispatch(ShellAction::RequestSessionAction {
                        action,
                        skip_confirm: false,
                    });
                }
                Ok(json!({
                    "ok": true,
                    "action": action.as_str(),
                    "skip_confirm": skip_confirm,
                }))
            }
            "profiles" => serialize_json(&snap.power.power_profiles.profiles),
            "active_profile" => Ok(json!(snap.power.power_profiles.active_profile)),
            "set_profile" => {
                let profile = extract_str(&params, &["profile", "name"]).ok_or_else(|| {
                    HostError::InvalidArgument("power.set_profile requires profile name".to_owned())
                })?;
                self.try_block_on(self.hub.power().set_power_profile(profile))?
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": true, "profile": profile }))
            }
            other => Err(HostError::Unsupported(format!("service.power.{other}"))),
        }
    }

    fn handle_pipewire_call(&self, method: &str, params: Value) -> HostResult<Value> {
        let snap = self.hub.snapshot();
        match method {
            "snapshot" | "status" | "read" | "state" | "audio_status" => {
                snapshot_domain_to_json(&snap, ServiceDomain::PipeWire)
            }
            "nodes" => serialize_json(&snap.pipewire.nodes),
            "sinks" => serialize_json(&snap.pipewire.sinks),
            "sources" => serialize_json(&snap.pipewire.sources),
            "streams" => serialize_json(&snap.pipewire.streams),
            "peak_level" => serialize_json(&snap.pipewire.mic_peak),
            "set_default_sink" => {
                let id = extract_u64(&params, &["id", "node_id"])
                    .and_then(|v| u32::try_from(v).ok())
                    .ok_or_else(|| {
                        HostError::InvalidArgument(
                            "pipewire.set_default_sink requires id".to_owned(),
                        )
                    })?;
                if self.offline_io_sandbox {
                    let mut next = self.hub.pipewire().snapshot();
                    next.default_sink_id = Some(id);
                    for sink in &mut next.sinks {
                        sink.is_default = sink.id == id;
                    }
                    self.hub.pipewire().set_snapshot(next.clone());
                    self.hub.sync_service_snapshots();
                    return serialize_json(&next);
                }
                let next = self
                    .try_block_on(self.hub.pipewire().set_default_sink(id))?
                    .map_err(service_err_to_host)?;
                self.hub.sync_service_snapshots();
                serialize_json(&next)
            }
            "set_default_source" => {
                let id = extract_u64(&params, &["id", "node_id"])
                    .and_then(|v| u32::try_from(v).ok())
                    .ok_or_else(|| {
                        HostError::InvalidArgument(
                            "pipewire.set_default_source requires id".to_owned(),
                        )
                    })?;
                if self.offline_io_sandbox {
                    let mut next = self.hub.pipewire().snapshot();
                    next.default_source_id = Some(id);
                    for src in &mut next.sources {
                        src.is_default = src.id == id;
                    }
                    self.hub.pipewire().set_snapshot(next.clone());
                    self.hub.sync_service_snapshots();
                    return serialize_json(&next);
                }
                let next = self
                    .try_block_on(self.hub.pipewire().set_default_source(id))?
                    .map_err(service_err_to_host)?;
                self.hub.sync_service_snapshots();
                serialize_json(&next)
            }
            "set_volume" => {
                let (id, volume) = if let Some(arr) = params.as_array() {
                    if arr.len() >= 2 {
                        let id = extract_u64_at(&params, &["id", "node_id"], 0)
                            .and_then(|v| u32::try_from(v).ok())
                            .or_else(|| snap.pipewire.default_sink().map(|d| d.id))
                            .ok_or_else(|| {
                                HostError::InvalidArgument(
                                    "pipewire.set_volume requires node id".to_owned(),
                                )
                            })?;
                        let volume =
                            extract_f64_at(&params, &["volume", "value"], 1).ok_or_else(|| {
                                HostError::InvalidArgument(
                                    "pipewire.set_volume requires volume".to_owned(),
                                )
                            })?;
                        (id, volume)
                    } else {
                        let id = snap.pipewire.default_sink().map(|d| d.id).ok_or_else(|| {
                            HostError::InvalidArgument(
                                "pipewire.set_volume requires node id".to_owned(),
                            )
                        })?;
                        let volume =
                            extract_f64_at(&params, &["volume", "value"], 0).ok_or_else(|| {
                                HostError::InvalidArgument(
                                    "pipewire.set_volume requires volume".to_owned(),
                                )
                            })?;
                        (id, volume)
                    }
                } else if params.is_number() {
                    let id = snap.pipewire.default_sink().map(|d| d.id).ok_or_else(|| {
                        HostError::InvalidArgument(
                            "pipewire.set_volume requires node id".to_owned(),
                        )
                    })?;
                    let volume = params.as_f64().ok_or_else(|| {
                        HostError::InvalidArgument("pipewire.set_volume requires volume".to_owned())
                    })?;
                    (id, volume)
                } else {
                    let id = extract_u64(&params, &["id", "node_id"])
                        .and_then(|v| u32::try_from(v).ok())
                        .or_else(|| snap.pipewire.default_sink().map(|d| d.id))
                        .ok_or_else(|| {
                            HostError::InvalidArgument(
                                "pipewire.set_volume requires node id".to_owned(),
                            )
                        })?;
                    let volume = extract_f64(&params, &["volume", "value"]).ok_or_else(|| {
                        HostError::InvalidArgument("pipewire.set_volume requires volume".to_owned())
                    })?;
                    (id, volume)
                };
                if self.offline_io_sandbox {
                    let next = apply_offline_pipewire_volume(&self.hub, id, volume);
                    return serialize_json(&next);
                }
                if self.hub.pipewire().is_live() {
                    let next = self.hub.pipewire().set_volume_optimistic(
                        &self.hub.runtime_handle(),
                        id,
                        volume,
                    );
                    self.hub.sync_service_snapshots();
                    return serialize_json(&next);
                }
                let next = self
                    .try_block_on(self.hub.pipewire().set_volume(id, volume))?
                    .map_err(service_err_to_host)?;
                self.hub.sync_service_snapshots();
                serialize_json(&next)
            }
            "set_muted" => {
                let (id, muted) = if let Some(arr) = params.as_array()
                    && arr.len() >= 2
                {
                    let id = extract_u64_at(&params, &["id", "node_id"], 0)
                        .and_then(|v| u32::try_from(v).ok())
                        .or_else(|| snap.pipewire.default_sink().map(|d| d.id))
                        .ok_or_else(|| {
                            HostError::InvalidArgument(
                                "pipewire.set_muted requires node id".to_owned(),
                            )
                        })?;
                    let muted =
                        extract_bool_at(&params, &["muted", "value"], 1).ok_or_else(|| {
                            HostError::InvalidArgument(
                                "pipewire.set_muted requires muted bool".to_owned(),
                            )
                        })?;
                    (id, muted)
                } else if let Some(muted) = params.as_bool() {
                    let id = snap.pipewire.default_sink().map(|d| d.id).ok_or_else(|| {
                        HostError::InvalidArgument("pipewire.set_muted requires node id".to_owned())
                    })?;
                    (id, muted)
                } else {
                    let id = extract_u64(&params, &["id", "node_id"])
                        .and_then(|v| u32::try_from(v).ok())
                        .or_else(|| snap.pipewire.default_sink().map(|d| d.id))
                        .ok_or_else(|| {
                            HostError::InvalidArgument(
                                "pipewire.set_muted requires node id".to_owned(),
                            )
                        })?;
                    let muted = extract_bool(&params, &["muted", "value"]).ok_or_else(|| {
                        HostError::InvalidArgument(
                            "pipewire.set_muted requires muted bool".to_owned(),
                        )
                    })?;
                    (id, muted)
                };
                if self.offline_io_sandbox {
                    let next = apply_offline_pipewire_muted(&self.hub, id, Some(muted));
                    return serialize_json(&next);
                }
                let next = self
                    .try_block_on(self.hub.pipewire().set_muted(id, muted))?
                    .map_err(service_err_to_host)?;
                self.hub.sync_service_snapshots();
                serialize_json(&next)
            }
            "toggle_mute" => {
                let id = extract_u64(&params, &["id", "node_id"])
                    .and_then(|v| u32::try_from(v).ok())
                    .or_else(|| snap.pipewire.default_sink().map(|d| d.id))
                    .ok_or_else(|| {
                        HostError::InvalidArgument(
                            "pipewire.toggle_mute requires node id".to_owned(),
                        )
                    })?;
                if self.offline_io_sandbox {
                    let next = apply_offline_pipewire_muted(&self.hub, id, None);
                    return serialize_json(&next);
                }
                let next = self
                    .try_block_on(self.hub.pipewire().toggle_mute(id))?
                    .map_err(service_err_to_host)?;
                self.hub.sync_service_snapshots();
                serialize_json(&next)
            }
            "set_stream_volume" => {
                let id = extract_u64_at(&params, &["id", "stream_id", "node_id"], 0)
                    .and_then(|v| u32::try_from(v).ok())
                    .ok_or_else(|| {
                        HostError::InvalidArgument(
                            "pipewire.set_stream_volume requires stream id".to_owned(),
                        )
                    })?;
                let volume = extract_f64_at(&params, &["volume", "value"], 1).ok_or_else(|| {
                    HostError::InvalidArgument(
                        "pipewire.set_stream_volume requires volume".to_owned(),
                    )
                })?;
                if self.offline_io_sandbox {
                    let next = apply_offline_pipewire_volume(&self.hub, id, volume);
                    return serialize_json(&next);
                }
                if self.hub.pipewire().is_live() {
                    let next = self.hub.pipewire().set_volume_optimistic(
                        &self.hub.runtime_handle(),
                        id,
                        volume,
                    );
                    self.hub.sync_service_snapshots();
                    return serialize_json(&next);
                }
                let next = self
                    .try_block_on(self.hub.pipewire().set_stream_volume(id, volume))?
                    .map_err(service_err_to_host)?;
                self.hub.sync_service_snapshots();
                serialize_json(&next)
            }
            "set_stream_muted" => {
                let id = extract_u64_at(&params, &["id", "stream_id", "node_id"], 0)
                    .and_then(|v| u32::try_from(v).ok())
                    .ok_or_else(|| {
                        HostError::InvalidArgument(
                            "pipewire.set_stream_muted requires stream id".to_owned(),
                        )
                    })?;
                let muted = extract_bool_at(&params, &["muted", "value"], 1).ok_or_else(|| {
                    HostError::InvalidArgument(
                        "pipewire.set_stream_muted requires muted bool".to_owned(),
                    )
                })?;
                if self.offline_io_sandbox {
                    let next = apply_offline_pipewire_muted(&self.hub, id, Some(muted));
                    return serialize_json(&next);
                }
                let next = self
                    .try_block_on(self.hub.pipewire().set_stream_muted(id, muted))?
                    .map_err(service_err_to_host)?;
                self.hub.sync_service_snapshots();
                serialize_json(&next)
            }
            other => Err(HostError::Unsupported(format!("service.pipewire.{other}"))),
        }
    }

    fn handle_idle_call(&self, method: &str, params: Value) -> HostResult<Value> {
        match method {
            "snapshot" | "status" | "read" | "monitor_status" => self.live_idle_status_json(),
            "is_inhibited" => {
                let inhibited = self.hub.idle().snapshot().is_inhibited()
                    || self.hub.idle().monitor_status().is_inhibited();
                Ok(json!(inhibited))
            }
            "set_inhibited" | "set_stay_awake" | "set_enabled" => {
                let enabled = extract_bool(&params, &["inhibited", "enabled", "value"])
                    .ok_or_else(|| {
                        HostError::InvalidArgument("idle.set_inhibited requires boolean".to_owned())
                    })?;
                let _ = self
                    .try_block_on(self.hub.idle().set_inhibited(enabled))?
                    .map_err(service_err_to_host)?;
                self.hub.sync_service_snapshots();
                self.live_idle_status_json()
            }
            "toggle" | "toggle_stay_awake" | "toggle_enabled" => {
                let _ = self
                    .try_block_on(self.hub.idle().toggle())?
                    .map_err(service_err_to_host)?;
                self.hub.sync_service_snapshots();
                self.live_idle_status_json()
            }
            other => Err(HostError::Unsupported(format!("service.idle.{other}"))),
        }
    }

    fn handle_lock_call(&self, method: &str) -> HostResult<Value> {
        match method {
            "status" | "snapshot" | "read" => {
                let status = self.effective_lock_status();
                Ok(json!({
                    "locked": status.locked,
                    "secure": status.secure,
                    "dpms_on": status.dpms_on,
                }))
            }
            "is_locked" => Ok(json!(self.effective_lock_status().locked)),
            "lock" => {
                self.dispatcher.dispatch(ShellAction::RequestLock);
                Ok(json!(true))
            }
            other => Err(HostError::Unsupported(format!("lock.{other}"))),
        }
    }

    fn handle_fcitx5_call(&self, method: &str, params: Value) -> HostResult<Value> {
        let snap = self.hub.snapshot();
        match method {
            "snapshot" | "status" | "read" | "state" => {
                snapshot_domain_to_json(&snap, ServiceDomain::Fcitx5)
            }
            "cycle" => {
                let next = self
                    .try_block_on_timeout(
                        FAST_BRIDGE_OP_TIMEOUT,
                        "fcitx5.cycle",
                        self.hub.fcitx5().next_input_method(),
                    )?
                    .map_err(service_err_to_host)?;
                self.hub.sync_service_snapshots();
                serialize_json(&next)
            }
            "toggle" => {
                let next = self
                    .try_block_on_timeout(
                        FAST_BRIDGE_OP_TIMEOUT,
                        "fcitx5.toggle",
                        self.hub.fcitx5().toggle(),
                    )?
                    .map_err(service_err_to_host)?;
                self.hub.sync_service_snapshots();
                serialize_json(&next)
            }
            "set_current_im" | "set_im" => {
                let im_name = extract_str(&params, &["im_name", "im", "name"])
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        HostError::InvalidArgument(
                            "fcitx5.set_current_im requires non-empty input method name".to_owned(),
                        )
                    })?;
                let next = self
                    .try_block_on_timeout(
                        FAST_BRIDGE_OP_TIMEOUT,
                        "fcitx5.set_current_im",
                        self.hub.fcitx5().set_current_im(im_name),
                    )?
                    .map_err(service_err_to_host)?;
                self.hub.sync_service_snapshots();
                serialize_json(&next)
            }
            other => Err(HostError::Unsupported(format!("service.fcitx5.{other}"))),
        }
    }

    fn handle_bluetooth_call(&self, method: &str, params: Value) -> HostResult<Value> {
        let snap = self.hub.snapshot();
        match method {
            "snapshot" | "status" | "read" => {
                snapshot_domain_to_json(&snap, ServiceDomain::Bluetooth)
            }
            "set_powered" => {
                let powered =
                    extract_bool(&params, &["powered", "enabled", "value"]).ok_or_else(|| {
                        HostError::InvalidArgument(
                            "bluetooth.set_powered requires powered bool".to_owned(),
                        )
                    })?;
                self.try_block_on(self.hub.bluetooth().set_powered(powered))?
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": true, "powered": powered }))
            }
            "set_discovery" => {
                let discovering = extract_bool(&params, &["discovering", "enabled", "value"])
                    .ok_or_else(|| {
                        HostError::InvalidArgument(
                            "bluetooth.set_discovery requires discovering bool".to_owned(),
                        )
                    })?;
                self.try_block_on(self.hub.bluetooth().set_discovery(discovering))?
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": true, "discovering": discovering }))
            }
            "connect" => {
                let address = extract_str(&params, &["address", "mac"]).ok_or_else(|| {
                    HostError::InvalidArgument("bluetooth.connect requires address".to_owned())
                })?;
                self.try_block_on(self.hub.bluetooth().connect(address))?
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": true }))
            }
            "disconnect" => {
                let address = extract_str(&params, &["address", "mac"]).ok_or_else(|| {
                    HostError::InvalidArgument("bluetooth.disconnect requires address".to_owned())
                })?;
                self.try_block_on(self.hub.bluetooth().disconnect(address))?
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": true }))
            }
            "pair" => {
                let address = extract_str(&params, &["address", "mac"]).ok_or_else(|| {
                    HostError::InvalidArgument("bluetooth.pair requires address".to_owned())
                })?;
                self.try_block_on(self.hub.bluetooth().pair(address))?
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": true }))
            }
            "remove" => {
                let address = extract_str(&params, &["address", "mac"]).ok_or_else(|| {
                    HostError::InvalidArgument("bluetooth.remove requires address".to_owned())
                })?;
                self.try_block_on(self.hub.bluetooth().remove(address))?
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": true }))
            }
            "set_trusted" => {
                let address = extract_str_at(&params, &["address", "mac"], 0).ok_or_else(|| {
                    HostError::InvalidArgument("bluetooth.set_trusted requires address".to_owned())
                })?;
                let trusted =
                    extract_bool_at(&params, &["trusted", "value"], 1).ok_or_else(|| {
                        HostError::InvalidArgument(
                            "bluetooth.set_trusted requires trusted bool".to_owned(),
                        )
                    })?;
                self.try_block_on(self.hub.bluetooth().set_trusted(address, trusted))?
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": true }))
            }
            other => Err(HostError::Unsupported(format!("service.bluetooth.{other}"))),
        }
    }

    fn handle_clipboard_call(&self, method: &str, params: Value) -> HostResult<Value> {
        match method {
            "snapshot" | "status" | "read" => {
                let snap = self.hub.snapshot();
                snapshot_domain_to_json(&snap, ServiceDomain::Clipboard)
            }
            "list" => serialize_json(&self.hub.clipboard().list()),
            "copy" => {
                if let Some(id) = extract_str(&params, &["id", "entry_id"]) {
                    if self.offline_io_sandbox {
                        let exists = self.hub.clipboard().list().iter().any(|e| e.id == id);
                        return Ok(json!({ "ok": exists, "id": id }));
                    }
                    self.hub
                        .clipboard()
                        .copy_entry(id)
                        .map_err(service_err_to_host)?;
                    Ok(json!({ "ok": true, "id": id }))
                } else if let Some(text) = extract_str(&params, &["text", "content"]) {
                    self.copy_clipboard_text(text)?;
                    Ok(json!({ "ok": true }))
                } else {
                    Err(HostError::InvalidArgument(
                        "clipboard.copy requires `id` or `text`".to_owned(),
                    ))
                }
            }
            "delete" => {
                let id = extract_str(&params, &["id", "entry_id"]).ok_or_else(|| {
                    HostError::InvalidArgument("clipboard.delete requires id".to_owned())
                })?;
                let removed = self
                    .hub
                    .clipboard()
                    .delete_entry(id)
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": removed, "deleted": removed }))
            }
            "pin" => {
                let id = extract_str(&params, &["id", "entry_id"])
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        HostError::InvalidArgument("clipboard.pin requires id".to_owned())
                    })?;
                let changed = self
                    .hub
                    .clipboard()
                    .set_pinned(id, true)
                    .map_err(service_err_to_host)?;
                Ok(json!({
                    "ok": true,
                    "id": id,
                    "pinned": true,
                    "changed": changed,
                }))
            }
            "unpin" => {
                let id = extract_str(&params, &["id", "entry_id"])
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        HostError::InvalidArgument("clipboard.unpin requires id".to_owned())
                    })?;
                let changed = self
                    .hub
                    .clipboard()
                    .set_pinned(id, false)
                    .map_err(service_err_to_host)?;
                Ok(json!({
                    "ok": true,
                    "id": id,
                    "pinned": false,
                    "changed": changed,
                }))
            }
            "toggle_pin" => {
                let id = extract_str(&params, &["id", "entry_id"])
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        HostError::InvalidArgument("clipboard.toggle_pin requires id".to_owned())
                    })?;
                let pinned = self
                    .hub
                    .clipboard()
                    .toggle_pin(id)
                    .map_err(service_err_to_host)?;
                Ok(json!({
                    "ok": true,
                    "id": id,
                    "pinned": pinned,
                }))
            }
            "clear" => {
                let include_pinned = parse_clipboard_clear_include_pinned_json(&params)?;
                self.hub
                    .clipboard()
                    .clear_with_options(include_pinned)
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": true, "include_pinned": include_pinned }))
            }
            other => Err(HostError::Unsupported(format!("service.clipboard.{other}"))),
        }
    }

    fn handle_notifications_call(
        &self,
        ext_id: &str,
        method: &str,
        params: Value,
    ) -> HostResult<Value> {
        match method {
            "snapshot" | "read" => {
                let snap = self.hub.snapshot();
                snapshot_domain_to_json(&snap, ServiceDomain::Notifications)
            }
            "status" => self.notifications_status(ext_id),
            "list_active" => self.notifications_list_active(ext_id),
            "list_history" => {
                let limit = extract_u64(&params, &["limit"]).map(|v| v as usize);
                self.notifications_list_history(ext_id, limit)
            }
            "is_dnd" => Ok(json!(self.notifications_is_dnd(ext_id)?)),
            "set_dnd" => {
                let enabled =
                    extract_bool(&params, &["enabled", "dnd", "value"]).ok_or_else(|| {
                        HostError::InvalidArgument(
                            "notifications.set_dnd requires boolean".to_owned(),
                        )
                    })?;
                Ok(json!(self.notifications_set_dnd(ext_id, enabled)?))
            }
            "toggle_dnd" => Ok(json!(self.notifications_toggle_dnd(ext_id)?)),
            "dismiss" => {
                let id = extract_u64(&params, &["id"]).and_then(|v| u32::try_from(v).ok());
                Ok(json!(self.notifications_dismiss(ext_id, id)?))
            }
            "dismiss_all" => Ok(json!(self.notifications_dismiss_all(ext_id)?)),
            "invoke" => {
                let id = extract_u64(&params, &["id"]).and_then(|v| u32::try_from(v).ok());
                Ok(json!(self.notifications_invoke(ext_id, id)?))
            }
            "invoke_action" => {
                let id = extract_u64_at(&params, &["id"], 0)
                    .and_then(|v| u32::try_from(v).ok())
                    .ok_or_else(|| {
                        HostError::InvalidArgument(
                            "notifications.invoke_action requires id".to_owned(),
                        )
                    })?;
                let key = extract_str_at(&params, &["key", "action", "action_key"], 1).ok_or_else(
                    || {
                        HostError::InvalidArgument(
                            "notifications.invoke_action requires action key".to_owned(),
                        )
                    },
                )?;
                Ok(json!(self.notifications_invoke_action(ext_id, id, key)?))
            }
            "mark_all_read" => {
                self.notifications_mark_all_read(ext_id)?;
                Ok(json!({ "ok": true }))
            }
            "remove_history" => {
                let id = extract_u64(&params, &["id"])
                    .and_then(|v| u32::try_from(v).ok())
                    .ok_or_else(|| {
                        HostError::InvalidArgument(
                            "notifications.remove_history requires id".to_owned(),
                        )
                    })?;
                Ok(json!(self.notifications_remove_history(ext_id, id)?))
            }
            "clear_history" => {
                self.notifications_clear_history(ext_id)?;
                Ok(json!({ "ok": true }))
            }
            "set_app_muted" => {
                let app_name =
                    extract_str_at(&params, &["app_name", "app"], 0).ok_or_else(|| {
                        HostError::InvalidArgument(
                            "notifications.set_app_muted requires app_name".to_owned(),
                        )
                    })?;
                let muted = extract_bool_at(&params, &["muted", "value"], 1).ok_or_else(|| {
                    HostError::InvalidArgument(
                        "notifications.set_app_muted requires muted".to_owned(),
                    )
                })?;
                self.notifications_set_app_muted(ext_id, app_name, muted)?;
                Ok(json!({ "ok": true }))
            }
            "send_test" => Ok(json!(self.notifications_send_test(ext_id)?)),
            other => Err(HostError::Unsupported(format!(
                "service.notifications.{other}"
            ))),
        }
    }

    fn handle_capture_call(&self, method: &str, params: Value) -> HostResult<Value> {
        match method {
            "status" => {
                let snap = self.hub.snapshot();
                serialize_json(&snap.capture)
            }
            "recent" => {
                let snap = self.hub.snapshot();
                serialize_json(&snap.capture.recent)
            }
            "open_overlay" => {
                let mode = extract_str(&params, &["mode"]).map(str::to_owned);
                self.dispatcher
                    .dispatch(ShellAction::OpenCaptureOverlay(mode));
                Ok(json!({ "ok": true }))
            }
            "close_overlay" => {
                self.dispatcher.dispatch(ShellAction::CloseCaptureOverlay);
                Ok(json!({ "ok": true }))
            }
            "screenshot" => {
                let target = parse_capture_target_json(&params);
                let include_cursor =
                    extract_bool(&params, &["include_cursor", "cursor"]).unwrap_or(false);
                let copy_to_clipboard =
                    extract_bool(&params, &["copy_to_clipboard", "clipboard"]).unwrap_or(true);
                let save_path = extract_str(&params, &["save_path", "path"]).map(str::to_owned);
                let action = CaptureAction::Screenshot {
                    target,
                    include_cursor,
                    copy_to_clipboard,
                    save_path,
                };
                let args_json = serde_json::to_string(&action)
                    .map_err(|err| HostError::OperationFailed(err.to_string()))?;
                self.dispatcher.dispatch(ShellAction::CaptureRequest {
                    action: "screenshot".to_owned(),
                    args_json,
                });
                Ok(json!({ "ok": true }))
            }
            "record_start" => {
                let target = parse_capture_target_json(&params);
                let include_cursor =
                    extract_bool(&params, &["include_cursor", "cursor"]).unwrap_or(true);
                let audio = parse_capture_audio_json(&params);
                let fps = extract_u64(&params, &["fps"])
                    .and_then(|v| u32::try_from(v).ok())
                    .unwrap_or(60);
                let save_path = extract_str(&params, &["save_path", "path"]).map(str::to_owned);
                let action = CaptureAction::RecordStart {
                    target,
                    include_cursor,
                    audio,
                    fps,
                    save_path,
                };
                let args_json = serde_json::to_string(&action)
                    .map_err(|err| HostError::OperationFailed(err.to_string()))?;
                self.dispatcher.dispatch(ShellAction::CaptureRequest {
                    action: "record-start".to_owned(),
                    args_json,
                });
                Ok(json!({ "ok": true }))
            }
            "record_stop" => {
                let args_json = serde_json::to_string(&CaptureAction::RecordStop)
                    .map_err(|err| HostError::OperationFailed(err.to_string()))?;
                self.dispatcher.dispatch(ShellAction::CaptureRequest {
                    action: "record-stop".to_owned(),
                    args_json,
                });
                Ok(json!({ "ok": true }))
            }
            "record_toggle" => {
                let target = parse_capture_target_json(&params);
                let include_cursor =
                    extract_bool(&params, &["include_cursor", "cursor"]).unwrap_or(true);
                let audio = parse_capture_audio_json(&params);
                let fps = extract_u64(&params, &["fps"])
                    .and_then(|v| u32::try_from(v).ok())
                    .unwrap_or(60);
                let action = CaptureAction::RecordToggle {
                    target,
                    include_cursor,
                    audio,
                    fps,
                };
                let args_json = serde_json::to_string(&action)
                    .map_err(|err| HostError::OperationFailed(err.to_string()))?;
                self.dispatcher.dispatch(ShellAction::CaptureRequest {
                    action: "record-toggle".to_owned(),
                    args_json,
                });
                Ok(json!({ "ok": true }))
            }
            "open_path" => {
                let path = extract_str(&params, &["path"]).ok_or_else(|| {
                    HostError::InvalidArgument("capture.open_path requires path".to_owned())
                })?;
                self.dispatcher
                    .dispatch(ShellAction::OpenFile(path.to_owned()));
                Ok(json!({ "ok": true }))
            }
            "open_folder" => {
                let folder = extract_str(&params, &["path"])
                    .and_then(|p| {
                        Path::new(p)
                            .parent()
                            .map(|dir| dir.to_string_lossy().into_owned())
                    })
                    .unwrap_or_else(|| {
                        let home = &self.xdg.home;
                        if home.is_empty() {
                            "/tmp".to_owned()
                        } else {
                            format!("{home}/Pictures/Screenshots")
                        }
                    });
                self.dispatcher.dispatch(ShellAction::OpenFile(folder));
                Ok(json!({ "ok": true }))
            }
            other => Err(HostError::Unsupported(format!("service.capture.{other}"))),
        }
    }

    fn handle_polkit_call(&self, method: &str, mut params: Value) -> HostResult<Value> {
        match method {
            "snapshot" | "state" | "status" => serialize_json(&self.hub.polkit().snapshot()),
            "active" => serialize_json(&self.hub.polkit().snapshot().active),
            "queue" => serialize_json(&self.hub.polkit().snapshot().queue),
            "select_identity" => {
                let (cookie, username) = match &params {
                    Value::String(u) => {
                        let cookie = self
                            .hub
                            .polkit()
                            .snapshot()
                            .active
                            .map(|p| p.cookie)
                            .ok_or_else(|| {
                                HostError::InvalidArgument(
                                    "polkit.select_identity requires active prompt or cookie"
                                        .to_owned(),
                                )
                            })?;
                        (cookie, u.as_str())
                    }
                    Value::Array(arr) if arr.len() == 1 => {
                        let username = arr[0].as_str().ok_or_else(|| {
                            HostError::InvalidArgument(
                                "polkit.select_identity requires username".to_owned(),
                            )
                        })?;
                        let cookie = self
                            .hub
                            .polkit()
                            .snapshot()
                            .active
                            .map(|p| p.cookie)
                            .ok_or_else(|| {
                                HostError::InvalidArgument(
                                    "polkit.select_identity requires active prompt or cookie"
                                        .to_owned(),
                                )
                            })?;
                        (cookie, username)
                    }
                    _ => {
                        let cookie = extract_str_at(&params, &["cookie"], 0)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                            .or_else(|| self.hub.polkit().snapshot().active.map(|p| p.cookie))
                            .ok_or_else(|| {
                                HostError::InvalidArgument(
                                    "polkit.select_identity requires cookie".to_owned(),
                                )
                            })?;
                        let username = extract_str_at(&params, &["username", "user"], 1)
                            .ok_or_else(|| {
                                HostError::InvalidArgument(
                                    "polkit.select_identity requires username".to_owned(),
                                )
                            })?;
                        (cookie, username)
                    }
                };
                Ok(Value::Bool(
                    self.hub.polkit().select_identity(&cookie, username),
                ))
            }
            "submit" | "respond" => {
                let extracted = self.extract_polkit_submit_args(&mut params);
                zeroize_json_value(&mut params);
                let (cookie, username, mut password) = extracted?;
                let res = self.try_block_on(self.hub.polkit().submit(
                    &cookie,
                    &username,
                    std::mem::take(&mut password),
                ));
                password.zeroize();
                let outcome = res?.map_err(service_err_to_host)?;
                Ok(match outcome {
                    SubmitOutcome::Succeeded => json!({
                        "ok": true,
                        "outcome": "succeeded",
                    }),
                    SubmitOutcome::Failed(msg) => json!({
                        "ok": false,
                        "outcome": "failed",
                        "error": msg,
                    }),
                    SubmitOutcome::Cancelled => json!({
                        "ok": false,
                        "outcome": "cancelled",
                    }),
                })
            }
            "cancel" => {
                let cookie = extract_str(&params, &["cookie"])
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| self.hub.polkit().snapshot().active.map(|p| p.cookie));
                let cancelled = cookie
                    .as_deref()
                    .is_some_and(|c| self.hub.polkit().cancel(c));
                Ok(Value::Bool(cancelled))
            }
            "unlock_drive" => {
                let device = extract_str_at(&params, &["device", "block_device"], 0)
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| {
                        HostError::InvalidArgument("polkit.unlock_drive requires device".to_owned())
                    })?;
                let label = extract_str_at(&params, &["label"], 1)
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(device);
                let cookie = self
                    .hub
                    .polkit()
                    .unlock_drive(device, label)
                    .map_err(service_err_to_host)?;
                Ok(Value::String(cookie))
            }
            other => Err(HostError::Unsupported(format!("service.polkit.{other}"))),
        }
    }

    fn extract_polkit_submit_args(
        &self,
        params: &mut Value,
    ) -> HostResult<(String, String, String)> {
        match params {
            Value::Object(map) => {
                let cookie = map
                    .get("cookie")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| self.hub.polkit().snapshot().active.map(|p| p.cookie))
                    .ok_or_else(|| {
                        HostError::InvalidArgument(
                            "polkit.submit requires active prompt or cookie".to_owned(),
                        )
                    })?;
                let username = map
                    .get("username")
                    .or_else(|| map.get("user"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let password = match map.remove("password") {
                    Some(Value::String(pw)) => pw,
                    _ => {
                        return Err(HostError::InvalidArgument(
                            "polkit.submit requires password".to_owned(),
                        ));
                    }
                };
                Ok((cookie, username, password))
            }
            Value::Array(arr) if arr.len() >= 3 => {
                let cookie = arr[0]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| self.hub.polkit().snapshot().active.map(|p| p.cookie))
                    .ok_or_else(|| {
                        HostError::InvalidArgument("polkit.submit requires cookie".to_owned())
                    })?;
                let username = arr[1].as_str().unwrap_or("").to_owned();
                let password = match std::mem::replace(&mut arr[2], Value::Null) {
                    Value::String(pw) => pw,
                    _ => {
                        return Err(HostError::InvalidArgument(
                            "polkit.submit requires password".to_owned(),
                        ));
                    }
                };
                Ok((cookie, username, password))
            }
            Value::Array(arr) if arr.len() == 2 => {
                let cookie = arr[0]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| self.hub.polkit().snapshot().active.map(|p| p.cookie))
                    .ok_or_else(|| {
                        HostError::InvalidArgument("polkit.submit requires cookie".to_owned())
                    })?;
                let password = match std::mem::replace(&mut arr[1], Value::Null) {
                    Value::String(pw) => pw,
                    _ => {
                        return Err(HostError::InvalidArgument(
                            "polkit.submit requires password".to_owned(),
                        ));
                    }
                };
                Ok((cookie, String::new(), password))
            }
            Value::Array(arr) if arr.len() == 1 => {
                let cookie = self
                    .hub
                    .polkit()
                    .snapshot()
                    .active
                    .map(|p| p.cookie)
                    .ok_or_else(|| {
                        HostError::InvalidArgument("no active polkit prompt".to_owned())
                    })?;
                let password = match std::mem::replace(&mut arr[0], Value::Null) {
                    Value::String(pw) => pw,
                    _ => {
                        return Err(HostError::InvalidArgument(
                            "polkit.submit requires password".to_owned(),
                        ));
                    }
                };
                Ok((cookie, String::new(), password))
            }
            Value::String(_) => {
                let cookie = self
                    .hub
                    .polkit()
                    .snapshot()
                    .active
                    .map(|p| p.cookie)
                    .ok_or_else(|| {
                        HostError::InvalidArgument("no active polkit prompt".to_owned())
                    })?;
                let password = match std::mem::take(params) {
                    Value::String(pw) => pw,
                    _ => unreachable!(),
                };
                Ok((cookie, String::new(), password))
            }
            _ => Err(HostError::InvalidArgument(
                "polkit.submit requires (cookie, username?, password)".to_owned(),
            )),
        }
    }

    fn handle_portal_call(&self, method: &str, params: Value) -> HostResult<Value> {
        match method {
            "snapshot" | "state" | "status" => serialize_json(&self.hub.portal_picker().snapshot()),
            "active" => serialize_json(&self.hub.portal_picker().snapshot().active),
            "confirm" => {
                let (request_id, selected_ids, persist) = match &params {
                    Value::Object(map) => {
                        let request_id = map
                            .get("request_id")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                            .or_else(|| {
                                self.hub
                                    .portal_picker()
                                    .snapshot()
                                    .active
                                    .map(|r| r.request_id)
                            })
                            .ok_or_else(|| {
                                HostError::InvalidArgument(
                                    "portal.confirm requires request_id".to_owned(),
                                )
                            })?;
                        let selected_ids = extract_string_list(map.get("selected_ids"))
                            .ok_or_else(|| {
                                HostError::InvalidArgument(
                                    "portal.confirm requires selected_ids".to_owned(),
                                )
                            })?;
                        let persist = map.get("persist").and_then(Value::as_bool).unwrap_or(false);
                        (request_id, selected_ids, persist)
                    }
                    Value::Array(arr) if arr.len() >= 2 => {
                        let request_id = arr[0]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                            .or_else(|| {
                                self.hub
                                    .portal_picker()
                                    .snapshot()
                                    .active
                                    .map(|r| r.request_id)
                            })
                            .ok_or_else(|| {
                                HostError::InvalidArgument(
                                    "portal.confirm requires request_id".to_owned(),
                                )
                            })?;
                        let selected_ids = extract_string_list(arr.get(1)).ok_or_else(|| {
                            HostError::InvalidArgument(
                                "portal.confirm requires selected_ids".to_owned(),
                            )
                        })?;
                        let persist = arr.get(2).and_then(Value::as_bool).unwrap_or(false);
                        (request_id, selected_ids, persist)
                    }
                    _ => {
                        return Err(HostError::InvalidArgument(
                            "portal.confirm requires (request_id, selected_ids, persist?)"
                                .to_owned(),
                        ));
                    }
                };
                Ok(Value::Bool(self.hub.portal_picker().confirm(
                    &request_id,
                    selected_ids,
                    persist,
                )))
            }
            "cancel" => {
                let request_id = extract_str(&params, &["request_id"])
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| {
                        self.hub
                            .portal_picker()
                            .snapshot()
                            .active
                            .map(|r| r.request_id)
                    });
                let cancelled = request_id
                    .as_deref()
                    .is_some_and(|id| self.hub.portal_picker().cancel(id));
                Ok(Value::Bool(cancelled))
            }
            other => Err(HostError::Unsupported(format!("service.portal.{other}"))),
        }
    }

    fn copy_clipboard_text(&self, text: &str) -> HostResult<()> {
        let _ = self.hub.clipboard().record_text(text, &["text/plain"]);
        if self.offline_io_sandbox {
            return Ok(());
        }
        let owned = text.to_owned();
        self.try_block_on(async move { io_host::clipboard_copy(&owned).await })?
            .map_err(service_err_to_host)
    }

    fn focus_notification_sender(&self, target: &InvokeTarget) {
        let snap = self.hub.snapshot();
        if let Some(window_id) = kylver_services::notifications::match_notification_window_id(
            snap.compositor.open_windows(),
            target.desktop_entry.as_deref(),
            &target.app_name,
        ) {
            self.dispatcher
                .dispatch(ShellAction::FocusWindow(window_id));
        }
    }

    fn validate_fs_path(&self, raw: &str) -> HostResult<PathBuf> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(HostError::InvalidArgument(
                "path must not be empty".to_owned(),
            ));
        }
        let expanded = expand_tilde(trimmed, &self.xdg.home);
        if expanded
            .components()
            .any(|c| matches!(c, Component::ParentDir))
        {
            return Err(HostError::InvalidArgument(
                "parent directory traversal (`..`) is not permitted".to_owned(),
            ));
        }
        Ok(expanded)
    }
}

impl HostBridge for RealHostBridge {
    fn config_get(&self, ext_id: &str) -> HostResult<Value> {
        let mut merged = serde_json::Map::new();
        let cfg = self.hub.snapshot().config;
        if let Ok(Value::Object(shell_cfg)) = serde_json::to_value(&cfg) {
            merged.insert("shell".to_owned(), Value::Object(shell_cfg));
        }
        if ext_id == "kylver.workspaces" {
            merged.insert(
                "workspace_count".to_owned(),
                Value::from(kylver_services::clamp_workspace_count(cfg.workspace_count)),
            );
        }
        if let Value::Object(persisted) = cfg.extensions.extension_settings_json(ext_id) {
            for (k, v) in persisted {
                merged.insert(k, v);
            }
        }
        if let Some(ext_map) = self
            .ext_configs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(ext_id)
        {
            for (k, v) in ext_map {
                merged.insert(k.clone(), v.clone());
            }
        }
        Ok(Value::Object(merged))
    }

    fn config_update_self(&self, ext_id: &str, patch: Value) -> HostResult<Value> {
        let Value::Object(patch_map) = patch else {
            return Err(HostError::InvalidArgument(
                "config_update_self expects a JSON object".to_owned(),
            ));
        };
        let mut guard = self
            .ext_configs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = guard.entry(ext_id.to_owned()).or_default();
        for (k, v) in patch_map {
            entry.insert(k, v);
        }
        let updated = Value::Object(entry.clone());
        drop(guard);
        self.dispatcher.dispatch(ShellAction::RequestRedraw);
        Ok(updated)
    }

    fn theme_tokens(&self) -> HostResult<Value> {
        let snap = self.hub.snapshot();
        serialize_json(&snap.theme.tokens)
    }

    fn ui_command(&self, ext_id: &str, command: UiCommand) -> HostResult<Value> {
        match command {
            UiCommand::TogglePanel { panel_id, monitor } => {
                self.open_or_toggle_panel(ext_id, panel_id, monitor, true, false)
            }
            UiCommand::OpenPanel { panel_id, monitor } => {
                self.open_or_toggle_panel(ext_id, panel_id, monitor, false, false)
            }
            UiCommand::ClosePanel { panel_id } => self.close_panel_cmd(ext_id, panel_id.as_deref()),
            UiCommand::TogglePopup { popup_id, monitor } => {
                self.open_or_toggle_panel(ext_id, popup_id, monitor, true, true)
            }
            UiCommand::OpenPopup { popup_id, monitor } => {
                self.open_or_toggle_panel(ext_id, popup_id, monitor, false, true)
            }
            UiCommand::ClosePopup { popup_id } => self.close_panel_cmd(ext_id, popup_id.as_deref()),
            UiCommand::OpenModal {
                modal_id,
                args,
                monitor,
            } => self.open_or_toggle_modal(&modal_id, args, monitor, false),
            UiCommand::ToggleModal {
                modal_id,
                args,
                monitor,
            } => self.open_or_toggle_modal(&modal_id, args, monitor, true),
            UiCommand::CloseModal { modal_id, reason } => {
                self.close_modal_cmd(modal_id.as_deref(), reason.as_deref())
            }
            UiCommand::SetOverlay { visible, .. } => {
                self.dispatcher.dispatch(ShellAction::SetPanelVisibility {
                    id: LUAU_HUD_SURFACE_ID.to_owned(),
                    visible,
                });
                self.dispatcher.dispatch(ShellAction::RequestRedraw);
                Ok(json!({ "visible": visible }))
            }
            UiCommand::SetInputMode { mode } => {
                *self
                    .hud_input_mode
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = mode;
                self.dispatcher.dispatch(ShellAction::RequestRedraw);
                Ok(json!({ "ok": true }))
            }
            UiCommand::ClipboardCopy { text } => {
                self.copy_clipboard_text(&text)?;
                Ok(json!({ "ok": true }))
            }
            UiCommand::ClipboardRead => {
                if self.offline_io_sandbox {
                    let latest = self
                        .hub
                        .clipboard()
                        .list()
                        .into_iter()
                        .find_map(|entry| entry.text)
                        .unwrap_or_default();
                    return Ok(json!(latest));
                }
                let text = self
                    .try_block_on(io_host::clipboard_read())?
                    .map_err(service_err_to_host)?;
                Ok(json!(text))
            }
            UiCommand::ShowTooltip { text } => {
                self.dispatcher.dispatch(ShellAction::ShowTooltip {
                    owner: ext_id.to_owned(),
                    text,
                    anchor_rect: None,
                    monitor_name: None,
                    monitor_global_id: None,
                    is_panel: false,
                });
                Ok(json!({ "ok": true }))
            }
            UiCommand::HideTooltip => {
                self.dispatcher.dispatch(ShellAction::HideTooltip {
                    owner: Some(ext_id.to_owned()),
                });
                Ok(json!({ "ok": true }))
            }
            UiCommand::Custom { name, payload } => match name.as_str() {
                "open_settings" => {
                    let page = extract_str(&payload, &["page"])
                        .map(str::trim)
                        .filter(|p| !p.is_empty())
                        .map(str::to_owned);
                    self.dispatcher.dispatch(ShellAction::OpenSettings(page));
                    Ok(json!({ "ok": true }))
                }
                "request_redraw" => {
                    self.dispatcher.dispatch(ShellAction::RequestRedraw);
                    Ok(json!({ "ok": true }))
                }
                "show_toast" | "toast" => {
                    let summary = extract_str(&payload, &["summary", "title", "message"])
                        .unwrap_or("Kylver")
                        .to_owned();
                    let body = extract_str(&payload, &["body", "detail"])
                        .unwrap_or("")
                        .to_owned();
                    let app_name = extract_str(&payload, &["app_name", "app"])
                        .unwrap_or(ext_id)
                        .to_owned();
                    let urgency = match extract_str(&payload, &["urgency"]).unwrap_or("normal") {
                        "low" => NotificationUrgency::Low,
                        "critical" => NotificationUrgency::Critical,
                        _ => NotificationUrgency::Normal,
                    };
                    let incoming = IncomingNotification {
                        app_name,
                        summary,
                        body,
                        urgency,
                        expire_timeout: -1,
                        ..IncomingNotification::default()
                    };
                    let outcome = self.hub.notifications().ingest(incoming);
                    self.dispatcher.dispatch(ShellAction::RequestRedraw);
                    Ok(json!({ "ok": true, "id": outcome.id }))
                }
                _ => Ok(json!({ "ok": true, "custom": name })),
            },
        }
    }

    fn ipc_register(&self, ext_id: &str, target: &str) -> HostResult<()> {
        let trimmed = target.trim();
        if trimmed.is_empty() {
            return Err(HostError::InvalidArgument(
                "ipc target must not be empty".to_owned(),
            ));
        }
        self.ipc_owners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(trimmed.to_owned(), ext_id.to_owned());
        Ok(())
    }

    fn ipc_call(
        &self,
        _ext_id: &str,
        target: &str,
        action: &str,
        args: Vec<Value>,
    ) -> HostResult<Value> {
        let owner = self
            .ipc_owners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(target)
            .cloned()
            .unwrap_or_else(|| target.to_owned());
        let Some(mgr_arc) = self.upgrade_extensions() else {
            return Err(HostError::OperationFailed(
                "ExtensionManager not attached to RealHostBridge".to_owned(),
            ));
        };
        let mut mgr = mgr_arc
            .try_lock()
            .map_err(|_| HostError::OperationFailed("re-entrant IPC call blocked".to_owned()))?;
        let res = mgr
            .on_ipc(&owner, action, args)
            .map_err(|err| HostError::OperationFailed(err.to_string()))?;
        self.dispatcher.dispatch(ShellAction::RequestRedraw);
        Ok(res)
    }

    fn timer_schedule(&self, ext_id: &str, spec: TimerSpec) -> HostResult<String> {
        let clamped = spec.clamp_with_warn(ext_id);

        if self.virtual_timers_enabled {
            let mut vtimers = self
                .virtual_timers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let existing_for_ext = vtimers.values().filter(|t| t.ext_id == ext_id).count();
            if existing_for_ext >= MAX_TIMERS_PER_EXT {
                return Err(HostError::InvalidArgument(format!(
                    "extension `{ext_id}` exceeded max timers ({MAX_TIMERS_PER_EXT})"
                )));
            }
            let seq = self.next_timer_id.fetch_add(1, Ordering::Relaxed);
            let timer_id = format!("vtimer:{ext_id}:{seq}");
            let now_ms = self.virtual_now_ms.load(Ordering::SeqCst);
            let topic = clamped.topic().to_owned();
            let (delay_ms, interval_ms) = match clamped {
                TimerSpec::AfterMs { delay_ms, .. } => (delay_ms, None),
                TimerSpec::EveryMs { interval_ms, .. } => (interval_ms, Some(interval_ms.max(1))),
                TimerSpec::WallClock { step_ms, .. } => {
                    let step = step_ms.max(1);
                    let rem = now_ms % step;
                    let wait = if rem == 0 { step } else { step - rem };
                    (wait, Some(step))
                }
            };
            vtimers.insert(
                timer_id.clone(),
                VirtualTimer {
                    ext_id: ext_id.to_owned(),
                    topic,
                    next_due_ms: now_ms.saturating_add(delay_ms),
                    interval_ms,
                },
            );
            return Ok(timer_id);
        }

        let Some(weak_mgr) = self
            .extensions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
        else {
            // Fall back to ExtensionManager's deterministic internal timer queue when not attached.
            return Err(HostError::Unsupported("timer_schedule".to_owned()));
        };

        let mut timers = self
            .timers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Prune completed one-shot/exited timer tasks before enforcing the per-extension cap.
        timers.retain(|_, t| !t.handle.is_finished());
        let existing_for_ext = timers.values().filter(|t| t.ext_id == ext_id).count();
        if existing_for_ext >= MAX_TIMERS_PER_EXT {
            return Err(HostError::InvalidArgument(format!(
                "extension `{ext_id}` exceeded max timers ({MAX_TIMERS_PER_EXT})"
            )));
        }

        let seq = self.next_timer_id.fetch_add(1, Ordering::Relaxed);
        let timer_id = format!("timer:{ext_id}:{seq}");
        let topic = clamped.topic().to_owned();
        let dispatcher = self.dispatcher.clone();
        let timer_id_clone = timer_id.clone();
        let timers_arc = Arc::clone(&self.timers);

        let join = self.hub.spawn_task(async move {
            match clamped {
                TimerSpec::AfterMs { delay_ms, .. } => {
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                    deliver_timer_topic(&weak_mgr, &topic, &timer_id_clone, &dispatcher);
                    let _ = timers_arc
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .remove(&timer_id_clone);
                }
                TimerSpec::EveryMs { interval_ms, .. } => {
                    let mut ticker = tokio::time::interval(Duration::from_millis(interval_ms));
                    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                    let _ = ticker.tick().await;
                    loop {
                        let _ = ticker.tick().await;
                        if !deliver_timer_topic(&weak_mgr, &topic, &timer_id_clone, &dispatcher) {
                            break;
                        }
                    }
                    let _ = timers_arc
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .remove(&timer_id_clone);
                }
                TimerSpec::WallClock { step_ms, .. } => {
                    let step = step_ms.max(1);
                    loop {
                        let now_ms = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .map_or(0, |d| d.as_millis() as u64);
                        let rem = now_ms % step;
                        let wait = if rem == 0 { step } else { step - rem };
                        tokio::time::sleep(Duration::from_millis(wait)).await;
                        if !deliver_timer_topic(&weak_mgr, &topic, &timer_id_clone, &dispatcher) {
                            break;
                        }
                    }
                    let _ = timers_arc
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .remove(&timer_id_clone);
                }
            }
        });

        timers.insert(
            timer_id.clone(),
            ActiveTimer {
                ext_id: ext_id.to_owned(),
                handle: join,
            },
        );
        Ok(timer_id)
    }

    fn timer_cancel(&self, ext_id: &str, timer_id: &str) -> HostResult<bool> {
        if self.virtual_timers_enabled {
            let mut vtimers = self
                .virtual_timers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(entry) = vtimers.get(timer_id)
                && entry.ext_id != ext_id
            {
                return Ok(false);
            }
            return Ok(vtimers.remove(timer_id).is_some());
        }

        let mut timers = self
            .timers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = timers.get(timer_id)
            && entry.ext_id != ext_id
        {
            return Ok(false);
        }
        if let Some(removed) = timers.remove(timer_id) {
            removed.handle.abort();
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn timer_cancel_all(&self, ext_id: &str) -> HostResult<usize> {
        if self.virtual_timers_enabled {
            let mut vtimers = self
                .virtual_timers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let before = vtimers.len();
            vtimers.retain(|_, t| t.ext_id != ext_id);
            return Ok(before.saturating_sub(vtimers.len()));
        }

        let mut timers = self
            .timers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let doomed: Vec<String> = timers
            .iter()
            .filter(|(_, t)| t.ext_id == ext_id)
            .map(|(k, _)| k.clone())
            .collect();
        let count = doomed.len();
        for key in doomed {
            if let Some(removed) = timers.remove(&key) {
                removed.handle.abort();
            }
        }
        Ok(count)
    }

    fn fs_read(&self, ext_id: &str, path: &str) -> HostResult<String> {
        let bytes = self.fs_read_bytes(ext_id, path)?;
        String::from_utf8(bytes)
            .map_err(|err| HostError::OperationFailed(format!("non-UTF-8 file: {err}")))
    }

    fn fs_read_bytes(&self, _ext_id: &str, path: &str) -> HostResult<Vec<u8>> {
        let target = self.validate_fs_path(path)?;
        let meta = std::fs::metadata(&target).map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                HostError::NotFound(target.display().to_string())
            } else {
                HostError::OperationFailed(format!("stat {}: {err}", target.display()))
            }
        })?;
        if !meta.is_file() {
            return Err(HostError::InvalidArgument(format!(
                "path {} is not a regular file",
                target.display()
            )));
        }
        if meta.len() > MAX_FS_READ_BYTES {
            return Err(HostError::InvalidArgument(format!(
                "file {} exceeds {MAX_FS_READ_BYTES} byte read limit",
                target.display()
            )));
        }
        let file = File::open(&target).map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                HostError::NotFound(target.display().to_string())
            } else {
                HostError::OperationFailed(format!("open {}: {err}", target.display()))
            }
        })?;
        let mut buf = Vec::with_capacity((meta.len() as usize).min(64 * 1024));
        file.take(MAX_FS_READ_BYTES + 1)
            .read_to_end(&mut buf)
            .map_err(|err| {
                HostError::OperationFailed(format!("read {}: {err}", target.display()))
            })?;
        if (buf.len() as u64) > MAX_FS_READ_BYTES {
            return Err(HostError::InvalidArgument(format!(
                "file {} exceeds {MAX_FS_READ_BYTES} byte read limit",
                target.display()
            )));
        }
        Ok(buf)
    }

    fn fs_write_atomic(&self, _ext_id: &str, path: &str, data: &[u8]) -> HostResult<()> {
        if data.len() > MAX_FS_WRITE_BYTES {
            return Err(HostError::InvalidArgument(format!(
                "write payload exceeds {MAX_FS_WRITE_BYTES} byte limit"
            )));
        }
        let target = self.validate_fs_path(path)?;
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|err| {
                HostError::OperationFailed(format!("mkdir {}: {err}", parent.display()))
            })?;
        }
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let tmp = target.with_extension(format!("tmp.{}.{stamp}", std::process::id()));
        std::fs::write(&tmp, data)
            .map_err(|err| HostError::OperationFailed(format!("write {}: {err}", tmp.display())))?;
        std::fs::rename(&tmp, &target).map_err(|err| {
            let _ = std::fs::remove_file(&tmp);
            HostError::OperationFailed(format!("rename {}: {err}", target.display()))
        })
    }

    fn fs_exists(&self, _ext_id: &str, path: &str) -> HostResult<bool> {
        let target = self.validate_fs_path(path)?;
        Ok(target.exists())
    }

    fn xdg_paths(&self) -> HostResult<XdgPaths> {
        Ok(self.xdg.clone())
    }

    fn process_run(
        &self,
        _ext_id: &str,
        request: ProcessRunRequest,
    ) -> HostResult<ProcessRunOutput> {
        if self.offline_io_sandbox {
            return Err(HostError::Unsupported(
                "process_run disabled in offline sandbox".to_owned(),
            ));
        }
        let spec = ProcessRunSpec {
            program: request.program,
            args: request.args,
            stdin: request.stdin,
            timeout_ms: request.timeout_ms,
            cwd: request.cwd,
            env: request.env,
        };
        let result = self
            .try_block_on(io_host::process_run(spec))?
            .map_err(service_err_to_host)?;
        Ok(ProcessRunOutput {
            exit_code: result.exit_code,
            stdout: result.stdout,
            stderr: result.stderr,
            timed_out: result.timed_out,
        })
    }

    fn process_spawn(&self, _ext_id: &str, request: ProcessSpawnRequest) -> HostResult<u32> {
        if self.offline_io_sandbox {
            return Err(HostError::Unsupported(
                "process_spawn disabled in offline sandbox".to_owned(),
            ));
        }
        let spec = ProcessSpawnSpec {
            program: request.program,
            args: request.args,
            cwd: request.cwd,
            env: request.env,
        };
        io_host::process_spawn_detached(&spec).map_err(service_err_to_host)
    }

    fn http_get(&self, _ext_id: &str, request: HttpRequest) -> HostResult<HttpResponse> {
        if self.offline_io_sandbox {
            return Err(HostError::Unsupported(
                "http_get disabled in offline sandbox".to_owned(),
            ));
        }
        let rt = self.hub.runtime_handle();
        let req = HttpHostRequest {
            url: request.url,
            headers: request.headers,
            timeout_ms: request.timeout_ms,
        };
        let resp = self
            .try_block_on(async move { io_host::http_get(&rt, req).await })?
            .map_err(service_err_to_host)?;
        Ok(HttpResponse {
            status: resp.status,
            body: resp.body,
            headers: resp.headers,
        })
    }

    fn http_download_cached(&self, _ext_id: &str, url: &str, ttl_secs: u64) -> HostResult<String> {
        if self.offline_io_sandbox {
            return Err(HostError::Unsupported(
                "http_download_cached disabled in offline sandbox".to_owned(),
            ));
        }
        let rt = self.hub.runtime_handle();
        let cache_dir = self.cache_dir.clone();
        let url_owned = url.to_owned();
        let path = self
            .try_block_on(async move {
                io_host::http_download_cached(&rt, &cache_dir, &url_owned, ttl_secs).await
            })?
            .map_err(service_err_to_host)?;
        Ok(path.to_string_lossy().into_owned())
    }

    fn socket_tcp_connect(
        &self,
        _ext_id: &str,
        host: &str,
        port: u16,
        nodelay: bool,
    ) -> HostResult<String> {
        if self.offline_io_sandbox {
            return Err(HostError::Unsupported(
                "socket_tcp_connect disabled in offline sandbox".to_owned(),
            ));
        }
        self.try_block_on(self.tcp_pool.connect(host, port, nodelay))?
            .map_err(service_err_to_host)
    }

    fn socket_tcp_send_bytes(
        &self,
        _ext_id: &str,
        handle: &str,
        bytes: &[u8],
    ) -> HostResult<usize> {
        self.try_block_on(self.tcp_pool.send_bytes(handle, bytes))?
            .map_err(service_err_to_host)
    }

    fn socket_tcp_recv_bytes(
        &self,
        _ext_id: &str,
        handle: &str,
        max_bytes: usize,
        timeout_ms: Option<u64>,
    ) -> HostResult<Vec<u8>> {
        self.try_block_on(self.tcp_pool.recv_bytes(handle, max_bytes, timeout_ms))?
            .map_err(service_err_to_host)
    }

    fn socket_tcp_close(&self, _ext_id: &str, handle: &str) -> HostResult<()> {
        self.tcp_pool.close(handle).map_err(service_err_to_host)
    }

    fn socket_unix_connect(&self, _ext_id: &str, path: &str) -> HostResult<String> {
        if self.offline_io_sandbox {
            return Err(HostError::Unsupported(
                "socket_unix_connect disabled in offline sandbox".to_owned(),
            ));
        }
        let target = self.validate_fs_path(path)?;
        self.try_block_on(self.unix_pool.connect(&target))?
            .map_err(service_err_to_host)
    }

    fn socket_unix_send_bytes(
        &self,
        _ext_id: &str,
        handle: &str,
        bytes: &[u8],
    ) -> HostResult<usize> {
        self.try_block_on(self.unix_pool.send_bytes(handle, bytes))?
            .map_err(service_err_to_host)
    }

    fn socket_unix_recv_bytes(
        &self,
        _ext_id: &str,
        handle: &str,
        max_bytes: usize,
        timeout_ms: Option<u64>,
    ) -> HostResult<Vec<u8>> {
        self.try_block_on(self.unix_pool.recv_bytes(handle, max_bytes, timeout_ms))?
            .map_err(service_err_to_host)
    }

    fn socket_unix_close(&self, _ext_id: &str, handle: &str) -> HostResult<()> {
        self.unix_pool.close(handle).map_err(service_err_to_host)
    }

    fn tz_query(&self, _ext_id: &str, action: &str, params: Value) -> HostResult<Value> {
        let now_secs = extract_i64(&params, &["unix_secs", "timestamp"])
            .unwrap_or_else(|| chrono::Utc::now().timestamp());
        match action {
            "list" | "list_zones" => Ok(json!(tz::list_zones())),
            "info" | "zone_info" => {
                let iana = extract_str(&params, &["zone", "iana", "tz"]).ok_or_else(|| {
                    HostError::InvalidArgument("tz.info requires `zone`".to_owned())
                })?;
                let info = tz::zone_info_at(iana, now_secs).ok_or_else(|| {
                    HostError::InvalidArgument(format!("unknown timezone `{iana}`"))
                })?;
                serialize_json(&info)
            }
            "offset" | "offset_secs" => {
                let iana = extract_str(&params, &["zone", "iana", "tz"]).ok_or_else(|| {
                    HostError::InvalidArgument("tz.offset requires `zone`".to_owned())
                })?;
                let offset = tz::zone_offset_secs(iana, now_secs).ok_or_else(|| {
                    HostError::InvalidArgument(format!("unknown timezone `{iana}`"))
                })?;
                Ok(json!(offset))
            }
            "format" => {
                let iana =
                    extract_str_at(&params, &["zone", "iana", "tz"], 0).ok_or_else(|| {
                        HostError::InvalidArgument("tz.format requires `zone`".to_owned())
                    })?;
                let fmt = extract_str_at(&params, &["format", "fmt"], 1).unwrap_or("%H:%M");
                let formatted = tz::format_in_zone(iana, now_secs, fmt).ok_or_else(|| {
                    HostError::InvalidArgument(format!("unknown timezone `{iana}`"))
                })?;
                Ok(json!(formatted))
            }
            "solar" | "solar_position" => {
                let lat = extract_f64_at(&params, &["lat", "latitude"], 0).unwrap_or(0.0);
                let lon = extract_f64_at(&params, &["lon", "longitude"], 1).unwrap_or(0.0);
                serialize_json(&tz::solar_position(now_secs, lat, lon))
            }
            "daylight" | "daylight_times" => {
                let lat = extract_f64_at(&params, &["lat", "latitude"], 0).unwrap_or(0.0);
                let lon = extract_f64_at(&params, &["lon", "longitude"], 1).unwrap_or(0.0);
                serialize_json(&tz::daylight_times(now_secs, lat, lon))
            }
            "lunar" | "lunar_phase" => serialize_json(&tz::lunar_phase(now_secs)),
            other => Err(HostError::Unsupported(format!("tz_query({other})"))),
        }
    }

    fn service_call(
        &self,
        ext_id: &str,
        domain: ServiceDomain,
        method: &str,
        params: Value,
    ) -> HostResult<Value> {
        match domain {
            ServiceDomain::Compositor => self.handle_compositor_call(method, params),
            ServiceDomain::Theme => self.handle_theme_call(method, params),
            ServiceDomain::Clock => self.handle_clock_call(method, params),
            ServiceDomain::Config => self.handle_config_call(method, params),
            ServiceDomain::Launcher => self.handle_launcher_call(method, params),
            ServiceDomain::Tray => self.handle_tray_call(method, params),
            ServiceDomain::Media => self.handle_media_call(method, params),
            ServiceDomain::Network => self.handle_network_call(method, params),
            ServiceDomain::Power => self.handle_power_call(method, params),
            ServiceDomain::PipeWire => self.handle_pipewire_call(method, params),
            ServiceDomain::Idle => self.handle_idle_call(method, params),
            ServiceDomain::Fcitx5 => self.handle_fcitx5_call(method, params),
            ServiceDomain::Bluetooth => self.handle_bluetooth_call(method, params),
            ServiceDomain::Clipboard => self.handle_clipboard_call(method, params),
            ServiceDomain::Notifications => self.handle_notifications_call(ext_id, method, params),
            ServiceDomain::Capture => self.handle_capture_call(method, params),
            ServiceDomain::Polkit => self.handle_polkit_call(method, params),
            ServiceDomain::Portal => self.handle_portal_call(method, params),
            ServiceDomain::Lock => self.handle_lock_call(method),
        }
    }

    fn notifications_status(&self, _ext_id: &str) -> HostResult<Value> {
        let snap = self.hub.notifications().snapshot();
        Ok(json!({
            "owned_dbus": snap.dbus_owned,
            "owner_name": snap.owner_name,
            "dnd": snap.dnd,
            "active_count": snap.active_toasts.len(),
            "history_count": snap.history.len(),
            "unread_count": snap.unread_count,
            "muted_apps": snap.muted_apps,
        }))
    }

    fn notifications_list_active(&self, _ext_id: &str) -> HostResult<Value> {
        serialize_json(&self.hub.notifications().snapshot().active_toasts)
    }

    fn notifications_list_history(&self, _ext_id: &str, limit: Option<usize>) -> HostResult<Value> {
        let history = self.hub.notifications().snapshot().history;
        match limit {
            Some(cap) => serialize_json(&history.into_iter().take(cap).collect::<Vec<_>>()),
            None => serialize_json(&history),
        }
    }

    fn notifications_is_dnd(&self, _ext_id: &str) -> HostResult<bool> {
        Ok(self.hub.notifications().is_dnd())
    }

    fn notifications_set_dnd(&self, _ext_id: &str, enabled: bool) -> HostResult<bool> {
        Ok(self.hub.notifications().set_dnd(enabled))
    }

    fn notifications_toggle_dnd(&self, _ext_id: &str) -> HostResult<bool> {
        Ok(self.hub.notifications().toggle_dnd())
    }

    fn notifications_dismiss(&self, _ext_id: &str, id: Option<u32>) -> HostResult<bool> {
        let dismissed = match id {
            Some(nid) => self.hub.notifications().dismiss(nid),
            None => self.hub.notifications().dismiss_newest().is_some(),
        };
        Ok(dismissed)
    }

    fn notifications_dismiss_all(&self, _ext_id: &str) -> HostResult<usize> {
        Ok(self.hub.notifications().dismiss_all().len())
    }

    fn notifications_invoke(&self, _ext_id: &str, id: Option<u32>) -> HostResult<bool> {
        if let Some(target) = self.hub.notifications().invoke(id, None) {
            self.focus_notification_sender(&target);
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn notifications_invoke_action(&self, _ext_id: &str, id: u32, key: &str) -> HostResult<bool> {
        if let Some(target) = self.hub.notifications().invoke_action(id, key, None) {
            self.focus_notification_sender(&target);
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn notifications_mark_all_read(&self, _ext_id: &str) -> HostResult<()> {
        self.hub.notifications().mark_all_read();
        Ok(())
    }

    fn notifications_remove_history(&self, _ext_id: &str, id: u32) -> HostResult<bool> {
        Ok(self.hub.notifications().remove_history(id))
    }

    fn notifications_clear_history(&self, _ext_id: &str) -> HostResult<()> {
        self.hub.notifications().clear_history();
        Ok(())
    }

    fn notifications_set_app_muted(
        &self,
        _ext_id: &str,
        app_name: &str,
        muted: bool,
    ) -> HostResult<()> {
        let _ = self.hub.notifications().set_app_muted(app_name, muted);
        Ok(())
    }

    fn notifications_send_test(&self, _ext_id: &str) -> HostResult<u32> {
        Ok(self.hub.notifications().send_test())
    }
}

impl Drop for RealHostBridge {
    fn drop(&mut self) {
        let timers = std::mem::take(
            &mut *self
                .timers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        for (_, timer) in timers {
            timer.handle.abort();
        }
        self.tcp_pool.close_all();
        self.unix_pool.close_all();
    }
}

/// RAII guard stopping the asynchronous [`ServiceHub`] -> [`ExtensionManager`] event forwarding
/// worker cleanly when dropped.
pub struct ExtensionEventGuard {
    active: Arc<AtomicBool>,
    tx: Option<mpsc::Sender<Option<ShellSnapshot>>>,
    thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for ExtensionEventGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExtensionEventGuard")
            .field("active", &self.active.load(Ordering::Relaxed))
            .finish()
    }
}

impl Drop for ExtensionEventGuard {
    fn drop(&mut self) {
        self.active.store(false, Ordering::Relaxed);
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(None);
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

/// Applies persisted `shell.toml` `[extensions]` enable/disable state and per-extension setting
/// overrides to `mgr` (used on startup and full shell reload).
///
/// Returns `true` if any extension state or config changed.
pub fn sync_extensions_config(mgr: &mut ExtensionManager, ext_cfg: &ExtensionsConfig) -> bool {
    let mut changed = false;
    let summaries = mgr.list_extensions();
    for ext in &summaries {
        let should_be_enabled = !ext_cfg.is_disabled(&ext.id);
        let is_disabled = matches!(ext.status, ExtensionStatus::Disabled);
        if should_be_enabled && is_disabled {
            if let Err(err) = mgr.set_enabled(&ext.id, true) {
                tracing::warn!(
                    ext_id = %ext.id,
                    error = %err,
                    "failed to re-enable extension from shell.toml"
                );
            } else {
                changed = true;
            }
        } else if !should_be_enabled && !is_disabled {
            if let Err(err) = mgr.set_enabled(&ext.id, false) {
                tracing::warn!(
                    ext_id = %ext.id,
                    error = %err,
                    "failed to disable extension from shell.toml"
                );
            } else {
                changed = true;
            }
        }
    }

    for ext in mgr.list_extensions() {
        if !matches!(ext.status, ExtensionStatus::Active) {
            continue;
        }
        let settings_json = ext_cfg.extension_settings_json(&ext.id);
        if settings_json.as_object().is_some_and(|map| !map.is_empty()) {
            if let Err(err) = mgr.on_config_changed(&ext.id, settings_json) {
                tracing::warn!(
                    ext_id = %ext.id,
                    error = %err,
                    "failed to apply persisted extension settings"
                );
            } else {
                changed = true;
            }
        }
    }
    changed
}

/// Extension ID of the bundled native workspace strip widget.
pub const WORKSPACES_EXTENSION_ID: &str = "kylver.workspaces";

/// Builds the effective JSON config payload delivered to extension `ext_id` on startup, reload,
/// or `shell.toml` updates.
///
/// For [`WORKSPACES_EXTENSION_ID`], injects top-level `workspace_count` from [`ShellConfig`] so
/// the unified workspace count setting drives the bar strip live alongside extension-local
/// preferences (such as `show_layout_badge`).
#[must_use]
pub fn extension_effective_config_json(shell_cfg: &ShellConfig, ext_id: &str) -> Value {
    let mut val = shell_cfg.extensions.extension_settings_json(ext_id);
    if ext_id == WORKSPACES_EXTENSION_ID
        && let Value::Object(ref mut map) = val
    {
        map.insert(
            "workspace_count".to_owned(),
            Value::from(kylver_services::clamp_workspace_count(
                shell_cfg.workspace_count,
            )),
        );
    }
    val
}

/// Applies full [`ShellConfig`] extension enablement, per-extension overrides, and top-level
/// `workspace_count` synchronization to `mgr`.
pub fn sync_shell_config_to_extensions(
    mgr: &mut ExtensionManager,
    shell_cfg: &ShellConfig,
) -> bool {
    let mut changed = sync_extensions_config(mgr, &shell_cfg.extensions);
    if mgr.list_extensions().iter().any(|ext| {
        ext.id == WORKSPACES_EXTENSION_ID && matches!(ext.status, ExtensionStatus::Active)
    }) {
        let ws_cfg = extension_effective_config_json(shell_cfg, WORKSPACES_EXTENSION_ID);
        if let Err(err) = mgr.on_config_changed(WORKSPACES_EXTENSION_ID, ws_cfg) {
            tracing::warn!(
                ext_id = WORKSPACES_EXTENSION_ID,
                error = %err,
                "failed to sync workspace_count into kylver.workspaces"
            );
        } else {
            changed = true;
        }
    }
    changed
}

fn sync_extensions_config_diff(
    mgr: &mut ExtensionManager,
    prev_cfg: &ShellConfig,
    next_cfg: &ShellConfig,
) -> bool {
    let prev = &prev_cfg.extensions;
    let next = &next_cfg.extensions;
    let ws_count_changed = kylver_services::clamp_workspace_count(prev_cfg.workspace_count)
        != kylver_services::clamp_workspace_count(next_cfg.workspace_count);
    if prev == next && !ws_count_changed {
        return false;
    }
    let mut changed = false;
    let summaries = mgr.list_extensions();
    for ext in &summaries {
        let should_be_enabled = !next.is_disabled(&ext.id);
        let is_disabled = matches!(ext.status, ExtensionStatus::Disabled);
        if should_be_enabled && is_disabled {
            if let Err(err) = mgr.set_enabled(&ext.id, true) {
                tracing::warn!(
                    ext_id = %ext.id,
                    error = %err,
                    "failed to enable extension on shell.toml reload"
                );
            } else {
                changed = true;
            }
        } else if !should_be_enabled && !is_disabled {
            if let Err(err) = mgr.set_enabled(&ext.id, false) {
                tracing::warn!(
                    ext_id = %ext.id,
                    error = %err,
                    "failed to disable extension on shell.toml reload"
                );
            } else {
                changed = true;
            }
        }
    }

    for ext in mgr.list_extensions() {
        if !matches!(ext.status, ExtensionStatus::Active) {
            continue;
        }
        let prev_val = extension_effective_config_json(prev_cfg, &ext.id);
        let next_val = extension_effective_config_json(next_cfg, &ext.id);
        if prev_val != next_val {
            if let Err(err) = mgr.on_config_changed(&ext.id, next_val) {
                tracing::warn!(
                    ext_id = %ext.id,
                    error = %err,
                    "failed to notify extension of shell.toml setting update"
                );
            } else {
                changed = true;
            }
        }
    }
    changed
}

/// Subscribes to [`ServiceHub`] reactive slices and forwards change events in deterministic
/// order to `extensions` via [`ExtensionManager::deliver_event`], requesting a shell redraw
/// whenever any extension handles an event.
///
/// Also reconciles `shell.toml` `[extensions]` enable/disable flags and per-extension setting
/// overrides whenever [`ServiceSlice::Config`] changes.
#[must_use]
pub fn wire_service_events_to_extensions(
    hub: &ServiceHub,
    extensions: Arc<Mutex<ExtensionManager>>,
    dispatcher: ShellDispatcher,
) -> ExtensionEventGuard {
    let active = Arc::new(AtomicBool::new(true));
    let active_sub = Arc::clone(&active);
    let active_worker = Arc::clone(&active);
    let initial_snap = hub.snapshot();
    let initial_slices = initial_snap.slices;
    let initial_wallpaper = initial_snap.theme.tokens.wallpaper;
    let initial_keyboard_layout = initial_snap.compositor.raw().input.keyboard.clone();
    let initial_shell_cfg = initial_snap.config;
    let weak_ext = Arc::downgrade(&extensions);
    let (tx, rx) = mpsc::channel::<Option<ShellSnapshot>>();
    let sub_tx = tx.clone();

    let worker = thread::Builder::new()
        .name("kylver-ext-events".to_owned())
        .spawn(move || {
            let mut prev_slices = initial_slices;
            let mut prev_wallpaper = initial_wallpaper;
            let mut prev_keyboard_layout = initial_keyboard_layout;
            let mut prev_shell_cfg = initial_shell_cfg;
            while let Ok(Some(snap)) = rx.recv() {
                if !active_worker.load(Ordering::Relaxed) {
                    break;
                }
                let Some(ext_arc) = weak_ext.upgrade() else {
                    break;
                };
                let changed = snap.slices.changed_slices(&prev_slices);
                prev_slices = snap.slices;
                if changed.is_empty() {
                    continue;
                }

                let any_delivered = match catch_unwind(AssertUnwindSafe(|| {
                    let mut delivered = false;
                    let mut mgr = ext_arc
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    for slice in changed {
                        if slice == ServiceSlice::Config
                            && (snap.config.extensions != prev_shell_cfg.extensions
                                || snap.config.workspace_count != prev_shell_cfg.workspace_count)
                        {
                            if sync_extensions_config_diff(&mut mgr, &prev_shell_cfg, &snap.config)
                            {
                                delivered = true;
                            }
                            prev_shell_cfg = snap.config.clone();
                        }
                        let domain = slice_to_domain(slice);
                        let topic = service_event_topic(slice);
                        let payload_res = if slice == ServiceSlice::Monitor {
                            serialize_json(&snap.monitor)
                        } else {
                            snapshot_domain_to_json(&snap, domain)
                        };
                        if let Ok(payload) = payload_res {
                            let touched = mgr.deliver_event(topic, payload);
                            if !touched.is_empty() {
                                delivered = true;
                            }
                        }
                        if slice == ServiceSlice::Compositor {
                            let next_keyboard = &snap.compositor.raw().input.keyboard;
                            if keyboard_layout_changed(&prev_keyboard_layout, next_keyboard) {
                                prev_keyboard_layout = next_keyboard.clone();
                                if let Ok(kb_payload) = serialize_json(next_keyboard) {
                                    let touched = mgr.deliver_event(
                                        "compositor.keyboard_layout_changed",
                                        kb_payload,
                                    );
                                    if !touched.is_empty() {
                                        delivered = true;
                                    }
                                }
                            }
                        }
                        if slice == ServiceSlice::Theme {
                            mgr.invalidate_all_bar_caches();
                            delivered = true;
                            if snap.theme.tokens.wallpaper != prev_wallpaper {
                                prev_wallpaper.clone_from(&snap.theme.tokens.wallpaper);
                                let bg_payload = json!({
                                    "wallpaper": snap.theme.tokens.wallpaper,
                                    "fit": snap.theme.tokens.wallpaper_fit.as_str(),
                                    "theme": snap.theme.active_preset,
                                });
                                let _ = mgr.deliver_event("background.changed", bg_payload);
                            }
                        }
                    }
                    delivered
                })) {
                    Ok(delivered) => delivered,
                    Err(err_payload) => {
                        tracing::error!(
                            panic = %panic_payload_message(err_payload.as_ref()),
                            "isolated panic in Luau extension service event worker"
                        );
                        false
                    }
                };

                if any_delivered {
                    dispatcher.dispatch(ShellAction::RequestRedraw);
                }
            }
        })
        .ok();

    hub.subscribe_slices(EXTENSION_EVENT_SLICES, move |snap| {
        if !active_sub.load(Ordering::Relaxed) {
            return;
        }
        let _ = sub_tx.send(Some(snap.clone()));
    });

    ExtensionEventGuard {
        active,
        tx: Some(tx),
        thread: worker,
    }
}

/// RAII guard owning the background [`ExtensionWatcher`] hot-reload thread.
pub struct ExtensionHotReloadGuard {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for ExtensionHotReloadGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExtensionHotReloadGuard")
            .field("running", &!self.stop.load(Ordering::Relaxed))
            .finish()
    }
}

impl Drop for ExtensionHotReloadGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

/// Spawns a lightweight background thread watching `roots` with [`ExtensionWatcher`] and applying
/// hot-reloads into `extensions`, requesting a shell redraw whenever an extension reloads.
///
/// # Errors
/// Returns [`LuauError`] if initializing [`ExtensionWatcher`] fails.
pub fn spawn_extension_hot_reload(
    extensions: Arc<Mutex<ExtensionManager>>,
    roots: Vec<PathBuf>,
    dispatcher: ShellDispatcher,
) -> Result<ExtensionHotReloadGuard, LuauError> {
    spawn_extension_hot_reload_with_bridge(extensions, roots, dispatcher, None)
}

/// Spawns the [`ExtensionWatcher`] hot-reload thread and refreshes `bridge`'s cached modal specs
/// whenever an extension reloads or is newly discovered.
///
/// # Errors
/// Returns [`LuauError`] if initializing [`ExtensionWatcher`] fails.
pub fn spawn_extension_hot_reload_with_bridge(
    extensions: Arc<Mutex<ExtensionManager>>,
    roots: Vec<PathBuf>,
    dispatcher: ShellDispatcher,
    bridge: Option<Arc<RealHostBridge>>,
) -> Result<ExtensionHotReloadGuard, LuauError> {
    let watcher = ExtensionWatcher::new(roots)?;
    let stop = Arc::new(AtomicBool::new(false));
    let stop_clone = Arc::clone(&stop);
    let weak_ext = Arc::downgrade(&extensions);
    let weak_bridge = bridge.as_ref().map(Arc::downgrade);

    let handle = thread::Builder::new()
        .name("kylver-ext-watch".to_owned())
        .spawn(move || {
            while !stop_clone.load(Ordering::Relaxed) {
                let Some(event) = watcher.recv_timeout(Duration::from_millis(200)) else {
                    continue;
                };
                if stop_clone.load(Ordering::Relaxed) {
                    break;
                }
                let Some(ext_arc) = weak_ext.upgrade() else {
                    break;
                };

                let mut pending = vec![event];
                pending.extend(watcher.drain_events());
                let reloaded_any = match catch_unwind(AssertUnwindSafe(|| {
                    let mut mgr = ext_arc
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let mut reloaded = false;
                    for ev in pending {
                        if let Some(ext_id) = mgr.extension_id_for_path(&ev.path) {
                            match mgr.reload_extension(&ext_id) {
                                Ok(()) => {
                                    tracing::info!(extension = %ext_id, "hot-reloaded Luau extension");
                                    reloaded = true;
                                }
                                Err(err) => {
                                    tracing::warn!(
                                        extension = %ext_id,
                                        error = %err,
                                        "hot-reload failed for Luau extension"
                                    );
                                }
                            }
                        } else {
                            let errs = mgr.discover_and_load();
                            for err in errs {
                                tracing::warn!(error = %err, "extension rediscovery error");
                            }
                            reloaded = true;
                        }
                    }
                    if reloaded && let Some(br) = weak_bridge.as_ref().and_then(Weak::upgrade) {
                        br.refresh_modal_cache_from(&mgr);
                    }
                    reloaded
                })) {
                    Ok(reloaded) => reloaded,
                    Err(err_payload) => {
                        tracing::error!(
                            panic = %panic_payload_message(err_payload.as_ref()),
                            "isolated panic in Luau extension hot-reload worker"
                        );
                        false
                    }
                };

                if reloaded_any {
                    dispatcher.dispatch(ShellAction::RequestRedraw);
                }
            }
        })
        .map_err(|err| LuauError::Watcher(err.to_string()))?;

    Ok(ExtensionHotReloadGuard {
        stop,
        thread: Some(handle),
    })
}

fn deliver_timer_topic(
    weak_mgr: &Weak<Mutex<ExtensionManager>>,
    topic: &str,
    timer_id: &str,
    dispatcher: &ShellDispatcher,
) -> bool {
    let Some(mgr_arc) = weak_mgr.upgrade() else {
        return false;
    };
    let touched = match catch_unwind(AssertUnwindSafe(|| {
        let mut mgr = mgr_arc
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        mgr.deliver_event(topic, json!({ "timer_id": timer_id, "topic": topic }))
    })) {
        Ok(ids) => ids,
        Err(err_payload) => {
            tracing::error!(
                topic,
                timer_id,
                panic = %panic_payload_message(err_payload.as_ref()),
                "isolated panic delivering Luau extension timer event"
            );
            Vec::new()
        }
    };
    if !touched.is_empty() {
        dispatcher.dispatch(ShellAction::RequestRedraw);
    }
    true
}

/// Converts a [`ServiceSlice`] into its matching [`ServiceDomain`].
#[must_use]
pub const fn slice_to_domain(slice: ServiceSlice) -> ServiceDomain {
    match slice {
        ServiceSlice::Compositor => ServiceDomain::Compositor,
        ServiceSlice::Theme => ServiceDomain::Theme,
        ServiceSlice::Clock => ServiceDomain::Clock,
        ServiceSlice::Config => ServiceDomain::Config,
        ServiceSlice::Launcher => ServiceDomain::Launcher,
        ServiceSlice::Tray => ServiceDomain::Tray,
        ServiceSlice::Media => ServiceDomain::Media,
        ServiceSlice::Network => ServiceDomain::Network,
        ServiceSlice::Power => ServiceDomain::Power,
        ServiceSlice::PipeWire => ServiceDomain::PipeWire,
        ServiceSlice::Idle => ServiceDomain::Idle,
        ServiceSlice::Fcitx5 => ServiceDomain::Fcitx5,
        ServiceSlice::Bluetooth => ServiceDomain::Bluetooth,
        ServiceSlice::Clipboard => ServiceDomain::Clipboard,
        ServiceSlice::Notifications => ServiceDomain::Notifications,
        ServiceSlice::Capture => ServiceDomain::Capture,
        ServiceSlice::Monitors => ServiceDomain::Compositor,
        ServiceSlice::Monitor => ServiceDomain::Compositor,
        ServiceSlice::Polkit => ServiceDomain::Polkit,
        ServiceSlice::PortalPicker => ServiceDomain::Portal,
    }
}

/// Returns the canonical Luau event topic emitted when `slice` changes.
#[must_use]
pub const fn service_event_topic(slice: ServiceSlice) -> &'static str {
    match slice {
        ServiceSlice::Compositor => "compositor.changed",
        ServiceSlice::Theme => "theme.changed",
        ServiceSlice::Clock => "clock.tick",
        ServiceSlice::Config => "config.changed",
        ServiceSlice::Launcher => "launcher.changed",
        ServiceSlice::Tray => "tray.changed",
        ServiceSlice::Media => "media.changed",
        ServiceSlice::Network => "network.changed",
        ServiceSlice::Power => "power.changed",
        ServiceSlice::PipeWire => "pipewire.changed",
        ServiceSlice::Idle => "idle.changed",
        ServiceSlice::Fcitx5 => "fcitx5.changed",
        ServiceSlice::Bluetooth => "bluetooth.changed",
        ServiceSlice::Clipboard => "clipboard.changed",
        ServiceSlice::Notifications => "notifications.changed",
        ServiceSlice::Capture => "capture.changed",
        ServiceSlice::Monitors => "compositor.brightness",
        ServiceSlice::Monitor => "monitor.changed",
        ServiceSlice::Polkit => "polkit.changed",
        ServiceSlice::PortalPicker => "portal.changed",
    }
}

/// Serializes one [`ServiceDomain`] from `snap` into a Luau-friendly JSON snapshot.
///
/// # Errors
/// Returns [`HostError`] if JSON serialization fails.
pub fn snapshot_domain_to_json(snap: &ShellSnapshot, domain: ServiceDomain) -> HostResult<Value> {
    match domain {
        ServiceDomain::Compositor => Ok(json!({
            "connected": snap.compositor.is_connected(),
            "wayland_display": snap.compositor.wayland_display(),
            "workspace_count": if snap.compositor.is_connected() {
                snap.compositor.workspace_count()
            } else {
                kylver_services::clamp_workspace_count(snap.config.workspace_count)
            },
            "workspaces": snap.compositor.workspaces(),
            "active_workspace": snap.compositor.active_workspace(),
            "outputs": snap.compositor.outputs(),
            "focused_output": snap.compositor.focused_output(),
            "windows": snap.compositor.visible_windows(),
            "active_window": snap.compositor.focused_window(),
            "active_layout": snap.compositor.active_layout(),
            "active_layout_icon": snap.compositor.active_layout_icon(),
            "available_layouts": snap.compositor.available_layouts(),
            "panels": snap.compositor.panels(),
            "theme_name": snap.compositor.theme_name(),
            "compositor_fps": snap.compositor.compositor_fps(),
            "compositor_cpu_tenths": snap.compositor.compositor_cpu_tenths(),
            "night_light": snap.compositor.raw().night_light,
            "brightness_by_connector": snap.brightness_by_connector,
            "monitor": snap.monitor,
            "input": snap.compositor.raw().input,
            "keyboard_locks": snap.compositor.raw().keyboard_locks,
        })),
        ServiceDomain::Theme => Ok(json!({
            "preset": snap.theme.active_preset,
            "revision": snap.theme.revision,
            "tokens": snap.theme.tokens,
            "available_presets": ThemeService::available_presets(),
        })),
        ServiceDomain::Clock => Ok(json!({
            "time_short": snap.clock.time_short,
            "time_seconds": snap.clock.time_seconds,
            "date_short": snap.clock.date_short,
            "date_iso": snap.clock.date_iso,
            "unix_seconds": snap.clock.unix_seconds,
        })),
        ServiceDomain::Config => serialize_json(&snap.config),
        ServiceDomain::Launcher => {
            let apps: Vec<Value> = snap
                .launcher
                .apps
                .iter()
                .map(|app| {
                    json!({
                        "id": app.id,
                        "desktop_id": app.desktop_id,
                        "name": app.name,
                        "generic_name": app.generic_name,
                        "comment": app.comment,
                        "exec": app.exec,
                        "icon_name": app.icon_name,
                        "icon_path": app.icon_path,
                        "terminal": app.terminal,
                        "categories": app.categories,
                    })
                })
                .collect();
            let open_windows: Vec<Value> = snap
                .launcher
                .open_windows
                .iter()
                .map(|w| {
                    json!({
                        "window_id": w.window_id,
                        "app_id": w.app_id,
                        "title": w.title,
                        "workspace_id": w.workspace_id,
                        "focused": w.focused,
                        "floating": w.floating,
                    })
                })
                .collect();
            let recent_files: Vec<Value> = snap
                .launcher
                .recent_files
                .iter()
                .map(|r| {
                    json!({
                        "name": r.name,
                        "path": r.path,
                        "parent_display": r.parent_display,
                        "is_dir": r.is_dir,
                        "modified_unix": r.modified_unix,
                        "relative_time": r.relative_time,
                    })
                })
                .collect();
            Ok(json!({
                "apps": apps,
                "open_windows": open_windows,
                "recent_files": recent_files,
                "pins": snap.launcher.pins.ids(),
            }))
        }
        ServiceDomain::Tray => Ok(json!({
            "items": snap.tray.items_json(),
            "count": snap.tray.items.len(),
            "available": snap.tray.available,
        })),
        ServiceDomain::Media => serialize_json(&snap.media),
        ServiceDomain::Network => serialize_json(&snap.network),
        ServiceDomain::Power => serialize_json(&snap.power),
        ServiceDomain::PipeWire => serialize_json(&snap.pipewire),
        ServiceDomain::Idle => serialize_json(&snap.idle),
        ServiceDomain::Fcitx5 => serialize_json(&snap.fcitx5),
        ServiceDomain::Bluetooth => serialize_json(&snap.bluetooth),
        ServiceDomain::Clipboard => Ok(json!({
            "entries": snap.clipboard,
            "count": snap.clipboard.len(),
        })),
        ServiceDomain::Notifications => serialize_json(&snap.notifications),
        ServiceDomain::Capture => serialize_json(&snap.capture),
        ServiceDomain::Polkit => serialize_json(&snap.polkit),
        ServiceDomain::Portal => serialize_json(&snap.portal_picker),
        ServiceDomain::Lock => Ok(json!({
            "locked": snap.compositor.raw().locked,
            "secure": false,
            "dpms_on": snap.compositor.raw().dpms_on,
        })),
    }
}

fn parse_capture_target_json(params: &Value) -> CaptureTarget {
    if let Some(target_val) = params.get("target")
        && let Ok(parsed) = serde_json::from_value::<CaptureTarget>(target_val.clone())
    {
        return parsed;
    }
    if let Some(obj) = params.as_object() {
        if let Some(win_id) = obj.get("window_id").and_then(Value::as_u64) {
            return CaptureTarget::Window { id: win_id };
        }
        if let (Some(x), Some(y), Some(w), Some(h)) = (
            obj.get("x").and_then(Value::as_i64),
            obj.get("y").and_then(Value::as_i64),
            obj.get("width").and_then(Value::as_u64),
            obj.get("height").and_then(Value::as_u64),
        ) {
            return CaptureTarget::Region {
                x: i32::try_from(x).unwrap_or(0),
                y: i32::try_from(y).unwrap_or(0),
                width: u32::try_from(w).unwrap_or(1),
                height: u32::try_from(h).unwrap_or(1),
            };
        }
    }
    CaptureTarget::FullScreen
}

fn parse_capture_audio_json(params: &Value) -> CaptureAudioMode {
    match extract_str(params, &["audio"])
        .unwrap_or("none")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "system" | "desktop" => CaptureAudioMode::System,
        "mic" | "microphone" => CaptureAudioMode::Mic,
        "both" | "all" => CaptureAudioMode::Both,
        _ => CaptureAudioMode::None,
    }
}

fn serialize_json<T: serde::Serialize + ?Sized>(val: &T) -> HostResult<Value> {
    serde_json::to_value(val).map_err(|err| HostError::OperationFailed(err.to_string()))
}

fn service_err_to_host(err: ServiceError) -> HostError {
    match err {
        ServiceError::Io(io_err) => HostError::OperationFailed(io_err.to_string()),
        ServiceError::InvalidArgs(msg) => HostError::InvalidArgument(msg),
        other => HostError::OperationFailed(other.to_string()),
    }
}

fn resolve_host_xdg_paths() -> XdgPaths {
    let home = std::env::var("HOME").unwrap_or_default();
    let config_home = std::env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if home.is_empty() {
                String::new()
            } else {
                format!("{home}/.config")
            }
        });
    let state_home = std::env::var("XDG_STATE_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if home.is_empty() {
                String::new()
            } else {
                format!("{home}/.local/state")
            }
        });
    let cache_home = std::env::var("XDG_CACHE_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if home.is_empty() {
                String::new()
            } else {
                format!("{home}/.cache")
            }
        });
    let data_home = std::env::var("XDG_DATA_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if home.is_empty() {
                String::new()
            } else {
                format!("{home}/.local/share")
            }
        });
    let runtime_dir = std::env::var("XDG_RUNTIME_DIR")
        .ok()
        .filter(|s| !s.is_empty());

    XdgPaths {
        home,
        config_home,
        state_home,
        cache_home,
        data_home,
        runtime_dir,
    }
}

fn expand_tilde(raw: &str, home: &str) -> PathBuf {
    if raw == "~" && !home.is_empty() {
        return PathBuf::from(home);
    }
    if let Some(rest) = raw.strip_prefix("~/")
        && !home.is_empty()
    {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(raw)
}

fn resolve_compositor_control_socket(snap: &ShellSnapshot) -> PathBuf {
    if let Some(explicit) = std::env::var_os("KYLVER_SOCKET").filter(|v| !v.is_empty()) {
        return PathBuf::from(explicit);
    }
    let display = snap.compositor.wayland_display();
    if !display.is_empty() {
        let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
        return socket_path_for_display(runtime_dir.as_deref(), Some(display));
    }
    default_socket_path()
}

fn extract_background_query(params: &Value) -> (Option<&str>, bool) {
    let target = match params {
        Value::Array(arr) => arr.first().unwrap_or(params),
        other => other,
    };
    if let Some(s) = target.as_str() {
        return (Some(s), false);
    }
    if let Some(obj) = target.as_object() {
        let theme = obj
            .get("theme")
            .or_else(|| obj.get("preset"))
            .and_then(Value::as_str);
        let all = obj
            .get("all_themes")
            .or_else(|| obj.get("all"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        return (theme, all);
    }
    (None, false)
}

fn extract_background_fit(params: &Value) -> Option<kylver_services::WallpaperFit> {
    if let Some(obj) = params.as_object()
        && let Some(raw) = obj.get("fit").and_then(Value::as_str)
    {
        return kylver_services::WallpaperFit::parse_str(raw);
    }
    if let Some(arr) = params.as_array()
        && let Some(raw) = arr.get(1).and_then(Value::as_str)
    {
        return kylver_services::WallpaperFit::parse_str(raw);
    }
    None
}

fn extract_prefetch_args(params: &Value) -> (Vec<PathBuf>, u32) {
    let mut paths = Vec::new();
    let mut max_px: u32 = 960;

    let push_list = |arr: &[Value], out: &mut Vec<PathBuf>| {
        for item in arr {
            if let Some(s) = item.as_str().filter(|s| !s.trim().is_empty()) {
                out.push(PathBuf::from(s));
            }
        }
    };

    if let Some(obj) = params.as_object() {
        if let Some(arr) = obj.get("paths").and_then(Value::as_array) {
            push_list(arr, &mut paths);
        }
        if let Some(px) = obj.get("max_px").and_then(Value::as_u64) {
            max_px = u32::try_from(px).unwrap_or(960);
        }
    } else if let Some(arr) = params.as_array() {
        if let Some(first_arr) = arr.first().and_then(Value::as_array) {
            push_list(first_arr, &mut paths);
            if let Some(px) = arr.get(1).and_then(Value::as_u64) {
                max_px = u32::try_from(px).unwrap_or(960);
            }
        } else {
            push_list(arr, &mut paths);
        }
    }

    (paths, max_px)
}

fn panic_payload_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(msg) = payload.downcast_ref::<&str>() {
        (*msg).to_owned()
    } else if let Some(msg) = payload.downcast_ref::<String>() {
        msg.clone()
    } else {
        "unknown panic payload".to_owned()
    }
}

fn apply_offline_pipewire_volume(
    hub: &ServiceHub,
    node_id: u32,
    volume: f64,
) -> kylver_services::pipewire::PipeWireSnapshot {
    let clamped = kylver_services::pipewire::clamp_volume(volume);
    let pct = kylver_services::pipewire::volume_to_percent(clamped);
    let mut next = hub.pipewire().snapshot();
    for sink in &mut next.sinks {
        if sink.id == node_id {
            sink.volume = clamped;
            sink.volume_pct = pct;
        }
    }
    for source in &mut next.sources {
        if source.id == node_id {
            source.volume = clamped;
            source.volume_pct = pct;
        }
    }
    for stream in &mut next.streams {
        if stream.id == node_id {
            stream.volume = clamped;
            stream.volume_pct = pct;
        }
    }
    hub.pipewire().set_snapshot(next.clone());
    hub.sync_service_snapshots();
    next
}

fn apply_offline_pipewire_muted(
    hub: &ServiceHub,
    node_id: u32,
    explicit: Option<bool>,
) -> kylver_services::pipewire::PipeWireSnapshot {
    let mut next = hub.pipewire().snapshot();
    for sink in &mut next.sinks {
        if sink.id == node_id {
            sink.muted = explicit.unwrap_or(!sink.muted);
        }
    }
    for source in &mut next.sources {
        if source.id == node_id {
            source.muted = explicit.unwrap_or(!source.muted);
        }
    }
    for stream in &mut next.streams {
        if stream.id == node_id {
            stream.muted = explicit.unwrap_or(!stream.muted);
        }
    }
    hub.pipewire().set_snapshot(next.clone());
    hub.sync_service_snapshots();
    next
}

fn extract_str<'a>(params: &'a Value, keys: &[&str]) -> Option<&'a str> {
    extract_str_at(params, keys, 0)
}

fn extract_str_at<'a>(params: &'a Value, keys: &[&str], pos: usize) -> Option<&'a str> {
    if pos == 0
        && let Some(s) = params.as_str()
    {
        return Some(s);
    }
    if let Some(obj) = params.as_object() {
        for key in keys {
            if let Some(s) = obj.get(*key).and_then(Value::as_str) {
                return Some(s);
            }
        }
    }
    if let Some(arr) = params.as_array()
        && let Some(s) = arr.get(pos).and_then(Value::as_str)
    {
        return Some(s);
    }
    None
}

fn extract_u64(params: &Value, keys: &[&str]) -> Option<u64> {
    extract_u64_at(params, keys, 0)
}

fn extract_u64_at(params: &Value, keys: &[&str], pos: usize) -> Option<u64> {
    if pos == 0
        && let Some(v) = params.as_u64()
    {
        return Some(v);
    }
    if let Some(obj) = params.as_object() {
        for key in keys {
            if let Some(v) = obj.get(*key).and_then(Value::as_u64) {
                return Some(v);
            }
        }
    }
    if let Some(arr) = params.as_array()
        && let Some(v) = arr.get(pos).and_then(Value::as_u64)
    {
        return Some(v);
    }
    None
}

fn extract_i64(params: &Value, keys: &[&str]) -> Option<i64> {
    extract_i64_at(params, keys, 0)
}

fn extract_i64_at(params: &Value, keys: &[&str], pos: usize) -> Option<i64> {
    if pos == 0
        && let Some(v) = params.as_i64()
    {
        return Some(v);
    }
    if let Some(obj) = params.as_object() {
        for key in keys {
            if let Some(v) = obj.get(*key).and_then(Value::as_i64) {
                return Some(v);
            }
        }
    }
    if let Some(arr) = params.as_array()
        && let Some(v) = arr.get(pos).and_then(Value::as_i64)
    {
        return Some(v);
    }
    None
}

fn extract_f64(params: &Value, keys: &[&str]) -> Option<f64> {
    extract_f64_at(params, keys, 0)
}

fn extract_f64_at(params: &Value, keys: &[&str], pos: usize) -> Option<f64> {
    if pos == 0
        && let Some(v) = params.as_f64()
    {
        return Some(v);
    }
    if let Some(obj) = params.as_object() {
        for key in keys {
            if let Some(v) = obj.get(*key).and_then(Value::as_f64) {
                return Some(v);
            }
        }
    }
    if let Some(arr) = params.as_array()
        && let Some(v) = arr.get(pos).and_then(Value::as_f64)
    {
        return Some(v);
    }
    None
}

fn extract_bool(params: &Value, keys: &[&str]) -> Option<bool> {
    extract_bool_at(params, keys, 0)
}

fn extract_bool_at(params: &Value, keys: &[&str], pos: usize) -> Option<bool> {
    if pos == 0
        && let Some(v) = params.as_bool()
    {
        return Some(v);
    }
    if let Some(obj) = params.as_object() {
        for key in keys {
            if let Some(v) = obj.get(*key).and_then(Value::as_bool) {
                return Some(v);
            }
        }
    }
    if let Some(arr) = params.as_array()
        && let Some(v) = arr.get(pos).and_then(Value::as_bool)
    {
        return Some(v);
    }
    None
}

fn keyboard_layout_changed(prev: &KeyboardLayoutSnapshot, next: &KeyboardLayoutSnapshot) -> bool {
    prev.active_index != next.active_index
        || prev.active_name != next.active_name
        || prev.active_short_code != next.active_short_code
        || prev.layouts != next.layouts
}

fn parse_json_strict_i32(val: &Value, label: &str) -> HostResult<i32> {
    if let Some(i) = val.as_i64() {
        return i32::try_from(i).map_err(|_| {
            HostError::InvalidArgument(format!("{label} must be a finite 32-bit integer, got {i}"))
        });
    }
    if let Some(u) = val.as_u64() {
        return i32::try_from(u).map_err(|_| {
            HostError::InvalidArgument(format!("{label} must be a finite 32-bit integer, got {u}"))
        });
    }
    if let Some(f) = val.as_f64() {
        if f.is_finite() && f.fract() == 0.0 && f >= f64::from(i32::MIN) && f <= f64::from(i32::MAX)
        {
            return Ok(f as i32);
        }
        return Err(HostError::InvalidArgument(format!(
            "{label} must be a finite 32-bit integer, got {f}"
        )));
    }
    Err(HostError::InvalidArgument(format!(
        "{label} must be a finite 32-bit integer"
    )))
}

fn parse_json_strict_u32(val: &Value, label: &str) -> HostResult<u32> {
    if let Some(u) = val.as_u64() {
        return u32::try_from(u).map_err(|_| {
            HostError::InvalidArgument(format!(
                "{label} must be a non-negative 32-bit integer, got {u}"
            ))
        });
    }
    if let Some(i) = val.as_i64() {
        return u32::try_from(i).map_err(|_| {
            HostError::InvalidArgument(format!(
                "{label} must be a non-negative 32-bit integer, got {i}"
            ))
        });
    }
    if let Some(f) = val.as_f64() {
        if f.is_finite() && f.fract() == 0.0 && f >= 0.0 && f <= f64::from(u32::MAX) {
            return Ok(f as u32);
        }
        return Err(HostError::InvalidArgument(format!(
            "{label} must be a non-negative 32-bit integer, got {f}"
        )));
    }
    Err(HostError::InvalidArgument(format!(
        "{label} must be a non-negative 32-bit integer"
    )))
}

fn parse_switch_keyboard_layout_delta(params: &Value) -> HostResult<i32> {
    match params {
        Value::Null => Ok(1),
        Value::Object(map) => match map.get("delta") {
            Some(Value::Null) => Ok(1),
            Some(v) => parse_json_strict_i32(v, "switch_keyboard_layout delta"),
            None if map.is_empty() => Ok(1),
            None => Err(HostError::InvalidArgument(
                "switch_keyboard_layout expects optional finite 32-bit integer `delta`".to_owned(),
            )),
        },
        Value::Array(arr) => match arr.first() {
            None | Some(Value::Null) => Ok(1),
            Some(v) => parse_json_strict_i32(v, "switch_keyboard_layout delta"),
        },
        other => parse_json_strict_i32(other, "switch_keyboard_layout delta"),
    }
}

fn parse_set_keyboard_layout_index(params: &Value) -> HostResult<u32> {
    let raw = match params {
        Value::Object(map) => map.get("index").ok_or_else(|| {
            HostError::InvalidArgument(
                "set_keyboard_layout requires non-negative integer `index`".to_owned(),
            )
        })?,
        Value::Array(arr) => arr.first().ok_or_else(|| {
            HostError::InvalidArgument(
                "set_keyboard_layout requires non-negative integer `index`".to_owned(),
            )
        })?,
        Value::Null => {
            return Err(HostError::InvalidArgument(
                "set_keyboard_layout requires non-negative integer `index`".to_owned(),
            ));
        }
        other => other,
    };
    parse_json_strict_u32(raw, "set_keyboard_layout index")
}

fn current_night_light_snapshot(snap: &ShellSnapshot) -> NightLightSnapshot {
    snap.compositor
        .raw()
        .night_light
        .clone()
        .unwrap_or_else(|| NightLightSnapshot {
            enabled: snap.monitor.night_light_enabled,
            active: snap.monitor.night_light_enabled,
            mode: if snap.monitor.night_light_enabled {
                "manual".to_owned()
            } else {
                "off".to_owned()
            },
            effective_kelvin: if snap.monitor.night_light_enabled {
                snap.monitor.night_light_kelvin
            } else {
                NightLightSnapshot::default().effective_kelvin
            },
            target_night_kelvin: snap.monitor.night_light_kelvin,
            ..NightLightSnapshot::default()
        })
}

fn monitor_brightness_entry_to_json(entry: &kylver_services::MonitorBrightnessEntry) -> Value {
    json!({
        "connector": entry.output_name,
        "output_name": entry.output_name,
        "available": entry.available,
        "percent": entry.percent,
        "backend": entry.backend,
        "device": entry.device,
    })
}

fn charge_limit_response_json(limit: &kylver_services::ChargeLimitSnapshot) -> Value {
    json!({
        "ok": true,
        "charge_limit": limit,
        "supported": limit.supported,
        "writable": limit.writable,
        "enabled": limit.enabled,
        "percent": limit.percent,
        "top_up_active": limit.top_up_active,
        "device": limit.device,
    })
}

fn now_unix_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

fn parse_json_strict_i64(val: &Value, label: &str) -> HostResult<i64> {
    if let Some(i) = val.as_i64() {
        return Ok(i);
    }
    if let Some(u) = val.as_u64() {
        return i64::try_from(u).map_err(|_| {
            HostError::InvalidArgument(format!("{label} must be a finite 64-bit integer, got {u}"))
        });
    }
    if let Some(f) = val.as_f64() {
        const MIN_I64_F64: f64 = -9_223_372_036_854_775_808.0;
        const TWO_POW_63_F64: f64 = 9_223_372_036_854_775_808.0;
        if f.is_finite() && f.fract() == 0.0 && (MIN_I64_F64..TWO_POW_63_F64).contains(&f) {
            return Ok(f as i64);
        }
        return Err(HostError::InvalidArgument(format!(
            "{label} must be a finite 64-bit integer, got {f}"
        )));
    }
    Err(HostError::InvalidArgument(format!(
        "{label} must be a finite 64-bit integer"
    )))
}

fn parse_media_seek_offset_json(params: &Value) -> HostResult<i64> {
    let raw = match params {
        Value::Object(map) => ["offset_us", "offset", "delta_us", "delta"]
            .iter()
            .find_map(|k| map.get(*k))
            .ok_or_else(|| {
                HostError::InvalidArgument("media.seek requires finite `offset_us`".to_owned())
            })?,
        Value::Array(arr) => arr.first().ok_or_else(|| {
            HostError::InvalidArgument("media.seek requires finite `offset_us`".to_owned())
        })?,
        Value::Null => {
            return Err(HostError::InvalidArgument(
                "media.seek requires finite `offset_us`".to_owned(),
            ));
        }
        other => other,
    };
    parse_json_strict_i64(raw, "media.seek offset_us")
}

fn parse_media_position_json(params: &Value) -> HostResult<i64> {
    let raw = match params {
        Value::Object(map) => ["position_us", "position"]
            .iter()
            .find_map(|k| map.get(*k))
            .ok_or_else(|| {
                HostError::InvalidArgument(
                    "media.set_position requires non-negative finite `position_us`".to_owned(),
                )
            })?,
        Value::Array(arr) => arr.first().ok_or_else(|| {
            HostError::InvalidArgument(
                "media.set_position requires non-negative finite `position_us`".to_owned(),
            )
        })?,
        Value::Null => {
            return Err(HostError::InvalidArgument(
                "media.set_position requires non-negative finite `position_us`".to_owned(),
            ));
        }
        other => other,
    };
    let parsed = parse_json_strict_i64(raw, "media.set_position position_us")?;
    if parsed < 0 {
        return Err(HostError::InvalidArgument(format!(
            "media.set_position position_us must be non-negative, got {parsed}"
        )));
    }
    Ok(parsed)
}

fn parse_theme_preview_slug(params: &Value) -> HostResult<Option<String>> {
    let raw = match params {
        Value::Null => return Ok(None),
        Value::String(s) => {
            let trimmed = s.trim();
            return Ok((!trimmed.is_empty()).then(|| trimmed.to_owned()));
        }
        Value::Array(arr) => match arr.first() {
            None | Some(Value::Null) => return Ok(None),
            Some(v) => v,
        },
        Value::Object(map) => {
            if map.is_empty() {
                return Ok(None);
            }
            match ["slug", "preset", "name", "theme"]
                .iter()
                .find_map(|k| map.get(*k))
            {
                None | Some(Value::Null) => return Ok(None),
                Some(v) => v,
            }
        }
        other => other,
    };
    match raw {
        Value::Null => Ok(None),
        Value::String(s) => {
            let trimmed = s.trim();
            Ok((!trimmed.is_empty()).then(|| trimmed.to_owned()))
        }
        other => Err(HostError::InvalidArgument(format!(
            "theme.preview_colors expects optional string slug, got {other}"
        ))),
    }
}

fn parse_power_charge_limit_params(params: &Value) -> HostResult<(bool, Option<u8>)> {
    let (raw_enabled, raw_percent) = match params {
        Value::Bool(_) => (params, None),
        Value::Array(arr) => {
            let enabled = arr.first().ok_or_else(|| {
                HostError::InvalidArgument(
                    "power.set_charge_limit requires boolean `enabled`".to_owned(),
                )
            })?;
            let pct = arr.get(1).filter(|v| !v.is_null());
            (enabled, pct)
        }
        Value::Object(map) => {
            let enabled = map.get("enabled").ok_or_else(|| {
                HostError::InvalidArgument(
                    "power.set_charge_limit requires boolean `enabled`".to_owned(),
                )
            })?;
            let pct = map.get("percent").filter(|v| !v.is_null());
            (enabled, pct)
        }
        _ => {
            return Err(HostError::InvalidArgument(
                "power.set_charge_limit requires boolean `enabled` and optional `percent` (50..=95)"
                    .to_owned(),
            ));
        }
    };
    let enabled = raw_enabled.as_bool().ok_or_else(|| {
        HostError::InvalidArgument(format!(
            "power.set_charge_limit expects boolean `enabled`, got {raw_enabled}"
        ))
    })?;
    let percent = match raw_percent {
        None => None,
        Some(v) => {
            let parsed = parse_json_strict_u32(v, "power.set_charge_limit percent")?;
            if !(u32::from(kylver_services::MIN_CHARGE_LIMIT_PERCENT)
                ..=u32::from(kylver_services::MAX_CHARGE_LIMIT_PERCENT))
                .contains(&parsed)
            {
                return Err(HostError::InvalidArgument(format!(
                    "power.set_charge_limit percent must be in {}..={}, got {parsed}",
                    kylver_services::MIN_CHARGE_LIMIT_PERCENT,
                    kylver_services::MAX_CHARGE_LIMIT_PERCENT
                )));
            }
            Some(parsed as u8)
        }
    };
    Ok((enabled, percent))
}

fn parse_clipboard_clear_include_pinned_json(params: &Value) -> HostResult<bool> {
    match params {
        Value::Null => Ok(false),
        Value::Bool(b) => Ok(*b),
        Value::Array(arr) => match arr.first() {
            None | Some(Value::Null) => Ok(false),
            Some(Value::Bool(b)) => Ok(*b),
            Some(other) => Err(HostError::InvalidArgument(format!(
                "clipboard.clear expects optional boolean `include_pinned`, got {other}"
            ))),
        },
        Value::Object(map) => match map.get("include_pinned") {
            None | Some(Value::Null) => Ok(false),
            Some(Value::Bool(b)) => Ok(*b),
            Some(other) => Err(HostError::InvalidArgument(format!(
                "clipboard.clear expects optional boolean `include_pinned`, got {other}"
            ))),
        },
        other => Err(HostError::InvalidArgument(format!(
            "clipboard.clear expects optional boolean `include_pinned`, got {other}"
        ))),
    }
}

fn zeroize_json_value(value: &mut Value) {
    match value {
        Value::String(s) => s.zeroize(),
        Value::Array(items) => {
            for item in items {
                zeroize_json_value(item);
            }
        }
        Value::Object(map) => {
            for v in map.values_mut() {
                zeroize_json_value(v);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

fn extract_string_list(value: Option<&Value>) -> Option<Vec<String>> {
    match value? {
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                if let Some(s) = item.as_str() {
                    out.push(s.to_owned());
                }
            }
            Some(out)
        }
        Value::String(single) => Some(vec![single.clone()]),
        _ => None,
    }
}

/// Checks whether any [`ServiceSlice`] revision changed between `prev` and `next`.
#[must_use]
pub fn slices_changed(prev: &SliceRevisions, next: &SliceRevisions) -> bool {
    !next.changed_slices(prev).is_empty()
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use kylver_services::ServiceHub;
    use tempfile::TempDir;

    use super::*;

    fn make_bridge() -> (RealHostBridge, ServiceHub, mpsc::Receiver<ShellAction>) {
        let hub = ServiceHub::offline();
        let (tx, rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);
        let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
        let bridge =
            RealHostBridge::new(hub.clone(), dispatcher, popups).with_offline_io_sandbox(true);
        (bridge, hub, rx)
    }

    #[test]
    fn service_read_covers_all_fifteen_domains() {
        let (bridge, _hub, _rx) = make_bridge();
        let domains = [
            ServiceDomain::Compositor,
            ServiceDomain::Theme,
            ServiceDomain::Clock,
            ServiceDomain::Config,
            ServiceDomain::Launcher,
            ServiceDomain::Tray,
            ServiceDomain::Media,
            ServiceDomain::Network,
            ServiceDomain::Power,
            ServiceDomain::PipeWire,
            ServiceDomain::Idle,
            ServiceDomain::Fcitx5,
            ServiceDomain::Bluetooth,
            ServiceDomain::Clipboard,
            ServiceDomain::Notifications,
        ];
        for domain in domains {
            let val = bridge
                .service_read(domain)
                .unwrap_or_else(|e| panic!("service_read({domain:?}) failed: {e}"));
            assert!(
                val.is_object(),
                "expected JSON object for domain {domain:?}, got {val:?}"
            );
        }
    }

    #[test]
    fn service_call_routes_compositor_launcher_and_theme_to_dispatcher() {
        let (bridge, _hub, rx) = make_bridge();

        bridge
            .service_call(
                "test-ext",
                ServiceDomain::Compositor,
                "switch_workspace",
                json!({ "workspace": 3 }),
            )
            .expect("switch_workspace");
        assert_eq!(
            rx.try_recv().expect("ws action"),
            ShellAction::SwitchWorkspace(3)
        );

        bridge
            .service_call(
                "test-ext",
                ServiceDomain::Compositor,
                "cycle_layout",
                json!({}),
            )
            .expect("cycle_layout");
        assert_eq!(
            rx.try_recv().expect("layout action"),
            ShellAction::CycleLayout
        );

        bridge
            .service_call(
                "test-ext",
                ServiceDomain::Compositor,
                "focus_window",
                json!({ "window_id": 42 }),
            )
            .expect("focus_window");
        assert_eq!(
            rx.try_recv().expect("focus action"),
            ShellAction::FocusWindow(42)
        );

        bridge
            .service_call(
                "test-ext",
                ServiceDomain::Launcher,
                "show",
                json!({ "route": "apps" }),
            )
            .expect("launcher show");
        assert_eq!(
            rx.try_recv().expect("launcher action"),
            ShellAction::ShowLauncher(Some("apps".to_owned()))
        );

        bridge
            .service_call("test-ext", ServiceDomain::Theme, "reload", json!({}))
            .expect("theme reload");
        assert_eq!(
            rx.try_recv().expect("reload action"),
            ShellAction::ReloadTheme
        );
    }

    #[test]
    fn service_call_routes_notifications_and_clipboard_to_offline_hub() {
        let (bridge, hub, _rx) = make_bridge();

        let id = bridge
            .notifications_send_test("notif-ext")
            .expect("send_test");
        assert!(id > 0);

        let dnd_after = bridge
            .service_call(
                "notif-ext",
                ServiceDomain::Notifications,
                "toggle_dnd",
                json!({}),
            )
            .expect("toggle_dnd");
        assert_eq!(dnd_after, json!(true));
        assert!(hub.notifications().is_dnd());

        let dismissed = bridge
            .service_call(
                "notif-ext",
                ServiceDomain::Notifications,
                "dismiss",
                json!({ "id": id }),
            )
            .expect("dismiss");
        assert_eq!(dismissed, json!(true));

        bridge
            .service_call(
                "clip-ext",
                ServiceDomain::Clipboard,
                "copy",
                json!({ "text": "hello kylver" }),
            )
            .expect("clipboard copy");
        let list = bridge
            .service_call("clip-ext", ServiceDomain::Clipboard, "list", json!({}))
            .expect("clipboard list");
        assert!(
            list.as_array()
                .is_some_and(|arr| arr.iter().any(|e| e["text"] == "hello kylver"))
        );
    }

    #[test]
    fn ui_commands_toggle_panel_modal_hud_and_toast() {
        let (bridge, hub, rx) = make_bridge();

        let open_res = bridge
            .ui_command(
                "clock",
                UiCommand::TogglePanel {
                    panel_id: Some("clock".to_owned()),
                    monitor: None,
                },
            )
            .expect("open panel");
        assert_eq!(open_res["visible"], json!(true));
        assert_eq!(
            bridge
                .popups()
                .lock()
                .expect("popups lock")
                .active_popout_owner(),
            Some("clock")
        );
        assert_eq!(
            rx.try_recv().expect("show panel"),
            ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned())
        );
        assert_eq!(rx.try_recv().expect("redraw"), ShellAction::RequestRedraw);

        let close_res = bridge
            .ui_command(
                "clock",
                UiCommand::TogglePanel {
                    panel_id: Some("clock".to_owned()),
                    monitor: None,
                },
            )
            .expect("toggle off panel");
        assert_eq!(close_res["visible"], json!(false));
        assert_eq!(
            rx.try_recv().expect("hide panel"),
            ShellAction::HidePanel(LUAU_PANEL_SURFACE_ID.to_owned())
        );
        assert_eq!(rx.try_recv().expect("redraw"), ShellAction::RequestRedraw);

        bridge
            .ui_command(
                "picker",
                UiCommand::OpenModal {
                    modal_id: "picker".to_owned(),
                    args: json!({ "query": "nord" }),
                    monitor: None,
                },
            )
            .expect("open modal");
        assert!(bridge.active_modal().is_active("picker"));
        assert_eq!(
            rx.try_recv().expect("show modal"),
            ShellAction::ShowPanel(LUAU_MODAL_SURFACE_ID.to_owned())
        );
        assert_eq!(rx.try_recv().expect("redraw"), ShellAction::RequestRedraw);

        bridge
            .ui_command(
                "picker",
                UiCommand::CloseModal {
                    modal_id: Some("picker".to_owned()),
                    reason: Some("escape".to_owned()),
                },
            )
            .expect("close modal");
        assert!(!bridge.active_modal().is_open());
        assert_eq!(
            rx.try_recv().expect("hide modal"),
            ShellAction::HidePanel(LUAU_MODAL_SURFACE_ID.to_owned())
        );
        assert_eq!(rx.try_recv().expect("redraw"), ShellAction::RequestRedraw);

        bridge
            .ui_command(
                "osd",
                UiCommand::Custom {
                    name: "show_toast".to_owned(),
                    payload: json!({ "summary": "Volume", "body": "80%" }),
                },
            )
            .expect("show toast");
        assert_eq!(hub.notifications().snapshot().active_toasts.len(), 1);
    }

    #[test]
    fn discovery_helpers_follow_precedence_rules() {
        let tmp = TempDir::new().expect("tempdir");
        let env_dir = tmp.path().join("from-env");
        let exe_prefix_dir = tmp.path().join("prefix/share/kylver/extensions");
        let exe_dir = tmp.path().join("prefix/bin");
        let home_dir = tmp.path().join("home/alice");
        let data_home_ext = home_dir.join(".local/share/kylver/extensions");
        let xdg_hi_share = tmp.path().join("opt/hi/share");
        let xdg_lo_share = tmp.path().join("opt/lo/share");
        let xdg_hi_ext = xdg_hi_share.join("kylver/extensions");
        let xdg_lo_ext = xdg_lo_share.join("kylver/extensions");
        let cwd_repo = tmp.path().join("repo");
        let cwd_ext = cwd_repo.join("extensions");
        let dev_exe_dir = tmp.path().join("devtree/target/debug");
        let dev_exe_ext = tmp.path().join("devtree/extensions");

        std::fs::create_dir_all(&env_dir).expect("mkdir env");
        std::fs::create_dir_all(&exe_prefix_dir).expect("mkdir prefix");
        std::fs::create_dir_all(&exe_dir).expect("mkdir exe");
        std::fs::create_dir_all(&data_home_ext).expect("mkdir data_home");
        std::fs::create_dir_all(&xdg_hi_ext).expect("mkdir xdg_hi");
        std::fs::create_dir_all(&xdg_lo_ext).expect("mkdir xdg_lo");
        std::fs::create_dir_all(&cwd_ext).expect("mkdir cwd");
        std::fs::create_dir_all(&dev_exe_dir).expect("mkdir dev_exe_dir");
        std::fs::create_dir_all(&dev_exe_ext).expect("mkdir dev_exe_ext");

        let xdg_data_dirs = format!("{}:{}", xdg_hi_share.display(), xdg_lo_share.display());
        let empty_xdg_data_dir = tmp.path().join("empty-xdg-share").display().to_string();

        // 1. KYLVER_EXTENSIONS_DIR wins over everything.
        let full_env = kylver_tokens::XdgEnv {
            home: Some(home_dir.clone()),
            xdg_data_dirs: Some(xdg_data_dirs.clone()),
            exe_dir: Some(exe_dir.clone()),
            cwd: Some(cwd_repo.clone()),
            ..kylver_tokens::XdgEnv::default()
        };
        assert_eq!(
            discover_bundled_extensions_dir_with(&full_env, Some(&env_dir)),
            Some(env_dir)
        );

        // 2. <exe_dir>/../share/kylver/extensions wins over XDG_DATA_HOME / XDG_DATA_DIRS.
        assert_eq!(
            discover_bundled_extensions_dir_with(&full_env, None),
            Some(exe_dir.join("../share/kylver/extensions"))
        );

        // 3. $XDG_DATA_HOME/kylver/extensions wins over $XDG_DATA_DIRS when prefix lacks extensions.
        let no_prefix_env = kylver_tokens::XdgEnv {
            exe_dir: None,
            ..full_env.clone()
        };
        assert_eq!(
            discover_bundled_extensions_dir_with(&no_prefix_env, None),
            Some(data_home_ext)
        );

        // 4. $XDG_DATA_DIRS in descending XDG order (hi before lo) wins over ./extensions.
        let xdg_only_env = kylver_tokens::XdgEnv {
            home: Some(tmp.path().join("home/empty")),
            xdg_data_dirs: Some(xdg_data_dirs),
            exe_dir: None,
            cwd: Some(cwd_repo.clone()),
            ..kylver_tokens::XdgEnv::default()
        };
        assert_eq!(
            discover_bundled_extensions_dir_with(&xdg_only_env, None),
            Some(xdg_hi_ext)
        );

        let xdg_lo_only_env = kylver_tokens::XdgEnv {
            xdg_data_dirs: Some(xdg_lo_share.display().to_string()),
            ..xdg_only_env.clone()
        };
        assert_eq!(
            discover_bundled_extensions_dir_with(&xdg_lo_only_env, None),
            Some(xdg_lo_ext)
        );

        // 5. ./extensions (cwd) when no data dirs match.
        let cwd_only_env = kylver_tokens::XdgEnv {
            home: None,
            xdg_data_dirs: Some(empty_xdg_data_dir.clone()),
            exe_dir: Some(dev_exe_dir.clone()),
            cwd: Some(cwd_repo),
            ..kylver_tokens::XdgEnv::default()
        };
        assert_eq!(
            discover_bundled_extensions_dir_with(&cwd_only_env, None),
            Some(cwd_ext)
        );

        // 6. <exe_dir>/../../extensions fallback when cwd lacks extensions.
        let dev_fallback_env = kylver_tokens::XdgEnv {
            home: None,
            xdg_data_dirs: Some(empty_xdg_data_dir),
            exe_dir: Some(dev_exe_dir.clone()),
            cwd: Some(tmp.path().join("no-extensions-cwd")),
            ..kylver_tokens::XdgEnv::default()
        };
        assert_eq!(
            discover_bundled_extensions_dir_with(&dev_fallback_env, None),
            Some(dev_exe_dir.join("../../extensions"))
        );

        assert_eq!(
            discover_user_extensions_dir_with(
                Some(Path::new("/tmp/xdg-cfg")),
                Some(Path::new("/tmp/home")),
            ),
            Some(PathBuf::from("/tmp/xdg-cfg/kylver/extensions"))
        );
        assert_eq!(
            discover_user_extensions_dir_with(None, Some(Path::new("/tmp/home"))),
            Some(PathBuf::from("/tmp/home/.config/kylver/extensions"))
        );
    }

    #[test]
    fn fs_helpers_enforce_path_safety_and_roundtrip() {
        let (bridge, _hub, _rx) = make_bridge();
        let tmp = TempDir::new().expect("tempdir");
        let file_path = tmp.path().join("data.txt");
        let path_str = file_path.to_string_lossy().into_owned();

        bridge
            .fs_write_atomic("test", &path_str, b"kylver-luau")
            .expect("write atomic");
        assert!(bridge.fs_exists("test", &path_str).expect("exists"));
        assert_eq!(
            bridge.fs_read("test", &path_str).expect("read"),
            "kylver-luau"
        );

        let traversal = bridge.fs_read("test", "/tmp/../etc/passwd");
        assert!(matches!(traversal, Err(HostError::InvalidArgument(_))));
    }

    #[test]
    fn fs_read_bytes_rejects_non_regular_files_and_oversized_files() {
        let (bridge, _hub, _rx) = make_bridge();
        let tmp = TempDir::new().expect("tempdir");

        // Directory is not a regular file -> must be rejected.
        let dir_path = tmp.path().to_string_lossy().into_owned();
        let dir_err = bridge.fs_read_bytes("test", &dir_path);
        assert!(matches!(dir_err, Err(HostError::InvalidArgument(_))));

        // Regular file larger than MAX_FS_READ_BYTES -> must be rejected.
        let big_path = tmp.path().join("too-large.bin");
        let file = File::create(&big_path).expect("create big file");
        file.set_len(MAX_FS_READ_BYTES + 16)
            .expect("extend big file");
        drop(file);
        let big_err = bridge.fs_read_bytes("test", &big_path.to_string_lossy());
        assert!(matches!(big_err, Err(HostError::InvalidArgument(_))));
    }

    #[test]
    fn wire_service_events_does_not_deadlock_when_extension_mutates_services() {
        let (bridge, hub, _rx) = make_bridge();
        let bridge = Arc::new(bridge);
        let tmp = TempDir::new().expect("tempdir");
        let ext_dir = tmp.path().join("mutator");
        std::fs::create_dir_all(&ext_dir).expect("mkdir");
        std::fs::write(
            ext_dir.join("manifest.toml"),
            r#"
id = "test.mutator"
name = "Mutator"
version = "0.1.0"
kinds = ["bar"]
capabilities = ["notifications", "clipboard"]
"#,
        )
        .expect("manifest");
        std::fs::write(
            ext_dir.join("init.luau"),
            r#"
local ext = {}
function ext.init()
    shell.notifications.on_change()
    shell.clipboard.on_change()
    return { notif_events = 0, clip_events = 0 }
end
function ext.on_event(state, topic, _payload)
    if topic == "notifications.changed" then
        state.notif_events = (state.notif_events or 0) + 1
    elseif topic == "clipboard.changed" then
        state.clip_events = (state.clip_events or 0) + 1
    end
end
function ext.on_action(_state, action, _payload)
    if action == "mutate" then
        shell.notifications.send_test()
        shell.clipboard.copy("deadlock-free")
    end
end
function ext.render_bar(state, _ctx)
    return ui.text(string.format("n=%d,c=%d", state.notif_events or 0, state.clip_events or 0))
end
return ext
"#,
        )
        .expect("script");

        let ext_mgr = Arc::new(Mutex::new(ExtensionManager::with_dirs(
            Arc::clone(&bridge) as Arc<dyn HostBridge>,
            Some(tmp.path().to_path_buf()),
            None,
        )));
        bridge.attach_extensions(&ext_mgr);
        {
            let mut mgr = ext_mgr.lock().expect("ext lock");
            assert!(mgr.discover_and_load().is_empty());
        }

        let guard =
            wire_service_events_to_extensions(&hub, Arc::clone(&ext_mgr), ShellDispatcher::noop());

        // Dispatch action while holding the ExtensionManager mutex; previously this self-deadlocked
        // inside ServiceHub's synchronous subscriber callback.
        {
            let mut mgr = ext_mgr.lock().expect("ext lock");
            mgr.dispatch_action("test.mutator", "mutate", json!({}))
                .expect("dispatch mutate");
        }

        // Wait briefly for the async event worker thread to deliver both events.
        let bar_ctx = kylver_luau::MonitorCtx {
            monitor_name: "eDP-1".to_owned(),
            width: 1440,
            height: 900,
            scale: 1.0,
            bar_position: "top".to_owned(),
            bar_thickness: 32.0,
            font_scale: 1.0,
            vertical: false,
            panel_open: false,
            fullscreen: false,
            reduce_motion: true,
        };
        let mut saw_events = false;
        for _ in 0..40 {
            let rendered = {
                let mut mgr = ext_mgr.lock().expect("ext lock");
                mgr.render_bar("test.mutator", &bar_ctx)
            };
            if let Some(kylver_luau::ViewNode::Text { text, .. }) = rendered
                && text.contains("n=1")
                && text.contains("c=1")
            {
                saw_events = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(
            saw_events,
            "async event worker must deliver notifications.changed and clipboard.changed without deadlock"
        );
        drop(guard);
    }

    #[test]
    fn modal_open_and_close_from_luau_callback_do_not_deadlock() {
        let (bridge, _hub, _rx) = make_bridge();
        let bridge = Arc::new(bridge);
        let tmp = TempDir::new().expect("tempdir");

        // Target modal extension with a command alias.
        let modal_dir = tmp.path().join("theme-picker");
        std::fs::create_dir_all(&modal_dir).expect("mkdir modal");
        std::fs::write(
            modal_dir.join("manifest.toml"),
            r#"
id = "test.picker"
name = "Picker"
version = "0.1.0"
kinds = ["modal"]

[modal]
commands = ["pick-theme"]
placement = "center"
width = 520
height = 400
"#,
        )
        .expect("modal manifest");
        std::fs::write(
            modal_dir.join("init.luau"),
            r#"
local ext = {}
function ext.init()
    return { opens = 0, closes = 0 }
end
function ext.on_open(state, _args, _ctx)
    state.opens = (state.opens or 0) + 1
end
function ext.on_close(state, _reason)
    state.closes = (state.closes or 0) + 1
end
function ext.render_modal(state, _ctx)
    return ui.text(string.format("o=%d,c=%d", state.opens or 0, state.closes or 0))
end
return ext
"#,
        )
        .expect("modal script");

        // Caller bar extension that opens and closes the modal from inside on_action.
        let caller_dir = tmp.path().join("caller");
        std::fs::create_dir_all(&caller_dir).expect("mkdir caller");
        std::fs::write(
            caller_dir.join("manifest.toml"),
            r#"
id = "test.caller"
name = "Caller"
version = "0.1.0"
kinds = ["bar"]
capabilities = ["ui"]
"#,
        )
        .expect("caller manifest");
        std::fs::write(
            caller_dir.join("init.luau"),
            r#"
local ext = {}
function ext.on_action(_state, action, _payload)
    if action == "open" then
        shell.ui.open_modal("pick-theme", { preset = "nord" })
    elseif action == "close" then
        shell.ui.close_modal("pick-theme", "done")
    end
end
return ext
"#,
        )
        .expect("caller script");

        let ext_mgr = Arc::new(Mutex::new(ExtensionManager::with_dirs(
            Arc::clone(&bridge) as Arc<dyn HostBridge>,
            Some(tmp.path().to_path_buf()),
            None,
        )));
        bridge.attach_extensions(&ext_mgr);
        {
            let mut mgr = ext_mgr.lock().expect("ext lock");
            assert!(mgr.discover_and_load().is_empty());
            bridge.refresh_modal_cache_from(&mgr);
        }

        // Open modal via command alias from inside Luau on_action (while ExtensionManager lock is held).
        {
            let mut mgr = ext_mgr.lock().expect("ext lock");
            mgr.dispatch_action("test.caller", "open", json!({}))
                .expect("dispatch open");
        }
        let active = bridge.active_modal().get().expect("modal should be active");
        assert_eq!(active.ext_id, "test.picker");
        assert_eq!(active.spec.width, Some(520.0));
        assert_eq!(active.spec.height, Some(400.0));

        // Wait for deferred on_modal_open to run.
        let modal_ctx = ModalCtx {
            monitor_name: "eDP-1".to_owned(),
            monitor_width: 1440,
            monitor_height: 900,
            scale: 1.0,
            font_scale: 1.0,
            corner_radius: 10.0,
            reduce_motion: true,
            is_light: false,
            args: json!({}),
            open_generation: 1,
        };
        let mut saw_open = false;
        for _ in 0..40 {
            let rendered = {
                let mut mgr = ext_mgr.lock().expect("ext lock");
                mgr.render_modal("test.picker", &modal_ctx)
            };
            if let Some(kylver_luau::ViewNode::Text { text, .. }) = rendered
                && text.contains("o=1")
            {
                saw_open = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(saw_open, "deferred on_modal_open must run cleanly");

        // Close modal via command alias from inside Luau on_action.
        {
            let mut mgr = ext_mgr.lock().expect("ext lock");
            mgr.dispatch_action("test.caller", "close", json!({}))
                .expect("dispatch close");
        }
        assert!(!bridge.active_modal().is_open());

        let mut saw_close = false;
        for _ in 0..40 {
            let rendered = {
                let mut mgr = ext_mgr.lock().expect("ext lock");
                mgr.render_modal("test.picker", &modal_ctx)
            };
            if let Some(kylver_luau::ViewNode::Text { text, .. }) = rendered
                && text.contains("c=1")
            {
                saw_close = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(saw_close, "deferred on_modal_close must run cleanly");
    }

    #[test]
    fn one_shot_after_ms_timers_prune_after_completion() {
        let (bridge, _hub, _rx) = make_bridge();
        let bridge = Arc::new(bridge);
        let ext_mgr = Arc::new(Mutex::new(ExtensionManager::with_dirs(
            Arc::clone(&bridge) as Arc<dyn HostBridge>,
            None,
            None,
        )));
        bridge.attach_extensions(&ext_mgr);

        // Schedule MAX_TIMERS_PER_EXT one-shot timers with minimum delay (50ms).
        for idx in 0..MAX_TIMERS_PER_EXT {
            let id = bridge
                .timer_schedule(
                    "timer.ext",
                    TimerSpec::AfterMs {
                        delay_ms: 50,
                        topic: format!("tick.{idx}"),
                    },
                )
                .expect("schedule first wave");
            assert!(id.starts_with("timer:timer.ext:"));
        }

        // Wait for one-shot tasks to fire and remove themselves.
        let mut drained = false;
        for _ in 0..40 {
            if bridge.timers.lock().expect("timers lock").is_empty() {
                drained = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(drained, "completed AfterMs timers must be removed from map");

        // Scheduling additional timers must succeed without hitting MAX_TIMERS_PER_EXT.
        let next_id = bridge
            .timer_schedule(
                "timer.ext",
                TimerSpec::AfterMs {
                    delay_ms: 50,
                    topic: "tick.after".to_owned(),
                },
            )
            .expect("schedule after prune");
        assert!(bridge.timer_cancel("timer.ext", &next_id).expect("cancel"));
    }

    #[test]
    fn open_settings_ui_and_launcher_calls_dispatch_open_settings_action() {
        let (tx, rx) = mpsc::channel();
        let hub = ServiceHub::offline();
        let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
        let bridge = RealHostBridge::new(hub, ShellDispatcher::from_mpsc(tx), popups)
            .with_offline_io_sandbox(true);

        let res1 = bridge
            .ui_command(
                "kylver.notifications",
                UiCommand::Custom {
                    name: "open_settings".to_owned(),
                    payload: json!({ "page": "notifications" }),
                },
            )
            .expect("ui open_settings");
        assert_eq!(res1["ok"], true);

        let res2 = bridge
            .service_call(
                "kylver.launcher",
                ServiceDomain::Launcher,
                "settings",
                json!({ "page": "appearance" }),
            )
            .expect("launcher settings");
        assert_eq!(res2["ok"], true);

        let res3 = bridge
            .service_call(
                "kylver.launcher",
                ServiceDomain::Launcher,
                "settings",
                json!({}),
            )
            .expect("launcher settings bare");
        assert_eq!(res3["ok"], true);

        assert_eq!(
            rx.try_recv().expect("action 1"),
            ShellAction::OpenSettings(Some("notifications".to_owned()))
        );
        assert_eq!(
            rx.try_recv().expect("action 2"),
            ShellAction::OpenSettings(Some("appearance".to_owned()))
        );
        assert_eq!(
            rx.try_recv().expect("action 3"),
            ShellAction::OpenSettings(None)
        );
    }

    #[test]
    fn sync_extensions_config_applies_disabled_list_and_setting_overrides_on_startup_and_reload() {
        use kylver_luau::NoopHostBridge;
        use kylver_services::ServicePaths;
        use tempfile::TempDir;

        let tmp = TempDir::new().expect("tempdir");
        let ext_root = tmp.path().join("extensions");
        let ext_dir = ext_root.join("sample");
        std::fs::create_dir_all(&ext_dir).expect("mkdir");
        std::fs::write(
            ext_dir.join("manifest.toml"),
            r#"
id = "test.sample"
name = "Sample"
version = "0.1.0"
kinds = ["bar"]
[defaults]
label = "default"
"#,
        )
        .expect("manifest");
        std::fs::write(
            ext_dir.join("init.luau"),
            r#"
local M = {}
function M.init()
    return { label = "default" }
end
function M.on_config_changed(state, cfg)
    state.label = cfg.label or state.label
end
function M.render_bar(state, _ctx)
    return ui.text(state.label)
end
return M
"#,
        )
        .expect("script");

        let mut mgr = ExtensionManager::with_dirs(Arc::new(NoopHostBridge), Some(ext_root), None);
        assert!(mgr.discover_and_load().is_empty());

        // 1. Startup sync disables extensions listed in `[extensions] disabled`.
        let mut ext_cfg = ExtensionsConfig::default();
        ext_cfg.set_disabled("test.sample", true);
        assert!(sync_extensions_config(&mut mgr, &ext_cfg));
        assert!(matches!(
            mgr.extension_status("test.sample"),
            Some(ExtensionStatus::Disabled)
        ));

        // 2. Live ServiceHub config update re-enables and pushes setting overrides via
        //    `wire_service_events_to_extensions`.
        let hub = ServiceHub::with_paths(ServicePaths::in_dir(tmp.path()));
        let ext_mgr = Arc::new(Mutex::new(mgr));
        let _guard =
            wire_service_events_to_extensions(&hub, Arc::clone(&ext_mgr), ShellDispatcher::noop());
        hub.update_config(|cfg| {
            cfg.extensions.set_disabled("test.sample", false);
            let _ =
                cfg.extensions
                    .set_extension_setting("test.sample", "label", json!("persisted"));
        })
        .expect("update config");

        let mut active_with_override = false;
        for _ in 0..40 {
            let mut locked = ext_mgr.lock().expect("lock");
            if matches!(
                locked.extension_status("test.sample"),
                Some(ExtensionStatus::Active)
            ) && let Some(node) =
                locked.render_bar("test.sample", &kylver_luau::MonitorCtx::default())
            {
                let rendered = serde_json::to_string(&node).unwrap_or_default();
                if rendered.contains("persisted") {
                    active_with_override = true;
                    break;
                }
            }
            drop(locked);
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            active_with_override,
            "config reload must re-enable extension and deliver persisted settings"
        );
    }

    #[test]
    fn pipewire_positional_multi_args_and_try_block_on_panic_isolation() {
        let (bridge, hub, _rx) = make_bridge();
        let bridge = bridge.with_offline_io_sandbox(true);

        // Seed a realistic PipeWire snapshot with sink id 42 (at 50%) and stream id 99 (at 80%).
        let mut pw = kylver_services::pipewire::PipeWireSnapshot {
            available: true,
            default_sink_id: Some(42),
            ..Default::default()
        };
        pw.sinks.push(kylver_services::pipewire::AudioDevice {
            id: 42,
            name: "alsa_output.test".to_owned(),
            description: "Test Speakers".to_owned(),
            volume: 0.50,
            volume_pct: 50,
            muted: false,
            is_default: true,
            active_port: None,
            profile: None,
            state: "RUNNING".to_owned(),
        });
        pw.streams.push(kylver_services::pipewire::AudioStream {
            id: 99,
            name: "Music".to_owned(),
            description: "Music Player".to_owned(),
            app_name: Some("Music".to_owned()),
            sec_pid: None,
            direction: kylver_services::pipewire::AudioStreamDirection::Playback,
            volume: 0.80,
            volume_pct: 80,
            muted: false,
            state: "RUNNING".to_owned(),
        });
        hub.pipewire().set_snapshot(pw);
        hub.sync_service_snapshots();

        // Luau `shell.pipewire.set_volume(42, 0.35)` encodes as JSON array `[42, 0.35]`.
        // Previously `extract_f64` read index 0 (`42.0`) and clamped it to `1.5` (150%)!
        let res = bridge
            .pipewire_call("kylver.audio", "set_volume", json!([42, 0.35]))
            .expect("positional set_volume");
        let vol = res["sinks"][0]["volume"].as_f64().expect("sink volume");
        assert!(
            (vol - 0.35).abs() < 1e-4,
            "expected sink volume 0.35 (not node id 42 clamped to 1.5), got {vol}"
        );

        // Positional `set_muted(42, true)` and `set_muted(42, false)`.
        let muted_res = bridge
            .pipewire_call("kylver.audio", "set_muted", json!([42, true]))
            .expect("positional set_muted true");
        assert_eq!(muted_res["sinks"][0]["muted"], json!(true));
        let unmuted_res = bridge
            .pipewire_call("kylver.audio", "set_muted", json!([42, false]))
            .expect("positional set_muted false");
        assert_eq!(unmuted_res["sinks"][0]["muted"], json!(false));

        // Positional `set_stream_volume(99, 0.25)` and `set_stream_muted(99, true)`.
        let st_res = bridge
            .pipewire_call("kylver.audio", "set_stream_volume", json!([99, 0.25]))
            .expect("positional set_stream_volume");
        let st_vol = st_res["streams"][0]["volume"]
            .as_f64()
            .expect("stream volume");
        assert!(
            (st_vol - 0.25).abs() < 1e-4,
            "expected stream volume 0.25, got {st_vol}"
        );
        let st_mute = bridge
            .pipewire_call("kylver.audio", "set_stream_muted", json!([99, true]))
            .expect("positional set_stream_muted");
        assert_eq!(st_mute["streams"][0]["muted"], json!(true));

        // Positional `notifications.set_app_muted("Slack", true)`.
        let notif_res = bridge
            .notifications_call(
                "kylver.notifications",
                "set_app_muted",
                json!(["Slack", true]),
            )
            .expect("positional set_app_muted");
        assert_eq!(notif_res["ok"], json!(true));
        assert!(
            hub.notifications()
                .snapshot()
                .muted_apps
                .iter()
                .any(|app| app.eq_ignore_ascii_case("Slack")),
            "Slack should be muted after positional set_app_muted"
        );

        // `try_block_on` must catch panics cleanly instead of calling `std::process::abort()`.
        let err = bridge
            .try_block_on(async {
                panic!("simulated async future panic");
            })
            .expect_err("panicking future must return HostError instead of aborting");
        assert!(
            err.to_string().contains("simulated async future panic"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn compositor_brightness_per_connector_bridge_and_backwards_compat() {
        let drm_dir = tempfile::tempdir().expect("drm tempdir");
        let bl_dir = tempfile::tempdir().expect("bl tempdir");
        std::fs::create_dir_all(drm_dir.path().join("card0-DP-1/ddc/i2c-7")).expect("mkdir ddc");

        let intel_bl = bl_dir.path().join("intel_backlight");
        std::fs::create_dir_all(&intel_bl).expect("mkdir backlight");
        std::fs::write(intel_bl.join("brightness"), "800\n").expect("write brightness");
        std::fs::write(intel_bl.join("max_brightness"), "1000\n").expect("write max_brightness");

        let transport = Arc::new(kylver_services::InMemoryDdcTransport::new().with_bus(7, 65));
        let monitors = kylver_services::MonitorBrightnessService::with_deps(
            drm_dir.path().to_path_buf(),
            bl_dir.path().to_path_buf(),
            transport.clone(),
            kylver_services::DEFAULT_BRIGHTNESS_CACHE_TTL,
            kylver_services::DEFAULT_BRIGHTNESS_WRITE_HOLDOFF,
            Duration::from_millis(20),
            None,
        );
        let hub = ServiceHub::offline_with_monitors(monitors);
        let dispatcher = ShellDispatcher::noop();
        let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
        let bridge =
            RealHostBridge::new(hub.clone(), dispatcher, popups).with_offline_io_sandbox(true);

        let edp = kylver_protocol::ipc::OutputSummary {
            name: "eDP-1".to_owned(),
            width: 1920,
            height: 1080,
            internal: true,
            focused: true,
            ..kylver_protocol::ipc::OutputSummary::default()
        };
        let dp = kylver_protocol::ipc::OutputSummary {
            name: "DP-1".to_owned(),
            width: 2560,
            height: 1440,
            internal: false,
            focused: false,
            ..kylver_protocol::ipc::OutputSummary::default()
        };
        hub.update_compositor_snapshot(kylver_protocol::ipc::CompositorSnapshot {
            outputs: vec![edp, dp],
            ..kylver_protocol::ipc::CompositorSnapshot::default()
        });

        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if hub
                .snapshot()
                .brightness_by_connector
                .get("DP-1")
                .is_some_and(|b| b.available && b.percent == 65)
            {
                break;
            }
            thread::sleep(Duration::from_millis(15));
        }

        // Verify ServiceSlice::Monitors mapping and Compositor snapshot exposure.
        assert_eq!(
            slice_to_domain(ServiceSlice::Monitors),
            ServiceDomain::Compositor
        );
        assert_eq!(
            service_event_topic(ServiceSlice::Monitors),
            "compositor.brightness"
        );
        let comp_snap = bridge
            .service_read(ServiceDomain::Compositor)
            .expect("compositor snapshot");
        assert_eq!(
            comp_snap["brightness_by_connector"]["DP-1"]["percent"],
            json!(65)
        );
        assert_eq!(
            comp_snap["brightness_by_connector"]["DP-1"]["backend"]["kind"],
            json!("ddc-ci")
        );
        assert_eq!(
            comp_snap["brightness_by_connector"]["DP-1"]["backend"]["bus"],
            json!(7)
        );

        // 0-arg backwards-compatible brightness_get targets focused output (eDP-1).
        let focused_get = bridge
            .service_call(
                "kylver.monitor",
                ServiceDomain::Compositor,
                "brightness_get",
                Value::Null,
            )
            .expect("0-arg brightness_get");
        assert_eq!(focused_get["connector"], json!("eDP-1"));
        assert_eq!(focused_get["available"], json!(true));
        assert_eq!(focused_get["percent"], json!(80));

        // 1-arg string and table brightness_get target explicit external connector DP-1.
        let dp_get = bridge
            .service_call(
                "kylver.monitor",
                ServiceDomain::Compositor,
                "brightness_get",
                json!("DP-1"),
            )
            .expect("1-arg string brightness_get");
        assert_eq!(dp_get["connector"], json!("DP-1"));
        assert_eq!(dp_get["percent"], json!(65));
        assert_eq!(dp_get["backend"]["kind"], json!("ddc-ci"));

        let dp_get_tbl = bridge
            .service_call(
                "kylver.monitor",
                ServiceDomain::Compositor,
                "brightness_get",
                json!({ "connector": "DP-1" }),
            )
            .expect("table brightness_get");
        assert_eq!(dp_get_tbl["percent"], json!(65));

        // Unknown connector reports clean Unavailable payload.
        let unknown_get = bridge
            .service_call(
                "kylver.monitor",
                ServiceDomain::Compositor,
                "brightness_get",
                json!("HDMI-A-9"),
            )
            .expect("unknown brightness_get");
        assert_eq!(unknown_get["connector"], json!("HDMI-A-9"));
        assert_eq!(unknown_get["available"], json!(false));
        assert_eq!(unknown_get["backend"]["kind"], json!("unavailable"));

        // 2-arg positional brightness_set(45, "DP-1") updates DP-1 without altering eDP-1.
        let dp_set = bridge
            .service_call(
                "kylver.monitor",
                ServiceDomain::Compositor,
                "brightness_set",
                json!([45, "DP-1"]),
            )
            .expect("positional 2-arg brightness_set");
        assert_eq!(dp_set["connector"], json!("DP-1"));
        assert_eq!(dp_set["percent"], json!(45));
        assert_eq!(
            hub.brightness_for_connector("eDP-1").map(|b| b.percent),
            Some(80)
        );

        // Table brightness_set({ percent = 30, connector = "DP-1" }).
        let dp_set_tbl = bridge
            .service_call(
                "kylver.monitor",
                ServiceDomain::Compositor,
                "brightness_set",
                json!({ "percent": 30, "connector": "DP-1" }),
            )
            .expect("table brightness_set");
        assert_eq!(dp_set_tbl["percent"], json!(30));

        // 1-arg backwards-compatible brightness_set(60) targets focused eDP-1 and writes mock sysfs.
        let edp_set = bridge
            .service_call(
                "kylver.monitor",
                ServiceDomain::Compositor,
                "brightness_set",
                json!(60),
            )
            .expect("1-arg brightness_set");
        assert_eq!(edp_set["connector"], json!("eDP-1"));
        assert_eq!(edp_set["percent"], json!(60));
        assert_eq!(
            std::fs::read_to_string(intel_bl.join("brightness"))
                .expect("read mock sysfs")
                .trim(),
            "600"
        );

        // Per-connector brightness_adjust([15, "DP-1"]) moves DP-1 from 30 -> 45.
        let dp_adj = bridge
            .service_call(
                "kylver.monitor",
                ServiceDomain::Compositor,
                "brightness_adjust",
                json!([15, "DP-1"]),
            )
            .expect("positional brightness_adjust");
        assert_eq!(dp_adj["connector"], json!("DP-1"));
        assert_eq!(dp_adj["percent"], json!(45));

        // Wait for coalesced DDC/CI write to commit to transport.
        let write_deadline = Instant::now() + Duration::from_secs(1);
        while transport.brightness_for_bus(7) != Some(45) && Instant::now() < write_deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(transport.brightness_for_bus(7), Some(45));

        // Offline sandbox fallback (empty brightness_by_connector) stays 100% hermetic.
        let offline_hub = ServiceHub::offline();
        let offline_bridge = RealHostBridge::new(
            offline_hub.clone(),
            ShellDispatcher::noop(),
            Arc::new(Mutex::new(PopupCoordinator::new())),
        )
        .with_offline_io_sandbox(true);
        let offline_get = offline_bridge
            .service_call(
                "kylver.monitor",
                ServiceDomain::Compositor,
                "brightness_get",
                Value::Null,
            )
            .expect("offline brightness_get");
        assert_eq!(offline_get["available"], json!(false));
        assert_eq!(offline_get["percent"], json!(100));
        assert!(
            offline_bridge
                .service_call(
                    "kylver.monitor",
                    ServiceDomain::Compositor,
                    "brightness_set",
                    json!(50),
                )
                .is_err()
        );
        assert!(
            offline_bridge
                .service_call(
                    "kylver.monitor",
                    ServiceDomain::Compositor,
                    "brightness_adjust",
                    json!(5),
                )
                .is_err()
        );
        offline_hub.stop();

        hub.stop();
    }

    #[test]
    fn polkit_and_portal_slice_mappings_and_service_calls_round_trip() {
        use std::collections::BTreeMap;

        use kylver_services::polkit::PolkitIdentity;
        use kylver_services::portal_picker::{
            PortalCandidate, PortalPickerRequest, PortalSourceKind,
        };

        assert_eq!(slice_to_domain(ServiceSlice::Polkit), ServiceDomain::Polkit);
        assert_eq!(
            slice_to_domain(ServiceSlice::PortalPicker),
            ServiceDomain::Portal
        );
        assert_eq!(service_event_topic(ServiceSlice::Polkit), "polkit.changed");
        assert_eq!(
            service_event_topic(ServiceSlice::PortalPicker),
            "portal.changed"
        );

        let (bridge, hub, _rx) = make_bridge();

        // 1. Polkit empty snapshot/state/status/active/queue
        let snap = bridge
            .service_call(
                "kylver.polkit",
                ServiceDomain::Polkit,
                "snapshot",
                Value::Null,
            )
            .expect("polkit.snapshot");
        assert_eq!(snap["registered"], json!(false));
        assert!(snap["active"].is_null());
        let state = bridge
            .service_call("kylver.polkit", ServiceDomain::Polkit, "state", Value::Null)
            .expect("polkit.state");
        assert_eq!(state, snap);
        let status = bridge
            .service_call(
                "kylver.polkit",
                ServiceDomain::Polkit,
                "status",
                Value::Null,
            )
            .expect("polkit.status");
        assert_eq!(status, snap);
        let active_none = bridge
            .service_call(
                "kylver.polkit",
                ServiceDomain::Polkit,
                "active",
                Value::Null,
            )
            .expect("polkit.active");
        assert!(active_none.is_null());
        let queue_empty = bridge
            .service_call("kylver.polkit", ServiceDomain::Polkit, "queue", Value::Null)
            .expect("polkit.queue");
        assert_eq!(queue_empty, json!([]));

        // 2. Enqueue Polkit prompt with details & multiple identities, then select_identity & cancel
        let mut details = BTreeMap::new();
        details.insert("program".to_owned(), "/usr/bin/gparted".to_owned());
        let _reply_rx = hub.polkit().enqueue_test_prompt_with_details(
            "cookie-alpha",
            "org.freedesktop.policykit.exec",
            "Authentication is required to run GParted",
            "gparted",
            details,
            vec![
                PolkitIdentity {
                    kind: "unix-user".to_owned(),
                    uid: Some(1000),
                    username: "alice".to_owned(),
                },
                PolkitIdentity {
                    kind: "unix-user".to_owned(),
                    uid: Some(0),
                    username: "root".to_owned(),
                },
            ],
        );

        let active = bridge
            .service_call(
                "kylver.polkit",
                ServiceDomain::Polkit,
                "active",
                Value::Null,
            )
            .expect("polkit.active after enqueue");
        assert_eq!(active["cookie"], json!("cookie-alpha"));
        assert_eq!(active["selected_identity"], json!("alice"));
        assert_eq!(active["details"]["program"], json!("/usr/bin/gparted"));

        let selected = bridge
            .service_call(
                "kylver.polkit",
                ServiceDomain::Polkit,
                "select_identity",
                json!(["cookie-alpha", "root"]),
            )
            .expect("polkit.select_identity");
        assert_eq!(selected, json!(true));
        let active_after_sel = bridge
            .service_call(
                "kylver.polkit",
                ServiceDomain::Polkit,
                "active",
                Value::Null,
            )
            .expect("polkit.active after select_identity");
        assert_eq!(active_after_sel["selected_identity"], json!("root"));

        // Submit/respond validation rejects unknown cookie or missing password cleanly
        assert!(
            bridge
                .service_call(
                    "kylver.polkit",
                    ServiceDomain::Polkit,
                    "submit",
                    json!(["unknown-cookie", "root", "secret-pw"]),
                )
                .is_err()
        );
        assert!(
            bridge
                .service_call(
                    "kylver.polkit",
                    ServiceDomain::Polkit,
                    "respond",
                    json!({ "cookie": "cookie-alpha" }),
                )
                .is_err()
        );

        let cancelled = bridge
            .service_call(
                "kylver.polkit",
                ServiceDomain::Polkit,
                "cancel",
                json!("cookie-alpha"),
            )
            .expect("polkit.cancel");
        assert_eq!(cancelled, json!(true));
        assert!(hub.polkit().snapshot().active.is_none());

        // 3. unlock_drive creates a DriveUnlock prompt and returns its cookie
        let drive_cookie = bridge
            .service_call(
                "kylver.polkit",
                ServiceDomain::Polkit,
                "unlock_drive",
                json!(["/dev/nvme0n1p3", "Backup"]),
            )
            .expect("polkit.unlock_drive");
        assert_eq!(drive_cookie, json!("drive-unlock:/dev/nvme0n1p3"));
        assert_eq!(
            bridge
                .service_call(
                    "kylver.polkit",
                    ServiceDomain::Polkit,
                    "cancel",
                    Value::Null
                )
                .expect("polkit.cancel active drive unlock"),
            json!(true)
        );

        // 4. PortalPicker snapshot, active, confirm, cancel round-trip
        let picker_empty = bridge
            .service_call(
                "kylver.portal-picker",
                ServiceDomain::Portal,
                "snapshot",
                Value::Null,
            )
            .expect("portal.snapshot");
        assert_eq!(picker_empty["queue_len"], json!(0));
        assert!(picker_empty["active"].is_null());

        let req1 = PortalPickerRequest {
            request_id: "pick-1".to_owned(),
            app_id: "com.obsproject.Studio".to_owned(),
            allow_monitors: true,
            allow_windows: true,
            multiple: true,
            allow_persist: true,
            cursor_mode: 2,
            candidates: vec![
                PortalCandidate {
                    id: "mon:DP-1".to_owned(),
                    kind: PortalSourceKind::Monitor,
                    title: "DP-1".to_owned(),
                    subtitle: "2560×1440".to_owned(),
                    app_id: None,
                    width: 2560,
                    height: 1440,
                    thumbnail_path: None,
                },
                PortalCandidate {
                    id: "win:42".to_owned(),
                    kind: PortalSourceKind::Window,
                    title: "Terminal".to_owned(),
                    subtitle: "foot".to_owned(),
                    app_id: Some("foot".to_owned()),
                    width: 1200,
                    height: 800,
                    thumbnail_path: None,
                },
            ],
        };
        let mut rx1 = hub.portal_picker().enqueue_test_request(req1);
        let active_pick = bridge
            .service_call(
                "kylver.portal-picker",
                ServiceDomain::Portal,
                "active",
                Value::Null,
            )
            .expect("portal.active");
        assert_eq!(active_pick["request_id"], json!("pick-1"));

        let confirmed = bridge
            .service_call(
                "kylver.portal-picker",
                ServiceDomain::Portal,
                "confirm",
                json!(["pick-1", ["mon:DP-1", "win:42"], true]),
            )
            .expect("portal.confirm");
        assert_eq!(confirmed, json!(true));
        let reply1 = rx1
            .try_recv()
            .expect("pick-1 reply delivered")
            .expect("pick-1 ok");
        assert_eq!(reply1, (true, r#"["mon:DP-1","win:42"]"#.to_owned(), true));

        let req2 = PortalPickerRequest {
            request_id: "pick-2".to_owned(),
            app_id: "firefox".to_owned(),
            allow_monitors: true,
            allow_windows: false,
            multiple: false,
            allow_persist: false,
            cursor_mode: 1,
            candidates: vec![],
        };
        let mut rx2 = hub.portal_picker().enqueue_test_request(req2);
        let cancelled_pick = bridge
            .service_call(
                "kylver.portal-picker",
                ServiceDomain::Portal,
                "cancel",
                Value::Null,
            )
            .expect("portal.cancel");
        assert_eq!(cancelled_pick, json!(true));
        let reply2 = rx2
            .try_recv()
            .expect("pick-2 reply delivered")
            .expect("pick-2 cancelled reply");
        assert_eq!(reply2, (false, "[]".to_owned(), false));

        hub.stop();
    }

    #[test]
    fn compositor_night_light_get_and_set_bridge_round_trip() {
        use kylver_protocol::ipc::{CompositorSnapshot, NightLightSnapshot};

        let hub = ServiceHub::offline();
        let comp_snap = CompositorSnapshot {
            night_light: Some(NightLightSnapshot {
                enabled: true,
                active: true,
                mode: "auto-solar".to_owned(),
                effective_kelvin: 3600,
                target_night_kelvin: 3600,
                hardware_ctm_active: true,
                yielded_outputs: vec!["DP-1".to_owned()],
                next_transition_unix: None,
            }),
            ..CompositorSnapshot::default()
        };
        hub.update_compositor_snapshot(comp_snap);

        let recorded: Arc<Mutex<Vec<ShellAction>>> = Arc::new(Mutex::new(Vec::new()));
        let rec_clone = Arc::clone(&recorded);
        let dispatcher = ShellDispatcher::new(move |act| {
            rec_clone.lock().expect("lock").push(act);
        });
        let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
        let bridge = RealHostBridge::new(hub.clone(), dispatcher, popups);

        let snap_json = bridge
            .service_read(ServiceDomain::Compositor)
            .expect("compositor snapshot");
        assert_eq!(snap_json["night_light"]["enabled"], json!(true));
        assert_eq!(snap_json["night_light"]["mode"], json!("auto-solar"));
        assert_eq!(snap_json["night_light"]["effective_kelvin"], json!(3600));
        assert_eq!(snap_json["night_light"]["yielded_outputs"], json!(["DP-1"]));

        let nl = bridge
            .service_call(
                "kylver.monitor",
                ServiceDomain::Compositor,
                "night_light_get",
                Value::Null,
            )
            .expect("night_light_get");
        assert_eq!(nl["target_night_kelvin"], json!(3600));

        // Partial update changes temperature while preserving existing mode (mode = "").
        let res = bridge
            .service_call(
                "kylver.monitor",
                ServiceDomain::Compositor,
                "night_light_set",
                json!({ "enabled": true, "temperature_k": 3200 }),
            )
            .expect("night_light_set");
        assert_eq!(res["ok"], json!(true));
        assert_eq!(res["temperature_k"], json!(3200));

        let actions = recorded.lock().expect("lock");
        assert!(actions.iter().any(|a| matches!(
            a,
            ShellAction::SetNightLight {
                enabled: true,
                temperature_k: 3200,
                mode,
            } if mode.is_empty()
        )));

        hub.stop();
    }

    #[test]
    fn real_host_bridge_lock_domain_enforces_capability_and_dispatches_request_lock() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let ext_root = tmp.path().join("extensions");

        let denied_dir = ext_root.join("test.no_lock");
        std::fs::create_dir_all(&denied_dir).expect("mkdir denied");
        std::fs::write(
            denied_dir.join("manifest.toml"),
            r#"
id = "test.no_lock"
name = "No Lock"
version = "0.1.0"
capabilities = ["ipc"]
kinds = ["service"]
"#,
        )
        .expect("write denied manifest");
        std::fs::write(
            denied_dir.join("init.luau"),
            r#"
local M = {}
function M.init() return {} end
function M.on_ipc(_state, action)
    if action == "status" then return shell.lock.status()
    elseif action == "is_locked" then return shell.lock.is_locked()
    elseif action == "lock" then return shell.lock.lock()
    end
end
return M
"#,
        )
        .expect("write denied script");

        let allowed_dir = ext_root.join("test.with_lock");
        std::fs::create_dir_all(&allowed_dir).expect("mkdir allowed");
        std::fs::write(
            allowed_dir.join("manifest.toml"),
            r#"
id = "test.with_lock"
name = "With Lock"
version = "0.1.0"
capabilities = ["lock", "ipc"]
kinds = ["service"]
"#,
        )
        .expect("write allowed manifest");
        std::fs::write(
            allowed_dir.join("init.luau"),
            r#"
local M = {}
function M.init() return {} end
function M.on_ipc(_state, action)
    if action == "status" then return shell.lock.status()
    elseif action == "is_locked" then return shell.lock.is_locked()
    elseif action == "lock" then return shell.lock.lock()
    end
end
return M
"#,
        )
        .expect("write allowed script");

        let (bridge, hub, rx) = make_bridge();
        hub.idle().update_lock_status(LockStatusSnapshot {
            locked: true,
            secure: true,
            dpms_on: false,
        });

        let bridge_arc = Arc::new(bridge);
        let mut mgr = ExtensionManager::with_dirs(
            Arc::clone(&bridge_arc) as Arc<dyn HostBridge>,
            Some(ext_root),
            None,
        );
        let errors = mgr.discover_and_load();
        assert!(errors.is_empty(), "load errors: {errors:?}");

        // Extension without `lock` capability must be denied on all lock methods.
        for method in ["status", "is_locked", "lock"] {
            let err = mgr
                .on_ipc("test.no_lock", method, Vec::new())
                .expect_err("expected capability denial");
            assert!(
                err.to_string().contains("lock"),
                "expected lock capability error for {method}, got: {err}"
            );
        }
        assert!(rx.try_recv().is_err(), "denied lock() must not dispatch");

        // Extension with `lock` capability reads live `{ locked, secure, dpms_on }` and dispatches RequestLock.
        let status = mgr
            .on_ipc("test.with_lock", "status", Vec::new())
            .expect("lock.status");
        assert_eq!(
            status,
            json!({ "locked": true, "secure": true, "dpms_on": false })
        );
        let is_locked = mgr
            .on_ipc("test.with_lock", "is_locked", Vec::new())
            .expect("lock.is_locked");
        assert_eq!(is_locked, json!(true));

        let locked_req = mgr
            .on_ipc("test.with_lock", "lock", Vec::new())
            .expect("lock.lock");
        assert_eq!(locked_req, json!(true));
        assert_eq!(
            rx.try_recv().expect("lock action"),
            ShellAction::RequestLock
        );

        hub.stop();
    }

    #[test]
    fn real_host_bridge_idle_domain_exposes_live_monitor_status_and_inhibitors() {
        let (bridge, hub, _rx) = make_bridge();
        hub.idle().set_local_screensaver_owned(true);

        let mut daemon = crate::idle_daemon::IdleDaemon::new(
            &kylver_services::IdleConfig {
                screensaver_secs: 90,
                dim_percent: 25,
                dpms_secs: 180,
                lock_secs: 240,
                suspend_secs: 600,
                suspend_on_battery_only: true,
            },
            PathBuf::from("/tmp/stay-awake"),
        );
        let _ = daemon.on_idle_notification(kylver_services::IdleNotificationKind::Dim, true);
        let _ = daemon.on_idle_notification(kylver_services::IdleNotificationKind::Dpms, true);
        daemon.sync_to_service(hub.idle());

        let iface = hub.idle().screensaver_interface();
        let cookie = iface
            .inhibit_for_owner(":1.55", "mpv", "Playing film")
            .expect("inhibit");
        hub.sync_service_snapshots();

        let status = bridge
            .service_call("test-ext", ServiceDomain::Idle, "status", Value::Null)
            .expect("idle.status");
        assert_eq!(status["dpms_secs"], json!(180));
        assert_eq!(status["suspend_secs"], json!(600));
        assert_eq!(status["dpms_off"], json!(true));
        assert_eq!(status["dimmed"], json!(true));
        assert_eq!(status["stay_awake"], json!(false));
        assert_eq!(
            status["app_inhibitors"],
            json!([{ "app": "mpv", "reason": "Playing film" }])
        );

        let is_inhibited = bridge
            .service_call("test-ext", ServiceDomain::Idle, "is_inhibited", Value::Null)
            .expect("idle.is_inhibited");
        assert_eq!(is_inhibited, json!(true));

        // Toggling stay_awake updates stay_awake in returned live status.
        let toggled = bridge
            .service_call("test-ext", ServiceDomain::Idle, "toggle", Value::Null)
            .expect("idle.toggle");
        assert_eq!(toggled["stay_awake"], json!(true));

        assert!(iface.uninhibit_for_owner(":1.55", cookie));
        hub.stop();
    }

    #[test]
    fn compositor_keyboard_layout_bridge_and_input_snapshot() {
        use kylver_protocol::ipc::{
            CompositorSnapshot, CursorSnapshot, InputDeviceSummary, InputSnapshot, XkbLayoutEntry,
        };

        let (bridge, hub, rx) = make_bridge();
        let initial_comp = CompositorSnapshot {
            active_workspace: 1,
            input: InputSnapshot {
                keyboard: KeyboardLayoutSnapshot {
                    active_index: 0,
                    active_name: "English (US)".to_owned(),
                    active_short_code: "US".to_owned(),
                    layouts: vec![
                        XkbLayoutEntry {
                            index: 0,
                            code: "us".to_owned(),
                            variant: String::new(),
                            name: "English (US)".to_owned(),
                            short_code: "US".to_owned(),
                        },
                        XkbLayoutEntry {
                            index: 1,
                            code: "de".to_owned(),
                            variant: "nodeadkeys".to_owned(),
                            name: "German (no dead keys)".to_owned(),
                            short_code: "DE".to_owned(),
                        },
                    ],
                    model: "pc105".to_owned(),
                    options: "grp:win_space_toggle".to_owned(),
                    repeat_delay: 400,
                    repeat_rate: 30,
                },
                cursor: CursorSnapshot {
                    theme: "Adwaita".to_owned(),
                    size: 24,
                },
                devices: vec![InputDeviceSummary {
                    sysname: "event3".to_owned(),
                    name: "AT Translated Set 2 keyboard".to_owned(),
                    kind: "keyboard".to_owned(),
                    vendor_id: 0x0001,
                    product_id: 0x0001,
                    tap_supported: false,
                    natural_scroll_supported: false,
                    mapped_output: None,
                }],
            },
            ..CompositorSnapshot::default()
        };
        hub.update_compositor_snapshot(initial_comp);

        let tmp = TempDir::new().expect("tempdir");
        let ext_dir = tmp.path().join("test.kbd");
        std::fs::create_dir_all(&ext_dir).expect("mkdir");
        std::fs::write(
            ext_dir.join("manifest.toml"),
            r#"
id = "test.kbd"
name = "Keyboard Layout Test"
version = "0.1.0"
kinds = ["bar"]
capabilities = ["compositor", "ipc"]
"#,
        )
        .expect("manifest");
        std::fs::write(
            ext_dir.join("init.luau"),
            r#"
local M = {}
function M.init()
    return {}
end
function M.on_ipc(_state, action, args)
    if action == "input_snapshot" then
        return shell.compositor.input_snapshot()
    elseif action == "snapshot" then
        return shell.compositor.snapshot()
    elseif action == "switch_default" then
        return shell.compositor.switch_keyboard_layout()
    elseif action == "switch_prev" then
        return shell.compositor.switch_keyboard_layout(-1)
    elseif action == "switch_table" then
        return shell.compositor.switch_keyboard_layout({ delta = 2 })
    elseif action == "switch_bad_str" then
        local ok, err = pcall(function() return shell.compositor.switch_keyboard_layout("next") end)
        return { ok = ok, err = tostring(err) }
    elseif action == "switch_bad_frac" then
        local ok, err = pcall(function() return shell.compositor.switch_keyboard_layout(1.5) end)
        return { ok = ok, err = tostring(err) }
    elseif action == "switch_bad_nan" then
        local ok, err = pcall(function() return shell.compositor.switch_keyboard_layout(0 / 0) end)
        return { ok = ok, err = tostring(err) }
    elseif action == "switch_bad_inf" then
        local ok, err = pcall(function() return shell.compositor.switch_keyboard_layout(math.huge) end)
        return { ok = ok, err = tostring(err) }
    elseif action == "set_index" then
        return shell.compositor.set_keyboard_layout(args[1])
    elseif action == "set_index_table" then
        return shell.compositor.set_keyboard_layout({ index = 1 })
    elseif action == "set_bad_neg" then
        local ok, err = pcall(function() return shell.compositor.set_keyboard_layout(-1) end)
        return { ok = ok, err = tostring(err) }
    elseif action == "set_bad_nan" then
        local ok, err = pcall(function() return shell.compositor.set_keyboard_layout(0 / 0) end)
        return { ok = ok, err = tostring(err) }
    end
    return nil
end
return M
"#,
        )
        .expect("script");

        let bridge_arc = Arc::new(bridge);
        let mut mgr = ExtensionManager::with_dirs(
            Arc::clone(&bridge_arc) as Arc<dyn HostBridge>,
            Some(tmp.path().to_path_buf()),
            None,
        );
        assert!(mgr.discover_and_load().is_empty());

        // 1. input_snapshot returns serialized CompositorSnapshot.input cleanly.
        let input_snap = mgr
            .on_ipc("test.kbd", "input_snapshot", Vec::new())
            .expect("input_snapshot");
        assert_eq!(input_snap["keyboard"]["active_short_code"], json!("US"));
        assert_eq!(input_snap["keyboard"]["layouts"][1]["code"], json!("de"));
        assert_eq!(input_snap["cursor"]["theme"], json!("Adwaita"));
        assert_eq!(input_snap["devices"][0]["sysname"], json!("event3"));

        let full_snap = mgr
            .on_ipc("test.kbd", "snapshot", Vec::new())
            .expect("snapshot");
        assert_eq!(full_snap["input"]["keyboard"]["active_index"], json!(0));

        // 2. switch_keyboard_layout default (+1), explicit (-1), and table ({ delta = 2 }).
        let res_def = mgr
            .on_ipc("test.kbd", "switch_default", Vec::new())
            .expect("switch_default");
        assert_eq!(res_def, json!({ "ok": true, "delta": 1 }));
        assert_eq!(
            rx.try_recv().expect("action 1"),
            ShellAction::SwitchKeyboardLayout(1)
        );

        let res_prev = mgr
            .on_ipc("test.kbd", "switch_prev", Vec::new())
            .expect("switch_prev");
        assert_eq!(res_prev, json!({ "ok": true, "delta": -1 }));
        assert_eq!(
            rx.try_recv().expect("action 2"),
            ShellAction::SwitchKeyboardLayout(-1)
        );

        let res_tbl = mgr
            .on_ipc("test.kbd", "switch_table", Vec::new())
            .expect("switch_table");
        assert_eq!(res_tbl, json!({ "ok": true, "delta": 2 }));
        assert_eq!(
            rx.try_recv().expect("action 3"),
            ShellAction::SwitchKeyboardLayout(2)
        );

        // 3. Invalid switch_keyboard_layout arguments are rejected without dispatching actions.
        for bad in [
            "switch_bad_str",
            "switch_bad_frac",
            "switch_bad_nan",
            "switch_bad_inf",
        ] {
            let outcome = mgr
                .on_ipc("test.kbd", bad, Vec::new())
                .expect("pcall wrapper");
            assert_eq!(
                outcome["ok"],
                json!(false),
                "{bad} must fail validation, got {outcome}"
            );
        }
        assert!(
            bridge_arc
                .compositor_call(
                    "test.kbd",
                    "switch_keyboard_layout",
                    json!(3_000_000_000_i64)
                )
                .is_err()
        );
        assert!(
            bridge_arc
                .compositor_call("test.kbd", "switch_keyboard_layout", json!({ "other": 1 }))
                .is_err()
        );
        assert!(rx.try_recv().is_err(), "invalid calls must not dispatch");

        // 4. set_keyboard_layout positional & table forms dispatch SetKeyboardLayoutIndex.
        let res_idx = mgr
            .on_ipc("test.kbd", "set_index", vec![json!(1)])
            .expect("set_index");
        assert_eq!(res_idx, json!({ "ok": true, "index": 1 }));
        assert_eq!(
            rx.try_recv().expect("action 4"),
            ShellAction::SetKeyboardLayoutIndex(1)
        );

        let res_idx_tbl = mgr
            .on_ipc("test.kbd", "set_index_table", Vec::new())
            .expect("set_index_table");
        assert_eq!(res_idx_tbl, json!({ "ok": true, "index": 1 }));
        assert_eq!(
            rx.try_recv().expect("action 5"),
            ShellAction::SetKeyboardLayoutIndex(1)
        );

        // 5. Invalid set_keyboard_layout arguments are rejected cleanly.
        for bad in ["set_bad_neg", "set_bad_nan"] {
            let outcome = mgr
                .on_ipc("test.kbd", bad, Vec::new())
                .expect("pcall wrapper");
            assert_eq!(
                outcome["ok"],
                json!(false),
                "{bad} must fail validation, got {outcome}"
            );
        }
        assert!(
            bridge_arc
                .compositor_call("test.kbd", "set_keyboard_layout", Value::Null)
                .is_err()
        );
        assert!(
            bridge_arc
                .compositor_call("test.kbd", "set_keyboard_layout", json!(-2))
                .is_err()
        );
        assert!(
            bridge_arc
                .compositor_call("test.kbd", "set_keyboard_layout", json!(5_000_000_000_u64))
                .is_err()
        );
        assert!(
            rx.try_recv().is_err(),
            "invalid set_keyboard_layout must not dispatch"
        );

        hub.stop();
    }

    #[test]
    fn compositor_keyboard_layout_changed_event_fires_only_on_layout_changes() {
        use kylver_protocol::ipc::{CompositorSnapshot, InputSnapshot, XkbLayoutEntry};

        let (bridge, hub, _rx) = make_bridge();
        let us = XkbLayoutEntry {
            index: 0,
            code: "us".to_owned(),
            variant: String::new(),
            name: "English (US)".to_owned(),
            short_code: "US".to_owned(),
        };
        let de = XkbLayoutEntry {
            index: 1,
            code: "de".to_owned(),
            variant: String::new(),
            name: "German".to_owned(),
            short_code: "DE".to_owned(),
        };
        let jp = XkbLayoutEntry {
            index: 2,
            code: "jp".to_owned(),
            variant: String::new(),
            name: "Japanese".to_owned(),
            short_code: "JP".to_owned(),
        };

        let mut comp = CompositorSnapshot {
            active_workspace: 1,
            input: InputSnapshot {
                keyboard: KeyboardLayoutSnapshot {
                    active_index: 0,
                    active_name: "English (US)".to_owned(),
                    active_short_code: "US".to_owned(),
                    layouts: vec![us.clone(), de.clone()],
                    ..KeyboardLayoutSnapshot::default()
                },
                ..InputSnapshot::default()
            },
            ..CompositorSnapshot::default()
        };
        hub.update_compositor_snapshot(comp.clone());

        let tmp = TempDir::new().expect("tempdir");
        let ext_dir = tmp.path().join("test.kbd_events");
        std::fs::create_dir_all(&ext_dir).expect("mkdir");
        std::fs::write(
            ext_dir.join("manifest.toml"),
            r#"
id = "test.kbd_events"
name = "Keyboard Layout Events"
version = "0.1.0"
kinds = ["bar"]
capabilities = ["compositor", "ipc"]
"#,
        )
        .expect("manifest");
        std::fs::write(
            ext_dir.join("init.luau"),
            r#"
local M = {}
function M.init()
    shell.compositor.on_change()
    shell.compositor.on_event("keyboard_layout_changed")
    return {
        comp_events = 0,
        kbd_events = 0,
        last_code = "",
        last_index = -1,
        layout_count = 0,
    }
end
function M.on_event(state, topic, payload)
    if topic == "compositor.changed" then
        state.comp_events += 1
        return true
    elseif topic == "compositor.keyboard_layout_changed" then
        state.kbd_events += 1
        state.last_code = payload.active_short_code or ""
        state.last_index = payload.active_index or -1
        state.layout_count = if payload.layouts then #payload.layouts else 0
        return true
    end
    return false
end
function M.on_ipc(state, action, _args)
    if action == "stats" then
        return {
            comp_events = state.comp_events,
            kbd_events = state.kbd_events,
            last_code = state.last_code,
            last_index = state.last_index,
            layout_count = state.layout_count,
        }
    end
    return nil
end
return M
"#,
        )
        .expect("script");

        let bridge_arc = Arc::new(bridge);
        let ext_mgr = Arc::new(Mutex::new(ExtensionManager::with_dirs(
            Arc::clone(&bridge_arc) as Arc<dyn HostBridge>,
            Some(tmp.path().to_path_buf()),
            None,
        )));
        bridge_arc.attach_extensions(&ext_mgr);
        {
            let mut mgr = ext_mgr.lock().expect("ext lock");
            assert!(mgr.discover_and_load().is_empty());
        }

        let guard =
            wire_service_events_to_extensions(&hub, Arc::clone(&ext_mgr), ShellDispatcher::noop());

        let wait_stats = |expected_comp: i64| -> Value {
            for _ in 0..50 {
                let stats = {
                    let mut mgr = ext_mgr.lock().expect("ext lock");
                    mgr.on_ipc("test.kbd_events", "stats", Vec::new())
                        .expect("stats")
                };
                if stats["comp_events"].as_i64() == Some(expected_comp) {
                    return stats;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            let mut mgr = ext_mgr.lock().expect("ext lock");
            mgr.on_ipc("test.kbd_events", "stats", Vec::new())
                .expect("stats")
        };

        // 1. Unrelated workspace/repeat update must NOT emit compositor.keyboard_layout_changed.
        comp.active_workspace = 2;
        comp.input.keyboard.repeat_rate = 45;
        hub.update_compositor_snapshot(comp.clone());
        let stats1 = wait_stats(1);
        assert_eq!(stats1["comp_events"], json!(1));
        assert_eq!(stats1["kbd_events"], json!(0));

        // 2. Switching active layout (US -> DE) emits compositor.keyboard_layout_changed once.
        comp.input.keyboard.active_index = 1;
        comp.input.keyboard.active_name = "German".to_owned();
        comp.input.keyboard.active_short_code = "DE".to_owned();
        hub.update_compositor_snapshot(comp.clone());
        let stats2 = wait_stats(2);
        assert_eq!(stats2["comp_events"], json!(2));
        assert_eq!(stats2["kbd_events"], json!(1));
        assert_eq!(stats2["last_code"], json!("DE"));
        assert_eq!(stats2["last_index"], json!(1));
        assert_eq!(stats2["layout_count"], json!(2));

        // 3. Another unrelated update (workspace 2 -> 3) must NOT re-emit layout event.
        comp.active_workspace = 3;
        hub.update_compositor_snapshot(comp.clone());
        let stats3 = wait_stats(3);
        assert_eq!(stats3["comp_events"], json!(3));
        assert_eq!(stats3["kbd_events"], json!(1));

        // 4. Changing configured layouts vector emits compositor.keyboard_layout_changed again.
        comp.input.keyboard.layouts = vec![us, de, jp];
        hub.update_compositor_snapshot(comp);
        let stats4 = wait_stats(4);
        assert_eq!(stats4["comp_events"], json!(4));
        assert_eq!(stats4["kbd_events"], json!(2));
        assert_eq!(stats4["layout_count"], json!(3));

        drop(guard);
        hub.stop();
    }

    #[test]
    fn fcitx5_luau_bridge_status_cycle_toggle_set_current_im_offline() {
        let tmp_home = TempDir::new().expect("tempdir home");
        let fcitx5_dir = tmp_home.path().join("config/fcitx5");
        std::fs::create_dir_all(&fcitx5_dir).expect("mkdir fcitx5");
        std::fs::write(
            fcitx5_dir.join("profile"),
            r#"
[Groups/0]
Name=Default
Default Layout=us
DefaultIM=mozc

[Groups/0/Items/0]
Name=keyboard-us
Layout=

[Groups/0/Items/1]
Name=mozc
Layout=

[Groups/0/Items/2]
Name=hangul
Layout=

[GroupOrder]
0=Default
"#,
        )
        .expect("write profile");

        let hub = ServiceHub::with_paths(kylver_services::ServicePaths::in_dir(tmp_home.path()));
        let (tx, _rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);
        let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
        let bridge = Arc::new(
            RealHostBridge::new(hub.clone(), dispatcher, popups).with_offline_io_sandbox(true),
        );

        let ext_root = TempDir::new().expect("tempdir ext");
        let ext_dir = ext_root.path().join("test.fcitx5");
        std::fs::create_dir_all(&ext_dir).expect("mkdir ext");
        std::fs::write(
            ext_dir.join("manifest.toml"),
            r#"
id = "test.fcitx5"
name = "Fcitx5 Test"
version = "0.1.0"
kinds = ["bar"]
capabilities = ["fcitx5", "ipc"]
"#,
        )
        .expect("manifest");
        std::fs::write(
            ext_dir.join("init.luau"),
            r#"
local M = {}
function M.init()
    shell.fcitx5.on_change()
    return { changes = 0, last_im = "" }
end
function M.on_event(state, topic, payload)
    if topic == "fcitx5.changed" then
        state.changes += 1
        state.last_im = payload.active_im or ""
        return true
    end
    return false
end
function M.on_ipc(state, action, args)
    if action == "status" then
        return shell.fcitx5.status()
    elseif action == "cycle" then
        return shell.fcitx5.cycle()
    elseif action == "toggle" then
        return shell.fcitx5.toggle()
    elseif action == "set_current_im" then
        return shell.fcitx5.set_current_im(args[1])
    elseif action == "set_current_im_try" then
        local ok, err = pcall(function() return shell.fcitx5.set_current_im(args[1]) end)
        return { ok = ok, err = tostring(err) }
    elseif action == "stats" then
        return { changes = state.changes, last_im = state.last_im }
    end
    return nil
end
return M
"#,
        )
        .expect("script");

        let ext_mgr = Arc::new(Mutex::new(ExtensionManager::with_dirs(
            Arc::clone(&bridge) as Arc<dyn HostBridge>,
            Some(ext_root.path().to_path_buf()),
            None,
        )));
        bridge.attach_extensions(&ext_mgr);
        {
            let mut mgr = ext_mgr.lock().expect("ext lock");
            assert!(mgr.discover_and_load().is_empty());
        }
        let guard =
            wire_service_events_to_extensions(&hub, Arc::clone(&ext_mgr), ShellDispatcher::noop());

        // status -> starts at mozc
        let st = {
            let mut mgr = ext_mgr.lock().expect("ext lock");
            mgr.on_ipc("test.fcitx5", "status", Vec::new())
                .expect("status")
        };
        assert_eq!(st["available"], json!(true));
        assert_eq!(st["active_im"], json!("mozc"));
        assert_eq!(st["short_label"], json!("あ"));
        assert_eq!(st["is_ime_active"], json!(true));

        // toggle -> turns IME off to keyboard-us
        let t1 = {
            let mut mgr = ext_mgr.lock().expect("ext lock");
            mgr.on_ipc("test.fcitx5", "toggle", Vec::new())
                .expect("toggle 1")
        };
        assert_eq!(t1["active_im"], json!("keyboard-us"));
        assert_eq!(t1["short_label"], json!("US"));
        assert_eq!(t1["is_ime_active"], json!(false));

        // toggle -> restores remembered mozc
        let t2 = {
            let mut mgr = ext_mgr.lock().expect("ext lock");
            mgr.on_ipc("test.fcitx5", "toggle", Vec::new())
                .expect("toggle 2")
        };
        assert_eq!(t2["active_im"], json!("mozc"));
        assert_eq!(t2["short_label"], json!("あ"));

        // cycle -> mozc -> hangul
        let cyc = {
            let mut mgr = ext_mgr.lock().expect("ext lock");
            mgr.on_ipc("test.fcitx5", "cycle", Vec::new())
                .expect("cycle")
        };
        assert_eq!(cyc["active_im"], json!("hangul"));
        assert_eq!(cyc["short_label"], json!("한"));

        // set_current_im -> keyboard-us
        let set_ok = {
            let mut mgr = ext_mgr.lock().expect("ext lock");
            mgr.on_ipc("test.fcitx5", "set_current_im", vec![json!("keyboard-us")])
                .expect("set_current_im")
        };
        assert_eq!(set_ok["active_im"], json!("keyboard-us"));
        assert_eq!(set_ok["short_label"], json!("US"));

        // set_current_im rejects empty, whitespace, and unknown IM names cleanly.
        for bad in ["", "   ", "unknown-im"] {
            let mut mgr = ext_mgr.lock().expect("ext lock");
            let outcome = mgr
                .on_ipc("test.fcitx5", "set_current_im_try", vec![json!(bad)])
                .expect("pcall wrapper");
            assert_eq!(
                outcome["ok"],
                json!(false),
                "set_current_im(`{bad}`) must fail, got {outcome}"
            );
        }

        // Reactive fcitx5.changed worker delivered updates cleanly without deadlocking.
        let mut saw_last_im = false;
        for _ in 0..50 {
            let stats = {
                let mut mgr = ext_mgr.lock().expect("ext lock");
                mgr.on_ipc("test.fcitx5", "stats", Vec::new())
                    .expect("stats")
            };
            if stats["last_im"] == json!("keyboard-us")
                && stats["changes"].as_i64().unwrap_or(0) >= 1
            {
                saw_last_im = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            saw_last_im,
            "fcitx5.changed event must be delivered to subscribed Luau extensions"
        );

        drop(guard);
        hub.stop();
    }

    #[test]
    fn monitor_slice_fan_out_delivers_monitor_changed_payload_to_subscribed_extensions() {
        let tmp = TempDir::new().expect("tempdir");
        let bl_dir = tmp.path().join("backlight/intel_backlight");
        let kbd_dir = tmp.path().join("leds/tpacpi::kbd_backlight");
        std::fs::create_dir_all(&bl_dir).expect("mkdir bl");
        std::fs::create_dir_all(&kbd_dir).expect("mkdir kbd");
        std::fs::write(bl_dir.join("max_brightness"), "1000\n").expect("write bl max");
        std::fs::write(bl_dir.join("brightness"), "500\n").expect("write bl cur");
        std::fs::write(kbd_dir.join("max_brightness"), "2\n").expect("write kbd max");
        std::fs::write(kbd_dir.join("brightness"), "1\n").expect("write kbd cur");

        let hub = ServiceHub::offline();
        hub.set_monitor_sysfs_roots(
            Some(tmp.path().join("backlight")),
            Some(tmp.path().join("leds")),
        );
        let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
        let bridge = Arc::new(
            RealHostBridge::new(hub.clone(), ShellDispatcher::noop(), popups)
                .with_offline_io_sandbox(true),
        );

        let ext_root = TempDir::new().expect("tempdir ext");
        let ext_dir = ext_root.path().join("test.monitor_osd");
        std::fs::create_dir_all(&ext_dir).expect("mkdir ext");
        std::fs::write(
            ext_dir.join("manifest.toml"),
            r#"
id = "test.monitor_osd"
name = "Monitor OSD Test"
version = "0.1.0"
kinds = ["hud"]
capabilities = ["compositor", "ipc"]
"#,
        )
        .expect("manifest");
        std::fs::write(
            ext_dir.join("init.luau"),
            r#"
local M = {}
function M.init()
    shell.on("monitor.changed")
    return { events = 0, last = nil }
end
function M.on_event(state, topic, payload)
    if topic == "monitor.changed" then
        state.events += 1
        state.last = payload
        return true
    end
    return false
end
function M.on_ipc(state, action, _args)
    if action == "stats" then
        return { events = state.events, last = state.last }
    elseif action == "snapshot" then
        return shell.monitor.snapshot()
    end
    return nil
end
return M
"#,
        )
        .expect("script");

        let ext_mgr = Arc::new(Mutex::new(ExtensionManager::with_dirs(
            Arc::clone(&bridge) as Arc<dyn HostBridge>,
            Some(ext_root.path().to_path_buf()),
            None,
        )));
        bridge.attach_extensions(&ext_mgr);
        {
            let mut mgr = ext_mgr.lock().expect("ext lock");
            assert!(mgr.discover_and_load().is_empty());
        }
        let guard =
            wire_service_events_to_extensions(&hub, Arc::clone(&ext_mgr), ShellDispatcher::noop());

        assert_eq!(
            slice_to_domain(ServiceSlice::Monitor),
            ServiceDomain::Compositor
        );
        assert_eq!(
            service_event_topic(ServiceSlice::Monitor),
            "monitor.changed"
        );

        let _ = hub.adjust_display_brightness(15).expect("display +15");
        let _ = hub.adjust_kbd_brightness(50).expect("kbd +50");
        let _ = hub.set_night_light(true, 3_600);

        let mut received = None;
        for _ in 0..80 {
            let stats = {
                let mut mgr = ext_mgr.lock().expect("ext lock");
                mgr.on_ipc("test.monitor_osd", "stats", Vec::new())
                    .expect("stats")
            };
            if stats["last"]["display_backlight"]["percent"] == json!(65)
                && stats["last"]["kbd_backlight"]["percent"] == json!(100)
                && stats["last"]["night_light_enabled"] == json!(true)
                && stats["last"]["night_light_kelvin"] == json!(3600)
            {
                received = Some(stats);
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        let stats = received.expect("monitor.changed event must deliver updated MonitorSnapshot");
        assert!(stats["events"].as_i64().unwrap_or(0) >= 1);

        let mon_snap = {
            let mut mgr = ext_mgr.lock().expect("ext lock");
            mgr.on_ipc("test.monitor_osd", "snapshot", Vec::new())
                .expect("monitor snapshot")
        };
        assert_eq!(mon_snap["display_backlight"]["percent"], json!(65));
        assert_eq!(mon_snap["kbd_backlight"]["percent"], json!(100));
        assert_eq!(mon_snap["night_light_enabled"], json!(true));
        assert_eq!(mon_snap["night_light_kelvin"], json!(3600));

        drop(guard);
        hub.stop();
    }

    #[test]
    fn compositor_keybinds_merges_builtin_catalog_with_keybind_overrides() {
        use std::collections::BTreeMap;

        let tmp = TempDir::new().expect("tempdir");
        let kb_path = tmp.path().join("keybinds.toml");
        let overrides = KeybindOverrides {
            bindings: BTreeMap::from([
                ("launcher_toggle".to_owned(), "Mod+D".to_owned()),
                ("keybinds_cheatsheet".to_owned(), "Mod+F1".to_owned()),
            ]),
            ..KeybindOverrides::default()
        };
        overrides.save_atomic(&kb_path).expect("save keybinds.toml");

        let hub = ServiceHub::offline();
        let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
        let bridge = Arc::new(
            RealHostBridge::new(hub.clone(), ShellDispatcher::noop(), popups)
                .with_offline_io_sandbox(true)
                .with_keybinds_path(kb_path),
        );

        let ext_root = TempDir::new().expect("tempdir ext");
        let ext_dir = ext_root.path().join("test.kb");
        std::fs::create_dir_all(&ext_dir).expect("mkdir ext");
        std::fs::write(
            ext_dir.join("manifest.toml"),
            r#"
id = "test.kb"
name = "Keybinds Test"
version = "0.1.0"
kinds = ["service"]
capabilities = ["compositor", "ipc"]
"#,
        )
        .expect("manifest");
        std::fs::write(
            ext_dir.join("init.luau"),
            r#"
local M = {}
function M.init() return {} end
function M.on_ipc(_state, action, _args)
    if action == "keybinds" then
        return shell.compositor.keybinds()
    end
    return nil
end
return M
"#,
        )
        .expect("script");

        let mut mgr = ExtensionManager::with_dirs(
            Arc::clone(&bridge) as Arc<dyn HostBridge>,
            Some(ext_root.path().to_path_buf()),
            None,
        );
        assert!(mgr.discover_and_load().is_empty());

        let result = mgr
            .on_ipc("test.kb", "keybinds", Vec::new())
            .expect("shell.compositor.keybinds()");
        let list = result.as_array().expect("keybinds must be array");
        assert_eq!(list.len(), BUILTIN_KEYBINDS.len());

        let launcher = list
            .iter()
            .find(|row| row["id"] == json!("launcher_toggle"))
            .expect("launcher_toggle entry");
        assert_eq!(launcher["chord"], json!("Mod+D"));
        assert_eq!(launcher["default_chord"], json!("Mod+Space"));
        assert_eq!(launcher["category"], json!("Shell & Apps"));
        assert_eq!(launcher["overridden"], json!(true));

        let cheatsheet = list
            .iter()
            .find(|row| row["id"] == json!("keybinds_cheatsheet"))
            .expect("keybinds_cheatsheet entry");
        assert_eq!(cheatsheet["chord"], json!("Mod+F1"));
        assert_eq!(cheatsheet["default_chord"], json!("Mod+Slash"));
        assert_eq!(cheatsheet["category"], json!("System & Overlays"));
        assert_eq!(cheatsheet["overridden"], json!(true));

        let vol_up = list
            .iter()
            .find(|row| row["id"] == json!("audio_volume_up"))
            .expect("audio_volume_up entry");
        assert_eq!(vol_up["chord"], vol_up["default_chord"]);
        assert_eq!(vol_up["category"], json!("Hardware & Media"));
        assert_eq!(vol_up["overridden"], json!(false));

        hub.stop();
    }

    #[test]
    fn compositor_kbd_brightness_and_night_light_bridges_update_monitor_state() {
        let tmp = TempDir::new().expect("tempdir");
        let kbd_dir = tmp.path().join("leds/tpacpi::kbd_backlight");
        std::fs::create_dir_all(&kbd_dir).expect("mkdir kbd");
        std::fs::write(kbd_dir.join("max_brightness"), "2\n").expect("write kbd max");
        std::fs::write(kbd_dir.join("brightness"), "1\n").expect("write kbd cur");

        let hub = ServiceHub::offline();
        hub.set_monitor_sysfs_roots(None, Some(tmp.path().join("leds")));
        let (tx, rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);
        let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
        let bridge = Arc::new(
            RealHostBridge::new(hub.clone(), dispatcher, popups).with_offline_io_sandbox(true),
        );

        let kbd_initial = bridge
            .compositor_call("test.ext", "kbd_brightness_get", Value::Null)
            .expect("kbd_brightness_get");
        assert_eq!(kbd_initial["available"], json!(true));
        assert_eq!(kbd_initial["percent"], json!(50));

        // Regression: absolute kbd_brightness_set(55) on a 2-step backlight currently at raw 1
        // (50%) must quantize directly to raw 1 (50%) rather than taking a forced +1 relative step
        // up to 100%.
        let kbd_set_55 = bridge
            .compositor_call("test.ext", "kbd_brightness_set", json!({ "percent": 55 }))
            .expect("kbd_brightness_set 55");
        assert_eq!(kbd_set_55["percent"], json!(50));
        assert_eq!(
            std::fs::read_to_string(kbd_dir.join("brightness"))
                .expect("read sysfs after set 55")
                .trim(),
            "1"
        );

        let kbd_set = bridge
            .compositor_call("test.ext", "kbd_brightness_set", json!({ "percent": 100 }))
            .expect("kbd_brightness_set 100");
        assert_eq!(kbd_set["percent"], json!(100));
        assert_eq!(
            std::fs::read_to_string(kbd_dir.join("brightness"))
                .expect("read sysfs")
                .trim(),
            "2"
        );

        let kbd_adj = bridge
            .compositor_call("test.ext", "kbd_brightness_adjust", json!({ "delta": -50 }))
            .expect("kbd_brightness_adjust -50");
        assert_eq!(kbd_adj["percent"], json!(50));

        // Night Light positional (enabled, kelvin) updates MonitorSnapshot AND dispatches SetNightLight.
        let nl_res = bridge
            .compositor_call("test.ext", "night_light_set", json!([true, 3400]))
            .expect("night_light_set");
        assert_eq!(nl_res["ok"], json!(true));
        assert_eq!(nl_res["enabled"], json!(true));
        assert_eq!(nl_res["kelvin"], json!(3400));
        assert!(hub.snapshot().monitor.night_light_enabled);
        assert_eq!(hub.snapshot().monitor.night_light_kelvin, 3400);

        let nl_get = bridge
            .compositor_call("test.ext", "night_light_get", Value::Null)
            .expect("night_light_get");
        assert_eq!(nl_get["enabled"], json!(true));
        assert_eq!(nl_get["effective_kelvin"], json!(3400));

        let actions: Vec<ShellAction> = rx.try_iter().collect();
        assert_eq!(
            actions,
            vec![ShellAction::SetNightLight {
                enabled: true,
                temperature_k: 3400,
                mode: String::new(),
            }]
        );

        // Out-of-bounds keyboard brightness rejected.
        assert!(
            bridge
                .compositor_call("test.ext", "kbd_brightness_set", json!({ "percent": 101 }))
                .is_err()
        );
        assert!(
            bridge
                .compositor_call("test.ext", "kbd_brightness_adjust", json!({ "delta": 200 }))
                .is_err()
        );

        hub.stop();
    }

    #[test]
    fn power_capabilities_and_session_action_enforce_dispatch_and_capability_gating() {
        let hub = ServiceHub::offline();
        hub.power()
            .set_capabilities(kylver_services::PowerCapabilities {
                can_suspend: true,
                can_reboot: true,
                can_poweroff: false,
            });
        let (tx, rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);
        let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
        let bridge = Arc::new(
            RealHostBridge::new(hub.clone(), dispatcher, popups).with_offline_io_sandbox(true),
        );

        let ext_root = TempDir::new().expect("tempdir ext");
        // Extension with power capability
        let allowed_dir = ext_root.path().join("test.power_ok");
        std::fs::create_dir_all(&allowed_dir).expect("mkdir allowed");
        std::fs::write(
            allowed_dir.join("manifest.toml"),
            r#"
id = "test.power_ok"
name = "Power Allowed"
version = "0.1.0"
kinds = ["service"]
capabilities = ["power", "ipc"]
"#,
        )
        .expect("manifest");
        std::fs::write(
            allowed_dir.join("init.luau"),
            r#"
local M = {}
function M.init() return {} end
function M.on_ipc(_state, action, args)
    if action == "caps" then
        return shell.power.capabilities()
    elseif action == "act" then
        return shell.power.session_action(args[1], args[2])
    elseif action == "act_try" then
        local ok, err = pcall(function() return shell.power.session_action(args[1], args[2]) end)
        return { ok = ok, err = tostring(err) }
    end
    return nil
end
return M
"#,
        )
        .expect("script");

        // Extension without power capability
        let denied_dir = ext_root.path().join("test.power_denied");
        std::fs::create_dir_all(&denied_dir).expect("mkdir denied");
        std::fs::write(
            denied_dir.join("manifest.toml"),
            r#"
id = "test.power_denied"
name = "Power Denied"
version = "0.1.0"
kinds = ["service"]
capabilities = ["ipc"]
"#,
        )
        .expect("manifest");
        std::fs::write(
            denied_dir.join("init.luau"),
            r#"
local M = {}
function M.init() return {} end
function M.on_ipc(_state, action, _args)
    if action == "try_caps" then
        local ok, err = pcall(shell.power.capabilities)
        return { ok = ok, err = tostring(err) }
    elseif action == "try_act" then
        local ok, err = pcall(function() return shell.power.session_action("reboot", false) end)
        return { ok = ok, err = tostring(err) }
    end
    return nil
end
return M
"#,
        )
        .expect("script");

        let mut mgr = ExtensionManager::with_dirs(
            Arc::clone(&bridge) as Arc<dyn HostBridge>,
            Some(ext_root.path().to_path_buf()),
            None,
        );
        assert!(mgr.discover_and_load().is_empty());

        let caps = mgr
            .on_ipc("test.power_ok", "caps", Vec::new())
            .expect("power.capabilities()");
        assert_eq!(
            caps,
            json!({
                "can_suspend": true,
                "can_reboot": true,
                "can_poweroff": false,
            })
        );

        let _ = mgr
            .on_ipc("test.power_ok", "act", vec![json!("logout")])
            .expect("session_action logout default");
        let _ = mgr
            .on_ipc("test.power_ok", "act", vec![json!("reboot"), json!(false)])
            .expect("session_action reboot confirm");
        let _ = mgr
            .on_ipc("test.power_ok", "act", vec![json!("shutdown"), json!(true)])
            .expect("session_action shutdown execute");

        let bad = mgr
            .on_ipc("test.power_ok", "act_try", vec![json!("hibernate")])
            .expect("invalid action pcall");
        assert_eq!(bad["ok"], json!(false));

        let denied_caps = mgr
            .on_ipc("test.power_denied", "try_caps", Vec::new())
            .expect("denied caps");
        assert_eq!(denied_caps["ok"], json!(false));
        let denied_act = mgr
            .on_ipc("test.power_denied", "try_act", Vec::new())
            .expect("denied act");
        assert_eq!(denied_act["ok"], json!(false));

        let actions: Vec<ShellAction> = rx.try_iter().collect();
        assert_eq!(
            actions,
            vec![
                ShellAction::RequestSessionAction {
                    action: SessionPowerAction::Logout,
                    skip_confirm: false,
                },
                ShellAction::RequestSessionAction {
                    action: SessionPowerAction::Reboot,
                    skip_confirm: false,
                },
                ShellAction::ExecuteSessionAction(SessionPowerAction::Shutdown),
            ]
        );

        hub.stop();
    }

    #[test]
    fn ui_command_show_and_hide_tooltip_emit_owner_scoped_shell_actions() {
        let hub = ServiceHub::offline();
        let (tx, rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);
        let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
        let bridge =
            RealHostBridge::new(hub.clone(), dispatcher, popups).with_offline_io_sandbox(true);

        let show_res = bridge
            .ui_command(
                "kylver.audio",
                UiCommand::ShowTooltip {
                    text: "Volume 75%".to_owned(),
                },
            )
            .expect("ShowTooltip");
        assert_eq!(show_res["ok"], json!(true));

        let hide_res = bridge
            .ui_command("kylver.audio", UiCommand::HideTooltip)
            .expect("HideTooltip");
        assert_eq!(hide_res["ok"], json!(true));

        let actions: Vec<ShellAction> = rx.try_iter().collect();
        assert_eq!(
            actions,
            vec![
                ShellAction::ShowTooltip {
                    owner: "kylver.audio".to_owned(),
                    text: "Volume 75%".to_owned(),
                    anchor_rect: None,
                    monitor_name: None,
                    monitor_global_id: None,
                    is_panel: false,
                },
                ShellAction::HideTooltip {
                    owner: Some("kylver.audio".to_owned()),
                },
            ]
        );

        hub.stop();
    }

    #[test]
    fn compositor_snapshot_domain_json_includes_keyboard_locks() {
        let hub = ServiceHub::offline();
        hub.update_compositor_snapshot(kylver_protocol::ipc::CompositorSnapshot {
            keyboard_locks: kylver_protocol::ipc::KeyboardLockState {
                caps_lock: true,
                num_lock: false,
            },
            ..kylver_protocol::ipc::CompositorSnapshot::default()
        });
        let snap = hub.snapshot();
        let Ok(json) = snapshot_domain_to_json(&snap, ServiceDomain::Compositor) else {
            panic!("snapshot_domain_to_json(ServiceDomain::Compositor) must succeed");
        };
        assert_eq!(
            json["keyboard_locks"],
            json!({
                "caps_lock": true,
                "num_lock": false,
            })
        );
        hub.stop();
    }

    #[test]
    fn wave8_media_seek_set_position_and_refresh_position_bridge() {
        let (bridge, hub, _rx) = make_bridge();

        hub.media().set_players(
            vec![kylver_services::media::MprisPlayer {
                bus_name: "org.mpris.MediaPlayer2.spotify".to_owned(),
                key: "spotify".to_owned(),
                identity: "Spotify".to_owned(),
                desktop_entry: None,
                owner_pid: None,
                playback_status: kylver_services::media::PlaybackStatus::Playing,
                title: "Track One".to_owned(),
                artist: "Artist".to_owned(),
                album: "Album".to_owned(),
                art_url: None,
                track_id: Some("/org/mpris/MediaPlayer2/Track/1".to_owned()),
                length_us: Some(180_000_000),
                position_us: Some(30_000_000),
                position_updated_at_ms: Some(1_000),
                can_play: true,
                can_pause: true,
                can_go_next: true,
                can_go_previous: true,
                can_seek: true,
                can_control: true,
                is_proxy: false,
                has_active_audio_stream: true,
            }],
            true,
        );
        hub.sync_service_snapshots();

        let refreshed = bridge
            .media_call("test.media", "refresh_position", Value::Null)
            .expect("refresh_position");
        assert_eq!(refreshed["ok"], json!(true));
        assert_eq!(refreshed["position_us"], json!(30_000_000));

        let set_res = bridge
            .media_call(
                "test.media",
                "set_position",
                json!({ "position_us": 60_000_000 }),
            )
            .expect("set_position");
        assert_eq!(set_res["ok"], json!(true));
        assert_eq!(set_res["position_us"], json!(60_000_000));
        assert_eq!(
            hub.snapshot().media.active.and_then(|p| p.position_us),
            Some(60_000_000)
        );

        let seek_res = bridge
            .media_call("test.media", "seek", json!({ "offset_us": -15_000_000 }))
            .expect("seek backward");
        assert_eq!(seek_res["ok"], json!(true));
        assert_eq!(seek_res["position_us"], json!(45_000_000));

        // Clamps above track length cleanly.
        let clamped_res = bridge
            .media_call("test.media", "set_position", json!(999_000_000))
            .expect("clamped set_position");
        assert_eq!(clamped_res["position_us"], json!(180_000_000));

        // Negative position_us and non-integer inputs are strictly rejected.
        assert!(
            bridge
                .media_call("test.media", "set_position", json!(-5))
                .is_err()
        );
        assert!(bridge.media_call("test.media", "seek", json!(1.5)).is_err());

        // Player with can_seek == false rejects seek & set_position.
        hub.media().set_players(
            vec![kylver_services::media::MprisPlayer {
                bus_name: "org.mpris.MediaPlayer2.radio".to_owned(),
                key: "radio".to_owned(),
                identity: "Radio".to_owned(),
                desktop_entry: None,
                owner_pid: None,
                playback_status: kylver_services::media::PlaybackStatus::Playing,
                title: "Live".to_owned(),
                artist: String::new(),
                album: String::new(),
                art_url: None,
                track_id: None,
                length_us: None,
                position_us: Some(0),
                position_updated_at_ms: Some(1_000),
                can_play: true,
                can_pause: true,
                can_go_next: false,
                can_go_previous: false,
                can_seek: false,
                can_control: true,
                is_proxy: false,
                has_active_audio_stream: true,
            }],
            true,
        );
        assert!(
            bridge
                .media_call("test.media", "set_position", json!(5_000_000))
                .is_err()
        );
        assert!(
            bridge
                .media_call("test.media", "seek", json!(5_000_000))
                .is_err()
        );

        hub.stop();
    }

    #[test]
    fn wave8_clipboard_pin_unpin_toggle_pin_and_clear_options_bridge() {
        let (bridge, hub, _rx) = make_bridge();

        let _ = hub.clipboard().record_text("first note", &["text/plain"]);
        let _ = hub.clipboard().record_text("second note", &["text/plain"]);
        let entries = hub.clipboard().list();
        assert_eq!(entries.len(), 2);
        let id_first = entries
            .iter()
            .find(|e| e.text.as_deref() == Some("first note"))
            .expect("first entry")
            .id
            .clone();

        let pin_res = bridge
            .clipboard_call("test.clip", "pin", json!({ "id": id_first }))
            .expect("clipboard.pin");
        assert_eq!(pin_res["ok"], json!(true));
        assert_eq!(pin_res["pinned"], json!(true));

        // clear(false) preserves pinned entry and removes unpinned entry.
        let clear_unpinned = bridge
            .clipboard_call("test.clip", "clear", json!({ "include_pinned": false }))
            .expect("clipboard.clear(false)");
        assert_eq!(clear_unpinned["ok"], json!(true));
        assert_eq!(clear_unpinned["include_pinned"], json!(false));
        let remaining = hub.clipboard().list();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].id, id_first);
        assert!(remaining[0].pinned);

        // toggle_pin flips true -> false -> true, and unpin sets false.
        let toggle_off = bridge
            .clipboard_call("test.clip", "toggle_pin", json!(id_first))
            .expect("clipboard.toggle_pin off");
        assert_eq!(toggle_off["pinned"], json!(false));
        let toggle_on = bridge
            .clipboard_call("test.clip", "toggle_pin", json!(id_first))
            .expect("clipboard.toggle_pin on");
        assert_eq!(toggle_on["pinned"], json!(true));
        let unpin_res = bridge
            .clipboard_call("test.clip", "unpin", json!(id_first))
            .expect("clipboard.unpin");
        assert_eq!(unpin_res["pinned"], json!(false));

        // Re-pin then clear(true) wipes everything including pinned.
        bridge
            .clipboard_call("test.clip", "pin", json!(id_first))
            .expect("re-pin");
        let clear_all = bridge
            .clipboard_call("test.clip", "clear", json!(true))
            .expect("clipboard.clear(true)");
        assert_eq!(clear_all["include_pinned"], json!(true));
        assert!(hub.clipboard().list().is_empty());

        // Non-boolean include_pinned is rejected.
        assert!(
            bridge
                .clipboard_call("test.clip", "clear", json!("yes"))
                .is_err()
        );

        hub.stop();
    }

    #[test]
    fn wave8_theme_list_current_preview_colors_revert_and_remove_bridge() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = kylver_services::ServicePaths::in_dir(tmp.path());
        let user_themes_dir = tmp.path().join("config/themes");
        std::fs::create_dir_all(&user_themes_dir).expect("mkdir user themes");
        let user_theme_file = user_themes_dir.join("my-sunset.toml");
        std::fs::write(
            &user_theme_file,
            r##"
name = "My Sunset"
is_light = false

[surface]
base = "#1c1418"
accent = "#e87a5d"
"##,
        )
        .expect("write user theme");
        let user_theme_toml = tmp.path().join("config/theme.toml");
        std::fs::write(&user_theme_toml, "preset = \"tokyo-night\"\n").expect("write theme.toml");

        let hub = ServiceHub::with_paths(paths);
        let (tx, rx) = mpsc::channel();
        let bridge = RealHostBridge::new(
            hub.clone(),
            ShellDispatcher::from_mpsc(tx),
            Arc::new(Mutex::new(PopupCoordinator::new())),
        )
        .with_offline_io_sandbox(true);

        // 1. theme.list returns rich ThemeEntry objects including stock + user themes.
        let list = bridge
            .theme_call("test.theme", "list", Value::Null)
            .expect("theme.list");
        let entries = list.as_array().expect("list array");
        let custom = entries
            .iter()
            .find(|e| e["slug"] == "my-sunset")
            .expect("custom my-sunset entry");
        assert_eq!(custom["is_user"], json!(true));
        assert_eq!(custom["deletable"], json!(true));
        assert_eq!(custom["palette"]["background"], json!("#1c1418"));
        assert_eq!(custom["palette"]["accent"], json!("#e87a5d"));
        assert!(custom["palette"]["foreground"].as_str().is_some());
        assert!(custom["palette"]["lighter_background"].as_str().is_some());

        let stock = entries
            .iter()
            .find(|e| e["slug"] == "tokyo-night")
            .expect("stock tokyo-night entry");
        assert_eq!(stock["is_stock"], json!(true));
        assert_eq!(stock["is_active"], json!(true));
        assert_eq!(stock["deletable"], json!(false));
        assert_eq!(stock["palette"]["background"], json!("#1a1b26"));
        assert_eq!(stock["palette"]["foreground"], json!("#c0caf5"));
        assert_eq!(stock["palette"]["accent"], json!("#7aa2f7"));

        let light = entries
            .iter()
            .find(|e| e["slug"] == "kylver-light")
            .expect("stock kylver-light entry");
        assert_eq!(light["is_light"], json!(true));
        assert_eq!(light["is_stock"], json!(true));
        assert_ne!(
            light["palette"]["background"],
            stock["palette"]["background"]
        );
        assert_ne!(
            light["palette"]["foreground"],
            stock["palette"]["foreground"]
        );

        // Launcher snapshot carries matching palette previews for dark, light, and custom themes.
        let launcher_palettes = &hub.snapshot().launcher.theme_palettes;
        assert_eq!(
            launcher_palettes
                .get("my-sunset")
                .map(|p| p.background.as_str()),
            Some("#1c1418")
        );
        assert_eq!(
            launcher_palettes
                .get("my-sunset")
                .map(|p| p.accent.as_str()),
            Some("#e87a5d")
        );
        assert_eq!(
            launcher_palettes
                .get("tokyo-night")
                .map(|p| p.background.as_str()),
            Some("#1a1b26")
        );
        assert_eq!(
            launcher_palettes
                .get("kylver-light")
                .map(|p| p.background.as_str()),
            light["palette"]["background"].as_str()
        );

        // 2. theme.current returns committed ThemeCurrentInfo.
        let current = bridge
            .theme_call("test.theme", "current", Value::Null)
            .expect("theme.current");
        assert_eq!(current["slug"], json!("tokyo-night"));
        assert_eq!(current["is_light"], json!(false));

        // 3. theme.preview_colors("nord") previews in-memory without writing theme.toml.
        let preview = bridge
            .theme_call("test.theme", "preview_colors", json!("nord"))
            .expect("theme.preview_colors(nord)");
        assert_eq!(preview["ok"], json!(true));
        assert_eq!(preview["preset"], json!("nord"));
        assert_eq!(preview["previewing"], json!(true));
        assert_eq!(hub.snapshot().theme.active_preset, "nord");
        assert_eq!(
            std::fs::read_to_string(&user_theme_toml).expect("read theme.toml"),
            "preset = \"tokyo-night\"\n"
        );
        assert!(
            rx.try_iter()
                .any(|a| matches!(a, ShellAction::RequestRedraw)),
            "preview_colors must dispatch RequestRedraw"
        );

        // 4. theme.preview_colors(null) reverts cleanly to committed theme.
        let reverted = bridge
            .theme_call("test.theme", "preview_colors", Value::Null)
            .expect("theme.preview_colors(nil)");
        assert_eq!(reverted["ok"], json!(true));
        assert_eq!(reverted["preset"], json!("tokyo-night"));
        assert_eq!(reverted["previewing"], json!(false));
        assert_eq!(hub.snapshot().theme.active_preset, "tokyo-night");
        assert!(
            rx.try_iter()
                .any(|a| matches!(a, ShellAction::RequestRedraw)),
            "preview_colors revert must dispatch RequestRedraw"
        );

        // 5. theme.remove deletes inactive user theme and rejects stock/traversal slugs.
        assert!(
            bridge
                .theme_call("test.theme", "remove", json!("tokyo-night"))
                .is_err()
        );
        assert!(
            bridge
                .theme_call("test.theme", "remove", json!("../escape"))
                .is_err()
        );
        let removed = bridge
            .theme_call("test.theme", "remove", json!("my-sunset"))
            .expect("theme.remove(my-sunset)");
        assert_eq!(removed["ok"], json!(true));
        assert!(!user_theme_file.exists());

        hub.stop();
    }

    #[test]
    fn wave8_network_vpn_list_connect_and_disconnect_bridge() {
        let (bridge, hub, _rx) = make_bridge();

        let mut net = hub.network().snapshot();
        net.vpns = vec![
            kylver_services::network::VpnConnection {
                uuid: "11111111-1111-1111-1111-111111111111".to_owned(),
                name: "Work WireGuard".to_owned(),
                vpn_type: "wireguard".to_owned(),
                active: true,
                state: kylver_services::network::NM_ACTIVE_CONNECTION_STATE_ACTIVATED,
                settings_path: Some("/org/freedesktop/NetworkManager/Settings/1".to_owned()),
                active_path: Some("/org/freedesktop/NetworkManager/ActiveConnection/1".to_owned()),
            },
            kylver_services::network::VpnConnection {
                uuid: "22222222-2222-2222-2222-222222222222".to_owned(),
                name: "Home OpenVPN".to_owned(),
                vpn_type: "vpn".to_owned(),
                active: false,
                state: kylver_services::network::NM_ACTIVE_CONNECTION_STATE_UNKNOWN,
                settings_path: Some("/org/freedesktop/NetworkManager/Settings/2".to_owned()),
                active_path: None,
            },
        ];
        net.active_vpn = Some("Work WireGuard".to_owned());
        hub.network().set_snapshot(net);
        hub.sync_service_snapshots();

        let vpn_list = bridge
            .network_call("test.net", "vpn_list", Value::Null)
            .expect("network.vpn_list");
        let arr = vpn_list.as_array().expect("vpn array");
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[0]["name"], json!("Work WireGuard"));
        assert_eq!(arr[0]["vpn_type"], json!("wireguard"));
        assert_eq!(arr[0]["active"], json!(true));
        assert_eq!(arr[1]["name"], json!("Home OpenVPN"));
        assert_eq!(arr[1]["active"], json!(false));

        // Unknown/unsafe VPN returns InvalidArgument; inactive disconnect returns InvalidArgument;
        // valid VPN in offline/sandbox mode returns OperationFailed synchronously.
        assert!(matches!(
            bridge.network_call("test.net", "vpn_connect", json!("nonexistent")),
            Err(HostError::InvalidArgument(_))
        ));
        assert!(matches!(
            bridge.network_call("test.net", "vpn_disconnect", json!("Home OpenVPN")),
            Err(HostError::InvalidArgument(_))
        ));
        assert!(matches!(
            bridge.network_call("test.net", "vpn_connect", json!("Home OpenVPN")),
            Err(HostError::OperationFailed(_))
        ));
        assert!(matches!(
            bridge.network_call("test.net", "vpn_disconnect", json!("Work WireGuard")),
            Err(HostError::OperationFailed(_))
        ));

        // When NetworkManager is available and not sandboxed, vpn_connect/vpn_disconnect resolve
        // synchronously and spawn async work immediately without blocking the UI thread.
        let mut live_net = hub.network().snapshot();
        live_net.available = true;
        hub.network().set_snapshot(live_net);
        hub.sync_service_snapshots();
        let (tx_live, _rx_live) = mpsc::channel();
        let live_bridge = RealHostBridge::new(
            hub.clone(),
            ShellDispatcher::from_mpsc(tx_live),
            Arc::new(Mutex::new(PopupCoordinator::new())),
        );
        let connect_res = live_bridge
            .network_call("test.net", "vpn_connect", json!("Home OpenVPN"))
            .expect("live vpn_connect returns pending immediately");
        assert_eq!(
            connect_res,
            json!({
                "ok": true,
                "uuid": "22222222-2222-2222-2222-222222222222",
                "pending": true,
            })
        );
        let disconnect_res = live_bridge
            .network_call("test.net", "vpn_disconnect", json!("Work WireGuard"))
            .expect("live vpn_disconnect returns pending immediately");
        assert_eq!(
            disconnect_res,
            json!({
                "ok": true,
                "uuid": "11111111-1111-1111-1111-111111111111",
                "pending": true,
            })
        );

        // `try_block_on_timeout` must bound stalled futures and report a timeout error.
        let timeout_err = live_bridge
            .try_block_on_timeout(Duration::from_millis(25), "test.stalled", async {
                tokio::time::sleep(Duration::from_secs(5)).await;
            })
            .expect_err("stalled future must time out cleanly");
        assert!(
            matches!(timeout_err, HostError::OperationFailed(ref msg) if msg.contains("timed out")),
            "expected timeout OperationFailed, got {timeout_err:?}"
        );

        hub.stop();
    }

    #[test]
    fn wave8_power_charge_limit_top_up_once_and_cancel_top_up_bridge() {
        let tmp = TempDir::new().expect("tempdir");
        let sysfs_root = tmp.path().join("power_supply");
        let bat0 = sysfs_root.join("BAT0");
        std::fs::create_dir_all(&bat0).expect("mkdir BAT0");
        let threshold_file = bat0.join("charge_control_end_threshold");
        std::fs::write(&threshold_file, "100\n").expect("write threshold");
        let state_file = tmp.path().join("charge-limit.json");

        let (bridge, hub, _rx) = make_bridge();
        let initial = hub
            .power()
            .set_charge_limit_paths(sysfs_root, Some(state_file));
        assert!(initial.supported);
        assert!(initial.writable);
        hub.sync_service_snapshots();

        let power_events = Arc::new(AtomicU64::new(0));
        let power_events_sub = Arc::clone(&power_events);
        hub.subscribe_slices(&[ServiceSlice::Power], move |_| {
            power_events_sub.fetch_add(1, Ordering::SeqCst);
        });

        let rev_before = hub.snapshot().slices.get(ServiceSlice::Power);

        // Enable 80% charge limit.
        let enabled_res = bridge
            .power_call("test.power", "set_charge_limit", json!([true, 80]))
            .expect("power.set_charge_limit(true, 80)");
        assert_eq!(enabled_res["ok"], json!(true));
        assert_eq!(enabled_res["enabled"], json!(true));
        assert_eq!(enabled_res["percent"], json!(80));
        assert_eq!(enabled_res["top_up_active"], json!(false));
        assert_eq!(
            std::fs::read_to_string(&threshold_file)
                .expect("read threshold")
                .trim(),
            "80"
        );
        assert!(hub.snapshot().slices.get(ServiceSlice::Power) > rev_before);
        assert!(power_events.load(Ordering::SeqCst) >= 1);

        // One-shot top-up writes 100 and marks top_up_active = true.
        let top_up_res = bridge
            .power_call("test.power", "top_up_once", Value::Null)
            .expect("power.top_up_once");
        assert_eq!(top_up_res["ok"], json!(true));
        assert_eq!(top_up_res["top_up_active"], json!(true));
        assert_eq!(
            std::fs::read_to_string(&threshold_file)
                .expect("read threshold after top_up_once")
                .trim(),
            "100"
        );
        assert!(hub.snapshot().power.top_up_active);

        // Cancel top-up re-arms 80% immediately.
        let cancel_res = bridge
            .power_call("test.power", "cancel_top_up", Value::Null)
            .expect("power.cancel_top_up");
        assert_eq!(cancel_res["ok"], json!(true));
        assert_eq!(cancel_res["top_up_active"], json!(false));
        assert_eq!(cancel_res["percent"], json!(80));
        assert_eq!(
            std::fs::read_to_string(&threshold_file)
                .expect("read threshold after cancel_top_up")
                .trim(),
            "80"
        );

        // Disable charge limit writes 100 while preserving saved percent.
        let disable_res = bridge
            .power_call(
                "test.power",
                "set_charge_limit",
                json!({ "enabled": false }),
            )
            .expect("power.set_charge_limit(false)");
        assert_eq!(disable_res["enabled"], json!(false));
        assert_eq!(
            std::fs::read_to_string(&threshold_file)
                .expect("read threshold after disable")
                .trim(),
            "100"
        );

        // Out-of-bounds percent and non-bool enabled are rejected cleanly.
        assert!(matches!(
            bridge.power_call("test.power", "set_charge_limit", json!([true, 49])),
            Err(HostError::InvalidArgument(_))
        ));
        assert!(matches!(
            bridge.power_call("test.power", "set_charge_limit", json!([true, 96])),
            Err(HostError::InvalidArgument(_))
        ));
        assert!(matches!(
            bridge.power_call("test.power", "set_charge_limit", json!(["yes", 80])),
            Err(HostError::InvalidArgument(_))
        ));

        hub.stop();
    }

    #[test]
    fn wave8_fcitx5_set_im_and_compositor_aliases_bridge() {
        let tmp = TempDir::new().expect("tempdir");
        let profile_path = tmp.path().join("config/fcitx5/profile");
        std::fs::create_dir_all(profile_path.parent().expect("parent")).expect("mkdir fcitx5");
        std::fs::write(
            &profile_path,
            r#"
[Groups/0]
Name=Default
Default Layout=us
DefaultIM=keyboard-us

[Groups/0/Items/0]
Name=keyboard-us
Layout=

[Groups/0/Items/1]
Name=mozc
Layout=

[GroupOrder]
0=Default
"#,
        )
        .expect("write fcitx5 profile");

        let drm_dir = tmp.path().join("drm");
        let bl_dir = tmp.path().join("backlight");
        std::fs::create_dir_all(drm_dir.join("card0-DP-1/ddc/i2c-5")).expect("mkdir ddc");
        std::fs::create_dir_all(&bl_dir).expect("mkdir backlight");
        let transport = Arc::new(kylver_services::InMemoryDdcTransport::new().with_bus(5, 70));
        let monitors = kylver_services::MonitorBrightnessService::with_deps(
            drm_dir,
            bl_dir,
            transport,
            kylver_services::DEFAULT_BRIGHTNESS_CACHE_TTL,
            kylver_services::DEFAULT_BRIGHTNESS_WRITE_HOLDOFF,
            Duration::from_millis(20),
            None,
        );
        let paths = kylver_services::ServicePaths::in_dir(tmp.path());
        let hub = ServiceHub::with_paths_and_monitors(paths, monitors);
        hub.update_compositor_snapshot(kylver_protocol::ipc::CompositorSnapshot {
            outputs: vec![kylver_protocol::ipc::OutputSummary {
                name: "DP-1".to_owned(),
                width: 2560,
                height: 1440,
                internal: false,
                focused: true,
                ..kylver_protocol::ipc::OutputSummary::default()
            }],
            ..kylver_protocol::ipc::CompositorSnapshot::default()
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if hub
                .snapshot()
                .brightness_by_connector
                .get("DP-1")
                .is_some_and(|b| b.available && b.percent == 70)
            {
                break;
            }
            thread::sleep(Duration::from_millis(15));
        }

        let (tx, rx) = mpsc::channel();
        let bridge = RealHostBridge::new(
            hub.clone(),
            ShellDispatcher::from_mpsc(tx),
            Arc::new(Mutex::new(PopupCoordinator::new())),
        )
        .with_offline_io_sandbox(true);

        // fcitx5.set_im switches active input method cleanly.
        let im_snap = bridge
            .fcitx5_call("test.im", "set_im", json!("mozc"))
            .expect("fcitx5.set_im");
        assert_eq!(im_snap["active_im"], json!("mozc"));
        assert_eq!(im_snap["is_ime_active"], json!(true));

        // compositor.brightness_list returns MonitorBrightnessEntry array.
        let blist = bridge
            .compositor_call("test.comp", "brightness_list", Value::Null)
            .expect("brightness_list");
        let blist_arr = blist.as_array().expect("brightness_list array");
        assert_eq!(blist_arr.len(), 1);
        assert_eq!(blist_arr[0]["output_name"], json!("DP-1"));
        assert_eq!(blist_arr[0]["percent"], json!(70));
        assert_eq!(blist_arr[0]["device"], json!("i2c-5"));

        // brightness_set accepts `output` key and updates MonitorBrightnessService.
        let bset = bridge
            .compositor_call(
                "test.comp",
                "brightness_set",
                json!({ "percent": 55, "output": "DP-1" }),
            )
            .expect("brightness_set with output");
        assert_eq!(bset["output_name"], json!("DP-1"));
        assert_eq!(bset["connector"], json!("DP-1"));
        assert_eq!(bset["percent"], json!(55));

        // night_light_status, set_night_light, toggle_night_light.
        let nl0 = bridge
            .compositor_call("test.comp", "night_light_status", Value::Null)
            .expect("night_light_status");
        assert_eq!(nl0["enabled"], json!(false));

        let nl1 = bridge
            .compositor_call("test.comp", "set_night_light", json!([true, 3600]))
            .expect("set_night_light");
        assert_eq!(nl1["enabled"], json!(true));
        assert_eq!(nl1["kelvin"], json!(3600));

        let nl2 = bridge
            .compositor_call("test.comp", "toggle_night_light", Value::Null)
            .expect("toggle_night_light off");
        assert_eq!(nl2["enabled"], json!(false));

        let nl3 = bridge
            .compositor_call("test.comp", "toggle_night_light", Value::Null)
            .expect("toggle_night_light on");
        assert_eq!(nl3["enabled"], json!(true));

        // cycle_xkb_layout & set_xkb_layout dispatch expected ShellActions.
        let cyc = bridge
            .compositor_call("test.comp", "cycle_xkb_layout", json!(1))
            .expect("cycle_xkb_layout");
        assert_eq!(cyc["delta"], json!(1));
        let set_xkb = bridge
            .compositor_call("test.comp", "set_xkb_layout", json!(2))
            .expect("set_xkb_layout");
        assert_eq!(set_xkb["index"], json!(2));

        let actions: Vec<ShellAction> = rx.try_iter().collect();
        assert!(actions.contains(&ShellAction::SwitchKeyboardLayout(1)));
        assert!(actions.contains(&ShellAction::SetKeyboardLayoutIndex(2)));
        assert!(
            actions
                .iter()
                .filter(|a| matches!(a, ShellAction::SetNightLight { .. }))
                .count()
                >= 3
        );

        hub.stop();
    }

    #[test]
    fn brightness_list_and_get_lazily_refresh_stale_external_monitors_only_on_demand() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let drm_dir = tmp.path().join("drm");
        let bl_dir = tmp.path().join("backlight");
        std::fs::create_dir_all(drm_dir.join("card0-DP-1/ddc/i2c-7")).expect("mkdir ddc");
        std::fs::create_dir_all(&bl_dir).expect("mkdir backlight");

        let transport = Arc::new(kylver_services::InMemoryDdcTransport::new().with_bus(7, 60));
        let ttl = Duration::from_millis(45);
        let monitors = kylver_services::MonitorBrightnessService::with_deps(
            drm_dir,
            bl_dir,
            transport.clone(),
            ttl,
            Duration::from_millis(40),
            Duration::from_millis(15),
            None,
        );
        let hub = ServiceHub::offline_with_monitors(monitors);
        let bridge = RealHostBridge::new(
            hub.clone(),
            ShellDispatcher::noop(),
            Arc::new(Mutex::new(PopupCoordinator::new())),
        )
        .with_offline_io_sandbox(true);

        hub.update_compositor_snapshot(kylver_protocol::ipc::CompositorSnapshot {
            outputs: vec![kylver_protocol::ipc::OutputSummary {
                name: "DP-1".to_owned(),
                width: 2560,
                height: 1440,
                internal: false,
                focused: true,
                ..kylver_protocol::ipc::OutputSummary::default()
            }],
            ..kylver_protocol::ipc::CompositorSnapshot::default()
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        while hub
            .snapshot()
            .brightness_by_connector
            .get("DP-1")
            .is_none_or(|b| !b.available || b.percent != 60)
            && Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(transport.get_calls(), vec![7]);

        // Idle across 3x TTL -> zero background DDC reads.
        thread::sleep(ttl * 3);
        assert_eq!(transport.get_calls(), vec![7]);

        // Opening monitor panel calls `brightness_list` -> triggers on-demand refresh of stale DP-1.
        transport.set_bus_value(7, 42);
        let _ = bridge
            .compositor_call("kylver.monitor", "brightness_list", Value::Null)
            .expect("brightness_list");
        let refresh_deadline = Instant::now() + Duration::from_secs(2);
        while hub
            .snapshot()
            .brightness_by_connector
            .get("DP-1")
            .map(|b| b.percent)
            != Some(42)
            && Instant::now() < refresh_deadline
        {
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(transport.get_calls(), vec![7, 7]);

        // Fresh query within TTL does not trigger another DDC read.
        transport.set_bus_value(7, 90);
        let fresh_get = bridge
            .compositor_call("kylver.monitor", "brightness_get", json!("DP-1"))
            .expect("fresh brightness_get");
        assert_eq!(fresh_get["percent"], json!(42));
        thread::sleep(Duration::from_millis(15));
        assert_eq!(transport.get_calls(), vec![7, 7]);

        // After TTL expires, `brightness_get("DP-1")` triggers lazy refresh to 90%.
        thread::sleep(ttl * 2);
        let _ = bridge
            .compositor_call("kylver.monitor", "brightness_get", json!("DP-1"))
            .expect("stale brightness_get");
        let get_deadline = Instant::now() + Duration::from_secs(2);
        while hub
            .snapshot()
            .brightness_by_connector
            .get("DP-1")
            .map(|b| b.percent)
            != Some(90)
            && Instant::now() < get_deadline
        {
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(transport.get_calls(), vec![7, 7, 7]);

        hub.stop();
    }

    #[test]
    fn sub_popup_commands_preserve_extension_owner_anchor_and_targeted_close() {
        let hub = ServiceHub::offline();
        let (tx, rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);
        let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
        let anchors = Arc::new(BarAnchorRegistry::new());
        let bridge =
            RealHostBridge::new(hub.clone(), dispatcher, popups).with_bar_anchors(anchors.clone());

        // Register a bar anchor for `kylver.tray` on DP-1.
        anchors.record(crate::overlay_host::BarWidgetAnchor {
            owner_id: "kylver.tray".to_owned(),
            monitor_name: "DP-1".to_owned(),
            monitor_global_id: Some(7),
            section: BarSection::Right,
            order: 2,
            rect: LogicalRect::from_array([1240.0, 0.0, 48.0, 30.0]),
            has_panel: true,
        });

        // 1. Opening `manage` popup from `kylver.tray` keeps owner_id = "kylver.tray" and
        //    sets content_panel_id = Some("manage") anchored to `kylver.tray`'s bar slot.
        let manage_res = bridge
            .ui_command(
                "kylver.tray",
                UiCommand::OpenPopup {
                    popup_id: Some("manage".to_owned()),
                    monitor: Some("DP-1".to_owned()),
                },
            )
            .expect("open tray manage popup");
        assert_eq!(manage_res["visible"], json!(true));
        assert_eq!(manage_res["owner_id"], json!("kylver.tray"));
        assert_eq!(manage_res["panel_id"], json!("manage"));
        {
            let popups = bridge.popups().lock().expect("popups lock");
            assert_eq!(popups.active_popout_owner(), Some("kylver.tray"));
            assert_eq!(popups.active_content_panel_id(), Some("manage"));
            assert_eq!(
                popups.active().and_then(|a| a.kind.monitor_global_id()),
                Some(7),
                "popup must inherit kylver.tray's registered bar anchor on DP-1"
            );
        }
        assert_eq!(
            rx.try_recv().expect("show luau-panel"),
            ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned())
        );
        assert_eq!(rx.try_recv().expect("redraw"), ShellAction::RequestRedraw);

        // 2. Closing a different sub-popup (`dbusmenu`) must NOT dismiss `manage`.
        let wrong_close = bridge
            .ui_command(
                "kylver.tray",
                UiCommand::ClosePopup {
                    popup_id: Some("dbusmenu".to_owned()),
                },
            )
            .expect("close mismatched sub-popup");
        assert_eq!(wrong_close["closed"], json!(false));
        assert!(rx.try_recv().is_err());

        // 3. Switching to `dbusmenu` via TogglePopup replaces `manage` instead of toggling off.
        let dbus_res = bridge
            .ui_command(
                "kylver.tray",
                UiCommand::TogglePopup {
                    popup_id: Some("dbusmenu".to_owned()),
                    monitor: Some("DP-1".to_owned()),
                },
            )
            .expect("switch to dbusmenu popup");
        assert_eq!(dbus_res["visible"], json!(true));
        {
            let popups = bridge.popups().lock().expect("popups lock");
            assert_eq!(popups.active_popout_owner(), Some("kylver.tray"));
            assert_eq!(popups.active_content_panel_id(), Some("dbusmenu"));
        }
        assert_eq!(
            rx.try_recv().expect("show luau-panel"),
            ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned())
        );
        assert_eq!(rx.try_recv().expect("redraw"), ShellAction::RequestRedraw);

        // 4. Closing `dbusmenu` dismisses the popup and hides LUAU_PANEL_SURFACE_ID.
        let close_res = bridge
            .ui_command(
                "kylver.tray",
                UiCommand::ClosePopup {
                    popup_id: Some("dbusmenu".to_owned()),
                },
            )
            .expect("close dbusmenu popup");
        assert_eq!(close_res["closed"], json!(true));
        assert!(
            bridge
                .popups()
                .lock()
                .expect("popups lock")
                .active()
                .is_none()
        );
        assert_eq!(
            rx.try_recv().expect("hide luau-panel"),
            ShellAction::HidePanel(LUAU_PANEL_SURFACE_ID.to_owned())
        );
        assert_eq!(rx.try_recv().expect("redraw"), ShellAction::RequestRedraw);

        // 5. Closing `dbusmenu` while another extension owns the active popup must NOT steal it.
        let _ = bridge
            .ui_command(
                "kylver.audio",
                UiCommand::OpenPanel {
                    panel_id: Some("kylver.audio".to_owned()),
                    monitor: None,
                },
            )
            .expect("open audio panel");
        while rx.try_recv().is_ok() {}
        let foreign_close = bridge
            .ui_command(
                "kylver.tray",
                UiCommand::ClosePopup {
                    popup_id: Some("dbusmenu".to_owned()),
                },
            )
            .expect("foreign close_popup");
        assert_eq!(foreign_close["closed"], json!(false));
        assert_eq!(
            bridge
                .popups()
                .lock()
                .expect("popups lock")
                .active_popout_owner(),
            Some("kylver.audio")
        );
        assert!(rx.try_recv().is_err());

        hub.stop();
    }

    #[test]
    fn wire_service_events_syncs_workspace_count_to_kylver_workspaces_live() {
        let bundled_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions");
        assert!(
            bundled_dir.join("kylver.workspaces/init.luau").is_file(),
            "bundled kylver.workspaces must exist"
        );

        let hub = ServiceHub::offline();
        let (tx, _rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);
        let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
        let bridge = Arc::new(RealHostBridge::new(hub.clone(), dispatcher.clone(), popups));
        let ext_mgr = Arc::new(Mutex::new(ExtensionManager::with_dirs(
            Arc::clone(&bridge) as Arc<dyn HostBridge>,
            Some(bundled_dir),
            None,
        )));

        {
            let mut mgr = ext_mgr.lock().expect("mgr lock");
            let errs = mgr.discover_and_load();
            assert!(errs.is_empty(), "load errors: {errs:?}");
            let _ = sync_shell_config_to_extensions(&mut mgr, &hub.snapshot().config);
        }

        let _guard = wire_service_events_to_extensions(&hub, Arc::clone(&ext_mgr), dispatcher);
        let monitor_ctx = kylver_luau::MonitorCtx {
            monitor_name: "DP-1".to_owned(),
            bar_thickness: 30.0,
            vertical: false,
            ..kylver_luau::MonitorCtx::default()
        };

        let ws_slot_count = |mgr: &mut ExtensionManager| -> usize {
            let node = mgr
                .render_bar(WORKSPACES_EXTENSION_ID, &monitor_ctx)
                .expect("render kylver.workspaces");
            fn count_ws(node: &kylver_luau::ViewNode) -> usize {
                match node {
                    kylver_luau::ViewNode::Row { children, .. }
                    | kylver_luau::ViewNode::Col { children, .. }
                    | kylver_luau::ViewNode::Scroll { children, .. } => {
                        children.iter().map(count_ws).sum()
                    }
                    kylver_luau::ViewNode::BarIconButton { props, .. } => usize::from(
                        props
                            .events
                            .key
                            .as_deref()
                            .is_some_and(|k| k.starts_with("ws-") && k != "ws-layout-badge"),
                    ),
                    _ => 0,
                }
            }
            count_ws(&node)
        };

        assert_eq!(
            ws_slot_count(&mut ext_mgr.lock().expect("mgr lock")),
            5,
            "default workspace_count must render 5 slots"
        );

        // 1. Connected compositor snapshot whose workspace_count (9) differs from ShellConfig (5)
        //    (e.g. higher-precedence kylver.toml or runtime Action::SetWorkspaceCount) must NOT be
        //    shadowed by RealHostBridge's injected ShellConfig.workspace_count.
        hub.update_compositor_snapshot(kylver_protocol::ipc::CompositorSnapshot {
            wayland_display: "wayland-test".to_owned(),
            active_workspace: 1,
            active_layout: "master".to_owned(),
            workspace_count: 9,
            ..kylver_protocol::ipc::CompositorSnapshot::default()
        });

        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if ws_slot_count(&mut ext_mgr.lock().expect("mgr lock")) == 9 {
                break;
            }
            thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(
            ws_slot_count(&mut ext_mgr.lock().expect("mgr lock")),
            9,
            "connected CompositorSnapshot workspace_count = 9 must take effect over ShellConfig default 5"
        );

        // 2. Updating an unrelated extension setting (show_layout_badge = false) while
        //    ShellConfig.workspace_count is unchanged (5) must NOT clobber the live compositor
        //    snapshot count (9).
        let mut cfg_badge = hub.snapshot().config;
        let _ = cfg_badge.extensions.set_extension_setting(
            WORKSPACES_EXTENSION_ID,
            "show_layout_badge",
            json!(false),
        );
        hub.set_config(cfg_badge);
        thread::sleep(Duration::from_millis(60));
        assert_eq!(
            ws_slot_count(&mut ext_mgr.lock().expect("mgr lock")),
            9,
            "unrelated extension config change must not revert connected compositor workspace_count"
        );

        // 3. Subsequent connected compositor snapshot update (9 -> 7) takes effect live.
        hub.update_compositor_snapshot(kylver_protocol::ipc::CompositorSnapshot {
            wayland_display: "wayland-test".to_owned(),
            active_workspace: 1,
            active_layout: "master".to_owned(),
            workspace_count: 7,
            ..kylver_protocol::ipc::CompositorSnapshot::default()
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if ws_slot_count(&mut ext_mgr.lock().expect("mgr lock")) == 7 {
                break;
            }
            thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(
            ws_slot_count(&mut ext_mgr.lock().expect("mgr lock")),
            7,
            "connected CompositorSnapshot update 9 -> 7 must update kylver.workspaces live"
        );

        // 4. Unified ShellConfig.workspace_count change (5 -> 8) via Settings updates live.
        let mut cfg8 = hub.snapshot().config;
        cfg8.workspace_count = 8;
        hub.set_config(cfg8);

        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if ws_slot_count(&mut ext_mgr.lock().expect("mgr lock")) == 8 {
                break;
            }
            thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(
            ws_slot_count(&mut ext_mgr.lock().expect("mgr lock")),
            8,
            "ServiceSlice::Config workspace_count = 8 must live-update kylver.workspaces to 8 slots"
        );

        // 5. Lowering ShellConfig.workspace_count (8 -> 3) updates live.
        let mut cfg3 = hub.snapshot().config;
        cfg3.workspace_count = 3;
        hub.set_config(cfg3);

        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if ws_slot_count(&mut ext_mgr.lock().expect("mgr lock")) == 3 {
                break;
            }
            thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(
            ws_slot_count(&mut ext_mgr.lock().expect("mgr lock")),
            3,
            "ServiceSlice::Config workspace_count = 3 must live-update kylver.workspaces to 3 slots"
        );

        hub.stop();
    }
}
