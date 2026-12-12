//! UPower battery & `net.hadess.PowerProfiles` D-Bus service plus 24-hour hourly battery usage
//! history persistence (`~/.local/state/kylver/battery/usage.json`).

use std::collections::{BTreeMap, HashMap};
use std::fs;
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
use crate::config::{kylver_state_dir, write_file_atomic};
use crate::io_host::{ProcessRunSpec, process_run};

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

const SECONDS_PER_HOUR: u64 = 3_600;
const SECONDS_PER_DAY: u64 = 86_400;
const USAGE_PERSIST_MIN_INTERVAL_SECS: u64 = 60;
const USAGE_PERSIST_MIN_PCT_DELTA: f64 = 1.0;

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

/// A single timestamped battery sample recorded to `usage.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BatteryUsageSample {
    /// Unix epoch timestamp in seconds.
    pub timestamp_secs: u64,
    /// Battery charge percentage (`0.0..=100.0`).
    pub percentage: f64,
    /// Whether AC charging was active when sampled.
    pub charging: bool,
    /// Instantaneous power draw/charge rate in watts.
    #[serde(default)]
    pub energy_rate_w: f64,
}

/// One hourly bucket aggregated over the rolling 24-hour usage window.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HourlyBatteryBucket {
    /// Start of the hour bucket as Unix epoch seconds (multiple of `3600`).
    pub hour_epoch: u64,
    /// Mean battery percentage across samples in this hour.
    pub avg_percentage: f64,
    /// Minimum battery percentage across samples in this hour.
    pub min_percentage: f64,
    /// Maximum battery percentage across samples in this hour.
    pub max_percentage: f64,
    /// Majority charging status for this hour.
    pub charging: bool,
    /// Number of samples aggregated into this bucket.
    pub sample_count: u32,
}

/// Persistent rolling 24-hour battery usage log (`~/.local/state/kylver/battery/usage.json`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BatteryUsageHistory {
    /// Chronologically ordered samples from the last 24 hours.
    #[serde(default)]
    pub samples: Vec<BatteryUsageSample>,
}

impl BatteryUsageHistory {
    /// Loads existing usage history from `path`, returning an empty history if missing or invalid.
    #[must_use]
    pub fn load(path: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        let mut history: Self = serde_json::from_str(&raw).unwrap_or_default();
        history.samples.retain(|s| s.percentage.is_finite());
        for sample in &mut history.samples {
            sample.percentage = sample.percentage.clamp(0.0, 100.0);
            if !sample.energy_rate_w.is_finite() {
                sample.energy_rate_w = 0.0;
            }
        }
        history
    }

    /// Persists the usage history atomically to `path`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if JSON serialization or atomic file replacement fails.
    pub fn save_atomic(&self, path: &Path) -> Result<(), ServiceError> {
        let data = if self
            .samples
            .iter()
            .all(|s| (0.0..=100.0).contains(&s.percentage) && s.energy_rate_w.is_finite())
        {
            serde_json::to_vec_pretty(self)?
        } else {
            let sanitized = Self {
                samples: self
                    .samples
                    .iter()
                    .filter(|s| s.percentage.is_finite())
                    .map(|s| BatteryUsageSample {
                        percentage: s.percentage.clamp(0.0, 100.0),
                        energy_rate_w: if s.energy_rate_w.is_finite() {
                            s.energy_rate_w
                        } else {
                            0.0
                        },
                        ..*s
                    })
                    .collect(),
            };
            serde_json::to_vec_pretty(&sanitized)?
        };
        write_file_atomic(path, &data)?;
        Ok(())
    }

    /// Appends `sample` and prunes samples older than 24 hours relative to `now_secs`.
    ///
    /// Returns `false` without mutating history when `sample.percentage` is non-finite
    /// (`NaN` or `±Inf`). Non-finite `sample.energy_rate_w` values are normalized to `0.0`
    /// so persisted JSON stays valid.
    pub fn record_sample(&mut self, mut sample: BatteryUsageSample, now_secs: u64) -> bool {
        if !sample.percentage.is_finite() {
            return false;
        }
        sample.percentage = sample.percentage.clamp(0.0, 100.0);
        if !sample.energy_rate_w.is_finite() {
            sample.energy_rate_w = 0.0;
        }
        self.samples.push(sample);
        self.prune(now_secs);
        true
    }

