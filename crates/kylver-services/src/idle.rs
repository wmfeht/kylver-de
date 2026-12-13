//! Idle inhibition, 4-stage dim/DPMS/lock/suspend state machine, and
//! `org.freedesktop.ScreenSaver` D-Bus service for `kylver-shell`.
//!
//! Coordinates:
//! - Persistent stay-awake flag under `~/.local/state/kylver/indicators/stay-awake` paired with
//!   `org.freedesktop.ScreenSaver` `Inhibit` / `UnInhibit` ([`IdleService`]).
//! - Live session D-Bus `org.freedesktop.ScreenSaver` object server exported at both
//!   `/org/freedesktop/ScreenSaver` and `/ScreenSaver` ([`ScreenSaverDbusInterface`]) with
//!   per-owner cookie isolation and `org.freedesktop.DBus.NameOwnerChanged` crash cleanup.
//! - Pure deterministic 4-stage idle transition state machine ([`IdleStateMachine`]) handling
//!   dim/screensaver, DPMS power-off, session lock, and battery-aware system suspend timeouts
//!   alongside application inhibitor leases ([`ScreenSaverInhibitRegistry`]).

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use chrono::Utc;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex as AsyncMutex;
use zbus::fdo::{DBusProxy, RequestNameFlags, RequestNameReply};
use zbus::names::WellKnownName;
use zbus::{Connection, Proxy};

use crate::ServiceError;
use crate::config::{
    DEFAULT_DPMS_SECS, DEFAULT_IDLE_DIM_PERCENT, DEFAULT_SUSPEND_SECS, IdleConfig,
    MAX_IDLE_DIM_PERCENT, MIN_IDLE_DIM_PERCENT, kylver_state_dir, write_file_atomic,
};
use crate::fs_watch::{self, WatchGuard, WatchTarget};

/// Default screensaver/dim timeout in seconds.
pub const DEFAULT_SCREENSAVER_SECS: u64 = 150;
/// Default lock timeout in seconds.
pub const DEFAULT_LOCK_SECS: u64 = 300;

/// Well-known Freedesktop ScreenSaver D-Bus service name.
pub const SCREENSAVER_BUS_NAME: &str = "org.freedesktop.ScreenSaver";
/// Canonical Freedesktop ScreenSaver D-Bus object path.
pub const SCREENSAVER_OBJECT_PATH: &str = "/org/freedesktop/ScreenSaver";
/// Legacy Freedesktop ScreenSaver D-Bus object path.
pub const SCREENSAVER_LEGACY_OBJECT_PATH: &str = "/ScreenSaver";
/// Freedesktop ScreenSaver D-Bus interface name.
pub const SCREENSAVER_INTERFACE: &str = "org.freedesktop.ScreenSaver";

const MAX_SCREENSAVER_INHIBITORS: usize = 256;
const MAX_SCREENSAVER_INHIBITORS_PER_OWNER: usize = 32;
const MAX_INHIBITOR_TEXT_BYTES: usize = 4096;

/// Returns the vanishing D-Bus unique bus name (`Some(":1.42")`) when a
/// `org.freedesktop.DBus.NameOwnerChanged` signal reports that a client connection exited.
///
/// Well-known bus name releases (such as `org.mpris.MediaPlayer2.firefox` transitioning to an
/// empty new owner while `:1.42` remains connected) return `None` so live application inhibit
/// leases are never spuriously purged.
#[must_use]
pub fn disconnected_unique_owner<'a>(
    name: &'a str,
    old_owner: Option<&'a str>,
    new_owner: Option<&'a str>,
) -> Option<&'a str> {
    let new_is_empty = new_owner.is_none_or(str::is_empty);
    if new_is_empty
        && name.starts_with(':')
        && let Some(old) = old_owner
        && old == name
    {
        Some(old)
    } else {
        None
    }
}

/// Reactive idle inhibition state exposed through [`crate::ShellSnapshot`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdleSnapshot {
    /// Whether the persistent Kylver `stay-awake` indicator flag is enabled.
    pub stay_awake: bool,
    /// Number of active session D-Bus `ScreenSaver` inhibit cookies held by or registered with
    /// this host.
    pub active_inhibitors: u32,
    /// Active `org.freedesktop.ScreenSaver` application inhibit leases.
    #[serde(default)]
    pub app_inhibitors: Vec<AppInhibitor>,
}

impl IdleSnapshot {
    /// Returns `true` when idle/screensaver is inhibited via the stay-awake flag, an outbound
    /// cookie, or an active application inhibitor lease.
    #[must_use]
    pub fn is_inhibited(&self) -> bool {
        self.stay_awake || self.active_inhibitors > 0 || !self.app_inhibitors.is_empty()
    }
}

/// Snapshot of compositor session lock, frame security readiness, and DPMS power state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockStatusSnapshot {
    /// Whether the compositor session is currently locked.
    pub locked: bool,
    /// Whether every connected output has committed an `ext-session-lock-v1` surface.
    pub secure: bool,
    /// Whether displays are currently powered on (DPMS on).
    pub dpms_on: bool,
}

impl Default for LockStatusSnapshot {
    fn default() -> Self {
        Self {
            locked: false,
            secure: false,
            dpms_on: true,
        }
    }
}

/// Resolves the default Kylver stay-awake indicator file path
/// (`$XDG_STATE_HOME/kylver/indicators/stay-awake` or
/// `~/.local/state/kylver/indicators/stay-awake`).
#[must_use]
pub fn default_stay_awake_path() -> PathBuf {
    kylver_state_dir()
        .map(|d| d.join("indicators/stay-awake"))
        .unwrap_or_else(|| std::env::temp_dir().join("kylver-stay-awake"))
}

/// Shared callback invoked whenever [`IdleSnapshot`] changes.
pub type IdleChangeCallback = Arc<dyn Fn(IdleSnapshot) + Send + Sync>;
type ActivityCallback = Arc<dyn Fn() + Send + Sync>;

struct IdleServiceInner {
    flag_path: Option<PathBuf>,
    snapshot: RwLock<IdleSnapshot>,
    connection: Mutex<Option<Connection>>,
    cookies: AsyncMutex<Vec<u32>>,
    watcher: Mutex<Option<WatchGuard>>,
    registry: Arc<Mutex<ScreenSaverInhibitRegistry>>,
    dbus_owned: Arc<AtomicBool>,
    active_flag: Arc<AtomicBool>,
    monitor_status: RwLock<IdleMonitorStatus>,
    lock_status: RwLock<LockStatusSnapshot>,
    lock_status_synced: AtomicBool,
    on_change: Mutex<Option<IdleChangeCallback>>,
    activity_callbacks: Mutex<Vec<ActivityCallback>>,
}

impl IdleServiceInner {
    fn notify_snapshot_change(&self, snapshot: IdleSnapshot) {
        let cb = self
            .on_change
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(callback) = cb {
            callback(snapshot);
        }
    }

    fn emit_user_activity(&self) {
        let callbacks: Vec<ActivityCallback> = self
            .activity_callbacks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for cb in callbacks {
            cb();
        }
    }

    fn sync_registry_into_snapshot(&self) -> IdleSnapshot {
        let app_inhibitors = self
            .registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .list();
        let app_count = u32::try_from(app_inhibitors.len()).unwrap_or(u32::MAX);
        let next = {
            let mut guard = self
                .snapshot
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.app_inhibitors = app_inhibitors.clone();
            if self.dbus_owned.load(Ordering::Acquire) || app_count > 0 {
                guard.active_inhibitors = app_count;
            } else {
                guard.active_inhibitors = 0;
            }
            guard.clone()
        };
        {
            let mut status = self
                .monitor_status
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            status.stay_awake = next.stay_awake;
            status.app_inhibitors = app_inhibitors;
            status.enabled = status.stay_awake_state_loaded
                && !next.stay_awake
                && status.app_inhibitors.is_empty()
                && next.active_inhibitors == 0;
        }
        next
    }
}

/// Session D-Bus `org.freedesktop.ScreenSaver` object server interface backed by a shared
/// [`ScreenSaverInhibitRegistry`].
///
/// Exported at both `/org/freedesktop/ScreenSaver` and `/ScreenSaver` on the session bus so
/// desktop media players, browsers, and power tools can inhibit idle dimming, DPMS, lock, and
/// auto-suspend cleanly.
#[derive(Clone)]
pub struct ScreenSaverDbusInterface {
    registry: Arc<Mutex<ScreenSaverInhibitRegistry>>,
    active_flag: Arc<AtomicBool>,
    on_inhibitors_changed: Arc<dyn Fn() + Send + Sync>,
    on_user_activity: Arc<dyn Fn() + Send + Sync>,
}

impl std::fmt::Debug for ScreenSaverDbusInterface {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScreenSaverDbusInterface")
            .field("active", &self.active_flag.load(Ordering::Acquire))
            .finish_non_exhaustive()
    }
}

impl ScreenSaverDbusInterface {
    /// Creates a new [`ScreenSaverDbusInterface`] backed by shared `registry` and `active_flag`
    /// state plus change/activity notification hooks.
    #[must_use]
    pub fn new(
        registry: Arc<Mutex<ScreenSaverInhibitRegistry>>,
        active_flag: Arc<AtomicBool>,
        on_inhibitors_changed: impl Fn() + Send + Sync + 'static,
        on_user_activity: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        Self {
            registry,
            active_flag,
            on_inhibitors_changed: Arc::new(on_inhibitors_changed),
            on_user_activity: Arc::new(on_user_activity),
        }
    }

    /// Registers an inhibit cookie for `owner` (`app`, `reason`) and triggers the inhibitor change
    /// callback.
    ///
    /// # Errors
    /// Returns [`ServiceError::InvalidArgs`] if the maximum number of concurrent inhibits is
    /// reached.
    pub fn inhibit_for_owner(
        &self,
        owner: &str,
        app: &str,
        reason: &str,
    ) -> Result<u32, ServiceError> {
        let cookie = self
            .registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .inhibit(owner, app, reason)?;
        (self.on_inhibitors_changed)();
        Ok(cookie)
    }

