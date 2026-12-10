//! Reactive Slice 1 background `tokio` + `notify` service bus and pure-Rust launcher providers
//! for `kylver-shell`.
//!
//! Coordinates live compositor state snapshots (pushed from `kylver_shell_v1.state_snapshot`),
//! layered TOML themes (`kylver-tokens`), wall-clock ticks, `shell.toml` hot-reload, XDG icon
//! lookup caching, and native launcher providers (`.desktop` apps, open windows,
//! `recently-used.xbel`, `pins.toml`, built-in menu tree, and ranked search) without linking GPU,
//! Smithay, Rune, Luau, or D-Bus crates.

pub mod clock;
pub mod compositor;
pub mod config;
pub mod fs_watch;
pub mod icon_lookup;
pub mod launcher;
pub mod theme;

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::Duration;

use kylver_protocol::ipc::CompositorSnapshot;
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use clock::{
    ClockSnapshot, duration_until_next_minute, duration_until_next_minute_from,
    duration_until_next_second, duration_until_next_second_from,
};
pub use compositor::{KylverCompositorSnapshot, layout_icon_for};
pub use config::{
    BarBackgroundMode, BarConfig, BarEdge, BarPosition, DEFAULT_MAX_RECENT, LauncherConfig,
    LauncherLayout, MAX_BAR_HEIGHT_SCALE, MAX_RECENT_LIMIT, MIN_BAR_HEIGHT_SCALE, ShellConfig,
    default_shell_config_path, kylver_config_dir,
};
pub use fs_watch::{
    DEFAULT_DEBOUNCE, WatchGuard, WatchTarget, dir_watch_targets, file_watch_targets,
    spawn_debounced_watcher,
};
pub use icon_lookup::{
    DEFAULT_ICON_CACHE_CAPACITY, MAX_RASTER_ICON_ALLOC_BYTES, MAX_RASTER_ICON_DIMENSION,
    RasterIcon, XdgIconCache, default_xdg_icon_dirs, detect_active_icon_themes,
    detect_active_icon_themes_from, is_symbolic_icon, load_raster_icon, resolve_xdg_icon,
    resolve_xdg_icon_with_themes,
};
pub use launcher::{
    AppBadge, BuiltInMenuRoute, DesktopApp, DisplayRow, LauncherActionKind, LauncherSnapshot,
    MenuItem, MenuKind, MenuTree, OpenWindowEntry, PinEntry, PinStore, PinTarget, PinnedChild,
    PowerActionKind, RecentFile, ResolvedRoute, RowSection,
};
pub use theme::{
    BUNDLED_PRESET_NAMES, DEFAULT_PRESET_NAME, SYSTEM_THEME_PATH, SemanticTokens, ThemeOverride,
    ThemeService, ThemeSnapshot, ThemeStore, bundled_preset_names, bundled_presets, preset_by_name,
    user_theme_path,
};

const RUNTIME_WORKER_THREADS: usize = 2;
const RUNTIME_MAX_BLOCKING_THREADS: usize = 8;
const RUNTIME_BLOCKING_KEEP_ALIVE: Duration = Duration::from_secs(10);

/// Errors returned by `kylver-services` operations.
#[derive(Debug, Error)]
pub enum ServiceError {
    /// Underlying filesystem or OS I/O error.
    #[error("service I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// JSON serialization or deserialization failure.
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    /// TOML deserialization failure.
    #[error("TOML parse error: {0}")]
    Toml(#[from] toml::de::Error),
    /// TOML serialization failure.
    #[error("TOML serialize error: {0}")]
    TomlSerialize(#[from] toml::ser::Error),
    /// Theme token parsing or validation error.
    #[error("theme token error: {0}")]
    Token(#[from] kylver_tokens::TokenError),
    /// Filesystem watcher initialization error.
    #[error("filesystem watcher error: {0}")]
    Watch(String),
    /// Configuration validation or lookup error.
    #[error("configuration error: {0}")]
    Config(String),
    /// Launcher provider or action error.
    #[error("launcher error: {0}")]
    Launcher(String),
    /// Subprocess spawn failure.
    #[error("failed to spawn `{command}`: {source}")]
    Spawn {
        /// Command line that failed to spawn.
        command: String,
        /// Underlying OS spawn error.
        #[source]
        source: std::io::Error,
    },
    /// Raster icon decoding error.
    #[error("image decode error: {0}")]
    Image(String),
}

/// Identifies a single reactive data domain inside [`ShellSnapshot`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ServiceSlice {
    /// Compositor workspaces, windows, active layout, and outputs.
    Compositor,
    /// Semantic design tokens and active theme preset.
    Theme,
    /// Local wall-clock time and calendar date.
    Clock,
    /// User shell configuration (`shell.toml`).
    Config,
    /// Launcher apps, open windows, recent files, pins, and menu tree.
    Launcher,
}

impl ServiceSlice {
    /// All Slice 1 reactive domains in canonical order.
    pub const ALL: [Self; 5] = [
        Self::Compositor,
        Self::Theme,
        Self::Clock,
        Self::Config,
        Self::Launcher,
    ];
}

/// Per-domain monotonic revision counters enabling selective wakeups of shell surfaces.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SliceRevisions {
    /// Revision counter for [`ServiceSlice::Compositor`].
    pub compositor: u64,
    /// Revision counter for [`ServiceSlice::Theme`].
    pub theme: u64,
    /// Revision counter for [`ServiceSlice::Clock`].
    pub clock: u64,
    /// Revision counter for [`ServiceSlice::Config`].
    pub config: u64,
    /// Revision counter for [`ServiceSlice::Launcher`].
    pub launcher: u64,
}

impl SliceRevisions {
    /// Returns initial revision counters (all set to `1`).
    #[must_use]
    pub const fn initial() -> Self {
        Self {
            compositor: 1,
            theme: 1,
            clock: 1,
            config: 1,
            launcher: 1,
        }
    }

