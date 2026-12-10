//! Idle inhibition, screen-dim/screensaver/lock state machine, and `org.freedesktop.ScreenSaver`
//! D-Bus service for `kylver-shell`.
//!
//! Coordinates:
//! - Persistent stay-awake flag under `~/.local/state/kylver/indicators/stay-awake` paired with
//!   `org.freedesktop.ScreenSaver` `Inhibit` / `UnInhibit` ([`IdleService`]).
//! - Pure deterministic idle transition state machine ([`IdleStateMachine`]) handling screensaver,
//!   dim, and lock timeouts alongside app inhibitor leases ([`ScreenSaverInhibitRegistry`]).

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex as AsyncMutex;
use zbus::{Connection, Proxy};

use crate::ServiceError;
use crate::config::{kylver_state_dir, write_file_atomic};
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
const MAX_INHIBITOR_TEXT_BYTES: usize = 4096;

/// Reactive idle inhibition state exposed through [`crate::ShellSnapshot`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdleSnapshot {
    /// Whether the persistent Kylver `stay-awake` indicator flag is enabled.
    pub stay_awake: bool,
    /// Number of active session D-Bus `ScreenSaver` inhibit cookies held by this host.
    pub active_inhibitors: u32,
}

impl IdleSnapshot {
    /// Returns `true` when idle/screensaver is inhibited via either the flag or an active cookie.
    #[must_use]
    pub const fn is_inhibited(&self) -> bool {
        self.stay_awake || self.active_inhibitors > 0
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

struct IdleServiceInner {
    flag_path: Option<PathBuf>,
    snapshot: RwLock<IdleSnapshot>,
    connection: Mutex<Option<Connection>>,
    cookies: AsyncMutex<Vec<u32>>,
    watcher: Mutex<Option<WatchGuard>>,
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
        Self {
            inner: Arc::new(IdleServiceInner {
                flag_path: Some(flag_path),
                snapshot: RwLock::new(IdleSnapshot {
                    stay_awake,
                    active_inhibitors: 0,
                }),
                connection: Mutex::new(None),
                cookies: AsyncMutex::new(Vec::new()),
                watcher: Mutex::new(None),
            }),
        }
    }

    /// Creates an isolated in-memory offline [`IdleService`] that never reads or writes host
    /// indicator files or D-Bus.
    #[must_use]
    pub fn offline() -> Self {
        Self {
            inner: Arc::new(IdleServiceInner {
                flag_path: None,
                snapshot: RwLock::new(IdleSnapshot::default()),
                connection: Mutex::new(None),
                cookies: AsyncMutex::new(Vec::new()),
                watcher: Mutex::new(None),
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
            Some(guard.clone())
        } else {
            None
        }
    }

    /// Enables or disables idle inhibition, syncing the `stay-awake` flag file (when configured)
    /// and calling `org.freedesktop.ScreenSaver.Inhibit` / `UnInhibit` when connected to D-Bus.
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

        let active_inhibitors =
            u32::try_from(self.inner.cookies.lock().await.len()).unwrap_or(u32::MAX);
        let next = IdleSnapshot {
            stay_awake: enabled,
            active_inhibitors,
        };
        *self
            .inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = next.clone();
        Ok(next)
    }

    /// Toggles idle inhibition on or off.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if updating the flag file fails.
    pub async fn toggle(&self) -> Result<IdleSnapshot, ServiceError> {
        let currently = self.snapshot().is_inhibited();
        self.set_inhibited(!currently).await
    }

    /// Starts the session D-Bus connection and `inotify` watcher for the `stay-awake` flag file.
    pub fn start(
        &self,
        rt: &tokio::runtime::Handle,
        running: Arc<AtomicBool>,
        connect_dbus: bool,
        on_change: impl Fn(IdleSnapshot) + Send + Sync + 'static,
    ) -> tokio::task::JoinHandle<()> {
        let service = self.clone();
        let on_change = Arc::new(on_change);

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
                            let count = u32::try_from(svc_sync.inner.cookies.lock().await.len())
                                .unwrap_or(u32::MAX);
                            let updated = {
                                let mut guard = svc_sync
                                    .inner
                                    .snapshot
                                    .write()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                guard.active_inhibitors = count;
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
            *service
                .inner
                .connection
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(conn);
            if service.snapshot().stay_awake {
                service.sync_dbus_inhibit(true).await;
                let count =
                    u32::try_from(service.inner.cookies.lock().await.len()).unwrap_or(u32::MAX);
                let updated = {
                    let mut guard = service
                        .inner
                        .snapshot
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard.active_inhibitors = count;
                    guard.clone()
                };
                on_change(updated);
            }
        })
    }

    /// Stops the filesystem watcher and releases any cached session D-Bus connection.
    pub fn stop(&self) {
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

const fn default_lock_secs() -> u64 {
    DEFAULT_LOCK_SECS
}

/// Configuration for the idle screensaver/dim/lock state machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdleMonitorConfig {
    /// Master enable switch for idle actions.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Timeout in seconds before dimming/screensaver activates (`0` disables).
    #[serde(default = "default_screensaver_secs", alias = "screensaver")]
    pub screensaver_secs: u64,
    /// Timeout in seconds before session lock activates (`0` disables).
    #[serde(default = "default_lock_secs", alias = "lock")]
    pub lock_secs: u64,
}

impl Default for IdleMonitorConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            screensaver_secs: DEFAULT_SCREENSAVER_SECS,
            lock_secs: DEFAULT_LOCK_SECS,
        }
    }
}

