// SPDX-License-Identifier: MIT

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

mod machine;
mod monitor;

pub use machine::{IdleAction, IdleNotificationKind, IdleStateMachine};
pub use monitor::{
    AppInhibitor, IdleMonitorConfig, IdleMonitorStatus, IdleProcessesStatus, IdleTimersStatus,
};

pub const DEFAULT_SCREENSAVER_SECS: u64 = 150;
pub const DEFAULT_LOCK_SECS: u64 = 300;

pub const SCREENSAVER_BUS_NAME: &str = "org.freedesktop.ScreenSaver";
pub const SCREENSAVER_OBJECT_PATH: &str = "/org/freedesktop/ScreenSaver";
pub const SCREENSAVER_LEGACY_OBJECT_PATH: &str = "/ScreenSaver";
pub const SCREENSAVER_INTERFACE: &str = "org.freedesktop.ScreenSaver";

const MAX_SCREENSAVER_INHIBITORS: usize = 256;
const MAX_SCREENSAVER_INHIBITORS_PER_OWNER: usize = 32;
const MAX_INHIBITOR_TEXT_BYTES: usize = 4096;

mod inhibitors;
mod screensaver;

pub use inhibitors::{ScreenSaverDbusInterface, ScreenSaverInhibitRegistry};
pub use screensaver::disconnected_unique_owner;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdleSnapshot {
    pub stay_awake: bool,
    pub active_inhibitors: u32,
    #[serde(default)]
    pub app_inhibitors: Vec<AppInhibitor>,
}

impl IdleSnapshot {
    #[must_use]
    pub fn is_inhibited(&self) -> bool {
        self.stay_awake || self.active_inhibitors > 0 || !self.app_inhibitors.is_empty()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockStatusSnapshot {
    pub locked: bool,
    pub secure: bool,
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

#[must_use]
pub fn default_stay_awake_path() -> PathBuf {
    kylver_state_dir()
        .map(|d| d.join("indicators/stay-awake"))
        .unwrap_or_else(|| std::env::temp_dir().join("kylver-stay-awake"))
}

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

#[derive(Clone)]
pub struct IdleService {
    inner: Arc<IdleServiceInner>,
}

impl IdleService {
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

    #[must_use]
    pub fn live() -> Self {
        Self::with_flag_path(default_stay_awake_path())
    }

    #[must_use]
    pub fn flag_path(&self) -> Option<&Path> {
        self.inner.flag_path.as_deref()
    }

    #[must_use]
    pub fn snapshot(&self) -> IdleSnapshot {
        self.inner
            .snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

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

    pub fn update_monitor_status(&self, status: IdleMonitorStatus) {
        let active = status.dimmed || status.dpms_off || status.locked;
        self.inner.active_flag.store(active, Ordering::Release);
        *self
            .inner
            .monitor_status
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = status;
    }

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

    #[must_use]
    pub fn lock_status(&self) -> LockStatusSnapshot {
        self.lock_status_with_sync().0
    }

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

    pub fn update_lock_state(&self, locked: bool, secure: bool) {
        let mut status = self.lock_status();
        status.locked = locked;
        status.secure = secure;
        self.update_lock_status(status);
    }

    pub fn update_dpms_on(&self, dpms_on: bool) {
        let mut status = self.lock_status();
        status.dpms_on = dpms_on;
        self.update_lock_status(status);
    }

    #[must_use]
    pub fn is_local_screensaver_owned(&self) -> bool {
        self.inner.dbus_owned.load(Ordering::Acquire)
    }

    pub fn set_local_screensaver_owned(&self, owned: bool) {
        self.inner.dbus_owned.store(owned, Ordering::Release);
    }

    pub fn subscribe_user_activity(&self, callback: impl Fn() + Send + Sync + 'static) {
        self.inner
            .activity_callbacks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(Arc::new(callback));
    }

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

    pub async fn set_inhibited(&self, enabled: bool) -> Result<IdleSnapshot, ServiceError> {
        if let Some(flag_path) = self.inner.flag_path.as_deref() {
            if enabled {
                write_file_atomic(flag_path, b"1\n")?;
            } else if flag_path.exists() {
                fs::remove_file(flag_path)?;
            }
        }
        self.sync_dbus_inhibit(enabled).await;

        let (app_inhibitors, active_inhibitors) = self.current_inhibitors().await;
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

    pub async fn toggle(&self) -> Result<IdleSnapshot, ServiceError> {
        let currently = self.snapshot().stay_awake;
        self.set_inhibited(!currently).await
    }

    async fn current_inhibitors(&self) -> (Vec<AppInhibitor>, u32) {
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
        (app_inhibitors, active_inhibitors)
    }

    async fn sync_flag_change(&self, want: bool) -> IdleSnapshot {
        self.sync_dbus_inhibit(want).await;
        let (app_inhibitors, count) = self.current_inhibitors().await;
        let mut guard = self
            .inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.active_inhibitors = count;
        guard.app_inhibitors = app_inhibitors;
        guard.clone()
    }

    fn watch_flag(
        &self,
        rt: &tokio::runtime::Handle,
        running: &Arc<AtomicBool>,
        on_change: &IdleChangeCallback,
    ) {
        let Some(flag_path) = self.inner.flag_path.clone() else {
            return;
        };
        let targets = vec![WatchTarget::file(flag_path)];
        let svc_for_watch = self.clone();
        let cb_for_watch = Arc::clone(on_change);
        let rt_for_watch = rt.clone();
        if let Ok(guard) = fs_watch::spawn_debounced_watcher(
            rt,
            targets,
            fs_watch::DEFAULT_DEBOUNCE,
            Arc::clone(running),
            move || {
                if let Some(snap) = svc_for_watch.refresh_from_disk() {
                    let want = snap.stay_awake;
                    let svc_sync = svc_for_watch.clone();
                    let cb_sync = Arc::clone(&cb_for_watch);
                    rt_for_watch.spawn(async move {
                        let updated = svc_sync.sync_flag_change(want).await;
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

        self.watch_flag(rt, &running, &on_change);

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
}

#[cfg(test)]
mod tests;