    /// Increments the revision counter for `slice`.
    pub const fn bump(&mut self, slice: ServiceSlice) {
        let slot = match slice {
            ServiceSlice::Compositor => &mut self.compositor,
            ServiceSlice::Theme => &mut self.theme,
            ServiceSlice::Clock => &mut self.clock,
            ServiceSlice::Config => &mut self.config,
            ServiceSlice::Launcher => &mut self.launcher,
        };
        *slot = slot.saturating_add(1);
    }

    /// Returns the revision counter for `slice`.
    #[must_use]
    pub const fn get(&self, slice: ServiceSlice) -> u64 {
        match slice {
            ServiceSlice::Compositor => self.compositor,
            ServiceSlice::Theme => self.theme,
            ServiceSlice::Clock => self.clock,
            ServiceSlice::Config => self.config,
            ServiceSlice::Launcher => self.launcher,
        }
    }

    /// Returns every [`ServiceSlice`] whose revision differs from `since`.
    #[must_use]
    pub fn changed_slices(&self, since: &Self) -> Vec<ServiceSlice> {
        ServiceSlice::ALL
            .into_iter()
            .filter(|&slice| self.get(slice) != since.get(slice))
            .collect()
    }

    /// Returns `true` if any slice listed in `interest` changed relative to `since`.
    #[must_use]
    pub fn any_changed(&self, since: &Self, interest: &[ServiceSlice]) -> bool {
        interest
            .iter()
            .any(|&slice| self.get(slice) != since.get(slice))
    }
}

/// Immutable reactive state snapshot shared across all mounted `kylver-shell` surfaces.
#[derive(Clone, Debug)]
pub struct ShellSnapshot {
    /// Live compositor workspaces, active layout, open windows, and outputs.
    pub compositor: KylverCompositorSnapshot,
    /// Formatted local wall-clock time and date.
    pub clock: ClockSnapshot,
    /// Resolved semantic theme tokens and active preset metadata.
    pub theme: ThemeSnapshot,
    /// User shell configuration (`shell.toml`).
    pub config: ShellConfig,
    /// Launcher providers snapshot (apps, open windows, recent files, pins, menu tree).
    pub launcher: LauncherSnapshot,
    /// Per-slice monotonic revision counters.
    pub slices: SliceRevisions,
    /// Global monotonically increasing snapshot revision.
    pub revision: u64,
}

/// Explicit filesystem paths used by [`ServiceHub::with_paths`] for deterministic testing or
/// custom environments.
#[derive(Clone, Debug, Default)]
pub struct ServicePaths {
    /// Optional `shell.toml` configuration path.
    pub shell_config: Option<PathBuf>,
    /// Optional immutable system `theme.toml` path.
    pub system_theme: Option<PathBuf>,
    /// Optional per-user `theme.toml` path.
    pub user_theme: Option<PathBuf>,
    /// Optional per-user `pins.toml` path.
    pub pins: Option<PathBuf>,
    /// Optional XDG `recently-used.xbel` path.
    pub recent_xbel: Option<PathBuf>,
    /// Application `.desktop` search directories (highest priority first).
    pub app_dirs: Vec<PathBuf>,
    /// XDG icon theme search directories.
    pub icon_dirs: Vec<PathBuf>,
    /// Optional pinned icon theme names (`None` auto-detects from XDG config).
    pub icon_themes: Option<Vec<String>>,
}

impl ServicePaths {
    /// Builds paths pointing at the live Linux desktop environment (`~/.config/kylver/*`,
    /// `/usr/share/kylver/theme.toml`, standard XDG application/icon/recent locations).
    #[must_use]
    pub fn live() -> Self {
        Self {
            shell_config: default_shell_config_path(),
            system_theme: Some(PathBuf::from(SYSTEM_THEME_PATH)),
            user_theme: user_theme_path(),
            pins: launcher::default_pins_path(),
            recent_xbel: Some(launcher::default_recent_xbel_path()),
            app_dirs: launcher::xdg_application_dirs(),
            icon_dirs: default_xdg_icon_dirs(),
            icon_themes: None,
        }
    }