    /// Releases `cookie` only if it is owned by `owner`. Returns `true` if removed.
    pub fn uninhibit_for_owner(&self, owner: &str, cookie: u32) -> bool {
        let removed = self
            .registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .uninhibit(owner, cookie);
        if removed {
            (self.on_inhibitors_changed)();
        }
        removed
    }

    /// Removes all inhibit cookies held by a disconnected D-Bus unique `owner`. Returns `true` if
    /// any cookies were purged.
    pub fn remove_owner(&self, owner: &str) -> bool {
        let removed = self
            .registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove_owner(owner);
        if removed {
            (self.on_inhibitors_changed)();
        }
        removed
    }

    /// Returns `true` when dimming, DPMS-off, or session lock is currently active.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.active_flag.load(Ordering::Acquire)
    }

    /// Emits a simulated user activity wake signal.
    pub fn trigger_user_activity(&self) {
        (self.on_user_activity)();
    }
}

#[zbus::interface(name = "org.freedesktop.ScreenSaver")]
impl ScreenSaverDbusInterface {
    /// Registers an idle/screensaver inhibit cookie for the calling D-Bus client.
    #[zbus(name = "Inhibit")]
    fn inhibit(
        &self,
        app: String,
        reason: String,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<u32> {
        let owner = header
            .sender()
            .map(|s| s.as_str().to_owned())
            .ok_or_else(|| {
                zbus::fdo::Error::InvalidArgs("missing D-Bus unique sender name".to_owned())
            })?;
        self.inhibit_for_owner(&owner, &app, &reason)
            .map_err(|err| zbus::fdo::Error::Failed(err.to_string()))
    }

    /// Releases an inhibit cookie previously returned by `Inhibit` (enforcing owner isolation).
    #[zbus(name = "UnInhibit")]
    fn un_inhibit(
        &self,
        cookie: u32,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<()> {
        let owner = header
            .sender()
            .map(|s| s.as_str().to_owned())
            .ok_or_else(|| {
                zbus::fdo::Error::InvalidArgs("missing D-Bus unique sender name".to_owned())
            })?;
        let _ = self.uninhibit_for_owner(&owner, cookie);
        Ok(())
    }

    /// Returns `true` when dimming, DPMS-off, or session lock is currently active.
    #[zbus(name = "GetActive")]
    fn get_active(&self) -> bool {
        self.is_active()
    }

    /// Simulates user activity to wake a dimmed or DPMS-off display.
    #[zbus(name = "SimulateUserActivity")]
    fn simulate_user_activity(&self) {
        self.trigger_user_activity();
    }
}

/// Reactive stay-awake & `org.freedesktop.ScreenSaver` idle inhibitor service.
#[derive(Clone)]
pub struct IdleService {
    inner: Arc<IdleServiceInner>,
}

impl IdleService {
    /// Creates an [`IdleService`] pinned to an explicit `stay-awake` flag path (no D-Bus I/O).
    #[must_use]
    pub fn with_flag_path(flag_path: PathBuf) -> Self {
        let stay_awake = flag_path.exists();
        let mut initial_status =
            IdleStateMachine::with_stay_awake_path(IdleMonitorConfig::default(), flag_path.clone())
                .status();
        initial_status.stay_awake = stay_awake;
        initial_status.enabled = !stay_awake;
        Self {
            inner: Arc::new(IdleServiceInner {
                flag_path: Some(flag_path),
                snapshot: RwLock::new(IdleSnapshot {
                    stay_awake,
                    active_inhibitors: 0,
                    app_inhibitors: Vec::new(),
                }),
                connection: Mutex::new(None),
                cookies: AsyncMutex::new(Vec::new()),
                watcher: Mutex::new(None),
                registry: Arc::new(Mutex::new(ScreenSaverInhibitRegistry::default())),
                dbus_owned: Arc::new(AtomicBool::new(false)),
                active_flag: Arc::new(AtomicBool::new(false)),
                monitor_status: RwLock::new(initial_status),
                lock_status: RwLock::new(LockStatusSnapshot::default()),
                lock_status_synced: AtomicBool::new(false),
                on_change: Mutex::new(None),
                activity_callbacks: Mutex::new(Vec::new()),
            }),
        }
    }

    /// Creates an isolated in-memory offline [`IdleService`] that never reads or writes host
    /// indicator files or D-Bus.
    #[must_use]
    pub fn offline() -> Self {
        let initial_status = IdleStateMachine::new(IdleMonitorConfig::default()).status();
        Self {
            inner: Arc::new(IdleServiceInner {
                flag_path: None,
                snapshot: RwLock::new(IdleSnapshot::default()),
                connection: Mutex::new(None),
                cookies: AsyncMutex::new(Vec::new()),
                watcher: Mutex::new(None),
                registry: Arc::new(Mutex::new(ScreenSaverInhibitRegistry::default())),
                dbus_owned: Arc::new(AtomicBool::new(false)),
                active_flag: Arc::new(AtomicBool::new(false)),
                monitor_status: RwLock::new(initial_status),
                lock_status: RwLock::new(LockStatusSnapshot::default()),
                lock_status_synced: AtomicBool::new(false),
                on_change: Mutex::new(None),
                activity_callbacks: Mutex::new(Vec::new()),
            }),
        }
    }

    /// Creates a live-configured [`IdleService`] using Kylver's default indicator flag path
    /// (offline until [`Self::start`] is called).
    #[must_use]
    pub fn live() -> Self {
        Self::with_flag_path(default_stay_awake_path())
    }

    /// Returns the path of the `stay-awake` flag file, if file-backed.
    #[must_use]
    pub fn flag_path(&self) -> Option<&Path> {
        self.inner.flag_path.as_deref()
    }

    /// Returns a cloned copy of the latest [`IdleSnapshot`].
    #[must_use]
    pub fn snapshot(&self) -> IdleSnapshot {
        self.inner
            .snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Returns a cloned copy of the latest live [`IdleMonitorStatus`].
    #[must_use]
    pub fn monitor_status(&self) -> IdleMonitorStatus {
        let snap = self.snapshot();
        let inhibited = snap.is_inhibited();
        let mut status = self
            .inner
            .monitor_status
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        status.stay_awake = snap.stay_awake;
        if self.is_local_screensaver_owned() || !snap.app_inhibitors.is_empty() {
            status.app_inhibitors = snap.app_inhibitors;
        }
        if inhibited {
            status.enabled = false;
        }
        status
    }

    /// Publishes an updated [`IdleMonitorStatus`] from the active idle state machine and syncs
    /// the `org.freedesktop.ScreenSaver.GetActive` flag.
    pub fn update_monitor_status(&self, status: IdleMonitorStatus) {
        let active = status.dimmed || status.dpms_off || status.locked;
        self.inner.active_flag.store(active, Ordering::Release);
        *self
            .inner
            .monitor_status
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = status;
    }

    /// Returns the latest compositor [`LockStatusSnapshot`] and whether it has been populated by
    /// live Wayland events (`LockStateChanged` / `DpmsChanged` / `StateSnapshot`).
    #[must_use]
    pub fn lock_status_with_sync(&self) -> (LockStatusSnapshot, bool) {
        let status = *self
            .inner
            .lock_status
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (
            status,
            self.inner.lock_status_synced.load(Ordering::Acquire),
        )
    }

    /// Returns the latest compositor [`LockStatusSnapshot`].
    #[must_use]
    pub fn lock_status(&self) -> LockStatusSnapshot {
        self.lock_status_with_sync().0
    }

    /// Replaces the tracked [`LockStatusSnapshot`] and updates `GetActive()` readiness.
    pub fn update_lock_status(&self, status: LockStatusSnapshot) {
        *self
            .inner
            .lock_status
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = status;
        self.inner.lock_status_synced.store(true, Ordering::Release);
        let mon = self
            .inner
            .monitor_status
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let active = status.locked || !status.dpms_on || mon.dimmed || mon.dpms_off;
        self.inner.active_flag.store(active, Ordering::Release);
    }

    /// Updates tracked session lock and security readiness bits from `lock_state_changed`.
    pub fn update_lock_state(&self, locked: bool, secure: bool) {
        let mut status = self.lock_status();
        status.locked = locked;
        status.secure = secure;
        self.update_lock_status(status);
    }

    /// Updates tracked display power state (`dpms_on`) from `dpms_changed`.
    pub fn update_dpms_on(&self, dpms_on: bool) {
        let mut status = self.lock_status();
        status.dpms_on = dpms_on;
        self.update_lock_status(status);
    }

    /// Returns `true` when this process currently owns the `org.freedesktop.ScreenSaver` session
    /// D-Bus name.
    #[must_use]
    pub fn is_local_screensaver_owned(&self) -> bool {
        self.inner.dbus_owned.load(Ordering::Acquire)
    }

    /// Explicitly marks whether this process owns `org.freedesktop.ScreenSaver` on session D-Bus
    /// (used to prevent self-deadlock in [`Self::set_inhibited`]).
    pub fn set_local_screensaver_owned(&self, owned: bool) {
        self.inner.dbus_owned.store(owned, Ordering::Release);
    }

    /// Registers a listener invoked whenever `org.freedesktop.ScreenSaver.SimulateUserActivity()`
    /// is called.
    pub fn subscribe_user_activity(&self, callback: impl Fn() + Send + Sync + 'static) {
        self.inner
            .activity_callbacks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(Arc::new(callback));
    }

    /// Builds a [`ScreenSaverDbusInterface`] wired directly to this [`IdleService`]'s shared
    /// [`ScreenSaverInhibitRegistry`], `GetActive()` state, and `SimulateUserActivity()` hooks.
    #[must_use]
    pub fn screensaver_interface(&self) -> ScreenSaverDbusInterface {
        let inner_change = Arc::clone(&self.inner);
        let inner_activity = Arc::clone(&self.inner);
        ScreenSaverDbusInterface::new(
            Arc::clone(&self.inner.registry),
            Arc::clone(&self.inner.active_flag),
            move || {
                let next = inner_change.sync_registry_into_snapshot();
                inner_change.notify_snapshot_change(next);
            },
            move || {
                inner_activity.emit_user_activity();
            },
        )
    }

    /// Purges all `org.freedesktop.ScreenSaver` inhibit cookies owned by a disconnected D-Bus
    /// unique `owner` and notifies listeners when active inhibitors changed.
    pub fn remove_screensaver_owner(&self, owner: &str) -> bool {
        let removed = self
            .inner
            .registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove_owner(owner);
        if removed {
            let next = self.inner.sync_registry_into_snapshot();
            self.inner.notify_snapshot_change(next);
        }
        removed
    }

    /// Re-reads the `stay-awake` flag file from disk and returns `Some(snapshot)` if changed.
    pub fn refresh_from_disk(&self) -> Option<IdleSnapshot> {
        let path = self.inner.flag_path.as_deref()?;
        let stay_awake = path.exists();
        let mut guard = self
            .inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.stay_awake != stay_awake {
            guard.stay_awake = stay_awake;
            let next = guard.clone();
            drop(guard);
            let mut status = self
                .inner
                .monitor_status
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            status.stay_awake = stay_awake;
            status.enabled = status.stay_awake_state_loaded
                && !stay_awake
                && status.app_inhibitors.is_empty()
                && next.active_inhibitors == 0;
            Some(next)
        } else {
            None
        }
    }

    /// Enables or disables idle inhibition, syncing the `stay-awake` flag file (when configured)
    /// and calling `org.freedesktop.ScreenSaver.Inhibit` / `UnInhibit` only when an external
    /// daemon owns `org.freedesktop.ScreenSaver` (preventing self-deadlock when `kylver-shell`
    /// owns the bus name itself).
    ///
    /// # Errors
    /// Returns [`ServiceError`] if updating the flag file fails.
    pub async fn set_inhibited(&self, enabled: bool) -> Result<IdleSnapshot, ServiceError> {
        if let Some(flag_path) = self.inner.flag_path.as_deref() {
            if enabled {
                write_file_atomic(flag_path, b"1\n")?;
            } else if flag_path.exists() {
                fs::remove_file(flag_path)?;
            }
        }
        self.sync_dbus_inhibit(enabled).await;

        let app_inhibitors = self
            .inner
            .registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .list();
        let active_inhibitors = if self.is_local_screensaver_owned() {
            u32::try_from(app_inhibitors.len()).unwrap_or(u32::MAX)
        } else {
            let outbound = u32::try_from(self.inner.cookies.lock().await.len()).unwrap_or(u32::MAX);
            let inbound = u32::try_from(app_inhibitors.len()).unwrap_or(u32::MAX);
            outbound.saturating_add(inbound)
        };
        let next = IdleSnapshot {
            stay_awake: enabled,
            active_inhibitors,
            app_inhibitors: app_inhibitors.clone(),
        };
        *self
            .inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = next.clone();
        {
            let mut status = self
                .inner
                .monitor_status
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            status.stay_awake = enabled;
            status.app_inhibitors = app_inhibitors;
            status.enabled = status.stay_awake_state_loaded
                && !enabled
                && status.app_inhibitors.is_empty()
                && active_inhibitors == 0;
        }
        self.inner.notify_snapshot_change(next.clone());
        Ok(next)
    }

    /// Toggles idle inhibition on or off.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if updating the flag file fails.
    pub async fn toggle(&self) -> Result<IdleSnapshot, ServiceError> {
        let currently = self.snapshot().stay_awake;
        self.set_inhibited(!currently).await
    }

    /// Starts the `inotify` watcher for the `stay-awake` flag file and (when `connect_dbus` is
    /// `true`) exports `org.freedesktop.ScreenSaver` at `/org/freedesktop/ScreenSaver` and
    /// `/ScreenSaver` with `RequestNameFlags::DoNotQueue` and `NameOwnerChanged` crash cleanup.
    pub fn start(
        &self,
        rt: &tokio::runtime::Handle,
        running: Arc<AtomicBool>,
        connect_dbus: bool,
        on_change: impl Fn(IdleSnapshot) + Send + Sync + 'static,
    ) -> tokio::task::JoinHandle<()> {
        let service = self.clone();
        let on_change: IdleChangeCallback = Arc::new(on_change);
        *self
            .inner
            .on_change
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::clone(&on_change));

        if let Some(flag_path) = self.inner.flag_path.clone() {
            let targets = vec![WatchTarget::file(flag_path)];
            let svc_for_watch = self.clone();
            let cb_for_watch = Arc::clone(&on_change);
            let rt_for_watch = rt.clone();
            if let Ok(guard) = fs_watch::spawn_debounced_watcher(
                rt,
                targets,
                fs_watch::DEFAULT_DEBOUNCE,
                Arc::clone(&running),
                move || {
                    if let Some(snap) = svc_for_watch.refresh_from_disk() {
                        let want = snap.stay_awake;
                        let svc_sync = svc_for_watch.clone();
                        let cb_sync = Arc::clone(&cb_for_watch);
                        rt_for_watch.spawn(async move {
                            svc_sync.sync_dbus_inhibit(want).await;
                            let app_inhibitors = svc_sync
                                .inner
                                .registry
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .list();
                            let count = if svc_sync.is_local_screensaver_owned() {
                                u32::try_from(app_inhibitors.len()).unwrap_or(u32::MAX)
                            } else {
                                let outbound =
                                    u32::try_from(svc_sync.inner.cookies.lock().await.len())
                                        .unwrap_or(u32::MAX);
                                let inbound =
                                    u32::try_from(app_inhibitors.len()).unwrap_or(u32::MAX);
                                outbound.saturating_add(inbound)
                            };
                            let updated = {
                                let mut guard = svc_sync
                                    .inner
                                    .snapshot
                                    .write()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                guard.active_inhibitors = count;
                                guard.app_inhibitors = app_inhibitors;
                                guard.clone()
                            };
                            cb_sync(updated);
                        });
                    }
                },
            ) {
                *self
                    .inner
                    .watcher
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(guard);
            }
        }

        rt.spawn(async move {
            if !connect_dbus || !running.load(Ordering::Acquire) {
                return;
            }
            let conn = match Connection::session().await {
                Ok(c) => c,
                Err(err) => {
                    tracing::debug!(error = %err, "session D-Bus unavailable; idle service using flag only");
                    return;
                }
            };
            service.run_screensaver_dbus_loop(conn, running, on_change).await;
        })
    }

    /// Exports `org.freedesktop.ScreenSaver` on an explicit D-Bus [`Connection`] and monitors
    /// `org.freedesktop.DBus.NameOwnerChanged` until `running` turns `false` or the stream closes.
    pub async fn run_screensaver_dbus_loop(
        &self,
        conn: Connection,
        running: Arc<AtomicBool>,
        on_change: IdleChangeCallback,
    ) {
        let iface = self.screensaver_interface();
        let exported_primary = conn
            .object_server()
            .at(SCREENSAVER_OBJECT_PATH, iface.clone())
            .await;
        if let Err(err) = exported_primary {
            tracing::warn!(
                error = %err,
                path = SCREENSAVER_OBJECT_PATH,
                "failed to export org.freedesktop.ScreenSaver D-Bus object"
            );
        }
        let exported_legacy = conn
            .object_server()
            .at(SCREENSAVER_LEGACY_OBJECT_PATH, iface)
            .await;
        if let Err(err) = exported_legacy {
            tracing::warn!(
                error = %err,
                path = SCREENSAVER_LEGACY_OBJECT_PATH,
                "failed to export legacy /ScreenSaver D-Bus object"
            );
        }

        let dbus_proxy = match DBusProxy::new(&conn).await {
            Ok(proxy) => proxy,
            Err(err) => {
                tracing::debug!(error = %err, "failed to create org.freedesktop.DBus proxy for ScreenSaver");
                self.set_local_screensaver_owned(false);
                self.inner
                    .connection
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take();
                return;
            }
        };

        // Subscribe to NameOwnerChanged BEFORE requesting `org.freedesktop.ScreenSaver` so no
        // early client disconnect signal can be missed between claiming the bus name and entering
        // the monitor loop.
        let mut owner_stream = match dbus_proxy.receive_name_owner_changed().await {
            Ok(stream) => Some(stream),
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "failed to subscribe to NameOwnerChanged for org.freedesktop.ScreenSaver"
                );
                None
            }
        };

        let claimed = match WellKnownName::try_from(SCREENSAVER_BUS_NAME) {
            Ok(well_known) => match dbus_proxy
                .request_name(well_known, RequestNameFlags::DoNotQueue.into())
                .await
            {
                Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => {
                    tracing::info!(
                        bus_name = SCREENSAVER_BUS_NAME,
                        "claimed org.freedesktop.ScreenSaver on session D-Bus"
                    );
                    true
                }
                Ok(RequestNameReply::Exists | RequestNameReply::InQueue) => {
                    tracing::info!(
                        bus_name = SCREENSAVER_BUS_NAME,
                        "org.freedesktop.ScreenSaver already owned by another daemon; falling back to client mode"
                    );
                    false
                }
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        "failed to request org.freedesktop.ScreenSaver; falling back to client mode"
                    );
                    false
                }
            },
            Err(_) => false,
        };

        // Publish ownership BEFORE caching `conn` so concurrent `set_inhibited` callers never
        // observe `connection = Some(..)` with `dbus_owned = false` and self-deadlock.
        self.set_local_screensaver_owned(claimed);
        *self
            .inner
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(conn.clone());

        if !claimed {
            if self.snapshot().stay_awake {
                self.sync_dbus_inhibit(true).await;
                let count =
                    u32::try_from(self.inner.cookies.lock().await.len()).unwrap_or(u32::MAX);
                let updated = {
                    let mut guard = self
                        .inner
                        .snapshot
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard.active_inhibitors = count;
                    guard.clone()
                };
                on_change(updated);
            }
            return;
        }

        let Some(ref mut stream) = owner_stream else {
            self.set_local_screensaver_owned(false);
            self.inner
                .connection
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            return;
        };

        let my_unique = conn.unique_name().map(ToString::to_string);

        while running.load(Ordering::Acquire) {
            let Some(signal) = stream.next().await else {
                break;
            };
            let Ok(args) = signal.args() else {
                continue;
            };
            let name = args.name().as_str();
            let old_owner = args.old_owner().as_ref().map(|u| u.as_str().to_owned());
            let new_owner = args.new_owner().as_ref().map(|u| u.as_str().to_owned());

            if name == SCREENSAVER_BUS_NAME {
                let still_mine = my_unique.is_some() && new_owner == my_unique;
                if !still_mine {
                    let cleared = self
                        .inner
                        .registry
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .clear();
                    self.set_local_screensaver_owned(false);
                    if cleared {
                        let next = self.inner.sync_registry_into_snapshot();
                        on_change(next);
                    }
                    break;
                }
                continue;
            }

            if let Some(disconnected_owner) =
                disconnected_unique_owner(name, old_owner.as_deref(), new_owner.as_deref())
            {
                let _ = self.remove_screensaver_owner(disconnected_owner);
            }
        }

        self.set_local_screensaver_owned(false);
        self.inner
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
    }

    /// Stops the filesystem watcher and releases any cached session D-Bus connection.
    pub fn stop(&self) {
        self.set_local_screensaver_owned(false);
        self.inner
            .watcher
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        self.inner
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
    }

    async fn sync_dbus_inhibit(&self, enable: bool) {
        // Prevent self-deadlock when `kylver-shell` itself owns `org.freedesktop.ScreenSaver`:
        // stay-awake is managed directly in-process via `IdleStateMachine::set_inhibit_state`.
        if self.is_local_screensaver_owned() {
            self.inner.cookies.lock().await.clear();
            return;
        }
        let conn_opt = self
            .inner
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let Some(conn) = conn_opt else {
            return;
        };
        let Ok(proxy) = Proxy::new(
            &conn,
            SCREENSAVER_BUS_NAME,
            SCREENSAVER_OBJECT_PATH,
            SCREENSAVER_INTERFACE,
        )
        .await
        else {
            return;
        };

        let mut cookies = self.inner.cookies.lock().await;
        if enable {
            if cookies.is_empty()
                && let Ok(reply) = proxy
                    .call_method("Inhibit", &("kylver-shell", "Stay Awake enabled"))
                    .await
                && let Ok(cookie) = reply.body().deserialize::<u32>()
            {
                cookies.push(cookie);
            }
        } else {
            for cookie in cookies.drain(..) {
                let _ = proxy.call_method("UnInhibit", &(cookie,)).await;
            }
        }
    }
}