impl IdleMonitorConfig {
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

    /// Returns the shortest non-zero timeout across screensaver and lock timers.
    #[must_use]
    pub const fn first_idle_timeout(&self) -> u64 {
        match (self.screensaver_secs, self.lock_secs) {
            (0, 0) => 0,
            (s, 0) => s,
            (0, l) => l,
            (s, l) => {
                if s < l {
                    s
                } else {
                    l
                }
            }
        }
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
    /// Whether the lock timer is armed.
    pub lock: bool,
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
    /// Whether the state machine is in an active idle/screensaver/lock cycle.
    pub in_idle_cycle: bool,
    /// Whether the screensaver/dim state is currently active.
    pub screensaver_started: bool,
    /// Configured screensaver timeout in seconds.
    pub screensaver: u64,
    /// Configured lock timeout in seconds.
    pub lock: u64,
    /// Delay after first idle for screensaver in seconds.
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
    /// Returns [`ServiceError::InvalidArgs`] when the 256-inhibitor cap is reached.
    pub fn inhibit(
        &mut self,
        owner: impl Into<String>,
        app: &str,
        reason: &str,
    ) -> Result<u32, ServiceError> {
        if self.entries.len() >= MAX_SCREENSAVER_INHIBITORS {
            return Err(ServiceError::InvalidArgs(
                "too many outstanding ScreenSaver inhibits".to_owned(),
            ));
        }
        let cookie = self.allocate_cookie();
        self.entries.insert(
            cookie,
            StoredInhibitor {
                app: truncate_utf8(app, MAX_INHIBITOR_TEXT_BYTES),
                reason: truncate_utf8(reason, MAX_INHIBITOR_TEXT_BYTES),
                owner: owner.into(),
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

/// Identifies which idle timer fired.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdleNotificationKind {
    /// Dim / screensaver idle threshold.
    Screensaver,
    /// Session lock idle threshold.
    Lock,
}

/// Side-effect emitted by [`IdleStateMachine`] transitions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdleAction {
    /// Activate screen dim / screensaver.
    StartScreensaver,
    /// Dismiss active screensaver and restore brightness.
    StopScreensaver,
    /// Lock the active session.
    Lock,
}

/// Pure, deterministic state machine for idle screensaver/lock transitions and inhibit suppression.
#[derive(Clone, Debug)]
pub struct IdleStateMachine {
    config: IdleMonitorConfig,
    stay_awake: bool,
    stay_awake_state_loaded: bool,
    stay_awake_state_path: String,
    active_inhibitors: u32,
    app_inhibitors: Vec<AppInhibitor>,
    screensaver_active: bool,
    locked: bool,
    screensaver_idle: bool,
    lock_idle: bool,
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
            screensaver_active: false,
            locked: false,
            screensaver_idle: false,
            lock_idle: false,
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

    /// Returns `true` when the screensaver or lock screen is active.
    #[must_use]
    pub const fn is_screensaver_or_lock_active(&self) -> bool {
        self.screensaver_active || self.locked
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
        let idle = self.screensaver_idle || self.lock_idle;
        let in_idle_cycle = idle || self.screensaver_active || self.locked;

        IdleMonitorStatus {
            enabled,
            stay_awake,
            stay_awake_state_loaded: self.stay_awake_state_loaded,
            stay_awake_state_path: self.stay_awake_state_path.clone(),
            app_inhibitors: self.app_inhibitors.clone(),
            idle,
            in_idle_cycle,
            screensaver_started: self.screensaver_active,
            screensaver: self.config.screensaver_secs,
            lock: self.config.lock_secs,
            screensaver_delay,
            lock_delay,
            timers: IdleTimersStatus {
                idle_monitor_rearm: false,
                screensaver: enabled
                    && self.config.screensaver_secs > 0
                    && !self.screensaver_active
                    && !self.locked,
                lock: enabled && self.config.lock_secs > 0 && !self.locked,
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

    /// Updates the configuration, returning any immediate action (e.g. stopping an active
    /// screensaver if disabled) and whether timer deadlines changed.
    pub fn set_config(&mut self, next: IdleMonitorConfig) -> (Option<IdleAction>, bool) {
        let timers_changed = self.config.enabled != next.enabled
            || self.config.screensaver_secs != next.screensaver_secs
            || self.config.lock_secs != next.lock_secs;
        self.config = next;
        let action = if (self.is_inhibited() || self.config.screensaver_secs == 0)
            && self.screensaver_active
        {
            self.screensaver_active = false;
            Some(IdleAction::StopScreensaver)
        } else {
            None
        };
        if timers_changed {
            self.screensaver_idle = false;
            self.lock_idle = false;
            self.record_event(format!(
                "idle-config: enabled={} screensaver={} lock={}",
                next.enabled, next.screensaver_secs, next.lock_secs
            ));
        }
        (action, timers_changed)
    }

    /// Updates `stay_awake` and `active_inhibitors` from [`IdleSnapshot`]. Returns
    /// `(action, changed)`.
    pub fn set_inhibit_state(
        &mut self,
        stay_awake: bool,
        active_inhibitors: u32,
    ) -> (Option<IdleAction>, bool) {
        let changed = self.stay_awake != stay_awake || self.active_inhibitors != active_inhibitors;
        self.stay_awake = stay_awake;
        self.active_inhibitors = active_inhibitors;
        if changed {
            self.record_event(format!(
                "stay-awake: {}",
                if stay_awake { "enabled" } else { "disabled" }
            ));
        }
        let action = if self.is_inhibited() && self.screensaver_active {
            self.screensaver_active = false;
            Some(IdleAction::StopScreensaver)
        } else {
            None
        };
        (action, changed || action.is_some())
    }

    /// Updates the list of active D-Bus `org.freedesktop.ScreenSaver` app inhibitors. Returns
    /// `(action, changed)`.
    pub fn set_app_inhibitors(
        &mut self,
        inhibitors: Vec<AppInhibitor>,
    ) -> (Option<IdleAction>, bool) {
        let changed = self.app_inhibitors != inhibitors;
        if !changed {
            return (None, false);
        }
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
        let action = if self.is_inhibited() && self.screensaver_active {
            self.screensaver_active = false;
            Some(IdleAction::StopScreensaver)
        } else {
            None
        };
        (action, true)
    }

    /// Updates external lock state (e.g. cleared when the lock screen unlocks). Returns whether
    /// state changed.
    pub fn set_locked(&mut self, locked: bool) -> bool {
        let changed = self.locked != locked || (locked && self.screensaver_active);
        self.locked = locked;
        if locked {
            self.screensaver_active = false;
        }
        if changed {
            self.record_event(if locked { "locked" } else { "unlocked" });
        }
        changed
    }

    /// Handles an idle/resume timer transition for `kind`.
    pub fn handle_notification(
        &mut self,
        kind: IdleNotificationKind,
        idled: bool,
    ) -> Option<IdleAction> {
        match (kind, idled) {
            (IdleNotificationKind::Screensaver, true) => {
                self.screensaver_idle = true;
                if self.is_inhibited()
                    || self.config.screensaver_secs == 0
                    || self.screensaver_active
                    || self.locked
                {
                    return None;
                }
                self.screensaver_active = true;
                self.record_event("screensaver-start");
                Some(IdleAction::StartScreensaver)
            }
            (IdleNotificationKind::Screensaver, false) => {
                self.screensaver_idle = false;
                if self.screensaver_active {
                    self.screensaver_active = false;
                    self.record_event("screensaver-stop");
                    Some(IdleAction::StopScreensaver)
                } else {
                    None
                }
            }
            (IdleNotificationKind::Lock, true) => {
                self.lock_idle = true;
                if self.is_inhibited() || self.config.lock_secs == 0 || self.locked {
                    return None;
                }
                self.screensaver_active = false;
                self.locked = true;
                self.record_event("lock-system");
                Some(IdleAction::Lock)
            }
            (IdleNotificationKind::Lock, false) => {
                self.lock_idle = false;
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_state_machine_transitions_and_inhibit_suppression() {
        let mut sm = IdleStateMachine::with_stay_awake_path(
            IdleMonitorConfig {
                enabled: true,
                screensaver_secs: 120,
                lock_secs: 300,
            },
            PathBuf::from("/tmp/stay-awake-test"),
        );

        assert!(!sm.is_inhibited());
        assert_eq!(sm.config().first_idle_timeout(), 120);
        assert_eq!(IdleMonitorConfig::delay_after_first_idle(300, 120), 180);

        // Idle fires screensaver, resume stops it.
        assert_eq!(
            sm.handle_notification(IdleNotificationKind::Screensaver, true),
            Some(IdleAction::StartScreensaver)
        );
        assert!(sm.is_screensaver_or_lock_active());
        assert_eq!(
            sm.handle_notification(IdleNotificationKind::Screensaver, false),
            Some(IdleAction::StopScreensaver)
        );
        assert!(!sm.is_screensaver_or_lock_active());

        // App inhibitor suppresses idle transitions and stops active screensaver.
        assert_eq!(
            sm.handle_notification(IdleNotificationKind::Screensaver, true),
            Some(IdleAction::StartScreensaver)
        );
        let (act, changed) = sm.set_app_inhibitors(vec![AppInhibitor {
            app: "mpv".to_owned(),
            reason: "Playing video".to_owned(),
        }]);
        assert!(changed);
        assert_eq!(act, Some(IdleAction::StopScreensaver));
        assert!(sm.is_inhibited());
        assert_eq!(
            sm.handle_notification(IdleNotificationKind::Lock, true),
            None
        );

        // Clearing inhibitor re-enables lock transition.
        let (act2, changed2) = sm.set_app_inhibitors(Vec::new());
        assert!(changed2);
        assert_eq!(act2, None);
        assert!(!sm.is_inhibited());
        assert_eq!(
            sm.handle_notification(IdleNotificationKind::Lock, true),
            Some(IdleAction::Lock)
        );
        assert!(sm.is_locked());
        assert!(sm.set_locked(false));
        assert!(!sm.is_locked());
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
    fn idle_service_persists_stay_awake_flag_offline() {
        let dir = tempfile::tempdir().expect("tempdir");
        let flag_path = dir.path().join("indicators/stay-awake");
        let svc = IdleService::with_flag_path(flag_path.clone());
        assert!(!svc.snapshot().is_inhibited());

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");
        let on = rt.block_on(svc.set_inhibited(true)).expect("inhibit on");
        assert!(on.stay_awake);
        assert!(on.is_inhibited());
        assert!(flag_path.is_file());

        let off = rt.block_on(svc.toggle()).expect("toggle off");
        assert!(!off.stay_awake);
        assert!(!off.is_inhibited());
        assert!(!flag_path.exists());
    }
}