    /// Builds completely isolated paths rooted inside `root` (ideal for `TempDir` unit tests).
    #[must_use]
    pub fn in_dir(root: &Path) -> Self {
        Self {
            shell_config: Some(root.join("config/shell.toml")),
            system_theme: Some(root.join("system/theme.toml")),
            user_theme: Some(root.join("config/theme.toml")),
            pins: Some(root.join("config/pins.toml")),
            recent_xbel: Some(root.join("data/recently-used.xbel")),
            app_dirs: vec![root.join("data/applications")],
            icon_dirs: vec![root.join("data/icons")],
            icon_themes: Some(Vec::new()),
        }
    }

    /// Builds an empty offline path set that never touches the host filesystem.
    #[must_use]
    pub fn offline() -> Self {
        Self {
            shell_config: None,
            system_theme: None,
            user_theme: None,
            pins: None,
            recent_xbel: None,
            app_dirs: Vec::new(),
            icon_dirs: Vec::new(),
            icon_themes: Some(Vec::new()),
        }
    }
}

type Subscriber = Arc<dyn Fn(&ShellSnapshot) + Send + Sync>;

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
    state: RwLock<ShellSnapshot>,
    subscribers: Mutex<Vec<SubscriberEntry>>,
    theme: ThemeService,
    icon_cache: Arc<XdgIconCache>,
    paths: ServicePaths,
    running: Arc<AtomicBool>,
    runtime_handle: tokio::runtime::Handle,
    watchers: Mutex<Vec<WatchGuard>>,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

impl ServiceHubInner {
    fn stop(&self) {
        self.running.store(false, Ordering::Release);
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

    fn snapshot(&self) -> ShellSnapshot {
        self.state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn mutate_slice(&self, slice: ServiceSlice, update: impl FnOnce(&mut ShellSnapshot) -> bool) {
        self.mutate_slices(|snap| {
            if update(snap) {
                vec![slice]
            } else {
                Vec::new()
            }
        });
    }

    fn mutate_slices(&self, update: impl FnOnce(&mut ShellSnapshot) -> Vec<ServiceSlice>) {
        let (updated, changed_slices) = {
            let mut guard = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let changed = update(&mut guard);
            if changed.is_empty() {
                return;
            }
            for &slice in &changed {
                guard.slices.bump(slice);
            }
            guard.revision = guard.revision.saturating_add(1);
            (guard.clone(), changed)
        };

        let listeners: Vec<Subscriber> = self
            .subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|entry| {
                entry
                    .interest
                    .is_none_or(|wanted| changed_slices.iter().any(|s| wanted.contains(s)))
            })
            .map(|entry| Arc::clone(&entry.listener))
            .collect();
        for listener in listeners {
            listener(&updated);
        }
    }

    fn refresh_clock(&self) {
        let next = ClockSnapshot::now();
        self.mutate_slice(ServiceSlice::Clock, |snap| {
            if snap.clock != next {
                snap.clock = next;
                true
            } else {
                false
            }
        });
    }

    fn reload_config(&self) -> ShellConfig {
        let Some(path) = self.paths.shell_config.as_deref() else {
            return self.snapshot().config;
        };
        let next = match ShellConfig::load_from_path(path) {
            Ok(cfg) => cfg,
            Err(err) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %err,
                    "ignoring invalid shell.toml during reload"
                );
                return self.snapshot().config;
            }
        };
        let mut max_recent_changed = false;
        self.mutate_slice(ServiceSlice::Config, |snap| {
            if snap.config != next {
                max_recent_changed = snap.config.launcher.max_recent != next.launcher.max_recent;
                snap.config = next.clone();
                true
            } else {
                false
            }
        });
        if max_recent_changed {
            self.refresh_launcher();
        }
        next
    }

    fn reload_theme(&self) -> ThemeSnapshot {
        let next = self.theme.reload();
        self.icon_cache.invalidate();
        self.mutate_slice(ServiceSlice::Theme, |snap| {
            snap.theme = next.clone();
            true
        });
        next
    }