const fn default_true() -> bool {
    true
}

const fn default_screensaver_secs() -> u64 {
    DEFAULT_SCREENSAVER_SECS
}

const fn default_dim_percent() -> u32 {
    DEFAULT_IDLE_DIM_PERCENT
}

const fn default_dpms_secs() -> u64 {
    DEFAULT_DPMS_SECS
}

const fn default_lock_secs() -> u64 {
    DEFAULT_LOCK_SECS
}

const fn default_suspend_secs() -> u64 {
    DEFAULT_SUSPEND_SECS
}

/// Configuration for the 4-stage idle dim/DPMS/lock/suspend state machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdleMonitorConfig {
    /// Master enable switch for idle actions.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Timeout in seconds before dimming/screensaver activates (`0` disables).
    #[serde(
        default = "default_screensaver_secs",
        alias = "screensaver",
        alias = "dim_secs"
    )]
    pub screensaver_secs: u64,
    /// Target screen brightness percentage during idle dimming (`1..=100`, default `20`).
    #[serde(default = "default_dim_percent")]
    pub dim_percent: u32,
    /// Timeout in seconds before display power-off (DPMS) activates (`0` disables).
    #[serde(default = "default_dpms_secs", alias = "dpms", alias = "dpms_off_secs")]
    pub dpms_secs: u64,
    /// Timeout in seconds before session lock activates (`0` disables).
    #[serde(default = "default_lock_secs", alias = "lock")]
    pub lock_secs: u64,
    /// Timeout in seconds before automatic system suspend activates (`0` disables).
    #[serde(default = "default_suspend_secs", alias = "suspend")]
    pub suspend_secs: u64,
    /// Restrict automatic idle suspend to battery power only (default `true`).
    #[serde(default = "default_true")]
    pub suspend_on_battery_only: bool,
}

