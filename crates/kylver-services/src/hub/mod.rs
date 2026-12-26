// SPDX-License-Identifier: MIT

//! Service lifecycle, shared state, and access to individual desktop services.

use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::Duration;

use crate::{
    BluetoothService, ClipboardHistoryService, Fcitx5Service, IdleService, MediaService,
    MonitorBrightnessService, NetworkService, NotificationService, PipeWireService, PolkitAgent,
    PortalPickerService, PowerService, SyncRuntimeInputs, SyncService, ThemeService,
    ThumbnailManager, TrayService, WatchGuard, XdgIconCache,
};

mod agent_consent;
pub use agent_consent::{ConsentPrompt, ConsentPurpose};
mod brightness;
mod capture;
mod configuration;
mod decorations;
mod init;
mod launch;
mod paths;
mod revisions;
mod session_services;
mod snapshots;
#[cfg(test)]
mod tests;
mod themes;
mod watchers;

pub use capture::{
    CaptureServiceSnapshot, RecentCaptureEntry, SCREENSHOT_ANNOTATE_ACTION_KEY,
    annotated_output_path, build_annotate_command,
};
pub use decorations::{ShellDecorationSnapshot, resolve_shell_decoration_from_roots};
pub use paths::ServicePaths;
pub use revisions::{ServiceSlice, SliceRevisions};
pub use snapshots::ShellSnapshot;

const RUNTIME_WORKER_THREADS: usize = 2;
const RUNTIME_MAX_BLOCKING_THREADS: usize = 8;
const RUNTIME_BLOCKING_KEEP_ALIVE: Duration = Duration::from_secs(10);

type Subscriber = Arc<dyn Fn(&Arc<ShellSnapshot>) + Send + Sync>;

struct SubscriberEntry {
    interest: Option<&'static [ServiceSlice]>,
    listener: Subscriber,
}

/// Owns the shared background Tokio runtime and stops watchers/tasks + shuts down the runtime
/// non-blockingly when the last [`ServiceHub`] handle is dropped.
struct OwnedRuntime {
    runtime: Mutex<Option<tokio::runtime::Runtime>>,
    inner: Mutex<Weak<ServiceHubInner>>,
}

impl OwnedRuntime {
    fn new() -> (Self, tokio::runtime::Handle) {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(RUNTIME_WORKER_THREADS)
            .max_blocking_threads(RUNTIME_MAX_BLOCKING_THREADS)
            .thread_keep_alive(RUNTIME_BLOCKING_KEEP_ALIVE)
            .thread_name("kylver-svc")
            .enable_all()
            .build()
            .expect("failed to initialize kylver-services background tokio runtime");
        let handle = rt.handle().clone();
        (
            Self {
                runtime: Mutex::new(Some(rt)),
                inner: Mutex::new(Weak::new()),
            },
            handle,
        )
    }

    fn attach(&self, inner: &Arc<ServiceHubInner>) {
        *self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::downgrade(inner);
    }
}

impl Drop for OwnedRuntime {
    fn drop(&mut self) {
        if let Some(inner) = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .upgrade()
        {
            inner.stop();
        }
        if let Some(rt) = self
            .runtime
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            rt.shutdown_background();
        }
    }
}