    fn apply_theme_toml(&self, toml_payload: &str) -> Result<ThemeSnapshot, ServiceError> {
        let next = self.theme.apply_toml(toml_payload)?;
        self.icon_cache.invalidate();
        self.mutate_slice(ServiceSlice::Theme, |snap| {
            snap.theme = next.clone();
            true
        });
        Ok(next)
    }

    fn apply_theme_preset(&self, preset_name: &str) -> Result<ThemeSnapshot, ServiceError> {
        let next = self.theme.apply_preset(preset_name)?;
        self.icon_cache.invalidate();
        self.mutate_slice(ServiceSlice::Theme, |snap| {
            snap.theme = next.clone();
            true
        });
        Ok(next)
    }

    fn refresh_launcher(&self) {
        let max_recent = self.snapshot().config.launcher.max_recent;
        let mut next = LauncherSnapshot::load_from(
            &self.paths.app_dirs,
            self.paths.pins.as_deref(),
            self.paths.recent_xbel.as_deref(),
            max_recent,
            &[],
            Some(&self.icon_cache),
        );
        self.mutate_slice(ServiceSlice::Launcher, |snap| {
            // Sync open_windows from the live compositor snapshot under the write lock so
            // concurrent compositor updates during disk scanning are never clobbered.
            next.open_windows = snap
                .compositor
                .open_windows()
                .iter()
                .map(OpenWindowEntry::from)
                .collect();
            if snap.launcher != next {
                snap.launcher = next;
                true
            } else {
                false
            }
        });
    }
}

/// Thread-safe reactive service bus coordinating compositor snapshots, TOML themes, `shell.toml`
/// hot-reload, wall-clock ticks, XDG icon caching, and launcher providers on a compact 2-thread
/// background Tokio runtime.
#[derive(Clone)]
pub struct ServiceHub {
    inner: Arc<ServiceHubInner>,
    _runtime: Arc<OwnedRuntime>,
}

impl Default for ServiceHub {
    fn default() -> Self {
        Self::new()
    }
}

impl ServiceHub {
    /// Creates a live [`ServiceHub`] using standard XDG and Kylver paths.
    #[must_use]
    pub fn new() -> Self {
        Self::with_paths(ServicePaths::live())
    }

    /// Creates a deterministic offline [`ServiceHub`] isolated from the host environment (never
    /// reads `$HOME` / `XDG_*` configs, apps, or themes).
    #[must_use]
    pub fn offline() -> Self {
        Self::with_paths(ServicePaths::offline())
    }

    /// Creates a [`ServiceHub`] pinned to explicit [`ServicePaths`] (ideal for isolated tests or
    /// custom installations).
    #[must_use]
    pub fn with_paths(paths: ServicePaths) -> Self {
        let (owned_rt, handle) = OwnedRuntime::new();
        let theme = ThemeService::from_paths(paths.system_theme.clone(), paths.user_theme.clone());
        let icon_cache = Arc::new(XdgIconCache::with_roots(
            DEFAULT_ICON_CACHE_CAPACITY,
            paths.icon_dirs.clone(),
            paths.icon_themes.clone(),
        ));
        let config = paths
            .shell_config
            .as_deref()
            .and_then(|p| match ShellConfig::load_from_path(p) {
                Ok(cfg) => Some(cfg),
                Err(err) => {
                    tracing::warn!(
                        path = %p.display(),
                        error = %err,
                        "failed to parse shell.toml; falling back to defaults"
                    );
                    None
                }
            })
            .unwrap_or_default();

        let compositor = KylverCompositorSnapshot::disconnected();
        let launcher = LauncherSnapshot::load_from(
            &paths.app_dirs,
            paths.pins.as_deref(),
            paths.recent_xbel.as_deref(),
            config.launcher.max_recent,
            compositor.open_windows(),
            Some(&icon_cache),
        );

        let initial = ShellSnapshot {
            compositor,
            clock: ClockSnapshot::now(),
            theme: theme.snapshot(),
            config,
            launcher,
            slices: SliceRevisions::initial(),
            revision: 1,
        };

        let inner = Arc::new(ServiceHubInner {
            state: RwLock::new(initial),
            subscribers: Mutex::new(Vec::new()),
            theme,
            icon_cache,
            paths,
            running: Arc::new(AtomicBool::new(false)),
            runtime_handle: handle,
            watchers: Mutex::new(Vec::new()),
            tasks: Mutex::new(Vec::new()),
        });
        owned_rt.attach(&inner);
        Self {
            inner,
            _runtime: Arc::new(owned_rt),
        }
    }

    /// Returns a cloned copy of the latest [`ShellSnapshot`].
    #[must_use]
    pub fn snapshot(&self) -> ShellSnapshot {
        self.inner.snapshot()
    }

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

