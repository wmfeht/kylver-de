// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex as AsyncMutex;
use zbus::fdo::PropertiesProxy;
use zbus::zvariant::OwnedValue;
use zbus::{Connection, Proxy};

use crate::ServiceError;
use crate::config::{kylver_state_dir, write_file_atomic, write_file_atomic_private};
use crate::io_host::{ProcessRunSpec, process_run};

mod charge;
mod session;
mod usage;
mod watch;
pub(crate) use charge::{BatteryThresholdInfo, probe_charge_threshold};
use charge::{ChargeLimitController, SYSFS_POWER_SUPPLY_ROOT};
pub use charge::{
    ChargeLimitSnapshot, default_charge_limit_state_path, read_charge_limit, read_charge_limit_in,
    write_charge_limit_in,
};
pub use session::{PowerCapabilities, SessionPowerAction, logind_can_result_is_allowed};
#[cfg(test)]
use usage::SECONDS_PER_HOUR;
pub use usage::{
    BatteryUsageHistory, BatteryUsageSample, HourlyBatteryBucket, should_persist_usage_sample,
};
#[cfg(test)]
use watch::prop_f64;

pub const UPOWER_BUS_NAME: &str = "org.freedesktop.UPower";
pub const UPOWER_OBJECT_PATH: &str = "/org/freedesktop/UPower";
pub const UPOWER_INTERFACE: &str = "org.freedesktop.UPower";
pub const UPOWER_DISPLAY_DEVICE_PATH: &str = "/org/freedesktop/UPower/devices/DisplayDevice";
pub const UPOWER_DEVICE_INTERFACE: &str = "org.freedesktop.UPower.Device";

pub const POWER_PROFILES_BUS_NAME: &str = "net.hadess.PowerProfiles";
pub const POWER_PROFILES_OBJECT_PATH: &str = "/net/hadess/PowerProfiles";
pub const POWER_PROFILES_INTERFACE: &str = "net.hadess.PowerProfiles";

pub const LOGIND_BUS_NAME: &str = "org.freedesktop.login1";
pub const LOGIND_OBJECT_PATH: &str = "/org/freedesktop/login1";
pub const LOGIND_MANAGER_INTERFACE: &str = "org.freedesktop.login1.Manager";

pub const DEFAULT_CHARGE_LIMIT_PERCENT: u8 = 80;
pub const MIN_CHARGE_LIMIT_PERCENT: u8 = 50;
pub const MAX_CHARGE_LIMIT_PERCENT: u8 = 95;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BatteryState {
    #[default]
    Unknown,
    Charging,
    Discharging,
    Empty,
    FullyCharged,
    PendingCharge,
    PendingDischarge,
}

impl BatteryState {
    #[must_use]
    pub const fn from_upower_u32(code: u32) -> Self {
        match code {
            1 => Self::Charging,
            2 => Self::Discharging,
            3 => Self::Empty,
            4 => Self::FullyCharged,
            5 => Self::PendingCharge,
            6 => Self::PendingDischarge,
            _ => Self::Unknown,
        }
    }

