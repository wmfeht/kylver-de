// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use kylver_protocol::ipc::OutputSummary;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::io::AsyncReadExt;
use tokio::sync::{Mutex as AsyncMutex, Notify};

mod backlight;
mod detection;
mod discovery;
mod keyboard;
mod memory;
mod outputs;
mod provider;
mod refresh;
mod transport;
mod upower;
mod write_queue;
mod writes;

pub use backlight::*;
pub use detection::*;
pub use keyboard::*;
pub use memory::*;
pub use outputs::*;
pub use provider::*;
pub use transport::*;
pub use upower::*;
pub use write_queue::*;

const SYSFS_BACKLIGHT_ROOT: &str = "/sys/class/backlight";
const SYSFS_LEDS_ROOT: &str = "/sys/class/leds";
const SYSFS_DRM_ROOT: &str = "/sys/class/drm";
const DEV_ROOT: &str = "/dev";
const DDCUTIL_PROGRAM: &str = "ddcutil";
const DDCUTIL_SLEEP_MULTIPLIER: &str = "0.4";
const DDC_VCP_BRIGHTNESS: &str = "10";

pub const UPOWER_KBD_BACKLIGHT_BUS_NAME: &str = "org.freedesktop.UPower";
pub const UPOWER_KBD_BACKLIGHT_OBJECT_PATH: &str = "/org/freedesktop/UPower/KbdBacklight";
pub const UPOWER_KBD_BACKLIGHT_INTERFACE: &str = "org.freedesktop.UPower.KbdBacklight";

const UPOWER_KBD_BACKLIGHT_TIMEOUT: Duration = Duration::from_secs(2);

pub const DEFAULT_BRIGHTNESS_CACHE_TTL: Duration = Duration::from_secs(30);

pub const DEFAULT_BRIGHTNESS_WRITE_HOLDOFF: Duration = Duration::from_millis(1_500);

pub const DEFAULT_BRIGHTNESS_WRITE_DEBOUNCE: Duration = Duration::from_millis(30);

pub const DEFAULT_SYSFS_WRITE_DEBOUNCE: Duration = Duration::from_millis(25);

pub const DEFAULT_MONITOR_WRITE_DEBOUNCE: Duration = Duration::from_millis(250);

pub const DEFAULT_DDCUTIL_TIMEOUT: Duration = Duration::from_secs(3);

type BrightnessSubscriber = Arc<dyn Fn(&BTreeMap<String, DisplayBrightnessInfo>) + Send + Sync>;

