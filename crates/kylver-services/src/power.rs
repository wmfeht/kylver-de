// SPDX-License-Identifier: MIT

//! UPower battery & `net.hadess.PowerProfiles` D-Bus service plus 24-hour hourly battery usage
//! history persistence (`~/.local/state/kylver/battery/usage.json`).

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

/// UPower well-known D-Bus service name.
pub const UPOWER_BUS_NAME: &str = "org.freedesktop.UPower";
/// UPower root D-Bus object path.
pub const UPOWER_OBJECT_PATH: &str = "/org/freedesktop/UPower";
/// UPower root D-Bus interface name.
pub const UPOWER_INTERFACE: &str = "org.freedesktop.UPower";
/// UPower composite display device object path.
pub const UPOWER_DISPLAY_DEVICE_PATH: &str = "/org/freedesktop/UPower/devices/DisplayDevice";
/// UPower device D-Bus interface name.
pub const UPOWER_DEVICE_INTERFACE: &str = "org.freedesktop.UPower.Device";

/// PowerProfilesDaemon well-known D-Bus service name.
pub const POWER_PROFILES_BUS_NAME: &str = "net.hadess.PowerProfiles";
/// PowerProfilesDaemon D-Bus object path.
pub const POWER_PROFILES_OBJECT_PATH: &str = "/net/hadess/PowerProfiles";
/// PowerProfilesDaemon D-Bus interface name.
pub const POWER_PROFILES_INTERFACE: &str = "net.hadess.PowerProfiles";

/// `systemd-logind` well-known D-Bus service name.
pub const LOGIND_BUS_NAME: &str = "org.freedesktop.login1";
/// `systemd-logind` manager object path.
pub const LOGIND_OBJECT_PATH: &str = "/org/freedesktop/login1";
/// `systemd-logind` manager interface name.
pub const LOGIND_MANAGER_INTERFACE: &str = "org.freedesktop.login1.Manager";

/// Default battery charge-threshold limit percentage (`80%`).
pub const DEFAULT_CHARGE_LIMIT_PERCENT: u8 = 80;
/// Minimum allowed battery charge-threshold limit percentage (`50%`).
pub const MIN_CHARGE_LIMIT_PERCENT: u8 = 50;
/// Maximum allowed battery charge-threshold limit percentage (`95%`).
pub const MAX_CHARGE_LIMIT_PERCENT: u8 = 95;

/// UPower battery charge state (`UpDeviceState`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BatteryState {
    /// Unknown or unreported battery state.
    #[default]
    Unknown,
    /// Battery is actively charging on AC power.
    Charging,
    /// Battery is discharging on battery power.
    Discharging,
    /// Battery is empty.
    Empty,
    /// Battery is fully charged.
    FullyCharged,
    /// Battery is connected to AC and waiting to begin charging.
    PendingCharge,
    /// Battery is waiting to begin discharging.
    PendingDischarge,
}

impl BatteryState {
    /// Converts UPower's `u32` `State` property (`0..=6`).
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

    /// Returns `true` when the battery is actively charging or topped off on AC.
    #[must_use]
    pub const fn is_charging_or_full(self) -> bool {
        matches!(
            self,
            Self::Charging | Self::FullyCharged | Self::PendingCharge
        )
    }
}

/// Snapshot of `org.freedesktop.UPower` `DisplayDevice`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BatterySnapshot {
    /// Whether a battery is physically present.
    pub is_present: bool,
    /// Battery charge percentage in `0.0..=100.0`.
    pub percentage: f64,
    /// Current battery charge/discharge state.
    pub state: BatteryState,
    /// Estimated seconds until empty (`0` when unknown or charging).
    pub time_to_empty: i64,
    /// Estimated seconds until full (`0` when unknown or discharging).
    pub time_to_full: i64,
    /// Current stored energy in Wh.
    pub energy: f64,
    /// Current charge or discharge power draw in W.
    pub energy_rate: f64,
    /// Full-charge energy capacity in Wh.
    pub energy_full: f64,
    /// Original factory design energy capacity in Wh.
    pub energy_full_design: f64,
    /// Battery health percentage (`energy_full / energy_full_design * 100`).
    pub capacity: f64,
}

/// Snapshot of `net.hadess.PowerProfiles`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PowerProfileSnapshot {
    /// Whether `power-profiles-daemon` is reachable on system D-Bus.
    pub available: bool,
    /// Currently active profile name (e.g. `"power-saver"`, `"balanced"`, `"performance"`).
    pub active_profile: String,
    /// Available profiles advertised by the daemon.
    pub profiles: Vec<String>,
}