    /// Registers a reactive listener invoked whenever any [`ServiceSlice`] updates.
    pub fn subscribe(&self, listener: impl Fn(&ShellSnapshot) + Send + Sync + 'static) {
        self.inner
            .subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(SubscriberEntry {
                interest: None,
                listener: Arc::new(listener),
            });
    }

    /// Registers a selective reactive listener invoked only when one of the specified
    /// [`ServiceSlice`] domains changes.
    pub fn subscribe_slices(
        &self,
        interest: &'static [ServiceSlice],
        listener: impl Fn(&ShellSnapshot) + Send + Sync + 'static,
    ) {
        self.inner
            .subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(SubscriberEntry {
                interest: Some(interest),
                listener: Arc::new(listener),
            });
    }

    /// Updates compositor state from a `kylver_shell_v1.state_snapshot` payload, bumping
    /// [`ServiceSlice::Compositor`] when compositor state changes and also bumping
    /// [`ServiceSlice::Launcher`] when open windows change (notifying each matching subscriber
    /// at most once).
    pub fn update_compositor_snapshot(&self, snapshot: CompositorSnapshot) {
        let next = KylverCompositorSnapshot::from_protocol(snapshot);
        self.inner.mutate_slices(|snap| {
            if snap.compositor == next {
                return Vec::new();
            }
            let next_windows: Vec<OpenWindowEntry> = next
                .open_windows()
                .iter()
                .map(OpenWindowEntry::from)
                .collect();
            let windows_changed = snap.launcher.open_windows != next_windows;
            if windows_changed {
                snap.launcher.open_windows = next_windows;
            }
            snap.compositor = next;

            let mut changed = vec![ServiceSlice::Compositor];
            if windows_changed {
                changed.push(ServiceSlice::Launcher);
            }
            changed
        });
    }

    /// Parses and applies a TOML theme payload (e.g. pushed by `kylver_shell_v1.theme_changed`),
    /// invalidates the XDG icon cache, and wakes [`ServiceSlice::Theme`] subscribers.
    ///
    /// # Errors
    /// Returns [`ServiceError::Token`] if `toml_payload` is malformed.
    pub fn apply_theme_toml(&self, toml_payload: &str) -> Result<ThemeSnapshot, ServiceError> {
        self.inner.apply_theme_toml(toml_payload)
    }

    /// Switches the active theme to a named bundled preset (e.g. `"tokyo-night"`), invalidates
    /// the XDG icon cache, and wakes [`ServiceSlice::Theme`] subscribers.
    ///
    /// # Errors
    /// Returns [`ServiceError::Config`] if `preset_name` is not a recognized preset.
    pub fn apply_theme_preset(&self, preset_name: &str) -> Result<ThemeSnapshot, ServiceError> {
        self.inner.apply_theme_preset(preset_name)
    }

    /// Reloads the layered system and user `theme.toml` files from disk, invalidates the XDG icon
    /// cache, and wakes [`ServiceSlice::Theme`] subscribers.
    pub fn reload_theme(&self) -> ThemeSnapshot {
        self.inner.reload_theme()
    }

    /// Reloads `shell.toml` from disk (keeping the previous config if the file is malformed) and
    /// wakes [`ServiceSlice::Config`] subscribers when values change.
    pub fn reload_config(&self) -> ShellConfig {
        self.inner.reload_config()
    }

    /// Refreshes the wall-clock snapshot immediately and wakes [`ServiceSlice::Clock`]
    /// subscribers if the formatted time changed.
    pub fn refresh_clock(&self) {
        self.inner.refresh_clock();
    }

    /// Rescans desktop applications, `pins.toml`, and `recently-used.xbel`, waking
    /// [`ServiceSlice::Launcher`] subscribers if anything changed.
    pub fn refresh_launcher(&self) {
        self.inner.refresh_launcher();
    }

    /// Pins `item_id`, persists `pins.toml` when a pins path is configured, and wakes
    /// [`ServiceSlice::Launcher`] subscribers.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if saving `pins.toml` fails.
    pub fn pin_item(&self, item_id: &str) -> Result<bool, ServiceError> {
        let mut changed = false;
        let mut store_to_save = None;
        self.inner.mutate_slice(ServiceSlice::Launcher, |snap| {
            if snap.launcher.pins.pin(item_id) {
                changed = true;
                store_to_save = Some(snap.launcher.pins.clone());
                true
            } else {
                false
            }
        });
        if let (Some(store), Some(path)) = (store_to_save, self.inner.paths.pins.as_deref()) {
            store.save(path)?;
        }
        Ok(changed)
    }