    /// Removes samples older than `SECONDS_PER_DAY` relative to `now_secs` and keeps chronological
    /// order.
    pub fn prune(&mut self, now_secs: u64) {
        let cutoff = now_secs.saturating_sub(SECONDS_PER_DAY);
        self.samples.retain(|s| s.timestamp_secs >= cutoff);
        self.samples.sort_by_key(|s| s.timestamp_secs);
    }

    /// Aggregates samples within the last 24 hours into at most 24 chronological hourly buckets.
    #[must_use]
    pub fn hourly_buckets(&self, now_secs: u64) -> Vec<HourlyBatteryBucket> {
        let cutoff = now_secs.saturating_sub(SECONDS_PER_DAY);
        let mut grouped: BTreeMap<u64, Vec<&BatteryUsageSample>> = BTreeMap::new();
        for sample in &self.samples {
            if sample.timestamp_secs < cutoff || !sample.percentage.is_finite() {
                continue;
            }
            let hour_epoch = (sample.timestamp_secs / SECONDS_PER_HOUR) * SECONDS_PER_HOUR;
            grouped.entry(hour_epoch).or_default().push(sample);
        }

        let mut buckets: Vec<HourlyBatteryBucket> = grouped
            .into_iter()
            .map(|(hour_epoch, items)| {
                let count = u32::try_from(items.len()).unwrap_or(u32::MAX);
                let mut sum = 0.0;
                let mut min_p = f64::INFINITY;
                let mut max_p = f64::NEG_INFINITY;
                let mut charging_votes = 0usize;
                for item in &items {
                    let pct = item.percentage.clamp(0.0, 100.0);
                    sum += pct;
                    min_p = min_p.min(pct);
                    max_p = max_p.max(pct);
                    if item.charging {
                        charging_votes += 1;
                    }
                }
                let avg = if items.is_empty() {
                    0.0
                } else {
                    (sum / items.len() as f64).clamp(0.0, 100.0)
                };
                HourlyBatteryBucket {
                    hour_epoch,
                    avg_percentage: avg,
                    min_percentage: if min_p.is_finite() { min_p } else { 0.0 },
                    max_percentage: if max_p.is_finite() { max_p } else { 0.0 },
                    charging: charging_votes * 2 >= items.len(),
                    sample_count: count,
                }
            })
            .collect();

        if buckets.len() > 24 {
            let drain_count = buckets.len() - 24;
            buckets.drain(..drain_count);
        }
        buckets
    }
}

/// Aggregated UPower + PowerProfiles snapshot exposed through [`crate::ShellSnapshot`].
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

/// Returns `true` when `sample` represents a meaningful change or sufficient elapsed time
/// (`>= 60s`, `>= 1%` change, or charging state transition) to justify persisting `usage.json`.
///
/// Always returns `false` when `sample.percentage` is non-finite (`NaN` or `±Inf`).
#[must_use]
pub fn should_persist_usage_sample(
    last: Option<(u64, f64, bool)>,
    sample: &BatteryUsageSample,
) -> bool {
    if !sample.percentage.is_finite() {
        return false;
    }
    let Some((last_ts, last_pct, last_charging)) = last else {
        return true;
    };
    let percentage = sample.percentage.clamp(0.0, 100.0);
    sample.timestamp_secs.saturating_sub(last_ts) >= USAGE_PERSIST_MIN_INTERVAL_SECS
        || !last_pct.is_finite()
        || (percentage - last_pct).abs() >= USAGE_PERSIST_MIN_PCT_DELTA
        || sample.charging != last_charging
}

struct PowerServiceInner {
    snapshot: RwLock<PowerSnapshot>,
    connection: AsyncMutex<Option<Connection>>,
    usage_path: Option<PathBuf>,
    usage_history: Mutex<BatteryUsageHistory>,
    last_persisted_sample: Mutex<Option<(u64, f64, bool)>>,
}

/// Reactive UPower + `net.hadess.PowerProfiles` service with 24h usage persistence.
#[derive(Clone)]
pub struct PowerService {
    inner: Arc<PowerServiceInner>,
}