struct ConnectorEntry {
    info: DisplayBrightnessInfo,
    last_refreshed: Option<Instant>,
    last_write_at: Option<Instant>,
    last_enqueued_gen: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum WriteDeviceKey {
    DdcBus(u32),
    Sysfs(String),
}

struct DeviceQueue {
    inner: BrightnessWriteQueue,
    latest_gen: u64,
    in_flight_gen: Option<u64>,
}

struct DeviceWorker {
    queue: Arc<Mutex<DeviceQueue>>,
    notify: Arc<Notify>,
    handle: tokio::task::JoinHandle<()>,
}

struct ServiceState {
    entries: BTreeMap<String, ConnectorEntry>,
    outputs: Vec<OutputDescriptor>,
    connector_set: BTreeSet<String>,
    pending_connector_set: Option<BTreeSet<String>>,
    discovery_task: Option<tokio::task::JoinHandle<()>>,
    discovered: bool,
    drm_root: PathBuf,
    backlight_root: PathBuf,
    transport: Arc<dyn DdcTransport>,
    cache_ttl: Duration,
    write_holdoff: Duration,
    write_debounce: Duration,
    sysfs_write_debounce: Duration,
    offline: bool,
    runtime_handle: Option<tokio::runtime::Handle>,
    workers: BTreeMap<WriteDeviceKey, DeviceWorker>,
    bus_locks: BTreeMap<u32, Arc<AsyncMutex<()>>>,
    in_flight_refreshes: BTreeSet<String>,
    refresh_tasks: Vec<tokio::task::JoinHandle<()>>,
    subscribers: Vec<BrightnessSubscriber>,
}

impl ServiceState {
    fn needs_refresh(&self, connector: &str, now: Instant) -> bool {
        if self.in_flight_refreshes.contains(connector) {
            return false;
        }
        self.entries
            .get(connector)
            .is_some_and(|entry| is_entry_stale(entry, now, self.cache_ttl, self.write_holdoff))
    }
}
fn is_entry_stale(
    entry: &ConnectorEntry,
    now: Instant,
    cache_ttl: Duration,
    write_holdoff: Duration,
) -> bool {
    if matches!(entry.info.backend, BrightnessBackend::Unavailable) {
        return false;
    }
    if entry
        .last_write_at
        .is_some_and(|w| now.saturating_duration_since(w) < write_holdoff)
    {
        return false;
    }
    entry
        .last_refreshed
        .is_none_or(|t| now.saturating_duration_since(t) >= cache_ttl)
}

struct RefreshFlightGuard {
    inner: Arc<MonitorBrightnessServiceInner>,
    connectors: BTreeSet<String>,
}

impl RefreshFlightGuard {
    fn mark_done(&mut self, connector: &str) {
        if self.connectors.remove(connector) {
            let mut guard = self
                .inner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.in_flight_refreshes.remove(connector);
        }
    }
}

impl Drop for RefreshFlightGuard {
    fn drop(&mut self) {
        if self.connectors.is_empty() {
            return;
        }
        let mut guard = self
            .inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for conn in &self.connectors {
            guard.in_flight_refreshes.remove(conn);
        }
    }
}

struct MonitorBrightnessServiceInner {
    state: Mutex<ServiceState>,
    write_gen: AtomicU64,
    discovery_gen: AtomicU64,
    active: AtomicBool,
    stop_notify: Notify,
}

impl MonitorBrightnessServiceInner {
    fn snapshot(&self) -> BTreeMap<String, DisplayBrightnessInfo> {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .entries
            .iter()
            .map(|(k, v)| (k.clone(), v.info.clone()))
            .collect()
    }

    fn notify_subscribers(&self) {
        let (snap, listeners) = {
            let guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let snap: BTreeMap<String, DisplayBrightnessInfo> = guard
                .entries
                .iter()
                .map(|(k, v)| (k.clone(), v.info.clone()))
                .collect();
            let listeners = guard.subscribers.clone();
            (snap, listeners)
        };
        for listener in listeners {
            listener(&snap);
        }
    }

    fn stop_all_workers(&self) {
        self.active.store(false, Ordering::Release);
        self.stop_notify.notify_waiters();
        let (workers, discovery_task, refresh_tasks) = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.pending_connector_set = None;
            guard.bus_locks.clear();
            guard.in_flight_refreshes.clear();
            (
                std::mem::take(&mut guard.workers),
                guard.discovery_task.take(),
                std::mem::take(&mut guard.refresh_tasks),
            )
        };
        if let Some(task) = discovery_task {
            task.abort();
        }
        for task in refresh_tasks {
            task.abort();
        }
        for (_, worker) in workers {
            worker.handle.abort();
        }
    }

    fn bus_lock_locked(guard: &mut ServiceState, bus: u32) -> Arc<AsyncMutex<()>> {
        Arc::clone(
            guard
                .bus_locks
                .entry(bus)
                .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
        )
    }

    fn prune_unused_workers_locked(guard: &mut ServiceState) {
        let mut active_buses = BTreeSet::new();
        let mut active_sysfs = BTreeSet::new();
        for entry in guard.entries.values() {
            match &entry.info.backend {
                BrightnessBackend::DdcCi { bus } => {
                    active_buses.insert(*bus);
                }
                BrightnessBackend::Sysfs { device } => {
                    active_sysfs.insert(device.clone());
                }
                BrightnessBackend::Unavailable => {}
            }
        }
        let stale: Vec<WriteDeviceKey> = guard
            .workers
            .keys()
            .filter(|key| match key {
                WriteDeviceKey::DdcBus(bus) => !active_buses.contains(bus),
                WriteDeviceKey::Sysfs(device) => !active_sysfs.contains(device),
            })
            .cloned()
            .collect();
        for key in stale {
            if let Some(worker) = guard.workers.remove(&key) {
                worker.handle.abort();
            }
        }
        guard.bus_locks.retain(|bus, _| active_buses.contains(bus));
    }
}