/// Aggregated UPower + PowerProfiles + sysfs charge-limit snapshot exposed through
/// [`crate::ShellSnapshot`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PowerSnapshot {
    /// Whether UPower or PowerProfilesDaemon is available on system D-Bus.
    pub available: bool,
    /// Whether the system is currently running on battery power.
    pub on_battery: bool,
    /// Composite display-device battery telemetry.
    pub battery: BatterySnapshot,
    /// Active and available power profiles.
    pub power_profiles: PowerProfileSnapshot,
    /// Rolling 24-hour hourly battery usage buckets.
    pub usage_24h: Vec<HourlyBatteryBucket>,
    /// Sysfs battery charge-threshold capability and state.
    #[serde(default)]
    pub charge_limit: ChargeLimitSnapshot,
    /// Top-level compatibility field mirroring [`ChargeLimitSnapshot::supported`].
    #[serde(default)]
    pub charge_limit_supported: bool,
    /// Top-level compatibility field mirroring [`ChargeLimitSnapshot::enabled`].
    #[serde(default)]
    pub charge_limit_enabled: bool,
    /// Top-level compatibility field mirroring [`ChargeLimitSnapshot::percent`].
    #[serde(default)]
    pub charge_limit_percent: u8,
    /// Top-level compatibility field mirroring [`ChargeLimitSnapshot::top_up_active`].
    #[serde(default)]
    pub top_up_active: bool,
}

impl PowerSnapshot {
    /// Updates [`Self::charge_limit`] and keeps the top-level compatibility fields
    /// (`charge_limit_supported`, `charge_limit_enabled`, `charge_limit_percent`,
    /// `top_up_active`) synchronized.
    pub fn set_charge_limit_snapshot(&mut self, charge_limit: ChargeLimitSnapshot) {
        self.charge_limit_supported = charge_limit.supported;
        self.charge_limit_enabled = charge_limit.enabled;
        self.charge_limit_percent = charge_limit.percent;
        self.top_up_active = charge_limit.top_up_active;
        self.charge_limit = charge_limit;
    }
}

/// Resolves the default Kylver battery usage persistence path
/// (`$XDG_STATE_HOME/kylver/battery/usage.json` or `~/.local/state/kylver/battery/usage.json`).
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

/// Reactive UPower + `net.hadess.PowerProfiles` + `systemd-logind` power service with 24h usage
/// persistence and sysfs battery charge-threshold control.
#[derive(Clone)]
pub struct PowerService {
    inner: Arc<PowerServiceInner>,
}

impl PowerService {
    /// Creates an offline [`PowerService`] using an explicit `usage_path` (no D-Bus or live sysfs
    /// calls until [`Self::start`] connects to the system bus).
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

    /// Creates a hermetic [`PowerService`] with explicit mock or custom `power_supply_root` and
    /// optional `charge_limit_state_path` and `usage_path` (ideal for isolated `TempDir` tests).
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

    /// Creates an isolated in-memory offline [`PowerService`] that never reads or writes host
    /// files or D-Bus and deterministically records [`SessionPowerAction`] invocations.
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

    /// Creates a live-configured [`PowerService`] backed by Kylver's default usage and
    /// charge-limit persistence paths (offline until [`Self::start`] is called).
    #[must_use]
    pub fn live() -> Self {
        Self::with_charge_limit_paths(
            Some(default_usage_json_path()),
            PathBuf::from(SYSFS_POWER_SUPPLY_ROOT),
            Some(default_charge_limit_state_path()),
        )
    }

    /// Applies an incoming UPower/PowerProfiles [`PowerSnapshot`], triggers top-up auto-rearm if
    /// the battery reached [`BatteryState::FullyCharged`] or [`BatteryState::Discharging`],
    /// refreshes sysfs charge-limit fields, and notifies registered subscribers on change.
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

    /// Returns a cloned copy of the current [`PowerSnapshot`].
    #[must_use]
    pub fn snapshot(&self) -> PowerSnapshot {
        self.inner
            .snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Replaces the in-memory snapshot directly (useful for headless tests).
    pub fn set_snapshot(&self, snapshot: PowerSnapshot) {
        *self
            .inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = snapshot;
    }

    /// Records a battery usage sample, updates 24h hourly buckets, and saves atomically to disk
    /// when a persistence path is configured.
    ///
    /// Samples with a non-finite `percentage` (`NaN` or `±Inf`) are ignored without mutating
    /// persisted history, returning the current 24h hourly buckets.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if persisting `usage.json` fails.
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

    /// Sets the active power profile via `net.hadess.PowerProfiles` D-Bus (falling back to
    /// standard `powerprofilesctl set <profile>` when D-Bus is not connected).
    ///
    /// # Errors
    /// Returns [`ServiceError`] if `profile` is empty or both D-Bus and `powerprofilesctl` fail.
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