impl Default for IdleMonitorConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            screensaver_secs: DEFAULT_SCREENSAVER_SECS,
            dim_percent: DEFAULT_IDLE_DIM_PERCENT,
            dpms_secs: DEFAULT_DPMS_SECS,
            lock_secs: DEFAULT_LOCK_SECS,
            suspend_secs: DEFAULT_SUSPEND_SECS,
            suspend_on_battery_only: true,
        }
    }
}

impl IdleMonitorConfig {
    /// Converts a user [`IdleConfig`] (`[idle]` section of `shell.toml`) into an
    /// [`IdleMonitorConfig`] with normalized timeouts and brightness percentage.
    #[must_use]
    pub fn from_idle_config(cfg: &IdleConfig) -> Self {
        let normalized = cfg.clone().normalized();
        Self {
            enabled: true,
            screensaver_secs: normalized.screensaver_secs,
            dim_percent: normalized
                .dim_percent
                .clamp(MIN_IDLE_DIM_PERCENT, MAX_IDLE_DIM_PERCENT),
            dpms_secs: normalized.dpms_secs,
            lock_secs: normalized.lock_secs,
            suspend_secs: normalized.suspend_secs,
            suspend_on_battery_only: normalized.suspend_on_battery_only,
        }
    }

    /// Parses an [`IdleMonitorConfig`] from a JSON string.
    ///
    /// # Errors
    /// Returns [`ServiceError::Json`] if `raw` is not valid JSON.
    pub fn from_json(raw: &str) -> Result<Self, ServiceError> {
        Ok(serde_json::from_str(raw)?)
    }

    /// Converts a timeout in seconds to milliseconds clamped to `u32::MAX`. Returns `None` when
    /// disabled (`0`).
    #[must_use]
    pub fn timeout_ms(secs: u64) -> Option<u32> {
        if secs == 0 {
            return None;
        }
        let ms = secs.saturating_mul(1_000);
        Some(u32::try_from(ms).unwrap_or(u32::MAX))
    }

    /// Returns the configured timeout in seconds for `kind` (`0` when disabled).
    #[must_use]
    pub const fn timeout_secs(&self, kind: IdleNotificationKind) -> u64 {
        match kind {
            IdleNotificationKind::Dim => self.screensaver_secs,
            IdleNotificationKind::Dpms => self.dpms_secs,
            IdleNotificationKind::Lock => self.lock_secs,
            IdleNotificationKind::Suspend => self.suspend_secs,
        }
    }

    /// Returns the configured timeout in milliseconds for `kind`, or `None` when disabled (`0`)
    /// or when [`Self::enabled`] is `false`.
    #[must_use]
    pub fn timeout_ms_for(&self, kind: IdleNotificationKind) -> Option<u32> {
        if !self.enabled {
            return None;
        }
        Self::timeout_ms(self.timeout_secs(kind))
    }

    /// Returns the shortest non-zero timeout across all 4 idle stages, or `0` if all are
    /// disabled.
    #[must_use]
    pub const fn first_idle_timeout(&self) -> u64 {
        let mut best = 0u64;
        let candidates = [
            self.screensaver_secs,
            self.dpms_secs,
            self.lock_secs,
            self.suspend_secs,
        ];
        let mut idx = 0;
        while idx < candidates.len() {
            let val = candidates[idx];
            if val > 0 && (best == 0 || val < best) {
                best = val;
            }
            idx += 1;
        }
        best
    }

    /// Returns the remaining delay after `first_idle_secs` for a given `timeout_secs`.
    #[must_use]
    pub const fn delay_after_first_idle(timeout_secs: u64, first_idle_secs: u64) -> u64 {
        if timeout_secs == 0 {
            return 0;
        }
        timeout_secs.saturating_sub(first_idle_secs)
    }
}

/// Application holding an `org.freedesktop.ScreenSaver` inhibit lease.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppInhibitor {
    /// Application identifier that requested idle inhibition.
    pub app: String,
    /// Human-readable reason provided by the application.
    pub reason: String,
}

/// Timer status block in [`IdleMonitorStatus`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IdleTimersStatus {
    /// Whether the idle monitor is pending re-arm.
    pub idle_monitor_rearm: bool,
    /// Whether the screensaver/dim timer is armed.
    pub screensaver: bool,
    /// Whether the DPMS power-off timer is armed.
    #[serde(default)]
    pub dpms: bool,
    /// Whether the lock timer is armed.
    pub lock: bool,
    /// Whether the auto-suspend timer is armed.
    #[serde(default)]
    pub suspend: bool,
    /// Whether the screensaver launch grace timer is running.
    pub screensaver_launch_grace: bool,
}

/// Running helper process status block in [`IdleMonitorStatus`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IdleProcessesStatus {
    /// Whether a screensaver helper is running.
    pub screensaver: bool,
    /// Whether a lock screen helper is running.
    pub lock: bool,
    /// Whether a wake helper is running.
    pub wake: bool,
}