impl Drop for MonitorBrightnessServiceInner {
    fn drop(&mut self) {
        self.stop_all_workers();
    }
}

#[derive(Clone)]
pub struct MonitorBrightnessService {
    inner: Arc<MonitorBrightnessServiceInner>,
}

impl std::fmt::Debug for MonitorBrightnessService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let guard = self
            .inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f.debug_struct("MonitorBrightnessService")
            .field("offline", &guard.offline)
            .field("connectors", &guard.entries.len())
            .field("active_workers", &guard.workers.len())
            .finish()
    }
}

impl Default for MonitorBrightnessService {
    fn default() -> Self {
        Self::offline()
    }
}

impl MonitorBrightnessService {
    #[must_use]
    pub fn offline() -> Self {
        Self {
            inner: Arc::new(MonitorBrightnessServiceInner {
                state: Mutex::new(ServiceState {
                    entries: BTreeMap::new(),
                    outputs: Vec::new(),
                    connector_set: BTreeSet::new(),
                    pending_connector_set: None,
                    discovery_task: None,
                    discovered: false,
                    drm_root: PathBuf::new(),
                    backlight_root: PathBuf::new(),
                    transport: Arc::new(OfflineDdcTransport),
                    cache_ttl: DEFAULT_BRIGHTNESS_CACHE_TTL,
                    write_holdoff: DEFAULT_BRIGHTNESS_WRITE_HOLDOFF,
                    write_debounce: DEFAULT_BRIGHTNESS_WRITE_DEBOUNCE,
                    sysfs_write_debounce: DEFAULT_SYSFS_WRITE_DEBOUNCE,
                    offline: true,
                    runtime_handle: None,
                    workers: BTreeMap::new(),
                    bus_locks: BTreeMap::new(),
                    in_flight_refreshes: BTreeSet::new(),
                    refresh_tasks: Vec::new(),
                    subscribers: Vec::new(),
                }),
                write_gen: AtomicU64::new(0),
                discovery_gen: AtomicU64::new(0),
                active: AtomicBool::new(false),
                stop_notify: Notify::new(),
            }),
        }
    }

    #[must_use]
    pub fn live(runtime_handle: Option<tokio::runtime::Handle>) -> Self {
        let service = Self::with_deps(
            PathBuf::from(SYSFS_DRM_ROOT),
            PathBuf::from(SYSFS_BACKLIGHT_ROOT),
            Arc::new(DdcutilTransport::new()),
            DEFAULT_BRIGHTNESS_CACHE_TTL,
            DEFAULT_BRIGHTNESS_WRITE_HOLDOFF,
            DEFAULT_BRIGHTNESS_WRITE_DEBOUNCE,
            runtime_handle,
        );
        service
            .inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .sysfs_write_debounce = DEFAULT_SYSFS_WRITE_DEBOUNCE;
        service
    }

    #[must_use]
    pub fn with_deps(
        drm_root: PathBuf,
        backlight_root: PathBuf,
        transport: Arc<dyn DdcTransport>,
        cache_ttl: Duration,
        write_holdoff: Duration,
        write_debounce: Duration,
        runtime_handle: Option<tokio::runtime::Handle>,
    ) -> Self {
        Self {
            inner: Arc::new(MonitorBrightnessServiceInner {
                state: Mutex::new(ServiceState {
                    entries: BTreeMap::new(),
                    outputs: Vec::new(),
                    connector_set: BTreeSet::new(),
                    pending_connector_set: None,
                    discovery_task: None,
                    discovered: false,
                    drm_root,
                    backlight_root,
                    transport,
                    cache_ttl,
                    write_holdoff,
                    write_debounce,
                    sysfs_write_debounce: write_debounce,
                    offline: false,
                    runtime_handle,
                    workers: BTreeMap::new(),
                    bus_locks: BTreeMap::new(),
                    in_flight_refreshes: BTreeSet::new(),
                    refresh_tasks: Vec::new(),
                    subscribers: Vec::new(),
                }),
                write_gen: AtomicU64::new(0),
                discovery_gen: AtomicU64::new(0),
                active: AtomicBool::new(true),
                stop_notify: Notify::new(),
            }),
        }
    }