    #[must_use]
    pub const fn is_charging_or_full(self) -> bool {
        matches!(
            self,
            Self::Charging | Self::FullyCharged | Self::PendingCharge
        )
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BatterySnapshot {
    pub is_present: bool,
    pub percentage: f64,
    pub state: BatteryState,
    pub time_to_empty: i64,
    pub time_to_full: i64,
    pub energy: f64,
    pub energy_rate: f64,
    pub energy_full: f64,
    pub energy_full_design: f64,
    pub capacity: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PowerProfileSnapshot {
    pub available: bool,
    pub active_profile: String,
    pub profiles: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PowerSnapshot {
    pub available: bool,
    pub on_battery: bool,
    pub battery: BatterySnapshot,
    pub power_profiles: PowerProfileSnapshot,
    pub usage_24h: Vec<HourlyBatteryBucket>,
    #[serde(default)]
    pub charge_limit: ChargeLimitSnapshot,
    #[serde(default)]
    pub charge_limit_supported: bool,
    #[serde(default)]
    pub charge_limit_enabled: bool,
    #[serde(default)]
    pub charge_limit_percent: u8,
    #[serde(default)]
    pub top_up_active: bool,
    #[serde(default)]
    pub lid_closed: bool,
}

impl PowerSnapshot {
    pub fn set_charge_limit_snapshot(&mut self, charge_limit: ChargeLimitSnapshot) {
        self.charge_limit_supported = charge_limit.supported;
        self.charge_limit_enabled = charge_limit.enabled;
        self.charge_limit_percent = charge_limit.percent;
        self.top_up_active = charge_limit.top_up_active;
        self.charge_limit = charge_limit;
    }
}

#[must_use]
pub fn default_usage_json_path() -> PathBuf {
    kylver_state_dir()
        .map(|d| d.join("battery/usage.json"))
        .unwrap_or_else(|| std::env::temp_dir().join("kylver-battery-usage.json"))
}

fn current_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

type PowerChangeCallback = Arc<dyn Fn(PowerSnapshot) + Send + Sync>;

struct PowerServiceInner {
    snapshot: RwLock<PowerSnapshot>,
    connection: AsyncMutex<Option<Connection>>,
    usage_path: Option<PathBuf>,
    usage_history: Mutex<BatteryUsageHistory>,
    last_persisted_sample: Mutex<Option<(u64, f64, bool)>>,
    charge_limit: Mutex<ChargeLimitController>,
    on_change: RwLock<Option<PowerChangeCallback>>,
    offline_mode: AtomicBool,
    capabilities: RwLock<PowerCapabilities>,
    recorded_session_actions: Mutex<Vec<SessionPowerAction>>,
}

#[derive(Clone)]
pub struct PowerService {
    inner: Arc<PowerServiceInner>,
}

impl PowerService {
    #[must_use]
    pub fn with_usage_path(usage_path: PathBuf) -> Self {
        let history = BatteryUsageHistory::load(&usage_path);
        let now = current_epoch_secs();
        let last_persisted = history
            .samples
            .last()
            .map(|s| (s.timestamp_secs, s.percentage, s.charging));
        let charge_limit_state_path = Some(usage_path.with_file_name("charge-limit.json"));
        let controller = ChargeLimitController::new(None, charge_limit_state_path);
        let initial = PowerSnapshot {
            usage_24h: history.hourly_buckets(now),
            ..PowerSnapshot::default()
        };
        Self {
            inner: Arc::new(PowerServiceInner {
                snapshot: RwLock::new(initial),
                connection: AsyncMutex::new(None),
                usage_path: Some(usage_path),
                usage_history: Mutex::new(history),
                last_persisted_sample: Mutex::new(last_persisted),
                charge_limit: Mutex::new(controller),
                on_change: RwLock::new(None),
                offline_mode: AtomicBool::new(true),
                capabilities: RwLock::new(PowerCapabilities::default()),
                recorded_session_actions: Mutex::new(Vec::new()),
            }),
        }
    }

    #[must_use]
    pub fn with_charge_limit_paths(
        usage_path: Option<PathBuf>,
        power_supply_root: PathBuf,
        charge_limit_state_path: Option<PathBuf>,
    ) -> Self {
        let history = usage_path
            .as_deref()
            .map(BatteryUsageHistory::load)
            .unwrap_or_default();
        let now = current_epoch_secs();
        let last_persisted = history
            .samples
            .last()
            .map(|s| (s.timestamp_secs, s.percentage, s.charging));
        let mut controller =
            ChargeLimitController::new(Some(power_supply_root), charge_limit_state_path);
        let mut initial = PowerSnapshot {
            usage_24h: history.hourly_buckets(now),
            ..PowerSnapshot::default()
        };
        if let Some(limit) = controller.read_snapshot() {
            initial.set_charge_limit_snapshot(limit);
        }
        Self {
            inner: Arc::new(PowerServiceInner {
                snapshot: RwLock::new(initial),
                connection: AsyncMutex::new(None),
                usage_path,
                usage_history: Mutex::new(history),
                last_persisted_sample: Mutex::new(last_persisted),
                charge_limit: Mutex::new(controller),
                on_change: RwLock::new(None),
                offline_mode: AtomicBool::new(true),
                capabilities: RwLock::new(PowerCapabilities::default()),
                recorded_session_actions: Mutex::new(Vec::new()),
            }),
        }
    }

    #[must_use]
    pub fn offline() -> Self {
        Self {
            inner: Arc::new(PowerServiceInner {
                snapshot: RwLock::new(PowerSnapshot::default()),
                connection: AsyncMutex::new(None),
                usage_path: None,
                usage_history: Mutex::new(BatteryUsageHistory::default()),
                last_persisted_sample: Mutex::new(None),
                charge_limit: Mutex::new(ChargeLimitController::new(None, None)),
                on_change: RwLock::new(None),
                offline_mode: AtomicBool::new(true),
                capabilities: RwLock::new(PowerCapabilities::all_allowed()),
                recorded_session_actions: Mutex::new(Vec::new()),
            }),
        }
    }

    #[must_use]
    pub fn live() -> Self {
        Self::with_charge_limit_paths(
            Some(default_usage_json_path()),
            PathBuf::from(SYSFS_POWER_SUPPLY_ROOT),
            Some(default_charge_limit_state_path()),
        )
    }

    pub fn apply_snapshot(&self, mut next: PowerSnapshot) -> PowerSnapshot {
        if let Err(err) = self.on_battery_state_update(next.battery.state) {
            tracing::warn!(error = %err, state = ?next.battery.state, "failed to auto-rearm battery charge limit after top-up");
        }
        let charge_limit = {
            let mut guard = self
                .inner
                .charge_limit
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.read_snapshot()
        };
        if let Some(limit) = charge_limit {
            next.set_charge_limit_snapshot(limit);
        } else {
            let existing = self.snapshot().charge_limit;
            next.set_charge_limit_snapshot(existing);
        }

        let changed = {
            let mut guard = self
                .inner
                .snapshot
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if *guard != next {
                *guard = next.clone();
                true
            } else {
                false
            }
        };
        if changed {
            self.notify_change(next.clone());
        }
        next
    }

    fn notify_change(&self, snapshot: PowerSnapshot) {
        let callback = self
            .inner
            .on_change
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(cb) = callback {
            cb(snapshot);
        }
    }

    #[must_use]
    pub fn snapshot(&self) -> PowerSnapshot {
        self.inner
            .snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn set_snapshot(&self, snapshot: PowerSnapshot) {
        *self
            .inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = snapshot;
    }

    pub fn record_usage_sample(
        &self,
        sample: BatteryUsageSample,
        now_secs: u64,
    ) -> Result<Vec<HourlyBatteryBucket>, ServiceError> {
        let sample_meta = (
            sample.timestamp_secs,
            sample.percentage.clamp(0.0, 100.0),
            sample.charging,
        );
        let (snapshot_to_save, buckets) = {
            let mut guard = self
                .inner
                .usage_history
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let recorded = guard.record_sample(sample, now_secs);
            let buckets = guard.hourly_buckets(now_secs);
            let snapshot_to_save = recorded.then(|| guard.clone());
            (snapshot_to_save, buckets)
        };
        let Some(snapshot_to_save) = snapshot_to_save else {
            return Ok(buckets);
        };
        if let Some(usage_path) = self.inner.usage_path.as_deref() {
            snapshot_to_save.save_atomic(usage_path)?;
        }
        *self
            .inner
            .last_persisted_sample
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(sample_meta);
        self.inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .usage_24h = buckets.clone();
        Ok(buckets)
    }

    async fn maybe_record_usage_sample_async(&self, sample: BatteryUsageSample, now_secs: u64) {
        let should_write = {
            let last = *self
                .inner
                .last_persisted_sample
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            should_persist_usage_sample(last, &sample)
        };
        if !should_write {
            return;
        }
        let sample_meta = (
            sample.timestamp_secs,
            sample.percentage.clamp(0.0, 100.0),
            sample.charging,
        );
        let Some((history_clone, buckets)) = ({
            let mut guard = self
                .inner
                .usage_history
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .record_sample(sample, now_secs)
                .then(|| (guard.clone(), guard.hourly_buckets(now_secs)))
        }) else {
            return;
        };
        *self
            .inner
            .last_persisted_sample
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(sample_meta);
        self.inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .usage_24h = buckets;

        if let Some(path) = self.inner.usage_path.clone() {
            let _ = tokio::task::spawn_blocking(move || {
                if let Err(err) = history_clone.save_atomic(&path) {
                    tracing::debug!(error = %err, path = %path.display(), "failed to persist battery usage.json");
                }
            })
            .await;
        }
    }

    async fn try_set_profile(&self, conn: &Connection, trimmed: &str) -> bool {
        let Ok(proxy) = Proxy::new(
            conn,
            POWER_PROFILES_BUS_NAME,
            POWER_PROFILES_OBJECT_PATH,
            POWER_PROFILES_INTERFACE,
        )
        .await
        else {
            return false;
        };
        if proxy.set_property("ActiveProfile", trimmed).await.is_err() {
            return false;
        }
        self.inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .power_profiles
            .active_profile = trimmed.to_owned();
        true
    }

    pub async fn set_power_profile(&self, profile: &str) -> Result<(), ServiceError> {
        let trimmed = profile.trim();
        if trimmed.is_empty() {
            return Err(ServiceError::InvalidArgs(
                "power profile name must not be empty".to_owned(),
            ));
        }

        let conn_opt = self.inner.connection.lock().await.clone();
        if let Some(conn) = conn_opt
            && self.try_set_profile(&conn, trimmed).await
        {
            return Ok(());
        }
        let res = process_run(ProcessRunSpec {
            program: "powerprofilesctl".to_owned(),
            args: vec!["set".to_owned(), trimmed.to_owned()],
            stdin: None,
            timeout_ms: Some(5_000),
            cwd: None,
            env: BTreeMap::new(),
        })
        .await?;
        if res.timed_out || res.exit_code != 0 {
            return Err(ServiceError::Dbus(format!(
                "powerprofilesctl set failed (code {}): {}",
                res.exit_code,
                res.stderr.trim()
            )));
        }
        self.inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .power_profiles
            .active_profile = trimmed.to_owned();
        Ok(())
    }
}

#[cfg(test)]
mod tests;