    /// Unpins `item_id`, persists `pins.toml` when a pins path is configured, and wakes
    /// [`ServiceSlice::Launcher`] subscribers.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if saving `pins.toml` fails.
    pub fn unpin_item(&self, item_id: &str) -> Result<bool, ServiceError> {
        let mut changed = false;
        let mut store_to_save = None;
        self.inner.mutate_slice(ServiceSlice::Launcher, |snap| {
            if snap.launcher.pins.unpin(item_id) {
                changed = true;
                store_to_save = Some(snap.launcher.pins.clone());
                true
            } else {
                false
            }
        });
        if let (Some(store), Some(path)) = (store_to_save, self.inner.paths.pins.as_deref()) {
            store.save(path)?;
        }
        Ok(changed)
    }

    /// Toggles pin state for `item_id`, persists `pins.toml` when configured, and returns whether
    /// `item_id` is now pinned. Invalid IDs (empty or `"root"`) are ignored as no-ops.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if saving `pins.toml` fails.
    pub fn toggle_pin(&self, item_id: &str) -> Result<bool, ServiceError> {
        let trimmed = item_id.trim();
        if trimmed.is_empty() || trimmed == "root" {
            return Ok(false);
        }
        let mut now_pinned = false;
        let mut store_to_save = None;
        self.inner.mutate_slice(ServiceSlice::Launcher, |snap| {
            let before = snap.launcher.pins.is_pinned(trimmed);
            now_pinned = snap.launcher.pins.toggle(trimmed);
            if now_pinned != before {
                store_to_save = Some(snap.launcher.pins.clone());
                true
            } else {
                false
            }
        });
        if let (Some(store), Some(path)) = (store_to_save, self.inner.paths.pins.as_deref()) {
            store.save(path)?;
        }
        Ok(now_pinned)
    }

    /// Starts background service workers:
    /// - Second-aligned wall-clock ticker (`ServiceSlice::Clock`)
    /// - `notify` watcher on `shell.toml` (`ServiceSlice::Config`)
    /// - `notify` watcher on system/user `theme.toml` (`ServiceSlice::Theme`)
    /// - `notify` watcher on `pins.toml`, `recently-used.xbel`, and `.desktop` dirs
    ///   (`ServiceSlice::Launcher`)
    ///
    /// Safe to call more than once; subsequent calls are no-ops until [`Self::stop`] is called.
    pub fn start_background_watchers(&self) {
        if self.inner.running.swap(true, Ordering::AcqRel) {
            return;
        }

        let rt = self.inner.runtime_handle.clone();

        // 1. Second-aligned wall-clock ticker.
        {
            let inner = Arc::clone(&self.inner);
            let running = Arc::clone(&self.inner.running);
            let task = rt.spawn(async move {
                while running.load(Ordering::Acquire) {
                    tokio::time::sleep(duration_until_next_second()).await;
                    if !running.load(Ordering::Acquire) {
                        break;
                    }
                    inner.refresh_clock();
                }
            });
            self.record_task(task);
        }

        // 2. `shell.toml` live config watcher.
        if let Some(config_path) = self.inner.paths.shell_config.clone() {
            let inner = Arc::clone(&self.inner);
            match spawn_debounced_watcher(
                &rt,
                vec![WatchTarget::file(config_path)],
                DEFAULT_DEBOUNCE,
                Arc::clone(&self.inner.running),
                move || {
                    let _ = inner.reload_config();
                },
            ) {
                Ok(guard) => self.record_watcher(guard),
                Err(err) => {
                    tracing::warn!(error = %err, "failed to start shell.toml watcher");
                }
            }
        }

        // 3. Layered `theme.toml` live theme watcher.
        let theme_paths = self.inner.theme.watched_paths().to_vec();
        if !theme_paths.is_empty() {
            let inner = Arc::clone(&self.inner);
            match spawn_debounced_watcher(
                &rt,
                file_watch_targets(&theme_paths),
                DEFAULT_DEBOUNCE,
                Arc::clone(&self.inner.running),
                move || {
                    let _ = inner.reload_theme();
                },
            ) {
                Ok(guard) => self.record_watcher(guard),
                Err(err) => {
                    tracing::warn!(error = %err, "failed to start theme.toml watcher");
                }
            }
        }

        // 4. Launcher `pins.toml`, `recently-used.xbel`, and `.desktop` directories watcher.
        let mut launcher_targets = Vec::new();
        if let Some(pins_path) = self.inner.paths.pins.clone() {
            launcher_targets.push(WatchTarget::file(pins_path));
        }
        if let Some(recent_path) = self.inner.paths.recent_xbel.clone() {
            launcher_targets.push(WatchTarget::file(recent_path));
        }
        launcher_targets.extend(dir_watch_targets(&self.inner.paths.app_dirs));
        if !launcher_targets.is_empty() {
            let inner = Arc::clone(&self.inner);
            match spawn_debounced_watcher(
                &rt,
                launcher_targets,
                DEFAULT_DEBOUNCE,
                Arc::clone(&self.inner.running),
                move || {
                    inner.refresh_launcher();
                },
            ) {
                Ok(guard) => self.record_watcher(guard),
                Err(err) => {
                    tracing::warn!(error = %err, "failed to start launcher watcher");
                }
            }
        }
    }