/// JSON-serializable status snapshot produced by [`IdleStateMachine`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IdleMonitorStatus {
    /// Effective idle monitoring enabled state (`!stayAwake && !appInhibited && config.enabled`).
    pub enabled: bool,
    /// Whether the persistent stay-awake indicator is enabled.
    pub stay_awake: bool,
    /// Whether the stay-awake state file has been loaded.
    pub stay_awake_state_loaded: bool,
    /// Configured stay-awake indicator path.
    pub stay_awake_state_path: String,
    /// Active D-Bus application inhibitors.
    pub app_inhibitors: Vec<AppInhibitor>,
    /// Whether any idle timer is currently in the idled state.
    pub idle: bool,
    /// Whether the state machine is in an active idle/dim/DPMS/lock cycle.
    pub in_idle_cycle: bool,
    /// Whether the screensaver/dim state is currently active (mirrors `dimmed`).
    pub screensaver_started: bool,
    /// Whether backlight dimming is currently active.
    #[serde(default)]
    pub dimmed: bool,
    /// Whether display outputs are currently powered off via idle DPMS.
    #[serde(default)]
    pub dpms_off: bool,
    /// Whether the session is currently locked.
    #[serde(default)]
    pub locked: bool,
    /// Configured screensaver/dim timeout in seconds.
    pub screensaver: u64,
    /// Configured display power-off (DPMS) timeout in seconds.
    #[serde(default)]
    pub dpms_secs: u64,
    /// Configured lock timeout in seconds.
    pub lock: u64,
    /// Configured automatic suspend timeout in seconds.
    #[serde(default)]
    pub suspend_secs: u64,
    /// Configured backlight dim target percentage (`1..=100`).
    #[serde(default)]
    pub dim_percent: u32,
    /// Whether automatic idle suspend is restricted to battery power.
    #[serde(default)]
    pub suspend_on_battery_only: bool,
    /// Whether the host is currently running on battery power.
    #[serde(default)]
    pub on_battery: bool,
    /// Delay after first idle for screensaver/dim in seconds.
    pub screensaver_delay: u64,
    /// Delay after first idle for lock in seconds.
    pub lock_delay: u64,
    /// Timer arm status flags.
    pub timers: IdleTimersStatus,
    /// Helper process flags.
    pub processes: IdleProcessesStatus,
    /// Name of the most recent state machine event.
    pub last_event: String,
    /// RFC 3339 timestamp of the most recent state machine event.
    pub last_event_at: String,
}

impl IdleMonitorStatus {
    /// Serializes this status snapshot as compact JSON.
    ///
    /// # Errors
    /// Returns [`ServiceError::Json`] if serialization fails.
    pub fn to_json(&self) -> Result<String, ServiceError> {
        Ok(serde_json::to_string(self)?)
    }

    /// Returns `true` when idle actions are currently suppressed.
    #[must_use]
    pub const fn is_inhibited(&self) -> bool {
        !self.enabled
    }
}

/// In-memory cookie registry backing `org.freedesktop.ScreenSaver` `Inhibit` / `UnInhibit`.
#[derive(Clone, Debug)]
pub struct ScreenSaverInhibitRegistry {
    entries: HashMap<u32, StoredInhibitor>,
    next_cookie: u32,
}

#[derive(Clone, Debug)]
struct StoredInhibitor {
    app: String,
    reason: String,
    owner: String,
}

impl Default for ScreenSaverInhibitRegistry {
    fn default() -> Self {
        Self::new(1)
    }
}

impl ScreenSaverInhibitRegistry {
    /// Creates a new registry starting cookie allocation at `initial_cookie` (clamped non-zero).
    #[must_use]
    pub fn new(initial_cookie: u32) -> Self {
        Self {
            entries: HashMap::new(),
            next_cookie: if initial_cookie == 0 {
                1
            } else {
                initial_cookie
            },
        }
    }

    /// Allocates a non-zero inhibit cookie owned by `owner`.
    ///
    /// # Errors
    /// Returns [`ServiceError::InvalidArgs`] when the global 256-inhibitor cap or per-owner
    /// 32-inhibitor cap is reached.
    pub fn inhibit(
        &mut self,
        owner: impl Into<String>,
        app: &str,
        reason: &str,
    ) -> Result<u32, ServiceError> {
        let owner = owner.into();
        if self.entries.len() >= MAX_SCREENSAVER_INHIBITORS {
            return Err(ServiceError::InvalidArgs(
                "too many outstanding ScreenSaver inhibits".to_owned(),
            ));
        }
        let owner_count = self
            .entries
            .values()
            .filter(|entry| entry.owner == owner)
            .count();
        if owner_count >= MAX_SCREENSAVER_INHIBITORS_PER_OWNER {
            return Err(ServiceError::InvalidArgs(
                "per-owner ScreenSaver inhibit limit reached".to_owned(),
            ));
        }
        let cookie = self.allocate_cookie();
        self.entries.insert(
            cookie,
            StoredInhibitor {
                app: truncate_utf8(app, MAX_INHIBITOR_TEXT_BYTES),
                reason: truncate_utf8(reason, MAX_INHIBITOR_TEXT_BYTES),
                owner,
            },
        );
        Ok(cookie)
    }

    /// Releases `cookie` only if it is owned by `owner`. Returns `true` if removed.
    pub fn uninhibit(&mut self, owner: &str, cookie: u32) -> bool {
        if self
            .entries
            .get(&cookie)
            .is_some_and(|entry| entry.owner == owner)
        {
            self.entries.remove(&cookie);
            true
        } else {
            false
        }
    }

    /// Releases every inhibit cookie held by a disconnected D-Bus unique `owner`.
    pub fn remove_owner(&mut self, owner: &str) -> bool {
        let before = self.entries.len();
        self.entries.retain(|_, entry| entry.owner != owner);
        self.entries.len() != before
    }

    /// Clears all outstanding inhibits (e.g. when the bus name is lost).
    pub fn clear(&mut self) -> bool {
        if self.entries.is_empty() {
            false
        } else {
            self.entries.clear();
            true
        }
    }

    /// Returns the number of active inhibits.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if no inhibits are active.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns a deterministically ordered list of active [`AppInhibitor`]s.
    #[must_use]
    pub fn list(&self) -> Vec<AppInhibitor> {
        let mut pairs: Vec<(u32, &StoredInhibitor)> =
            self.entries.iter().map(|(&c, v)| (c, v)).collect();
        pairs.sort_by_key(|(c, _)| *c);
        pairs
            .into_iter()
            .map(|(_, v)| AppInhibitor {
                app: v.app.clone(),
                reason: v.reason.clone(),
            })
            .collect()
    }

    fn allocate_cookie(&mut self) -> u32 {
        while self.next_cookie == 0 || self.entries.contains_key(&self.next_cookie) {
            self.next_cookie = self.next_cookie.wrapping_add(1);
            if self.next_cookie == 0 {
                self.next_cookie = 1;
            }
        }
        let cookie = self.next_cookie;
        self.next_cookie = self.next_cookie.wrapping_add(1);
        if self.next_cookie == 0 {
            self.next_cookie = 1;
        }
        cookie
    }
}

fn truncate_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_owned()
}

/// Identifies which of the 4 ordered idle timer stages fired.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IdleNotificationKind {
    /// Stage 1: backlight dimming / screensaver idle threshold.
    #[serde(alias = "screensaver")]
    Dim,
    /// Stage 2: display power-off (DPMS) idle threshold.
    Dpms,
    /// Stage 3: session lock idle threshold.
    Lock,
    /// Stage 4: automatic system suspend idle threshold.
    Suspend,
}

impl IdleNotificationKind {
    /// All 4 ordered idle stages.
    pub const ALL: [Self; 4] = [Self::Dim, Self::Dpms, Self::Lock, Self::Suspend];

    /// Legacy screensaver constructor alias mapping to [`Self::Dim`].
    #[must_use]
    pub const fn screensaver() -> Self {
        Self::Dim
    }

    /// Returns the canonical lowercase stage identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dim => "dim",
            Self::Dpms => "dpms",
            Self::Lock => "lock",
            Self::Suspend => "suspend",
        }
    }
}

/// Side-effect emitted by [`IdleStateMachine`] transitions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdleAction {
    /// Dim the display backlight to `target_percent` (`1..=100`).
    DimBacklight {
        /// Target brightness percentage (`1..=100`).
        target_percent: u32,
    },
    /// Restore display backlight brightness after dimming ends.
    RestoreBacklight,
    /// Power display outputs off via compositor DPMS.
    DpmsOff,
    /// Power display outputs back on via compositor DPMS.
    DpmsOn,
    /// Lock the active session.
    Lock,
    /// Suspend the system via `org.freedesktop.login1.Manager.Suspend(true)`.
    Suspend,
}

/// Pure, deterministic 4-stage state machine for idle dim/DPMS/lock/suspend transitions and
/// inhibit suppression.
#[derive(Clone, Debug)]
pub struct IdleStateMachine {
    config: IdleMonitorConfig,
    stay_awake: bool,
    stay_awake_state_loaded: bool,
    stay_awake_state_path: String,
    active_inhibitors: u32,
    app_inhibitors: Vec<AppInhibitor>,
    on_battery: bool,
    dimmed: bool,
    dpms_off: bool,
    locked: bool,
    suspend_triggered: bool,
    dim_idle: bool,
    dpms_idle: bool,
    lock_idle: bool,
    suspend_idle: bool,
    last_event: String,
    last_event_at: String,
}

impl IdleStateMachine {
    /// Creates a new state machine initialized with `config`.
    #[must_use]
    pub fn new(config: IdleMonitorConfig) -> Self {
        Self::with_stay_awake_path(config, default_stay_awake_path())
    }

