// SPDX-License-Identifier: MIT

//! Real [`HostBridge`] implementation connecting sandboxed Luau shell extensions to Kylver's
//! [`ServiceHub`], [`ShellDispatcher`], [`PopupCoordinator`], [`ActiveModalState`], and OS I/O.
//!
//! Also provides extension directory discovery (`discover_bundled_extensions_dir`,
//! `discover_user_extensions_dir`) and RAII lifecycle guards ([`ExtensionEventGuard`],
//! [`ExtensionHotReloadGuard`]) wiring reactive service snapshots and filesystem hot-reloads into
//! an [`ExtensionManager`].

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use kylver_luau::{
    ExtensionManager, HostBridge, HostError, HostResult, HttpRequest, HttpResponse,
    OverlayInputMode, ProcessRunOutput, ProcessRunRequest, ProcessSpawnRequest, ServiceDomain,
    TimerSpec, UiCommand, XdgPaths,
};
use kylver_services::io_host::{TcpSocketManager, UnixSocketManager};
use kylver_services::{ServiceError, ServiceHub, ServiceSlice};
use serde_json::{Value, json};

use crate::overlay_host::{BarAnchorRegistry, PopupCoordinator};
use crate::surface::{ShellAction, ShellDispatcher};

mod arguments;
mod brightness;
mod capture_bridge;
mod clipboard_bridge;
mod compositor_bridge;
mod device_bridge;
mod discovery;
mod extension_config;
mod hot_reload;
mod io_bridge;
mod keyboard_backlight;
mod media_bridge;
mod modal_cache;
mod monitor_settings;
mod network_bridge;
mod night_light;
mod notifications_bridge;
mod overlays;
mod paths;
mod pipewire_bridge;
mod portal_polkit_bridge;
mod power_bridge;
mod runtime;
mod service_events;
mod session_bridge;
mod snapshots;
mod system_bridge;
mod theme_bridge;
mod timers;
mod ui_commands;

pub use discovery::{
    discover_bundled_extensions_dir, discover_bundled_extensions_dir_with,
    discover_user_extensions_dir, discover_user_extensions_dir_with,
};
pub(crate) use extension_config::clock_requires_second_ticks;
pub use extension_config::{
    RuntimeExtensionConfigs, WORKSPACES_EXTENSION_ID, extension_effective_config_json,
    sync_extensions_config, sync_shell_config_to_extensions,
};
pub use hot_reload::{
    ExtensionHotReloadGuard, spawn_extension_hot_reload, spawn_extension_hot_reload_with_bridge,
};
use modal_cache::ModalRegistryCache;
pub use notifications_bridge::dispatch_notification_invocation;
pub use overlays::{ActiveModal, ActiveModalState};
use paths::resolve_host_xdg_paths;
pub(crate) use service_events::fan_out_event as fan_out_bar_event;
pub use service_events::{
    ExtensionEventGuard, OfflineExtensionEvents, service_event_topic, slice_to_domain,
    slices_changed, wire_service_events_to_extensions,
};
pub use snapshots::snapshot_domain_to_json;
use timers::{ActiveTimer, VirtualTimer};