struct ServiceHubInner {
    state: RwLock<Arc<ShellSnapshot>>,
    subscribers: Mutex<Vec<SubscriberEntry>>,
    clock_seconds_needed: AtomicBool,
    clock_wake: tokio::sync::Notify,
    theme: ThemeService,
    wallpaper_catalog: Mutex<Vec<PathBuf>>,
    decorations: Mutex<kylver_luau::DecorationPluginRegistry>,
    icon_cache: Arc<XdgIconCache>,
    tray: TrayService,
    media: MediaService,
    network: NetworkService,
    power: PowerService,
    pipewire: PipeWireService,
    bluetooth: BluetoothService,
    notifications: NotificationService,
    fcitx5: Fcitx5Service,
    clipboard: ClipboardHistoryService,
    idle: IdleService,
    monitors: MonitorBrightnessService,
    backlight_root: RwLock<Option<PathBuf>>,
    leds_root: RwLock<Option<PathBuf>>,
    polkit: PolkitAgent,
    portal_picker: PortalPickerService,
    thumbnails: ThumbnailManager,
    sync: SyncService,
    input_store: kylver_tokens::InputConfigStore,
    sync_trigger_tx: Mutex<Option<tokio::sync::mpsc::UnboundedSender<bool>>>,
    launcher_history: crate::LauncherHistoryStore,
    pins_write_lock: Mutex<()>,
    pins_write_rev: AtomicU64,
    app_overrides_write_lock: Mutex<()>,
    app_overrides_write_rev: AtomicU64,
    paths: ServicePaths,
    running: Arc<AtomicBool>,
    session_running: Arc<AtomicBool>,
    runtime_handle: tokio::runtime::Handle,
    watchers: Mutex<Vec<WatchGuard>>,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

impl ServiceHubInner {
    fn stop(&self) {
        self.running.store(false, Ordering::Release);
        self.session_running.store(false, Ordering::Release);
        *self
            .sync_trigger_tx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        self.bluetooth.stop();
        self.idle.stop();
        self.fcitx5.stop();
        self.pipewire.stop();
        self.monitors.stop();
        self.polkit.cancel_all();
        self.portal_picker.stop();
        self.notifications.stop();
        self.clipboard.stop_watchers();
        self.thumbnails.shutdown();
        let _ = self.launcher_history.flush_default();
        for task in self
            .tasks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain(..)
        {
            task.abort();
        }
        self.watchers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }

    fn sync_runtime_inputs(&self) -> SyncRuntimeInputs {
        let committed_theme = self.theme.committed_snapshot();
        let input = self.input_store.snapshot().config;
        SyncRuntimeInputs::from_theme_and_input(&committed_theme, input)
    }

    fn request_sync(&self, reload_plugins: bool) {
        if self.sync.is_offline() {
            return;
        }
        if let Some(tx) = self
            .sync_trigger_tx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
        {
            let _ = tx.send(reload_plugins);
        }
    }
}

impl Drop for ServiceHubInner {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Thread-safe reactive service bus coordinating compositor snapshots, TOML themes, `shell.toml`
/// hot-reload, wall-clock ticks, XDG icon caching, and launcher providers on a compact 2-thread
/// background Tokio runtime.
#[derive(Clone)]
pub struct ServiceHub {
    // Declared BEFORE `inner` so `OwnedRuntime::drop` runs while `inner` is still alive and can
    // upgrade its `Weak<ServiceHubInner>` to stop background services before shutting down tokio.
    _runtime: Arc<OwnedRuntime>,
    inner: Arc<ServiceHubInner>,
}

impl Default for ServiceHub {
    fn default() -> Self {
        Self::new()
    }
}

impl ServiceHub {
    /// Returns a handle to the shared background Tokio runtime (2 worker threads).
    #[must_use]
    pub fn runtime_handle(&self) -> tokio::runtime::Handle {
        self.inner.runtime_handle.clone()
    }

    /// Spawns an asynchronous task onto the shared background Tokio runtime.
    pub fn spawn_task<F>(&self, future: F) -> tokio::task::JoinHandle<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        self.inner.runtime_handle.spawn(future)
    }

    /// Runs a blocking closure on the Tokio blocking thread pool so UI threads never stall on
    /// filesystem or subprocess I/O.
    pub fn spawn_blocking<F, R>(&self, f: F) -> tokio::task::JoinHandle<R>
    where
        F: FnOnce() -> R + Send + 'static,
        R: Send + 'static,
    {
        self.inner.runtime_handle.spawn_blocking(f)
    }