    pub fn attach_runtime(&self, handle: tokio::runtime::Handle) {
        self.inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .runtime_handle = Some(handle);
    }

    #[must_use]
    pub fn is_offline(&self) -> bool {
        self.inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .offline
    }

    #[must_use]
    pub fn snapshot(&self) -> BTreeMap<String, DisplayBrightnessInfo> {
        self.inner.snapshot()
    }

    #[must_use]
    pub fn get_cached(&self, connector: &str) -> Option<DisplayBrightnessInfo> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entries
            .get(connector)
            .map(|entry| entry.info.clone())
    }

    pub fn subscribe(
        &self,
        listener: impl Fn(&BTreeMap<String, DisplayBrightnessInfo>) + Send + Sync + 'static,
    ) {
        self.inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .subscribers
            .push(Arc::new(listener));
    }

    pub fn set_connector_info(&self, info: DisplayBrightnessInfo) {
        let changed = {
            let mut guard = self
                .inner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let connector = info.connector.clone();
            let prev = guard.entries.get(&connector).map(|e| &e.info);
            if prev == Some(&info) {
                false
            } else {
                guard.entries.insert(
                    connector,
                    ConnectorEntry {
                        info,
                        last_refreshed: Some(Instant::now()),
                        last_write_at: None,
                        last_enqueued_gen: 0,
                    },
                );
                true
            }
        };
        if changed {
            self.inner.notify_subscribers();
        }
    }

    pub fn replace_connectors(&self, entries: BTreeMap<String, DisplayBrightnessInfo>) {
        let changed = {
            let mut guard = self
                .inner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let same = guard.entries.len() == entries.len()
                && entries
                    .iter()
                    .all(|(k, v)| guard.entries.get(k).map(|e| &e.info) == Some(v));
            if same {
                false
            } else {
                let now = Instant::now();
                guard.entries = entries
                    .into_iter()
                    .map(|(key, mut info)| {
                        if info.connector.is_empty() {
                            info.connector = key.clone();
                        }
                        (
                            key,
                            ConnectorEntry {
                                info,
                                last_refreshed: Some(now),
                                last_write_at: None,
                                last_enqueued_gen: 0,
                            },
                        )
                    })
                    .collect();
                true
            }
        };
        if changed {
            self.inner.notify_subscribers();
        }
    }

    pub fn start(
        &self,
        rt: &tokio::runtime::Handle,
        running: Arc<AtomicBool>,
        initial_outputs: Vec<OutputSummary>,
    ) -> tokio::task::JoinHandle<()> {
        {
            let mut guard = self
                .inner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.offline {
                guard.offline = false;
                guard.drm_root = PathBuf::from(SYSFS_DRM_ROOT);
                guard.backlight_root = PathBuf::from(SYSFS_BACKLIGHT_ROOT);
                guard.transport = Arc::new(DdcutilTransport::new());
            }
            guard.runtime_handle = Some(rt.clone());
        }
        self.inner.active.store(true, Ordering::Release);

        let service = self.clone();
        rt.spawn(async move {
            let running_now =
                || running.load(Ordering::Acquire) && service.inner.active.load(Ordering::Acquire);
            if initial_outputs.is_empty() || !running_now() {
                return;
            }
            let stop_fut = service.inner.stop_notify.notified();
            tokio::pin!(stop_fut);
            stop_fut.as_mut().enable();
            if !running_now() {
                return;
            }
            tokio::select! {
                _ = service.discover_and_refresh(&initial_outputs) => {}
                () = &mut stop_fut => {}
            }
        })
    }

    pub fn invalidate_cache(&self, connector: Option<&str>) {
        let mut guard = self
            .inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match connector.map(str::trim).filter(|s| !s.is_empty()) {
            Some(name) => {
                if let Some(entry) = guard.entries.get_mut(name) {
                    entry.last_refreshed = None;
                }
            }
            None => {
                for entry in guard.entries.values_mut() {
                    entry.last_refreshed = None;
                }
            }
        }
    }

    #[must_use]
    pub fn request_refresh_if_stale(&self) -> bool {
        if !self.inner.active.load(Ordering::Acquire) {
            return false;
        }
        let now = Instant::now();
        let mut guard = self
            .inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.offline || !self.inner.active.load(Ordering::Acquire) {
            return false;
        }
        let ttl = guard.cache_ttl;
        let holdoff = guard.write_holdoff;
        let stale: Vec<String> = guard
            .entries
            .iter()
            .filter(|(conn, entry)| {
                !guard.in_flight_refreshes.contains(*conn)
                    && is_entry_stale(entry, now, ttl, holdoff)
            })
            .map(|(conn, _)| conn.clone())
            .collect();
        if stale.is_empty() {
            return false;
        }
        let Some(rt) = guard
            .runtime_handle
            .clone()
            .or_else(|| tokio::runtime::Handle::try_current().ok())
        else {
            return false;
        };
        for conn in &stale {
            guard.in_flight_refreshes.insert(conn.clone());
        }
        self.spawn_refresh_connectors_locked(&mut guard, stale, rt);
        true
    }

    #[must_use]
    pub fn request_connector_refresh_if_stale(&self, connector: &str) -> bool {
        let trimmed = connector.trim();
        if trimmed.is_empty() || !self.inner.active.load(Ordering::Acquire) {
            return false;
        }
        let now = Instant::now();
        let mut guard = self
            .inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.offline || !self.inner.active.load(Ordering::Acquire) {
            return false;
        }
        if !guard.needs_refresh(trimmed, now) {
            return false;
        }
        let Some(rt) = guard
            .runtime_handle
            .clone()
            .or_else(|| tokio::runtime::Handle::try_current().ok())
        else {
            return false;
        };
        let conn = trimmed.to_owned();
        guard.in_flight_refreshes.insert(conn.clone());
        self.spawn_refresh_connectors_locked(&mut guard, vec![conn], rt);
        true
    }

    fn spawn_refresh_connectors_locked(
        &self,
        guard: &mut ServiceState,
        connectors: Vec<String>,
        rt: tokio::runtime::Handle,
    ) {
        let flight_set: BTreeSet<String> = connectors.iter().cloned().collect();
        let service = self.clone();
        let handle = rt.spawn(async move {
            let mut flight = RefreshFlightGuard {
                inner: Arc::clone(&service.inner),
                connectors: flight_set,
            };
            for conn in connectors {
                if !service.inner.active.load(Ordering::Acquire) {
                    break;
                }
                let _ = service.refresh_connector(&conn, false).await;
                flight.mark_done(&conn);
            }
        });

        guard.refresh_tasks.retain(|h| !h.is_finished());
        guard.refresh_tasks.push(handle);
    }

    pub fn stop(&self) {
        self.inner.stop_all_workers();
    }

    #[must_use]
    pub fn entries(&self) -> Vec<MonitorBrightnessEntry> {
        self.snapshot()
            .into_values()
            .map(MonitorBrightnessEntry::from)
            .collect()
    }

    pub fn set_monitor_brightness(
        &self,
        output_name: Option<&str>,
        percent: u32,
    ) -> Result<MonitorBrightnessEntry, String> {
        if let Some(name) = output_name.map(str::trim).filter(|s| !s.is_empty()) {
            return self
                .set_brightness(name, percent.min(100))
                .map(MonitorBrightnessEntry::from);
        }

        let snap = self.snapshot();
        if let Some(internal) = snap
            .values()
            .find(|info| info.available && matches!(info.backend, BrightnessBackend::Sysfs { .. }))
        {
            return self
                .set_brightness(&internal.connector, percent.clamp(1, 100))
                .map(MonitorBrightnessEntry::from);
        }
        if let Some(first_avail) = snap.values().find(|info| info.available) {
            return self
                .set_brightness(&first_avail.connector, percent.min(100))
                .map(MonitorBrightnessEntry::from);
        }

        let (offline, backlight_root) = {
            let guard = self
                .inner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (guard.offline, guard.backlight_root.clone())
        };
        if offline {
            return Err("no backlight device available in offline mode".to_owned());
        }
        let status = set_backlight_percent_in(&backlight_root, percent.clamp(1, 100))?;
        Ok(backlight_status_to_entry(None, status))
    }
}

#[cfg(test)]
mod tests;