    /// Stops all active background watchers and tasks cleanly without blocking.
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

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use kylver_protocol::ipc::{WindowSummary, WorkspaceSnapshot};

    use super::*;

    #[test]
    fn slice_revisions_tracks_bumps_and_selective_changes() {
        let initial = SliceRevisions::initial();
        assert_eq!(initial.get(ServiceSlice::Compositor), 1);
        assert!(initial.changed_slices(&initial).is_empty());
        assert!(!initial.any_changed(&initial, &ServiceSlice::ALL));

        let mut next = initial;
        next.bump(ServiceSlice::Theme);
        next.bump(ServiceSlice::Launcher);
        assert_eq!(next.get(ServiceSlice::Theme), 2);
        assert_eq!(next.get(ServiceSlice::Launcher), 2);
        assert_eq!(next.get(ServiceSlice::Clock), 1);
        assert_eq!(
            next.changed_slices(&initial),
            vec![ServiceSlice::Theme, ServiceSlice::Launcher]
        );
        assert!(next.any_changed(&initial, &[ServiceSlice::Theme]));
        assert!(!next.any_changed(&initial, &[ServiceSlice::Clock, ServiceSlice::Config]));
    }

    #[test]
    fn service_hub_selective_slice_wakeups_and_compositor_updates() {
        let hub = ServiceHub::offline();
        let comp_hits = Arc::new(AtomicUsize::new(0));
        let launcher_hits = Arc::new(AtomicUsize::new(0));
        let comp_and_launcher_hits = Arc::new(AtomicUsize::new(0));
        let theme_hits = Arc::new(AtomicUsize::new(0));
        let all_hits = Arc::new(AtomicUsize::new(0));

        let c_cb = Arc::clone(&comp_hits);
        hub.subscribe_slices(&[ServiceSlice::Compositor], move |_| {
            c_cb.fetch_add(1, Ordering::AcqRel);
        });

        let l_cb = Arc::clone(&launcher_hits);
        hub.subscribe_slices(&[ServiceSlice::Launcher], move |_| {
            l_cb.fetch_add(1, Ordering::AcqRel);
        });

        let cl_cb = Arc::clone(&comp_and_launcher_hits);
        hub.subscribe_slices(
            &[ServiceSlice::Compositor, ServiceSlice::Launcher],
            move |_| {
                cl_cb.fetch_add(1, Ordering::AcqRel);
            },
        );

        let t_cb = Arc::clone(&theme_hits);
        hub.subscribe_slices(&[ServiceSlice::Theme], move |_| {
            t_cb.fetch_add(1, Ordering::AcqRel);
        });

        let a_cb = Arc::clone(&all_hits);
        hub.subscribe(move |_| {
            a_cb.fetch_add(1, Ordering::AcqRel);
        });

        let mut proto = CompositorSnapshot {
            wayland_display: "wayland-1".to_owned(),
            active_workspace: 2,
            active_layout: "master".to_owned(),
            available_layouts: vec!["master".to_owned(), "dwindle".to_owned()],
            focused_window_id: Some(55),
            shell_connected: true,
            theme_name: "kylver-dark".to_owned(),
            roundness_percent: 100,
            workspaces: vec![WorkspaceSnapshot {
                id: 2,
                name: "2".to_owned(),
                layout_id: "master".to_owned(),
                window_count: 1,
                active: true,
                urgent: false,
            }],
            windows: vec![WindowSummary {
                id: 55,
                app_id: "foot".to_owned(),
                title: "Shell".to_owned(),
                workspace_id: 2,
                focused: true,
                floating: false,
                fullscreen: false,
            }],
            outputs: Vec::new(),
            panels: Vec::new(),
        };

        // Window list changed from empty -> 1 window: both Compositor and Launcher slices bump,
        // while dual/all subscribers fire exactly once (no double notification).
        hub.update_compositor_snapshot(proto.clone());
        assert_eq!(comp_hits.load(Ordering::Acquire), 1);
        assert_eq!(launcher_hits.load(Ordering::Acquire), 1);
        assert_eq!(comp_and_launcher_hits.load(Ordering::Acquire), 1);
        assert_eq!(theme_hits.load(Ordering::Acquire), 0);
        assert_eq!(all_hits.load(Ordering::Acquire), 1);

        // Identical compositor snapshot must not spuriously notify.
        hub.update_compositor_snapshot(proto.clone());
        assert_eq!(comp_hits.load(Ordering::Acquire), 1);
        assert_eq!(launcher_hits.load(Ordering::Acquire), 1);

        // Layout-only change with identical open windows wakes Compositor, NOT Launcher.
        proto.active_layout = "dwindle".to_owned();
        hub.update_compositor_snapshot(proto);
        assert_eq!(comp_hits.load(Ordering::Acquire), 2);
        assert_eq!(launcher_hits.load(Ordering::Acquire), 1);
        assert_eq!(comp_and_launcher_hits.load(Ordering::Acquire), 2);
        assert_eq!(all_hits.load(Ordering::Acquire), 2);

        let snap = hub.snapshot();
        assert_eq!(snap.compositor.active_workspace_id(), 2);
        assert_eq!(snap.compositor.active_layout_icon(), "layout-grid");
        assert_eq!(snap.launcher.open_windows.len(), 1);
        assert_eq!(snap.launcher.open_windows[0].window_id, 55);

        // Theme TOML update wakes Theme subscriber only, not Compositor or Launcher.
        let updated_theme = hub
            .apply_theme_toml("preset = \"tokyo-night\"\nroundness = 140\n")
            .expect("apply theme toml");
        assert_eq!(updated_theme.active_preset, "tokyo-night");
        assert_eq!(comp_hits.load(Ordering::Acquire), 2);
        assert_eq!(launcher_hits.load(Ordering::Acquire), 1);
        assert_eq!(theme_hits.load(Ordering::Acquire), 1);
        assert_eq!(all_hits.load(Ordering::Acquire), 3);

        // Invalid toggle_pin IDs must be no-ops without bumping Launcher.
        assert!(!hub.toggle_pin("").expect("empty toggle_pin"));
        assert!(!hub.toggle_pin("   ").expect("blank toggle_pin"));
        assert!(!hub.toggle_pin("root").expect("root toggle_pin"));
        assert_eq!(launcher_hits.load(Ordering::Acquire), 1);
    }