    /// Returns the shared bounded [`XdgIconCache`] (invalidated automatically on theme reloads).
    #[must_use]
    pub fn icon_cache(&self) -> Arc<XdgIconCache> {
        Arc::clone(&self.inner.icon_cache)
    }

    /// Returns the SNI / DBusMenu system tray service handle.
    #[must_use]
    pub fn tray(&self) -> &TrayService {
        &self.inner.tray
    }

    /// Returns the MPRIS2 media player service handle.
    #[must_use]
    pub fn media(&self) -> &MediaService {
        &self.inner.media
    }

    /// Returns the NetworkManager D-Bus service handle.
    #[must_use]
    pub fn network(&self) -> &NetworkService {
        &self.inner.network
    }

    /// Returns the UPower + PowerProfilesDaemon service handle.
    #[must_use]
    pub fn power(&self) -> &PowerService {
        &self.inner.power
    }

    /// Returns the PipeWire / WirePlumber audio service handle.
    #[must_use]
    pub fn pipewire(&self) -> &PipeWireService {
        &self.inner.pipewire
    }

    /// Returns the BlueZ Bluetooth service handle.
    #[must_use]
    pub fn bluetooth(&self) -> &BluetoothService {
        &self.inner.bluetooth
    }

    /// Returns the `org.freedesktop.Notifications` service handle.
    #[must_use]
    pub fn notifications(&self) -> &NotificationService {
        &self.inner.notifications
    }

    /// Returns the Fcitx5 input method indicator service handle.
    #[must_use]
    pub fn fcitx5(&self) -> &Fcitx5Service {
        &self.inner.fcitx5
    }

    #[must_use]
    pub fn launcher_history(&self) -> &crate::LauncherHistoryStore {
        &self.inner.launcher_history
    }

    /// Returns the clipboard history store service handle.
    #[must_use]
    pub fn clipboard(&self) -> &ClipboardHistoryService {
        &self.inner.clipboard
    }

    /// Returns the idle / stay-awake inhibitor service handle.
    #[must_use]
    pub fn idle(&self) -> &IdleService {
        &self.inner.idle
    }

    /// Returns the per-connector monitor brightness service handle (sysfs backlight + DDC/CI).
    #[must_use]
    pub fn monitors(&self) -> &MonitorBrightnessService {
        &self.inner.monitors
    }

    /// Returns the native PolicyKit1 authentication agent & LUKS drive-unlock handle.
    #[must_use]
    pub fn polkit(&self) -> &PolkitAgent {
        &self.inner.polkit
    }

    /// Returns the session D-Bus XDG Desktop Portal ScreenCast source picker service handle.
    #[must_use]
    pub fn portal_picker(&self) -> &PortalPickerService {
        &self.inner.portal_picker
    }

    /// Returns the external theme & settings sync service handle.
    #[must_use]
    pub fn sync(&self) -> &SyncService {
        &self.inner.sync
    }

    /// Builds current [`SyncRuntimeInputs`] from the committed theme snapshot and `input.toml`
    /// configuration.
    #[must_use]
    pub fn sync_runtime_inputs(&self) -> SyncRuntimeInputs {
        self.inner.sync_runtime_inputs()
    }

    /// Returns the bounded async image thumbnail manager handle.
    #[must_use]
    pub fn thumbnails(&self) -> &ThumbnailManager {
        &self.inner.thumbnails
    }

    /// Returns `true` when background session services (D-Bus, PipeWire, NetworkManager, BlueZ,
    /// UPower) have been started via [`Self::start_session_services`].
    #[must_use]
    pub fn is_session_services_running(&self) -> bool {
        self.inner.session_running.load(Ordering::Acquire)
    }

    /// Stops all active background watchers, session services, and tasks cleanly without blocking.
    pub fn stop(&self) {
        self.inner.stop();
    }

    fn record_watcher(&self, guard: WatchGuard) {
        self.inner
            .watchers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(guard);
    }

    fn record_task(&self, task: tokio::task::JoinHandle<()>) {
        self.inner
            .tasks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(task);
    }
}