// Keep the original tracing target across capability modules.
const LOG_TARGET: &str = module_path!();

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
/// Tight upper bound for synchronous D-Bus/sysfs/fs waits executed from widget workers.
const FAST_BRIDGE_OP_TIMEOUT: Duration = Duration::from_millis(1_500);
/// Default upper bound for `try_block_on` host bridge waits so stalled services never hang a
/// widget worker indefinitely.
const DEFAULT_BRIDGE_OP_TIMEOUT: Duration = Duration::from_secs(5);
use kylver_luau::POLKIT_SUBMIT_TIMEOUT;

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
    ext_configs: RuntimeExtensionConfigs,
    timers: Arc<Mutex<HashMap<String, ActiveTimer>>>,
    virtual_timers_enabled: bool,
    virtual_now_ms: AtomicU64,
    virtual_timers: Mutex<HashMap<String, VirtualTimer>>,
    next_timer_id: AtomicU64,
    choosing_wallpaper: Arc<AtomicBool>,
    file_chooser_counter: AtomicU64,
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
            ext_configs: Arc::new(Mutex::new(HashMap::new())),
            timers: Arc::new(Mutex::new(HashMap::new())),
            virtual_timers_enabled: false,
            virtual_now_ms: AtomicU64::new(0),
            virtual_timers: Mutex::new(HashMap::new()),
            next_timer_id: AtomicU64::new(1),
            choosing_wallpaper: Arc::new(AtomicBool::new(false)),
            file_chooser_counter: AtomicU64::new(1),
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

    /// Shares runtime extension config overrides with [`crate::ShellHost`].
    #[must_use]
    pub fn with_ext_configs(mut self, ext_configs: RuntimeExtensionConfigs) -> Self {
        self.ext_configs = ext_configs;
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

    /// Rebuilds the cached modal command alias and [`kylver_luau::ModalSpec`] registry from `mgr`.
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

    fn upgrade_extensions(&self) -> Option<Arc<Mutex<ExtensionManager>>> {
        self.extensions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .and_then(Weak::upgrade)
    }

    pub(super) fn weak_extensions(&self) -> Option<Weak<Mutex<ExtensionManager>>> {
        self.extensions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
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
            merged.extend(persisted);
        }

        if let Some(ext_map) = self
            .ext_configs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(ext_id)
        {
            merged.extend(
                ext_map
                    .iter()
                    .map(|(key, value)| (key.clone(), value.clone())),
            );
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
        if ext_id == "kylver.clock" {
            let cfg = self.hub.snapshot_arc().config.clone();
            let needed = clock_requires_second_ticks(&cfg, updated.as_object());
            self.hub.set_clock_seconds_needed(needed);
        }
        self.dispatcher.dispatch(ShellAction::RequestRedraw);
        Ok(updated)
    }

    fn theme_tokens(&self) -> HostResult<Value> {
        let snap = self.hub.snapshot();
        serialize_json(&snap.theme.tokens)
    }

    fn ui_command(&self, ext_id: &str, command: UiCommand) -> HostResult<Value> {
        self.dispatch_ui(ext_id, command)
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
        let handle = {
            let mgr = mgr_arc.try_lock().map_err(|_| {
                HostError::OperationFailed("re-entrant IPC call blocked".to_owned())
            })?;
            mgr.extension_handle(&owner).ok_or_else(|| {
                HostError::OperationFailed(format!("IPC target '{target}' is not registered"))
            })?
        };
        let res = handle
            .try_on_ipc(&owner, action, args)
            .map_err(|err| HostError::OperationFailed(err.to_string()))?;
        self.dispatcher.dispatch(ShellAction::RequestRedraw);
        Ok(res)
    }

    fn timer_schedule(&self, ext_id: &str, spec: TimerSpec) -> HostResult<String> {
        self.schedule_timer(ext_id, spec)
    }

    fn timer_cancel(&self, ext_id: &str, timer_id: &str) -> HostResult<bool> {
        self.cancel_timer(ext_id, timer_id)
    }

    fn timer_cancel_all(&self, ext_id: &str) -> HostResult<usize> {
        self.cancel_timer_all(ext_id)
    }

    fn fs_read(&self, ext_id: &str, path: &str) -> HostResult<String> {
        let bytes = self.fs_read_bytes(ext_id, path)?;
        String::from_utf8(bytes)
            .map_err(|err| HostError::OperationFailed(format!("non-UTF-8 file: {err}")))
    }

    fn fs_read_bytes(&self, _ext_id: &str, path: &str) -> HostResult<Vec<u8>> {
        self.read_file(path)
    }

    fn fs_write_atomic(&self, _ext_id: &str, path: &str, data: &[u8]) -> HostResult<()> {
        self.write_file(path, data)
    }

    fn fs_exists(&self, _ext_id: &str, path: &str) -> HostResult<bool> {
        let target = self.validate_fs_path(path)?;
        self.try_block_on_timeout(
            FAST_BRIDGE_OP_TIMEOUT,
            "fs.exists",
            self.hub.spawn_blocking(move || target.exists()),
        )?
        .map_err(|err| HostError::OperationFailed(format!("fs.exists task failed: {err}")))
    }

    fn xdg_paths(&self) -> HostResult<XdgPaths> {
        Ok(self.xdg.clone())
    }

    fn process_run(
        &self,
        _ext_id: &str,
        request: ProcessRunRequest,
    ) -> HostResult<ProcessRunOutput> {
        self.run_process(request)
    }

    fn process_spawn(&self, _ext_id: &str, request: ProcessSpawnRequest) -> HostResult<u32> {
        self.spawn_process(request)
    }

    fn http_get(&self, _ext_id: &str, request: HttpRequest) -> HostResult<HttpResponse> {
        self.fetch_http(request)
    }

    fn http_download_cached(&self, _ext_id: &str, url: &str, ttl_secs: u64) -> HostResult<String> {
        self.download_cached(url, ttl_secs)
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
        self.query_timezone(action, params)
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
            self.handle_notification_invocation(&target);
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn notifications_mark_read(&self, _ext_id: &str, id: u32) -> HostResult<bool> {
        Ok(self.hub.notifications().mark_read(id))
    }

    fn notifications_mark_read_ids(&self, _ext_id: &str, ids: &[u32]) -> HostResult<usize> {
        Ok(self.hub.notifications().mark_read_ids(ids))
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

#[cfg(test)]
mod tests;