impl PowerService {
    /// Creates an offline [`PowerService`] using an explicit `usage_path` (no D-Bus calls).
    #[must_use]
    pub fn with_usage_path(usage_path: PathBuf) -> Self {
        let history = BatteryUsageHistory::load(&usage_path);
        let now = current_epoch_secs();
        let last_persisted = history
            .samples
            .last()
            .map(|s| (s.timestamp_secs, s.percentage, s.charging));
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
            }),
        }
    }

    /// Creates an isolated in-memory offline [`PowerService`] that never reads or writes host
    /// files or D-Bus.
    #[must_use]
    pub fn offline() -> Self {
        Self {
            inner: Arc::new(PowerServiceInner {
                snapshot: RwLock::new(PowerSnapshot::default()),
                connection: AsyncMutex::new(None),
                usage_path: None,
                usage_history: Mutex::new(BatteryUsageHistory::default()),
                last_persisted_sample: Mutex::new(None),
            }),
        }
    }

    /// Creates a live-configured [`PowerService`] backed by Kylver's default usage file path
    /// (offline until [`Self::start`] is called).
    #[must_use]
    pub fn live() -> Self {
        Self::with_usage_path(default_usage_json_path())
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

    /// Starts the async system D-Bus UPower & PowerProfiles watchers on `rt`.
    pub fn start(
        &self,
        rt: &tokio::runtime::Handle,
        running: Arc<AtomicBool>,
        on_change: impl Fn(PowerSnapshot) + Send + Sync + 'static,
    ) -> tokio::task::JoinHandle<()> {
        let service = self.clone();
        let on_change = Arc::new(on_change);
        rt.spawn(async move {
            let conn = match Connection::system().await {
                Ok(c) => c,
                Err(err) => {
                    tracing::debug!(error = %err, "system D-Bus unavailable; power service offline");
                    return;
                }
            };
            *service.inner.connection.lock().await = Some(conn.clone());

            service.refresh_from_dbus(&conn, &on_change).await;

            let built_upower = match PropertiesProxy::builder(&conn)
                .destination(UPOWER_BUS_NAME)
                .ok()
                .and_then(|b| b.path(UPOWER_OBJECT_PATH).ok())
            {
                Some(b) => b.build().await.ok(),
                None => None,
            };
            let mut upower_stream = match &built_upower {
                Some(p) => p.receive_properties_changed().await.ok(),
                None => None,
            };

            let built_display = match PropertiesProxy::builder(&conn)
                .destination(UPOWER_BUS_NAME)
                .ok()
                .and_then(|b| b.path(UPOWER_DISPLAY_DEVICE_PATH).ok())
            {
                Some(b) => b.build().await.ok(),
                None => None,
            };
            let mut display_stream = match &built_display {
                Some(p) => p.receive_properties_changed().await.ok(),
                None => None,
            };

            let built_profiles = match PropertiesProxy::builder(&conn)
                .destination(POWER_PROFILES_BUS_NAME)
                .ok()
                .and_then(|b| b.path(POWER_PROFILES_OBJECT_PATH).ok())
            {
                Some(b) => b.build().await.ok(),
                None => None,
            };
            let mut profiles_stream = match &built_profiles {
                Some(p) => p.receive_properties_changed().await.ok(),
                None => None,
            };

            let had_streams =
                upower_stream.is_some() || display_stream.is_some() || profiles_stream.is_some();

            while running.load(Ordering::Acquire) {
                if had_streams
                    && upower_stream.is_none()
                    && display_stream.is_none()
                    && profiles_stream.is_none()
                {
                    tracing::debug!("all power D-Bus streams closed; exiting power watcher");
                    break;
                }
                tokio::select! {
                    sig_opt = async {
                        match upower_stream.as_mut() {
                            Some(s) => s.next().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        match sig_opt {
                            Some(_) => {
                                service.refresh_from_dbus(&conn, &on_change).await;
                            }
                            None => {
                                upower_stream = None;
                            }
                        }
                    }
                    sig_opt = async {
                        match display_stream.as_mut() {
                            Some(s) => s.next().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        match sig_opt {
                            Some(_) => {
                                service.refresh_from_dbus(&conn, &on_change).await;
                            }
                            None => {
                                display_stream = None;
                            }
                        }
                    }
                    sig_opt = async {
                        match profiles_stream.as_mut() {
                            Some(s) => s.next().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        match sig_opt {
                            Some(_) => {
                                service.refresh_from_dbus(&conn, &on_change).await;
                            }
                            None => {
                                profiles_stream = None;
                            }
                        }
                    }
                    () = tokio::time::sleep(Duration::from_secs(30)) => {
                        if running.load(Ordering::Acquire) {
                            service.refresh_from_dbus(&conn, &on_change).await;
                        }
                    }
                }
            }
            *service.inner.connection.lock().await = None;
        })
    }

    async fn refresh_from_dbus(
        &self,
        conn: &Connection,
        on_change: &Arc<impl Fn(PowerSnapshot) + Send + Sync + 'static>,
    ) {
        let mut available = false;
        let on_battery =
            match Proxy::new(conn, UPOWER_BUS_NAME, UPOWER_OBJECT_PATH, UPOWER_INTERFACE).await {
                Ok(up) => match up.get_property::<bool>("OnBattery").await {
                    Ok(v) => {
                        available = true;
                        v
                    }
                    Err(_) => false,
                },
                Err(_) => false,
            };

        let battery_opt = fetch_display_device(conn).await;
        if battery_opt.is_some() {
            available = true;
        }
        let battery = battery_opt.unwrap_or_default();
        if battery.is_present {
            let now = current_epoch_secs();
            self.maybe_record_usage_sample_async(
                BatteryUsageSample {
                    timestamp_secs: now,
                    percentage: battery.percentage,
                    charging: battery.state.is_charging_or_full(),
                    energy_rate_w: battery.energy_rate,
                },
                now,
            )
            .await;
        }

        let power_profiles = fetch_power_profiles(conn).await;
        if power_profiles.available {
            available = true;
        }

        let usage_24h = {
            let guard = self
                .inner
                .usage_history
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.hourly_buckets(current_epoch_secs())
        };

        let next = PowerSnapshot {
            available,
            on_battery,
            battery,
            power_profiles,
            usage_24h,
        };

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
            on_change(next);
        }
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
            && let Ok(proxy) = Proxy::new(
                &conn,
                POWER_PROFILES_BUS_NAME,
                POWER_PROFILES_OBJECT_PATH,
                POWER_PROFILES_INTERFACE,
            )
            .await
            && proxy.set_property("ActiveProfile", trimmed).await.is_ok()
        {
            self.inner
                .snapshot
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .power_profiles
                .active_profile = trimmed.to_owned();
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

async fn fetch_display_device(conn: &Connection) -> Option<BatterySnapshot> {
    let props_proxy = PropertiesProxy::builder(conn)
        .destination(UPOWER_BUS_NAME)
        .ok()?
        .path(UPOWER_DISPLAY_DEVICE_PATH)
        .ok()?
        .build()
        .await
        .ok()?;
    let iface = zbus::names::InterfaceName::try_from(UPOWER_DEVICE_INTERFACE).ok()?;
    let all = props_proxy.get_all(iface).await.ok()?;

    Some(BatterySnapshot {
        is_present: prop_bool(&all, "IsPresent").unwrap_or(false),
        percentage: prop_f64(&all, "Percentage")
            .unwrap_or(0.0)
            .clamp(0.0, 100.0),
        state: prop_u32(&all, "State")
            .map(BatteryState::from_upower_u32)
            .unwrap_or(BatteryState::Unknown),
        time_to_empty: prop_i64(&all, "TimeToEmpty").unwrap_or(0),
        time_to_full: prop_i64(&all, "TimeToFull").unwrap_or(0),
        energy: prop_f64(&all, "Energy").unwrap_or(0.0),
        energy_rate: prop_f64(&all, "EnergyRate").unwrap_or(0.0),
        energy_full: prop_f64(&all, "EnergyFull").unwrap_or(0.0),
        energy_full_design: prop_f64(&all, "EnergyFullDesign").unwrap_or(0.0),
        capacity: prop_f64(&all, "Capacity").unwrap_or(100.0),
    })
}

async fn fetch_power_profiles(conn: &Connection) -> PowerProfileSnapshot {
    let Ok(proxy) = Proxy::new(
        conn,
        POWER_PROFILES_BUS_NAME,
        POWER_PROFILES_OBJECT_PATH,
        POWER_PROFILES_INTERFACE,
    )
    .await
    else {
        return PowerProfileSnapshot::default();
    };

    let Ok(active_profile) = proxy.get_property::<String>("ActiveProfile").await else {
        return PowerProfileSnapshot::default();
    };
    let raw_profiles = proxy
        .get_property::<Vec<HashMap<String, OwnedValue>>>("Profiles")
        .await
        .unwrap_or_default();
    let profiles: Vec<String> = raw_profiles
        .into_iter()
        .filter_map(|entry| {
            entry
                .get("Profile")
                .and_then(|v| String::try_from(v.clone()).ok())
        })
        .collect();

    PowerProfileSnapshot {
        available: true,
        active_profile,
        profiles,
    }
}

fn prop_bool(map: &HashMap<String, OwnedValue>, key: &str) -> Option<bool> {
    bool::try_from(map.get(key)?).ok()
}

fn prop_u32(map: &HashMap<String, OwnedValue>, key: &str) -> Option<u32> {
    u32::try_from(map.get(key)?).ok()
}

fn prop_i64(map: &HashMap<String, OwnedValue>, key: &str) -> Option<i64> {
    i64::try_from(map.get(key)?).ok()
}

fn prop_f64(map: &HashMap<String, OwnedValue>, key: &str) -> Option<f64> {
    f64::try_from(map.get(key)?).ok().filter(|v| v.is_finite())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn battery_state_mapping_and_usage_history_aggregation() {
        assert_eq!(BatteryState::from_upower_u32(1), BatteryState::Charging);
        assert!(BatteryState::Charging.is_charging_or_full());
        assert!(!BatteryState::Discharging.is_charging_or_full());
        assert_eq!(BatteryState::from_upower_u32(99), BatteryState::Unknown);

        let dir = tempfile::tempdir().expect("tempdir");
        let usage_path = dir.path().join("battery/usage.json");
        let svc = PowerService::with_usage_path(usage_path.clone());

        let base: u64 = 1_700_000_000;
        let now = base + 30 * SECONDS_PER_HOUR;

        // Stale sample (>24h old) gets pruned.
        svc.record_usage_sample(
            BatteryUsageSample {
                timestamp_secs: base,
                percentage: 10.0,
                charging: false,
                energy_rate_w: 8.0,
            },
            now,
        )
        .expect("record stale");

        // Two samples in the same hour aggregate into one hourly bucket.
        let h1 = now - 2 * SECONDS_PER_HOUR;
        svc.record_usage_sample(
            BatteryUsageSample {
                timestamp_secs: h1,
                percentage: 60.0,
                charging: true,
                energy_rate_w: 25.0,
            },
            now,
        )
        .expect("record h1a");
        let buckets = svc
            .record_usage_sample(
                BatteryUsageSample {
                    timestamp_secs: h1 + 600,
                    percentage: 80.0,
                    charging: true,
                    energy_rate_w: 25.0,
                },
                now,
            )
            .expect("record h1b");

        assert_eq!(buckets.len(), 1);
        assert_eq!(buckets[0].sample_count, 2);
        assert!((buckets[0].avg_percentage - 70.0).abs() < 1e-6);
        assert!(buckets[0].charging);
        assert!(usage_path.is_file());

        // Reloading from disk preserves persisted samples.
        let reloaded = BatteryUsageHistory::load(&usage_path);
        assert_eq!(reloaded.samples.len(), 2);
    }

    #[test]
    fn record_sample_rejects_non_finite_percentage_on_empty_and_populated_history() {
        let dir = tempfile::tempdir().expect("tempdir");
        let usage_path = dir.path().join("battery/usage.json");
        let now: u64 = 1_700_100_000;
        let h1 = (now / SECONDS_PER_HOUR) * SECONDS_PER_HOUR;

        // Empty history rejects NaN, +Inf, and -Inf without mutating or poisoning JSON.
        let mut history = BatteryUsageHistory::default();
        for bad_pct in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let accepted = history.record_sample(
                BatteryUsageSample {
                    timestamp_secs: h1,
                    percentage: bad_pct,
                    charging: false,
                    energy_rate_w: 10.0,
                },
                now,
            );
            assert!(!accepted);
            assert!(history.samples.is_empty());
            assert!(history.hourly_buckets(now).is_empty());
        }
        history.save_atomic(&usage_path).expect("save empty");
        assert!(BatteryUsageHistory::load(&usage_path).samples.is_empty());

        // Populated history preserves valid samples and finite hourly buckets after bad samples.
        assert!(history.record_sample(
            BatteryUsageSample {
                timestamp_secs: h1,
                percentage: 60.0,
                charging: false,
                energy_rate_w: 12.0,
            },
            now,
        ));
        assert!(history.record_sample(
            BatteryUsageSample {
                timestamp_secs: h1 + 300,
                percentage: 80.0,
                charging: true,
                energy_rate_w: 24.0,
            },
            now,
        ));

        for (idx, bad_pct) in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY]
            .into_iter()
            .enumerate()
        {
            let accepted = history.record_sample(
                BatteryUsageSample {
                    timestamp_secs: h1 + 600 + (idx as u64) * 60,
                    percentage: bad_pct,
                    charging: false,
                    energy_rate_w: 15.0,
                },
                now,
            );
            assert!(!accepted);
        }

        assert_eq!(history.samples.len(), 2);
        let buckets = history.hourly_buckets(now);
        assert_eq!(buckets.len(), 1);
        assert_eq!(buckets[0].sample_count, 2);
        assert!(buckets[0].avg_percentage.is_finite());
        assert!(buckets[0].min_percentage.is_finite());
        assert!(buckets[0].max_percentage.is_finite());
        assert!((0.0..=100.0).contains(&buckets[0].avg_percentage));
        assert!((buckets[0].avg_percentage - 70.0).abs() < 1e-6);
        assert!((buckets[0].min_percentage - 60.0).abs() < 1e-6);
        assert!((buckets[0].max_percentage - 80.0).abs() < 1e-6);

        history.save_atomic(&usage_path).expect("save populated");
        let raw = fs::read_to_string(&usage_path).expect("read json");
        assert!(
            !raw.contains("null"),
            "persisted JSON must not contain null: {raw}"
        );
        let reloaded = BatteryUsageHistory::load(&usage_path);
        assert_eq!(reloaded, history);
    }

    #[test]
    fn record_sample_clamps_out_of_range_finite_percentages() {
        let dir = tempfile::tempdir().expect("tempdir");
        let usage_path = dir.path().join("battery/usage.json");
        let now: u64 = 1_700_100_000;
        let h1 = (now / SECONDS_PER_HOUR) * SECONDS_PER_HOUR;

        let mut history = BatteryUsageHistory::default();
        assert!(history.record_sample(
            BatteryUsageSample {
                timestamp_secs: h1,
                percentage: -10.0,
                charging: false,
                energy_rate_w: 5.0,
            },
            now,
        ));
        assert!(history.record_sample(
            BatteryUsageSample {
                timestamp_secs: h1 + 120,
                percentage: 150.0,
                charging: true,
                energy_rate_w: 20.0,
            },
            now,
        ));

        assert_eq!(history.samples.len(), 2);
        assert!((history.samples[0].percentage - 0.0).abs() < 1e-6);
        assert!((history.samples[1].percentage - 100.0).abs() < 1e-6);

        let buckets = history.hourly_buckets(now);
        assert_eq!(buckets.len(), 1);
        assert_eq!(buckets[0].sample_count, 2);
        assert!((buckets[0].min_percentage - 0.0).abs() < 1e-6);
        assert!((buckets[0].max_percentage - 100.0).abs() < 1e-6);
        assert!((buckets[0].avg_percentage - 50.0).abs() < 1e-6);

        history.save_atomic(&usage_path).expect("save clamped");
        let reloaded = BatteryUsageHistory::load(&usage_path);
        assert_eq!(reloaded, history);
    }

    #[test]
    fn record_sample_normalizes_non_finite_energy_rate_for_json_roundtrip() {
        let dir = tempfile::tempdir().expect("tempdir");
        let usage_path = dir.path().join("battery/usage.json");
        let now: u64 = 1_700_100_000;
        let h1 = (now / SECONDS_PER_HOUR) * SECONDS_PER_HOUR;

        let mut history = BatteryUsageHistory::default();
        for (idx, bad_rate) in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY]
            .into_iter()
            .enumerate()
        {
            assert!(history.record_sample(
                BatteryUsageSample {
                    timestamp_secs: h1 + (idx as u64) * 60,
                    percentage: 55.0 + (idx as f64) * 10.0,
                    charging: false,
                    energy_rate_w: bad_rate,
                },
                now,
            ));
        }

        assert_eq!(history.samples.len(), 3);
        for sample in &history.samples {
            assert!(sample.energy_rate_w.is_finite());
            assert!((sample.energy_rate_w - 0.0).abs() < 1e-6);
        }

        history
            .save_atomic(&usage_path)
            .expect("save sanitized energy rates");
        let raw = fs::read_to_string(&usage_path).expect("read json");
        assert!(
            !raw.contains("null"),
            "persisted JSON must not contain null: {raw}"
        );
        let reloaded = BatteryUsageHistory::load(&usage_path);
        assert_eq!(reloaded, history);
    }

    #[test]
    fn hourly_buckets_and_save_atomic_sanitize_directly_inserted_non_finite_samples() {
        let dir = tempfile::tempdir().expect("tempdir");
        let usage_path = dir.path().join("battery/usage.json");
        let now: u64 = 1_700_100_000;
        let h1 = (now / SECONDS_PER_HOUR) * SECONDS_PER_HOUR;

        let history = BatteryUsageHistory {
            samples: vec![
                BatteryUsageSample {
                    timestamp_secs: h1,
                    percentage: 40.0,
                    charging: false,
                    energy_rate_w: f64::NAN,
                },
                BatteryUsageSample {
                    timestamp_secs: h1 + 60,
                    percentage: f64::NAN,
                    charging: false,
                    energy_rate_w: 10.0,
                },
                BatteryUsageSample {
                    timestamp_secs: h1 + 120,
                    percentage: f64::INFINITY,
                    charging: true,
                    energy_rate_w: 10.0,
                },
                BatteryUsageSample {
                    timestamp_secs: h1 + 180,
                    percentage: 120.0,
                    charging: true,
                    energy_rate_w: f64::NEG_INFINITY,
                },
            ],
        };

        let buckets = history.hourly_buckets(now);
        assert_eq!(buckets.len(), 1);
        assert_eq!(buckets[0].sample_count, 2);
        assert!((buckets[0].min_percentage - 40.0).abs() < 1e-6);
        assert!((buckets[0].max_percentage - 100.0).abs() < 1e-6);
        assert!((buckets[0].avg_percentage - 70.0).abs() < 1e-6);

        history.save_atomic(&usage_path).expect("save sanitized");
        let reloaded = BatteryUsageHistory::load(&usage_path);
        assert_eq!(reloaded.samples.len(), 2);
        assert!((reloaded.samples[0].percentage - 40.0).abs() < 1e-6);
        assert!((reloaded.samples[0].energy_rate_w - 0.0).abs() < 1e-6);
        assert!((reloaded.samples[1].percentage - 100.0).abs() < 1e-6);
        assert!((reloaded.samples[1].energy_rate_w - 0.0).abs() < 1e-6);
    }

    #[test]
    fn save_atomic_clamps_directly_inserted_out_of_range_finite_percentages() {
        let dir = tempfile::tempdir().expect("tempdir");
        let usage_path = dir.path().join("battery/usage.json");
        let h1: u64 = (1_700_100_000 / SECONDS_PER_HOUR) * SECONDS_PER_HOUR;

        let history = BatteryUsageHistory {
            samples: vec![
                BatteryUsageSample {
                    timestamp_secs: h1,
                    percentage: -10.0,
                    charging: false,
                    energy_rate_w: 8.5,
                },
                BatteryUsageSample {
                    timestamp_secs: h1 + 60,
                    percentage: 120.0,
                    charging: true,
                    energy_rate_w: 19.0,
                },
            ],
        };

        history
            .save_atomic(&usage_path)
            .expect("save clamped finite samples");
        let raw = fs::read_to_string(&usage_path).expect("read persisted json");
        let persisted: BatteryUsageHistory =
            serde_json::from_str(&raw).expect("parse persisted json directly");
        assert_eq!(persisted.samples.len(), 2);
        assert!((persisted.samples[0].percentage - 0.0).abs() < 1e-6);
        assert!((persisted.samples[0].energy_rate_w - 8.5).abs() < 1e-6);
        assert!((persisted.samples[1].percentage - 100.0).abs() < 1e-6);
        assert!((persisted.samples[1].energy_rate_w - 19.0).abs() < 1e-6);
    }

    #[test]
    fn power_service_and_should_persist_reject_non_finite_samples() {
        let now: u64 = 1_700_100_000;
        let h1 = (now / SECONDS_PER_HOUR) * SECONDS_PER_HOUR;

        for bad_pct in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let bad_sample = BatteryUsageSample {
                timestamp_secs: h1 + 600,
                percentage: bad_pct,
                charging: true,
                energy_rate_w: 10.0,
            };
            assert!(!should_persist_usage_sample(None, &bad_sample));
            assert!(!should_persist_usage_sample(
                Some((h1, 50.0, false)),
                &bad_sample
            ));
        }

        let dir = tempfile::tempdir().expect("tempdir");
        let usage_path = dir.path().join("battery/usage.json");
        let svc = PowerService::with_usage_path(usage_path.clone());

        // Non-finite samples on an empty service leave history empty and do not write a file.
        for bad_pct in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let buckets = svc
                .record_usage_sample(
                    BatteryUsageSample {
                        timestamp_secs: h1,
                        percentage: bad_pct,
                        charging: false,
                        energy_rate_w: 10.0,
                    },
                    now,
                )
                .expect("ignore bad sample on empty service");
            assert!(buckets.is_empty());
        }
        assert!(!usage_path.exists());

        // Valid sample persists cleanly.
        let buckets = svc
            .record_usage_sample(
                BatteryUsageSample {
                    timestamp_secs: h1,
                    percentage: 72.0,
                    charging: false,
                    energy_rate_w: 14.0,
                },
                now,
            )
            .expect("record valid sample");
        assert_eq!(buckets.len(), 1);
        assert!((buckets[0].avg_percentage - 72.0).abs() < 1e-6);

        // Non-finite samples after valid history keep buckets and persisted JSON intact.
        for bad_pct in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let buckets = svc
                .record_usage_sample(
                    BatteryUsageSample {
                        timestamp_secs: h1 + 300,
                        percentage: bad_pct,
                        charging: true,
                        energy_rate_w: f64::NAN,
                    },
                    now,
                )
                .expect("ignore bad sample on populated service");
            assert_eq!(buckets.len(), 1);
            assert_eq!(buckets[0].sample_count, 1);
            assert!((buckets[0].avg_percentage - 72.0).abs() < 1e-6);
        }

        let reloaded = BatteryUsageHistory::load(&usage_path);
        assert_eq!(reloaded.samples.len(), 1);
        assert!((reloaded.samples[0].percentage - 72.0).abs() < 1e-6);
    }

    #[test]
    fn prop_f64_rejects_non_finite_dbus_values() {
        let mut map: HashMap<String, OwnedValue> = HashMap::new();
        map.insert("finite".to_owned(), OwnedValue::from(42.5_f64));
        map.insert("nan".to_owned(), OwnedValue::from(f64::NAN));
        map.insert("inf".to_owned(), OwnedValue::from(f64::INFINITY));
        map.insert("neg_inf".to_owned(), OwnedValue::from(f64::NEG_INFINITY));

        assert_eq!(prop_f64(&map, "finite"), Some(42.5));
        assert_eq!(prop_f64(&map, "nan"), None);
        assert_eq!(prop_f64(&map, "inf"), None);
        assert_eq!(prop_f64(&map, "neg_inf"), None);
        assert_eq!(prop_f64(&map, "missing"), None);
    }
}