    /// Creates a new state machine recording an explicit `stay_awake_path` in status output.
    #[must_use]
    pub fn with_stay_awake_path(config: IdleMonitorConfig, stay_awake_path: PathBuf) -> Self {
        Self {
            config,
            stay_awake: false,
            stay_awake_state_loaded: true,
            stay_awake_state_path: stay_awake_path.to_string_lossy().into_owned(),
            active_inhibitors: 0,
            app_inhibitors: Vec::new(),
            on_battery: false,
            dimmed: false,
            dpms_off: false,
            locked: false,
            suspend_triggered: false,
            dim_idle: false,
            dpms_idle: false,
            lock_idle: false,
            suspend_idle: false,
            last_event: "service-ready".to_owned(),
            last_event_at: Utc::now().to_rfc3339(),
        }
    }

    /// Returns the active [`IdleMonitorConfig`].
    #[must_use]
    pub const fn config(&self) -> IdleMonitorConfig {
        self.config
    }

    /// Returns `true` when locked.
    #[must_use]
    pub const fn is_locked(&self) -> bool {
        self.locked
    }

    /// Returns `true` when backlight dimming is active.
    #[must_use]
    pub const fn is_dimmed(&self) -> bool {
        self.dimmed
    }

    /// Returns `true` when displays are powered off via DPMS.
    #[must_use]
    pub const fn is_dpms_off(&self) -> bool {
        self.dpms_off
    }

    /// Returns `true` when the system is currently running on battery power.
    #[must_use]
    pub const fn is_on_battery(&self) -> bool {
        self.on_battery
    }

    /// Returns `true` when dimming, DPMS-off, or the lock screen is active.
    #[must_use]
    pub const fn is_screensaver_or_lock_active(&self) -> bool {
        self.dimmed || self.dpms_off || self.locked
    }

    /// Returns `true` when idle actions must be suppressed (`stay_awake` OR active inhibitors OR
    /// `!config.enabled`).
    #[must_use]
    pub fn is_inhibited(&self) -> bool {
        self.stay_awake
            || self.active_inhibitors > 0
            || !self.app_inhibitors.is_empty()
            || !self.config.enabled
    }

    /// Builds the current [`IdleMonitorStatus`] snapshot.
    #[must_use]
    pub fn status(&self) -> IdleMonitorStatus {
        self.status_with_overrides(
            self.stay_awake,
            self.active_inhibitors,
            IdleProcessesStatus::default(),
        )
    }

    /// Builds [`IdleMonitorStatus`] using explicit effective `stay_awake`/`active_inhibitors` and
    /// live process flags without mutating state.
    #[must_use]
    pub fn status_with_overrides(
        &self,
        stay_awake: bool,
        active_inhibitors: u32,
        processes: IdleProcessesStatus,
    ) -> IdleMonitorStatus {
        let app_inhibited = !self.app_inhibitors.is_empty() || active_inhibitors > 0;
        let enabled =
            self.stay_awake_state_loaded && self.config.enabled && !stay_awake && !app_inhibited;
        let first_idle = self.config.first_idle_timeout();
        let screensaver_delay =
            IdleMonitorConfig::delay_after_first_idle(self.config.screensaver_secs, first_idle);
        let lock_delay =
            IdleMonitorConfig::delay_after_first_idle(self.config.lock_secs, first_idle);
        let idle = self.dim_idle || self.dpms_idle || self.lock_idle || self.suspend_idle;
        let in_idle_cycle = idle || self.dimmed || self.dpms_off || self.locked;

        IdleMonitorStatus {
            enabled,
            stay_awake,
            stay_awake_state_loaded: self.stay_awake_state_loaded,
            stay_awake_state_path: self.stay_awake_state_path.clone(),
            app_inhibitors: self.app_inhibitors.clone(),
            idle,
            in_idle_cycle,
            screensaver_started: self.dimmed,
            dimmed: self.dimmed,
            dpms_off: self.dpms_off,
            locked: self.locked,
            screensaver: self.config.screensaver_secs,
            dpms_secs: self.config.dpms_secs,
            lock: self.config.lock_secs,
            suspend_secs: self.config.suspend_secs,
            dim_percent: self.config.dim_percent,
            suspend_on_battery_only: self.config.suspend_on_battery_only,
            on_battery: self.on_battery,
            screensaver_delay,
            lock_delay,
            timers: IdleTimersStatus {
                idle_monitor_rearm: false,
                screensaver: enabled && self.config.screensaver_secs > 0 && !self.dimmed,
                dpms: enabled && self.config.dpms_secs > 0 && !self.dpms_off,
                lock: enabled && self.config.lock_secs > 0 && !self.locked,
                suspend: enabled
                    && self.config.suspend_secs > 0
                    && !self.suspend_triggered
                    && (!self.config.suspend_on_battery_only || self.on_battery),
                screensaver_launch_grace: false,
            },
            processes,
            last_event: self.last_event.clone(),
            last_event_at: self.last_event_at.clone(),
        }
    }

    fn record_event(&mut self, event: impl Into<String>) {
        self.last_event = event.into();
        self.last_event_at = Utc::now().to_rfc3339();
    }

    fn wake_display_actions(&mut self) -> Vec<IdleAction> {
        let mut actions = Vec::new();
        if self.dpms_off {
            self.dpms_off = false;
            actions.push(IdleAction::DpmsOn);
        }
        if self.dimmed {
            self.dimmed = false;
            actions.push(IdleAction::RestoreBacklight);
        }
        actions
    }

    /// Updates the configuration, returning any immediate wake actions (e.g. waking DPMS or
    /// restoring dimmed backlight when disabled) and whether any timer deadlines changed.
    pub fn set_config(&mut self, next: IdleMonitorConfig) -> (Vec<IdleAction>, bool) {
        let timers_changed = self.config.enabled != next.enabled
            || self.config.screensaver_secs != next.screensaver_secs
            || self.config.dpms_secs != next.dpms_secs
            || self.config.lock_secs != next.lock_secs
            || self.config.suspend_secs != next.suspend_secs;
        let policy_changed = self.config.dim_percent != next.dim_percent
            || self.config.suspend_on_battery_only != next.suspend_on_battery_only;
        self.config = next;

        let mut actions = Vec::new();
        if (self.is_inhibited() || self.config.dpms_secs == 0) && self.dpms_off {
            self.dpms_off = false;
            actions.push(IdleAction::DpmsOn);
        }
        if (self.is_inhibited() || self.config.screensaver_secs == 0) && self.dimmed {
            self.dimmed = false;
            actions.push(IdleAction::RestoreBacklight);
        }

        if timers_changed {
            self.dim_idle = false;
            self.dpms_idle = false;
            self.lock_idle = false;
            self.suspend_idle = false;
            self.suspend_triggered = false;
            self.record_event(format!(
                "idle-config: enabled={} dim={} dpms={} lock={} suspend={}",
                next.enabled,
                next.screensaver_secs,
                next.dpms_secs,
                next.lock_secs,
                next.suspend_secs
            ));
        } else if policy_changed {
            self.record_event(format!(
                "idle-policy: dim_percent={} suspend_on_battery_only={}",
                next.dim_percent, next.suspend_on_battery_only
            ));
        }

        (actions, timers_changed)
    }

    /// Returns `true` when the suspend idle stage has already fired `idled` in the current cycle.
    #[must_use]
    pub const fn is_suspend_idle(&self) -> bool {
        self.suspend_idle
    }

    fn clear_idle_flags(&mut self) {
        self.dim_idle = false;
        self.dpms_idle = false;
        self.lock_idle = false;
        self.suspend_idle = false;
        self.suspend_triggered = false;
    }

    /// Updates `stay_awake` and `active_inhibitors` from [`IdleSnapshot`]. Returns
    /// `(actions, changed)`.
    pub fn set_inhibit_state(
        &mut self,
        stay_awake: bool,
        active_inhibitors: u32,
    ) -> (Vec<IdleAction>, bool) {
        let was_inhibited = self.is_inhibited();
        let changed = self.stay_awake != stay_awake || self.active_inhibitors != active_inhibitors;
        self.stay_awake = stay_awake;
        self.active_inhibitors = active_inhibitors;
        if changed {
            self.record_event(format!(
                "stay-awake: {}",
                if stay_awake { "enabled" } else { "disabled" }
            ));
        }
        let actions = if self.is_inhibited() {
            self.wake_display_actions()
        } else {
            if was_inhibited {
                self.clear_idle_flags();
            }
            Vec::new()
        };
        let any = changed || !actions.is_empty();
        (actions, any)
    }