    #[test]
    fn service_hub_hot_reloads_shell_toml_and_persists_pins_in_tempdir() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = ServicePaths::in_dir(dir.path());
        let app_dir = paths.app_dirs[0].clone();
        fs::create_dir_all(&app_dir).expect("mkdir apps");
        fs::write(
            app_dir.join("foot.desktop"),
            "[Desktop Entry]\nType=Application\nName=Foot\nExec=foot\n",
        )
        .expect("write foot.desktop");
        fs::write(
            app_dir.join("firefox.desktop"),
            "[Desktop Entry]\nType=Application\nName=Firefox\nExec=firefox %u\n",
        )
        .expect("write firefox.desktop");

        let config_path = paths
            .shell_config
            .clone()
            .expect("shell_config path present");
        let pins_path = paths.pins.clone().expect("pins path present");

        let hub = ServiceHub::with_paths(paths);
        assert_eq!(hub.snapshot().launcher.apps.len(), 2);
        // Default pins seeded automatically when pins.toml doesn't exist yet.
        assert!(hub.snapshot().launcher.pins.is_pinned("apps.foot"));

        assert!(hub.unpin_item("apps.foot").expect("unpin foot"));
        assert!(!hub.snapshot().launcher.pins.is_pinned("apps.foot"));
        assert!(pins_path.is_file());

        let config_hits = Arc::new(AtomicUsize::new(0));
        let cfg_cb = Arc::clone(&config_hits);
        hub.subscribe_slices(&[ServiceSlice::Config], move |_| {
            cfg_cb.fetch_add(1, Ordering::AcqRel);
        });

        hub.start_background_watchers();

        let next_cfg = ShellConfig {
            bar: BarConfig {
                position: BarPosition::Bottom,
                background: BarBackgroundMode::Glassy,
                floating: true,
                show_clock: true,
                show_window_title: false,
                bar_height_scale: 1.2,
            },
            launcher: LauncherConfig {
                layout: LauncherLayout::Omacast,
                max_recent: 12,
                show_open_windows: true,
            },
        };
        next_cfg
            .save_atomic(&config_path)
            .expect("save shell.toml atomically");

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while config_hits.load(Ordering::Acquire) == 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }

        assert!(
            config_hits.load(Ordering::Acquire) >= 1,
            "notify watcher must reload shell.toml"
        );
        assert_eq!(hub.snapshot().config, next_cfg);

        // Malformed TOML reload keeps last valid config.
        fs::write(&config_path, "[[[broken").expect("write malformed");
        assert_eq!(hub.reload_config(), next_cfg);

        hub.stop();
    }
}