    /// Updates the list of active D-Bus `org.freedesktop.ScreenSaver` app inhibitors. Returns
    /// `(actions, changed)`.
    pub fn set_app_inhibitors(&mut self, inhibitors: Vec<AppInhibitor>) -> (Vec<IdleAction>, bool) {
        let changed = self.app_inhibitors != inhibitors;
        if !changed {
            return (Vec::new(), false);
        }
        let was_inhibited = self.is_inhibited();
        let apps = if inhibitors.is_empty() {
            "none".to_owned()
        } else {
            inhibitors
                .iter()
                .map(|i| i.app.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        };
        self.app_inhibitors = inhibitors;
        self.record_event(format!("app-inhibitors: {apps}"));
        let actions = if self.is_inhibited() {
            self.wake_display_actions()
        } else {
            if was_inhibited {
                self.clear_idle_flags();
            }
            Vec::new()
        };
        (actions, true)
    }

    /// Updates live AC vs battery state (controlling `suspend_on_battery_only`). Returns `true`
    /// when power source changed.
    pub fn set_on_battery(&mut self, on_battery: bool) -> bool {
        if self.on_battery == on_battery {
            return false;
        }
        self.on_battery = on_battery;
        if on_battery && self.config.suspend_on_battery_only && self.suspend_idle {
            self.suspend_idle = false;
            self.suspend_triggered = false;
        }
        self.record_event(if on_battery {
            "power: battery"
        } else {
            "power: ac"
        });
        true
    }

    /// Updates external lock state (e.g. cleared when the lock screen unlocks). Returns whether
    /// state changed.
    pub fn set_locked(&mut self, locked: bool) -> bool {
        let changed = self.locked != locked;
        self.locked = locked;
        if !locked {
            self.lock_idle = false;
        }
        if changed {
            self.record_event(if locked { "locked" } else { "unlocked" });
        }
        changed
    }

    /// Updates external compositor DPMS power state (`dpms_off == true` when all displays are off).
    /// Returns whether state changed.
    pub fn set_dpms_off(&mut self, dpms_off: bool) -> bool {
        if self.dpms_off == dpms_off {
            return false;
        }
        self.dpms_off = dpms_off;
        if !dpms_off {
            self.dpms_idle = false;
        }
        self.record_event(if dpms_off {
            "dpms-off-external"
        } else {
            "dpms-on-external"
        });
        true
    }

    /// Handles an explicit `org.freedesktop.ScreenSaver.SimulateUserActivity()` wake request,
    /// resetting idle cycle flags and waking DPMS/dimming if active (without unlocking a locked
    /// session).
    pub fn simulate_user_activity(&mut self) -> Vec<IdleAction> {
        self.dim_idle = false;
        self.dpms_idle = false;
        self.lock_idle = false;
        self.suspend_idle = false;
        self.suspend_triggered = false;
        let actions = self.wake_display_actions();
        if !actions.is_empty() {
            self.record_event("simulate-user-activity");
        }
        actions
    }

    /// Handles an idle/resume timer transition for `kind`.
    ///
    /// When multiple stages share the exact same non-zero timeout (for example
    /// `dpms_secs == lock_secs == 300`), tied stages execute in deterministic safety order:
    /// `Dim` -> `Lock` -> `DpmsOff` -> `Suspend`.
    pub fn handle_notification(
        &mut self,
        kind: IdleNotificationKind,
        idled: bool,
    ) -> Vec<IdleAction> {
        if !idled {
            match kind {
                IdleNotificationKind::Dim => self.dim_idle = false,
                IdleNotificationKind::Dpms => self.dpms_idle = false,
                IdleNotificationKind::Lock => self.lock_idle = false,
                IdleNotificationKind::Suspend => self.suspend_idle = false,
            }
            self.suspend_triggered = false;
            let actions = self.wake_display_actions();
            if !actions.is_empty() {
                self.record_event("user-resumed");
            }
            return actions;
        }

        match kind {
            IdleNotificationKind::Dim => self.dim_idle = true,
            IdleNotificationKind::Dpms => self.dpms_idle = true,
            IdleNotificationKind::Lock => self.lock_idle = true,
            IdleNotificationKind::Suspend => self.suspend_idle = true,
        }

        if self.is_inhibited() {
            return Vec::new();
        }

        let threshold = self.config.timeout_secs(kind);
        if threshold == 0 {
            return Vec::new();
        }

        // Evaluate all stages matching this exact deadline in deterministic priority order:
        // Dim -> Lock -> DpmsOff -> Suspend (so `lock == dpms` always emits `Lock` before
        // `DpmsOff`, and subsequent notifications for the same deadline are idempotent no-ops).
        let mut actions = Vec::new();

        if self.config.screensaver_secs == threshold && !self.dimmed {
            self.dimmed = true;
            self.dim_idle = true;
            let target_percent = self
                .config
                .dim_percent
                .clamp(MIN_IDLE_DIM_PERCENT, MAX_IDLE_DIM_PERCENT);
            self.record_event("dim-start");
            actions.push(IdleAction::DimBacklight { target_percent });
        }

        if self.config.lock_secs == threshold && !self.locked {
            self.locked = true;
            self.lock_idle = true;
            self.record_event("lock-system");
            actions.push(IdleAction::Lock);
        }

        if self.config.dpms_secs == threshold && !self.dpms_off {
            self.dpms_off = true;
            self.dpms_idle = true;
            self.record_event("dpms-off");
            actions.push(IdleAction::DpmsOff);
        }

        if self.config.suspend_secs == threshold && !self.suspend_triggered {
            self.suspend_idle = true;
            if !self.config.suspend_on_battery_only || self.on_battery {
                self.suspend_triggered = true;
                self.record_event("suspend-system");
                actions.push(IdleAction::Suspend);
            } else {
                self.record_event("suspend-suppressed-ac");
            }
        }

        actions
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;

    #[test]
    fn idle_state_machine_transitions_and_inhibit_suppression() {
        let mut sm = IdleStateMachine::with_stay_awake_path(
            IdleMonitorConfig {
                enabled: true,
                screensaver_secs: 120,
                dim_percent: 20,
                dpms_secs: 0,
                lock_secs: 300,
                suspend_secs: 0,
                suspend_on_battery_only: true,
            },
            PathBuf::from("/tmp/stay-awake-test"),
        );

        assert!(!sm.is_inhibited());
        assert_eq!(sm.config().first_idle_timeout(), 120);
        assert_eq!(IdleMonitorConfig::delay_after_first_idle(300, 120), 180);

        // Idle fires dim/screensaver, resume restores backlight.
        assert_eq!(
            sm.handle_notification(IdleNotificationKind::screensaver(), true),
            vec![IdleAction::DimBacklight { target_percent: 20 }]
        );
        assert!(sm.is_screensaver_or_lock_active());
        assert!(sm.status().dimmed);
        assert!(sm.status().screensaver_started);
        assert_eq!(
            sm.handle_notification(IdleNotificationKind::Dim, false),
            vec![IdleAction::RestoreBacklight]
        );
        assert!(!sm.is_screensaver_or_lock_active());

        // App inhibitor suppresses idle transitions and restores active dimming.
        assert_eq!(
            sm.handle_notification(IdleNotificationKind::Dim, true),
            vec![IdleAction::DimBacklight { target_percent: 20 }]
        );
        let (act, changed) = sm.set_app_inhibitors(vec![AppInhibitor {
            app: "mpv".to_owned(),
            reason: "Playing video".to_owned(),
        }]);
        assert!(changed);
        assert_eq!(act, vec![IdleAction::RestoreBacklight]);
        assert!(sm.is_inhibited());
        assert_eq!(
            sm.handle_notification(IdleNotificationKind::Lock, true),
            Vec::<IdleAction>::new()
        );

        // Clearing inhibitor re-enables lock transition.
        let (act2, changed2) = sm.set_app_inhibitors(Vec::new());
        assert!(changed2);
        assert!(act2.is_empty());
        assert!(!sm.is_inhibited());
        assert_eq!(
            sm.handle_notification(IdleNotificationKind::Lock, true),
            vec![IdleAction::Lock]
        );
        assert!(sm.is_locked());
        assert!(sm.set_locked(false));
        assert!(!sm.is_locked());
    }

    #[test]
    fn four_stage_idle_pipeline_and_battery_only_suspend() {
        let cfg = IdleMonitorConfig::from_idle_config(&IdleConfig {
            screensaver_secs: 150,
            dim_percent: 25,
            dpms_secs: 240,
            lock_secs: 300,
            suspend_secs: 600,
            suspend_on_battery_only: true,
        });
        let mut sm = IdleStateMachine::new(cfg);

        // Stage 1: Dim
        assert_eq!(
            sm.handle_notification(IdleNotificationKind::Dim, true),
            vec![IdleAction::DimBacklight { target_percent: 25 }]
        );
        // Stage 2: DPMS off
        assert_eq!(
            sm.handle_notification(IdleNotificationKind::Dpms, true),
            vec![IdleAction::DpmsOff]
        );
        // Stage 3: Lock
        assert_eq!(
            sm.handle_notification(IdleNotificationKind::Lock, true),
            vec![IdleAction::Lock]
        );
        // Stage 4: Suspend suppressed on AC power (`on_battery == false`).
        assert_eq!(
            sm.handle_notification(IdleNotificationKind::Suspend, true),
            Vec::<IdleAction>::new()
        );
        let status = sm.status();
        assert!(status.dimmed);
        assert!(status.dpms_off);
        assert!(status.locked);
        assert_eq!(status.dpms_secs, 240);
        assert_eq!(status.suspend_secs, 600);
        assert_eq!(status.last_event, "suspend-suppressed-ac");

        // Resuming wakes DPMS and restores backlight, keeping the session locked until unlocked.
        assert_eq!(
            sm.handle_notification(IdleNotificationKind::Dim, false),
            vec![IdleAction::DpmsOn, IdleAction::RestoreBacklight]
        );
        assert!(sm.is_locked());
        assert!(!sm.is_dpms_off());
        assert!(!sm.is_dimmed());

        // Switching to battery allows stage 4 suspend to fire.
        assert!(sm.set_on_battery(true));
        assert_eq!(
            sm.handle_notification(IdleNotificationKind::Suspend, true),
            vec![IdleAction::Suspend]
        );
        // Duplicate suspend in the same idle cycle is suppressed until resume.
        assert_eq!(
            sm.handle_notification(IdleNotificationKind::Suspend, true),
            Vec::<IdleAction>::new()
        );
        assert_eq!(
            sm.handle_notification(IdleNotificationKind::Suspend, false),
            Vec::<IdleAction>::new()
        );
        assert_eq!(
            sm.handle_notification(IdleNotificationKind::Suspend, true),
            vec![IdleAction::Suspend]
        );
    }

    #[test]
    fn equal_dpms_and_lock_timeouts_emit_lock_before_dpms_off() {
        let cfg = IdleMonitorConfig::from_idle_config(&IdleConfig {
            screensaver_secs: 150,
            dim_percent: 20,
            dpms_secs: 300,
            lock_secs: 300,
            suspend_secs: 0,
            suspend_on_battery_only: true,
        });

        // Even if DPMS notification arrives first, Lock is emitted before DpmsOff.
        let mut sm1 = IdleStateMachine::new(cfg);
        assert_eq!(
            sm1.handle_notification(IdleNotificationKind::Dpms, true),
            vec![IdleAction::Lock, IdleAction::DpmsOff]
        );
        // Second tied notification is a no-op.
        assert_eq!(
            sm1.handle_notification(IdleNotificationKind::Lock, true),
            Vec::<IdleAction>::new()
        );

        // Same deterministic order if Lock notification arrives first.
        let mut sm2 = IdleStateMachine::new(cfg);
        assert_eq!(
            sm2.handle_notification(IdleNotificationKind::Lock, true),
            vec![IdleAction::Lock, IdleAction::DpmsOff]
        );
        assert_eq!(
            sm2.handle_notification(IdleNotificationKind::Dpms, true),
            Vec::<IdleAction>::new()
        );
    }

    #[test]
    fn simulate_user_activity_wakes_dpms_and_dim_without_unlocking() {
        let mut sm = IdleStateMachine::new(IdleMonitorConfig {
            enabled: true,
            screensaver_secs: 60,
            dim_percent: 15,
            dpms_secs: 120,
            lock_secs: 120,
            suspend_secs: 0,
            suspend_on_battery_only: true,
        });
        assert_eq!(
            sm.handle_notification(IdleNotificationKind::Dim, true),
            vec![IdleAction::DimBacklight { target_percent: 15 }]
        );
        assert_eq!(
            sm.handle_notification(IdleNotificationKind::Dpms, true),
            vec![IdleAction::Lock, IdleAction::DpmsOff]
        );

        assert_eq!(
            sm.simulate_user_activity(),
            vec![IdleAction::DpmsOn, IdleAction::RestoreBacklight]
        );
        assert!(!sm.is_dpms_off());
        assert!(!sm.is_dimmed());
        assert!(sm.is_locked());
    }

    #[test]
    fn screensaver_registry_enforces_owner_isolation_and_cap() {
        let mut reg = ScreenSaverInhibitRegistry::new(0);
        let c1 = reg.inhibit(":1.10", "firefox", "video").expect("c1");
        let c2 = reg.inhibit(":1.10", "firefox", "audio").expect("c2");
        let c3 = reg.inhibit(":1.20", "mpv", "playback").expect("c3");
        assert!(c1 > 0 && c2 > c1 && c3 > c2);
        assert_eq!(reg.len(), 3);

        // Wrong owner cannot uninhibit another client's cookie.
        assert!(!reg.uninhibit(":1.20", c1));
        assert!(reg.uninhibit(":1.10", c1));
        assert_eq!(reg.len(), 2);

        // Disconnecting owner removes remaining cookies for that owner only.
        assert!(reg.remove_owner(":1.10"));
        assert_eq!(reg.len(), 1);
        assert_eq!(reg.list()[0].app, "mpv");
    }

    #[test]
    fn screensaver_dbus_interface_updates_idle_service_and_cleans_up_crashed_owners() {
        let svc = IdleService::offline();
        svc.set_local_screensaver_owned(true);
        let activity_hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&activity_hits);
        svc.subscribe_user_activity(move || {
            hits_clone.fetch_add(1, Ordering::Relaxed);
        });

        let iface = svc.screensaver_interface();
        assert!(!iface.is_active());

        let c_mpv = iface
            .inhibit_for_owner(":1.42", "mpv", "Playing movie")
            .expect("mpv inhibit");
        let c_ff = iface
            .inhibit_for_owner(":1.99", "firefox", "WebRTC call")
            .expect("firefox inhibit");

        let snap = svc.snapshot();
        assert_eq!(snap.active_inhibitors, 2);
        assert_eq!(snap.app_inhibitors.len(), 2);
        assert!(snap.is_inhibited());

        // Owner isolation: `:1.99` cannot release `:1.42`'s cookie.
        assert!(!iface.uninhibit_for_owner(":1.99", c_mpv));
        assert_eq!(svc.snapshot().active_inhibitors, 2);

        // Simulated crash/disconnect of `:1.42` purges its cookie while keeping `:1.99`.
        assert!(svc.remove_screensaver_owner(":1.42"));
        let snap_after_crash = svc.snapshot();
        assert_eq!(snap_after_crash.active_inhibitors, 1);
        assert_eq!(snap_after_crash.app_inhibitors.len(), 1);
        assert_eq!(snap_after_crash.app_inhibitors[0].app, "firefox");

        // Releasing `:1.99`'s cookie clears all app inhibitors.
        assert!(iface.uninhibit_for_owner(":1.99", c_ff));
        assert_eq!(svc.snapshot().active_inhibitors, 0);
        assert!(svc.snapshot().app_inhibitors.is_empty());

        // GetActive reflects monitor/lock status and SimulateUserActivity invokes callback.
        svc.update_lock_state(true, true);
        assert!(iface.is_active());
        iface.trigger_user_activity();
        assert_eq!(activity_hits.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn idle_service_persists_stay_awake_flag_offline_and_avoids_self_deadlock() {
        let dir = tempfile::tempdir().expect("tempdir");
        let flag_path = dir.path().join("indicators/stay-awake");
        let svc = IdleService::with_flag_path(flag_path.clone());
        svc.set_local_screensaver_owned(true);
        assert!(!svc.snapshot().is_inhibited());

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");
        let on = rt.block_on(svc.set_inhibited(true)).expect("inhibit on");
        assert!(on.stay_awake);
        assert!(on.is_inhibited());
        assert_eq!(on.active_inhibitors, 0);
        assert!(flag_path.is_file());

        let off = rt.block_on(svc.toggle()).expect("toggle off");
        assert!(!off.stay_awake);
        assert!(!off.is_inhibited());
        assert!(!flag_path.exists());
    }

    #[test]
    fn name_owner_changed_disconnect_predicate_ignores_well_known_bus_names() {
        // Live app releasing an MPRIS well-known name must NOT purge its ScreenSaver cookies.
        assert_eq!(
            disconnected_unique_owner("org.mpris.MediaPlayer2.firefox", Some(":1.42"), Some(""),),
            None
        );
        assert_eq!(
            disconnected_unique_owner("org.mpris.MediaPlayer2.firefox", Some(":1.42"), None),
            None
        );
        // Unique name still owned by another non-empty owner is not a disconnect.
        assert_eq!(
            disconnected_unique_owner(":1.42", Some(":1.42"), Some(":1.42")),
            None
        );
        // Mismatched old_owner vs unique name is ignored.
        assert_eq!(
            disconnected_unique_owner(":1.42", Some(":1.99"), Some("")),
            None
        );
        // Unique bus name vanishing with empty new_owner IS a client disconnect.
        assert_eq!(
            disconnected_unique_owner(":1.42", Some(":1.42"), Some("")),
            Some(":1.42")
        );
        assert_eq!(
            disconnected_unique_owner(":1.42", Some(":1.42"), None),
            Some(":1.42")
        );
    }

    #[test]
    fn screensaver_registry_per_owner_cap_prevents_starving_other_clients() {
        let mut reg = ScreenSaverInhibitRegistry::new(1);
        for i in 0..MAX_SCREENSAVER_INHIBITORS_PER_OWNER {
            let cookie = reg
                .inhibit(":1.10", "spammy-app", &format!("lease-{i}"))
                .expect("within per-owner cap");
            assert!(cookie > 0);
        }
        // 33rd cookie from the same owner must fail.
        assert!(reg.inhibit(":1.10", "spammy-app", "overflow").is_err());

        // A second distinct owner can still allocate cookies without starvation.
        let other_cookie = reg
            .inhibit(":1.20", "mpv", "Playing film")
            .expect("second owner must not be starved");
        assert!(other_cookie > 0);
        assert_eq!(reg.len(), MAX_SCREENSAVER_INHIBITORS_PER_OWNER + 1);
    }

    #[test]
    fn state_machine_clears_idle_flags_on_inhibit_end_and_ac_to_battery_transition() {
        let mut sm = IdleStateMachine::new(IdleMonitorConfig {
            enabled: true,
            screensaver_secs: 60,
            dim_percent: 20,
            dpms_secs: 120,
            lock_secs: 180,
            suspend_secs: 300,
            suspend_on_battery_only: true,
        });

        // While inhibited, incoming idle notifications mark idle flags without emitting actions.
        let _ = sm.set_inhibit_state(true, 0);
        assert!(
            sm.handle_notification(IdleNotificationKind::Dim, true)
                .is_empty()
        );
        assert!(
            sm.handle_notification(IdleNotificationKind::Dpms, true)
                .is_empty()
        );
        assert!(sm.status().idle);

        // Exiting inhibited state clears stale idle flags so re-armed timers start fresh.
        let _ = sm.set_inhibit_state(false, 0);
        assert!(!sm.status().idle);

        // Same for app inhibitors ending.
        let _ = sm.set_app_inhibitors(vec![AppInhibitor {
            app: "mpv".to_owned(),
            reason: "video".to_owned(),
        }]);
        assert!(
            sm.handle_notification(IdleNotificationKind::Lock, true)
                .is_empty()
        );
        assert!(sm.status().idle);
        let _ = sm.set_app_inhibitors(Vec::new());
        assert!(!sm.status().idle);

        // AC -> battery while `suspend_idle` is set clears `suspend_idle`.
        assert!(
            sm.handle_notification(IdleNotificationKind::Suspend, true)
                .is_empty()
        );
        assert!(sm.is_suspend_idle());
        assert!(sm.set_on_battery(true));
        assert!(!sm.is_suspend_idle());
    }

    #[test]
    fn monitor_status_reflects_one_to_two_app_inhibitor_transition() {
        let svc = IdleService::offline();
        svc.set_local_screensaver_owned(true);
        let iface = svc.screensaver_interface();

        let _c1 = iface
            .inhibit_for_owner(":1.10", "mpv", "Video 1")
            .expect("c1");
        assert_eq!(svc.monitor_status().app_inhibitors.len(), 1);

        let _c2 = iface
            .inhibit_for_owner(":1.20", "firefox", "Call")
            .expect("c2");
        assert_eq!(svc.monitor_status().app_inhibitors.len(), 2);
    }
}
