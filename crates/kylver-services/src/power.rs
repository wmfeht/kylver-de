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

const FULL_CHARGE_THRESHOLD_PERCENT: u8 = 100;
const SYSFS_POWER_SUPPLY_ROOT: &str = "/sys/class/power_supply";
const CHARGE_CONTROL_END_THRESHOLD: &str = "charge_control_end_threshold";
const CHARGE_STOP_THRESHOLD: &str = "charge_stop_threshold";

const LOGIND_CALL_TIMEOUT: Duration = Duration::from_secs(5);

const SECONDS_PER_HOUR: u64 = 3_600;
const SECONDS_PER_DAY: u64 = 86_400;
const USAGE_PERSIST_MIN_INTERVAL_SECS: u64 = 60;
const USAGE_PERSIST_MIN_PCT_DELTA: f64 = 1.0;

/// User-initiated session or machine power transition action.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SessionPowerAction {
    /// Lock the active Wayland desktop session.
    Lock,
    /// End the active compositor session and return to the login greeter.
    Logout,
    /// Suspend the machine to RAM via `org.freedesktop.login1.Manager.Suspend`.
    Suspend,
    /// Reboot the machine via `org.freedesktop.login1.Manager.Reboot`.
    Reboot,
    /// Power off the machine via `org.freedesktop.login1.Manager.PowerOff`.
    Shutdown,
}

impl SessionPowerAction {
    /// Returns the canonical lowercase kebab-case wire/UI identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Lock => "lock",
            Self::Logout => "logout",
            Self::Suspend => "suspend",
            Self::Reboot => "reboot",
            Self::Shutdown => "shutdown",
        }
    }

    /// Parses a session or power action name case-insensitively (accepting common aliases such as
    /// `"poweroff"` / `"power-off"` for [`Self::Shutdown`]).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "lock" => Some(Self::Lock),
            "logout" | "log-out" | "log_out" | "signout" => Some(Self::Logout),
            "suspend" | "sleep" => Some(Self::Suspend),
            "reboot" | "restart" => Some(Self::Reboot),
            "shutdown" | "shut-down" | "poweroff" | "power-off" | "power_off" => {
                Some(Self::Shutdown)
            }
            _ => None,
        }
    }
}

/// Machine power-transition capabilities reported by `org.freedesktop.login1.Manager`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PowerCapabilities {
    /// Whether `CanSuspend()` permits suspending (`"yes"` or `"challenge"`).
    pub can_suspend: bool,
    /// Whether `CanReboot()` permits rebooting (`"yes"` or `"challenge"`).
    pub can_reboot: bool,
    /// Whether `CanPowerOff()` permits shutting down (`"yes"` or `"challenge"`).
    pub can_poweroff: bool,
}

impl PowerCapabilities {
    /// Returns a [`PowerCapabilities`] value with suspend, reboot, and poweroff all enabled.
    #[must_use]
    pub const fn all_allowed() -> Self {
        Self {
            can_suspend: true,
            can_reboot: true,
            can_poweroff: true,
        }
    }
}

/// Interprets a `systemd-logind` `Can*()` string reply (`"yes"`, `"challenge"`, `"no"`, `"na"`).
#[must_use]
pub fn logind_can_result_is_allowed(reply: &str) -> bool {
    matches!(
        reply.trim().to_ascii_lowercase().as_str(),
        "yes" | "challenge"
    )
}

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

/// Snapshot of Linux sysfs battery charge-threshold capability and state.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChargeLimitSnapshot {
    /// Whether a supported sysfs battery charge-threshold control file was discovered.
    pub supported: bool,
    /// Whether the current user has write permission to the sysfs threshold control file.
    pub writable: bool,
    /// Whether a charge limit below 100% is currently active (or armed while top-up is active).
    pub enabled: bool,
    /// Configured charge limit percentage (`50..=95`, default `80`).
    pub percent: u8,
    /// Minimum allowed charge limit percentage (`50`).
    pub min_percent: u8,
    /// Maximum allowed charge limit percentage (`95`).
    pub max_percent: u8,
    /// Whether a one-shot 100% top-up override is currently active.
    pub top_up_active: bool,
    /// Sysfs power-supply battery device directory name (e.g. `"BAT0"`), if discovered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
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

/// Resolves the default Kylver battery charge-limit persistence path
/// (`$XDG_STATE_HOME/kylver/battery/charge-limit.json` or
/// `~/.local/state/kylver/battery/charge-limit.json`).
#[must_use]
pub fn default_charge_limit_state_path() -> PathBuf {
    kylver_state_dir()
        .map(|d| d.join("battery/charge-limit.json"))
        .unwrap_or_else(|| std::env::temp_dir().join("kylver-battery-charge-limit.json"))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct PersistedChargeLimitState {
    #[serde(default = "default_saved_limit_percent")]
    saved_limit_percent: u8,
    #[serde(default)]
    top_up_active: bool,
}

const fn default_saved_limit_percent() -> u8 {
    DEFAULT_CHARGE_LIMIT_PERCENT
}

impl Default for PersistedChargeLimitState {
    fn default() -> Self {
        Self {
            saved_limit_percent: DEFAULT_CHARGE_LIMIT_PERCENT,
            top_up_active: false,
        }
    }
}

impl PersistedChargeLimitState {
    fn load(path: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        let mut parsed: Self = serde_json::from_str(&raw).unwrap_or_default();
        parsed.saved_limit_percent = clamp_charge_limit_percent(parsed.saved_limit_percent);
        parsed
    }

    fn save_atomic(&self, path: &Path) -> Result<(), ServiceError> {
        let normalized = Self {
            saved_limit_percent: clamp_charge_limit_percent(self.saved_limit_percent),
            top_up_active: self.top_up_active,
        };
        let data = serde_json::to_vec_pretty(&normalized)?;
        write_file_atomic_private(path, &data)?;
        Ok(())
    }
}

const fn clamp_charge_limit_percent(percent: u8) -> u8 {
    if percent < MIN_CHARGE_LIMIT_PERCENT {
        MIN_CHARGE_LIMIT_PERCENT
    } else if percent > MAX_CHARGE_LIMIT_PERCENT {
        MAX_CHARGE_LIMIT_PERCENT
    } else {
        percent
    }
}

struct ChargeThresholdTarget {
    device: String,
    attr_name: &'static str,
    path: PathBuf,
}

fn is_safe_power_supply_dir(power_supply_root: &Path, entry_path: &Path) -> bool {
    let Ok(sym_meta) = fs::symlink_metadata(entry_path) else {
        return false;
    };
    if sym_meta.file_type().is_symlink() {
        let Ok(canonical_entry) = fs::canonicalize(entry_path) else {
            return false;
        };
        if !canonical_entry.is_dir() {
            return false;
        }
        if power_supply_root == Path::new(SYSFS_POWER_SUPPLY_ROOT) {
            canonical_entry.starts_with(Path::new("/sys"))
        } else {
            fs::canonicalize(power_supply_root)
                .is_ok_and(|canonical_root| canonical_entry.starts_with(&canonical_root))
        }
    } else {
        sym_meta.file_type().is_dir()
    }
}

fn is_safe_regular_sysfs_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file())
}

fn find_charge_threshold_target(power_supply_root: &Path) -> Option<ChargeThresholdTarget> {
    let mut candidates: Vec<(String, PathBuf)> = fs::read_dir(power_supply_root)
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().to_str()?.to_owned();
            if !name.starts_with("BAT") {
                return None;
            }
            let path = entry.path();
            if is_safe_power_supply_dir(power_supply_root, &path) {
                Some((name, path))
            } else {
                None
            }
        })
        .collect();
    candidates.sort_by(|a, b| a.0.cmp(&b.0));

    for (device, dir) in candidates {
        for attr_name in [CHARGE_CONTROL_END_THRESHOLD, CHARGE_STOP_THRESHOLD] {
            let path = dir.join(attr_name);
            if is_safe_regular_sysfs_file(&path) {
                return Some(ChargeThresholdTarget {
                    device,
                    attr_name,
                    path,
                });
            }
        }
    }
    None
}

fn probe_sysfs_writable(path: &Path) -> bool {
    if !is_safe_regular_sysfs_file(path) {
        return false;
    }
    fs::OpenOptions::new().write(true).open(path).is_ok()
}

fn read_sysfs_threshold_value(path: &Path) -> Option<u8> {
    if !is_safe_regular_sysfs_file(path) {
        return None;
    }
    fs::read_to_string(path).ok()?.trim().parse::<u8>().ok()
}

fn write_sysfs_threshold_value(
    target: &ChargeThresholdTarget,
    raw_value: u8,
) -> Result<(), ServiceError> {
    if !is_safe_regular_sysfs_file(&target.path) {
        return Err(ServiceError::Config(format!(
            "battery charge threshold file `{}` is not a regular file",
            target.path.display()
        )));
    }
    let mut file = fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(&target.path)
        .map_err(|err| {
            if err.kind() == std::io::ErrorKind::PermissionDenied {
                ServiceError::PermissionDenied(format!(
                    "{} requires udev rule or pkexec helper",
                    target.attr_name
                ))
            } else {
                ServiceError::Io(err)
            }
        })?;
    let payload = format!("{raw_value}\n");
    file.write_all(payload.as_bytes()).map_err(|err| {
        if err.kind() == std::io::ErrorKind::PermissionDenied {
            ServiceError::PermissionDenied(format!(
                "{} requires udev rule or pkexec helper",
                target.attr_name
            ))
        } else {
            ServiceError::Io(err)
        }
    })?;
    Ok(())
}

/// Reads the current battery charge-threshold state from the live Linux sysfs root
/// (`/sys/class/power_supply`) and default persisted state file.
#[must_use]
pub fn read_charge_limit() -> ChargeLimitSnapshot {
    let state_path = default_charge_limit_state_path();
    read_charge_limit_in(Path::new(SYSFS_POWER_SUPPLY_ROOT), Some(&state_path))
}

/// Deterministic helper reading battery charge-threshold state from `power_supply_root`
/// (`BAT*/charge_control_end_threshold`, falling back to `BAT*/charge_stop_threshold`) and
/// optional persisted `state_file` (`charge-limit.json`).
#[must_use]
pub fn read_charge_limit_in(
    power_supply_root: &Path,
    state_file: Option<&Path>,
) -> ChargeLimitSnapshot {
    let persisted = state_file
        .map(PersistedChargeLimitState::load)
        .unwrap_or_default();
    read_charge_limit_with_state(power_supply_root, &persisted)
}

fn read_charge_limit_with_state(
    power_supply_root: &Path,
    persisted: &PersistedChargeLimitState,
) -> ChargeLimitSnapshot {
    let saved_percent = clamp_charge_limit_percent(persisted.saved_limit_percent);
    let Some(target) = find_charge_threshold_target(power_supply_root) else {
        return ChargeLimitSnapshot {
            supported: false,
            writable: false,
            enabled: false,
            percent: saved_percent,
            min_percent: MIN_CHARGE_LIMIT_PERCENT,
            max_percent: MAX_CHARGE_LIMIT_PERCENT,
            top_up_active: false,
            device: None,
        };
    };

    let Some(raw_val) = read_sysfs_threshold_value(&target.path) else {
        return ChargeLimitSnapshot {
            supported: false,
            writable: false,
            enabled: false,
            percent: saved_percent,
            min_percent: MIN_CHARGE_LIMIT_PERCENT,
            max_percent: MAX_CHARGE_LIMIT_PERCENT,
            top_up_active: false,
            device: Some(target.device),
        };
    };

    let writable = probe_sysfs_writable(&target.path);
    let hw_uncapped = raw_val == 0 || raw_val >= FULL_CHARGE_THRESHOLD_PERCENT;

    let (enabled, percent, top_up_active) = if hw_uncapped {
        if persisted.top_up_active {
            (true, saved_percent, true)
        } else {
            (false, saved_percent, false)
        }
    } else {
        (true, clamp_charge_limit_percent(raw_val), false)
    };

    ChargeLimitSnapshot {
        supported: true,
        writable,
        enabled,
        percent,
        min_percent: MIN_CHARGE_LIMIT_PERCENT,
        max_percent: MAX_CHARGE_LIMIT_PERCENT,
        top_up_active,
        device: Some(target.device),
    }
}

/// Deterministic helper writing a battery charge threshold to the first supported `BAT*` device
/// under `power_supply_root` (`charge_control_end_threshold`, falling back to
/// `charge_stop_threshold`).
///
/// When `enabled` is `true`, writes `percent.clamp(50, 95)`. When `enabled` is `false`, writes
/// `100` to lift the threshold while returning `percent.clamp(50, 95)` in the snapshot.
///
/// # Errors
/// Returns [`ServiceError::PermissionDenied`] when sysfs denies write access,
/// [`ServiceError::Config`] when no supported battery threshold device exists, or
/// [`ServiceError::Io`] on other I/O errors.
pub fn write_charge_limit_in(
    power_supply_root: &Path,
    enabled: bool,
    percent: u8,
) -> Result<ChargeLimitSnapshot, ServiceError> {
    let target = find_charge_threshold_target(power_supply_root).ok_or_else(|| {
        ServiceError::Config("battery charge limit is not supported on this device".to_owned())
    })?;
    let clamped = clamp_charge_limit_percent(percent);
    let raw_target = if enabled {
        clamped
    } else {
        FULL_CHARGE_THRESHOLD_PERCENT
    };
    write_sysfs_threshold_value(&target, raw_target)?;
    Ok(ChargeLimitSnapshot {
        supported: true,
        writable: true,
        enabled,
        percent: clamped,
        min_percent: MIN_CHARGE_LIMIT_PERCENT,
        max_percent: MAX_CHARGE_LIMIT_PERCENT,
        top_up_active: false,
        device: Some(target.device),
    })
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

type PowerChangeCallback = Arc<dyn Fn(PowerSnapshot) + Send + Sync>;

struct ChargeLimitController {
    power_supply_root: Option<PathBuf>,
    state_path: Option<PathBuf>,
    state: PersistedChargeLimitState,
    awaiting_state_exit: Option<BatteryState>,
}

impl ChargeLimitController {
    fn new(power_supply_root: Option<PathBuf>, state_path: Option<PathBuf>) -> Self {
        let state_exists = state_path.as_deref().is_some_and(Path::is_file);
        let mut state = state_path
            .as_deref()
            .map(PersistedChargeLimitState::load)
            .unwrap_or_default();
        if let Some(root) = power_supply_root.as_deref() {
            let probed = read_charge_limit_with_state(root, &state);
            if probed.supported && probed.enabled && !probed.top_up_active {
                if !state_exists {
                    state.saved_limit_percent = clamp_charge_limit_percent(probed.percent);
                }
                state.top_up_active = false;
            }
        }
        Self {
            power_supply_root,
            state_path,
            state,
            awaiting_state_exit: None,
        }
    }

    fn read_snapshot(&mut self) -> Option<ChargeLimitSnapshot> {
        let root = self.power_supply_root.as_deref()?;
        let snap = read_charge_limit_with_state(root, &self.state);
        if snap.supported && snap.enabled && !snap.top_up_active && self.state.top_up_active {
            self.state.top_up_active = false;
            self.awaiting_state_exit = None;
        }
        Some(snap)
    }

    fn persist_if_configured(&self) -> Result<(), ServiceError> {
        if let Some(path) = self.state_path.as_deref() {
            self.state.save_atomic(path)?;
        }
        Ok(())
    }
}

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

    /// Reconfigures the sysfs `power_supply_root` and optional `charge_limit_state_path` on an
    /// existing service (useful for hermetic integration tests) and refreshes the cached
    /// [`ChargeLimitSnapshot`].
    pub fn set_charge_limit_paths(
        &self,
        power_supply_root: PathBuf,
        charge_limit_state_path: Option<PathBuf>,
    ) -> ChargeLimitSnapshot {
        let limit = {
            let mut controller =
                ChargeLimitController::new(Some(power_supply_root), charge_limit_state_path);
            let snap = controller.read_snapshot().unwrap_or_default();
            *self
                .inner
                .charge_limit
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = controller;
            snap
        };
        self.update_snapshot_charge_limit(limit.clone());
        limit
    }

    /// Re-reads the configured sysfs power-supply root and updates the cached
    /// [`ChargeLimitSnapshot`].
    #[must_use]
    pub fn refresh_charge_limit(&self) -> ChargeLimitSnapshot {
        let probed = {
            let mut guard = self
                .inner
                .charge_limit
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.read_snapshot()
        };
        match probed {
            Some(limit) => {
                self.update_snapshot_charge_limit(limit.clone());
                limit
            }
            None => self.snapshot().charge_limit,
        }
    }

    /// Enables or disables the battery charge threshold in sysfs and persists the saved limit
    /// atomically (`0600`).
    ///
    /// - When `enabled` is `false`, writes `100` to sysfs while preserving `saved_limit_percent`
    ///   and clearing `top_up_active`.
    /// - When `enabled` is `true`, restores `saved_limit_percent` (or writes `percent.clamp(50, 95)`
    ///   when `Some`) and clears `top_up_active`.
    ///
    /// # Errors
    /// Returns [`ServiceError::PermissionDenied`] when sysfs denies write access,
    /// [`ServiceError::Config`] when charge limiting is unsupported or offline, or
    /// [`ServiceError::Io`] / [`ServiceError::Json`] on persistence failure.
    pub fn set_charge_limit(
        &self,
        enabled: bool,
        percent: Option<u8>,
    ) -> Result<ChargeLimitSnapshot, ServiceError> {
        let updated = {
            let mut guard = self
                .inner
                .charge_limit
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let root = self.resolve_power_supply_root_locked(&guard)?;
            let target_percent = if enabled {
                percent.map_or(guard.state.saved_limit_percent, clamp_charge_limit_percent)
            } else {
                clamp_charge_limit_percent(guard.state.saved_limit_percent)
            };
            let written = write_charge_limit_in(&root, enabled, target_percent)?;
            if enabled {
                guard.state.saved_limit_percent = written.percent;
            }
            guard.state.top_up_active = false;
            guard.awaiting_state_exit = None;
            guard.persist_if_configured()?;
            written
        };
        self.update_snapshot_charge_limit(updated.clone());
        Ok(updated)
    }

    /// Temporarily lifts the battery charge threshold to `100%` for one charge cycle, persists
    /// `top_up_active = true`, and automatically re-arms `saved_limit_percent` once UPower
    /// transitions to [`BatteryState::FullyCharged`] or [`BatteryState::Discharging`].
    ///
    /// # Errors
    /// Returns [`ServiceError::PermissionDenied`] when sysfs denies write access,
    /// [`ServiceError::Config`] when charge limiting is unsupported or offline, or
    /// [`ServiceError::Io`] / [`ServiceError::Json`] on persistence failure.
    pub fn top_up_once(&self) -> Result<ChargeLimitSnapshot, ServiceError> {
        let current_state = self.snapshot().battery.state;
        let updated = {
            let mut guard = self
                .inner
                .charge_limit
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let root = self.resolve_power_supply_root_locked(&guard)?;
            let saved = clamp_charge_limit_percent(guard.state.saved_limit_percent);
            let written = write_charge_limit_in(&root, false, saved)?;
            guard.state.saved_limit_percent = saved;
            guard.state.top_up_active = true;
            guard.awaiting_state_exit = matches!(
                current_state,
                BatteryState::FullyCharged | BatteryState::Discharging
            )
            .then_some(current_state);
            guard.persist_if_configured()?;
            ChargeLimitSnapshot {
                supported: true,
                writable: true,
                enabled: true,
                percent: saved,
                min_percent: MIN_CHARGE_LIMIT_PERCENT,
                max_percent: MAX_CHARGE_LIMIT_PERCENT,
                top_up_active: true,
                device: written.device,
            }
        };
        self.update_snapshot_charge_limit(updated.clone());
        Ok(updated)
    }

    /// Cancels an active one-shot top-up, immediately re-arming `saved_limit_percent` in sysfs and
    /// clearing `top_up_active`.
    ///
    /// # Errors
    /// Returns [`ServiceError::PermissionDenied`] when sysfs denies write access,
    /// [`ServiceError::Config`] when charge limiting is unsupported or offline, or
    /// [`ServiceError::Io`] / [`ServiceError::Json`] on persistence failure.
    pub fn cancel_top_up(&self) -> Result<ChargeLimitSnapshot, ServiceError> {
        let updated = {
            let mut guard = self
                .inner
                .charge_limit
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let root = self.resolve_power_supply_root_locked(&guard)?;
            let saved = clamp_charge_limit_percent(guard.state.saved_limit_percent);
            let written = write_charge_limit_in(&root, true, saved)?;
            guard.state.saved_limit_percent = saved;
            guard.state.top_up_active = false;
            guard.awaiting_state_exit = None;
            guard.persist_if_configured()?;
            written
        };
        self.update_snapshot_charge_limit(updated.clone());
        Ok(updated)
    }

    /// Processes a UPower battery charge-state update and automatically re-arms the saved battery
    /// charge limit when `top_up_active` is set and `state` transitions to
    /// [`BatteryState::FullyCharged`] or [`BatteryState::Discharging`].
    ///
    /// Does not prematurely re-arm while [`BatteryState::Charging`],
    /// [`BatteryState::PendingCharge`], or [`BatteryState::Unknown`], nor while the EC has not yet
    /// exited the initial [`BatteryState::FullyCharged`] or [`BatteryState::Discharging`] state
    /// that was already present when [`Self::top_up_once`] was triggered.
    ///
    /// Returns `Ok(Some(snapshot))` when auto-rearm fired, or `Ok(None)` when no transition was
    /// required.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if re-arming the sysfs threshold or persisting state fails.
    pub fn on_battery_state_update(
        &self,
        state: BatteryState,
    ) -> Result<Option<ChargeLimitSnapshot>, ServiceError> {
        let rearmed = {
            let mut guard = self
                .inner
                .charge_limit
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !guard.state.top_up_active {
                guard.awaiting_state_exit = None;
                return Ok(None);
            }
            if guard.awaiting_state_exit == Some(state) {
                return Ok(None);
            }
            guard.awaiting_state_exit = None;
            if !matches!(
                state,
                BatteryState::FullyCharged | BatteryState::Discharging
            ) {
                return Ok(None);
            }
            let root = self.resolve_power_supply_root_locked(&guard)?;
            let saved = clamp_charge_limit_percent(guard.state.saved_limit_percent);
            let written = write_charge_limit_in(&root, true, saved)?;
            guard.state.top_up_active = false;
            guard.persist_if_configured()?;
            written
        };
        self.update_snapshot_charge_limit(rearmed.clone());
        Ok(Some(rearmed))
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

    fn resolve_power_supply_root_locked(
        &self,
        guard: &ChargeLimitController,
    ) -> Result<PathBuf, ServiceError> {
        if let Some(root) = guard.power_supply_root.as_ref() {
            return Ok(root.clone());
        }
        if self.inner.offline_mode.load(Ordering::Acquire) {
            return Err(ServiceError::Config(
                "battery charge limit is unavailable in offline mode".to_owned(),
            ));
        }
        Ok(PathBuf::from(SYSFS_POWER_SUPPLY_ROOT))
    }

    fn update_snapshot_charge_limit(&self, limit: ChargeLimitSnapshot) {
        let updated = {
            let mut guard = self
                .inner
                .snapshot
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.charge_limit == limit
                && guard.charge_limit_supported == limit.supported
                && guard.charge_limit_enabled == limit.enabled
                && guard.charge_limit_percent == limit.percent
                && guard.top_up_active == limit.top_up_active
            {
                None
            } else {
                guard.set_charge_limit_snapshot(limit);
                Some(guard.clone())
            }
        };
        if let Some(next) = updated {
            self.notify_change(next);
        }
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

    /// Returns the most recently probed (or configured) [`PowerCapabilities`].
    #[must_use]
    pub fn capabilities(&self) -> PowerCapabilities {
        *self
            .inner
            .capabilities
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Replaces cached [`PowerCapabilities`] directly (useful for headless tests).
    pub fn set_capabilities(&self, capabilities: PowerCapabilities) {
        *self
            .inner
            .capabilities
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = capabilities;
    }

    /// Returns all [`SessionPowerAction`]s recorded while running in [`Self::offline`] mode.
    #[must_use]
    pub fn recorded_session_actions(&self) -> Vec<SessionPowerAction> {
        self.inner
            .recorded_session_actions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Drains and returns all [`SessionPowerAction`]s recorded while running in [`Self::offline`]
    /// mode.
    #[must_use]
    pub fn take_recorded_session_actions(&self) -> Vec<SessionPowerAction> {
        std::mem::take(
            &mut *self
                .inner
                .recorded_session_actions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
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
        let on_change: PowerChangeCallback = Arc::new(on_change);
        *service
            .inner
            .on_change
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::clone(&on_change));
        service.inner.offline_mode.store(false, Ordering::Release);
        rt.spawn(async move {
            let init_svc = service.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let limit = {
                    let mut cl = init_svc
                        .inner
                        .charge_limit
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if cl.power_supply_root.is_none() {
                        let state_path = cl.state_path.clone();
                        *cl = ChargeLimitController::new(
                            Some(PathBuf::from(SYSFS_POWER_SUPPLY_ROOT)),
                            state_path,
                        );
                    }
                    cl.read_snapshot()
                };
                if let Some(limit) = limit {
                    init_svc.update_snapshot_charge_limit(limit);
                }
            })
            .await;

            let conn = match Connection::system().await {
                Ok(c) => c,
                Err(err) => {
                    tracing::debug!(error = %err, "system D-Bus unavailable; power service offline");
                    return;
                }
            };
            *service.inner.connection.lock().await = Some(conn.clone());

            let _ = service.probe_capabilities_with_conn(&conn).await;
            service.refresh_from_dbus(&conn).await;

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
                                service.refresh_from_dbus(&conn).await;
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
                                service.refresh_from_dbus(&conn).await;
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
                                service.refresh_from_dbus(&conn).await;
                            }
                            None => {
                                profiles_stream = None;
                            }
                        }
                    }
                    () = tokio::time::sleep(Duration::from_secs(30)) => {
                        if running.load(Ordering::Acquire) {
                            service.refresh_from_dbus(&conn).await;
                        }
                    }
                }
            }
            *service.inner.connection.lock().await = None;
        })
    }

    async fn refresh_from_dbus(&self, conn: &Connection) {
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
            ..PowerSnapshot::default()
        };

        let svc = self.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let _ = svc.apply_snapshot(next);
        })
        .await;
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

    /// Probes `org.freedesktop.login1.Manager` for `CanSuspend()`, `CanReboot()`, and
    /// `CanPowerOff()`, updating and returning the cached [`PowerCapabilities`].
    ///
    /// In [`Self::offline`] mode this returns the in-memory capabilities without touching D-Bus.
    pub async fn probe_capabilities(&self) -> PowerCapabilities {
        if self.inner.offline_mode.load(Ordering::Acquire) {
            return self.capabilities();
        }
        let conn = match self.system_connection().await {
            Ok(conn) => conn,
            Err(err) => {
                tracing::debug!(error = %err, "logind capability probe skipped: system D-Bus unavailable");
                return self.capabilities();
            }
        };
        self.probe_capabilities_with_conn(&conn).await
    }

    async fn probe_capabilities_with_conn(&self, conn: &Connection) -> PowerCapabilities {
        let probed = tokio::time::timeout(LOGIND_CALL_TIMEOUT, async {
            let proxy = Proxy::new(
                conn,
                LOGIND_BUS_NAME,
                LOGIND_OBJECT_PATH,
                LOGIND_MANAGER_INTERFACE,
            )
            .await
            .ok()?;
            let can_suspend = proxy
                .call::<_, _, String>("CanSuspend", &())
                .await
                .map(|reply| logind_can_result_is_allowed(&reply))
                .unwrap_or(false);
            let can_reboot = proxy
                .call::<_, _, String>("CanReboot", &())
                .await
                .map(|reply| logind_can_result_is_allowed(&reply))
                .unwrap_or(false);
            let can_poweroff = proxy
                .call::<_, _, String>("CanPowerOff", &())
                .await
                .map(|reply| logind_can_result_is_allowed(&reply))
                .unwrap_or(false);
            Some(PowerCapabilities {
                can_suspend,
                can_reboot,
                can_poweroff,
            })
        })
        .await
        .ok()
        .flatten();

        if let Some(caps) = probed {
            self.set_capabilities(caps);
            caps
        } else {
            self.capabilities()
        }
    }

    /// Executes a machine power transition (`Suspend`, `Reboot`, or `Shutdown`) natively over
    /// system D-Bus (`org.freedesktop.login1.Manager.{Suspend,Reboot,PowerOff}(true)`).
    ///
    /// When created via [`Self::offline`], deterministically records `action` in memory and
    /// returns `Ok(())` without touching D-Bus.
    ///
    /// # Errors
    /// Returns [`ServiceError::InvalidArgs`] if `Lock` or `Logout` is invoked in live mode (those
    /// transitions must be dispatched through the compositor Wayland protocol), or
    /// [`ServiceError::Dbus`] if `logind` rejects or times out.
    pub async fn execute_session_action(
        &self,
        action: SessionPowerAction,
    ) -> Result<(), ServiceError> {
        if self.inner.offline_mode.load(Ordering::Acquire) {
            self.inner
                .recorded_session_actions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(action);
            return Ok(());
        }

        let method = match action {
            SessionPowerAction::Suspend => "Suspend",
            SessionPowerAction::Reboot => "Reboot",
            SessionPowerAction::Shutdown => "PowerOff",
            SessionPowerAction::Lock | SessionPowerAction::Logout => {
                return Err(ServiceError::InvalidArgs(format!(
                    "session action `{}` must be executed via compositor Wayland transport, not logind",
                    action.as_str()
                )));
            }
        };

        let conn = self.system_connection().await?;
        tokio::time::timeout(LOGIND_CALL_TIMEOUT, async {
            let proxy = Proxy::new(
                &conn,
                LOGIND_BUS_NAME,
                LOGIND_OBJECT_PATH,
                LOGIND_MANAGER_INTERFACE,
            )
            .await
            .map_err(|err| {
                ServiceError::Dbus(format!("failed to create logind Manager proxy: {err}"))
            })?;
            proxy.call_method(method, &(true,)).await.map_err(|err| {
                ServiceError::Dbus(format!("logind Manager.{method}(true) failed: {err}"))
            })?;
            Ok(())
        })
        .await
        .map_err(|_| {
            ServiceError::Dbus(format!(
                "logind Manager.{method}(true) timed out after {}s",
                LOGIND_CALL_TIMEOUT.as_secs()
            ))
        })?
    }

    /// Suspends the machine via `org.freedesktop.login1.Manager.Suspend(true)` (or records
    /// [`SessionPowerAction::Suspend`] in offline mode).
    ///
    /// # Errors
    /// Returns [`ServiceError`] if `logind` rejects or times out.
    pub async fn suspend(&self) -> Result<(), ServiceError> {
        self.execute_session_action(SessionPowerAction::Suspend)
            .await
    }

    /// Reboots the machine via `org.freedesktop.login1.Manager.Reboot(true)` (or records
    /// [`SessionPowerAction::Reboot`] in offline mode).
    ///
    /// # Errors
    /// Returns [`ServiceError`] if `logind` rejects or times out.
    pub async fn reboot(&self) -> Result<(), ServiceError> {
        self.execute_session_action(SessionPowerAction::Reboot)
            .await
    }

    /// Powers off the machine via `org.freedesktop.login1.Manager.PowerOff(true)` (or records
    /// [`SessionPowerAction::Shutdown`] in offline mode).
    ///
    /// # Errors
    /// Returns [`ServiceError`] if `logind` rejects or times out.
    pub async fn power_off(&self) -> Result<(), ServiceError> {
        self.execute_session_action(SessionPowerAction::Shutdown)
            .await
    }

    async fn system_connection(&self) -> Result<Connection, ServiceError> {
        if let Some(existing) = self.inner.connection.lock().await.clone() {
            return Ok(existing);
        }
        let conn = Connection::system().await.map_err(|err| {
            ServiceError::Dbus(format!("failed to connect to system D-Bus: {err}"))
        })?;
        *self.inner.connection.lock().await = Some(conn.clone());
        Ok(conn)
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

    #[test]
    fn session_power_action_parsing_and_logind_can_replies() {
        for (action, tag) in [
            (SessionPowerAction::Lock, "lock"),
            (SessionPowerAction::Logout, "logout"),
            (SessionPowerAction::Suspend, "suspend"),
            (SessionPowerAction::Reboot, "reboot"),
            (SessionPowerAction::Shutdown, "shutdown"),
        ] {
            assert_eq!(action.as_str(), tag);
            assert_eq!(SessionPowerAction::parse(tag), Some(action));
            assert_eq!(
                SessionPowerAction::parse(&tag.to_ascii_uppercase()),
                Some(action)
            );
        }
        assert_eq!(
            SessionPowerAction::parse("poweroff"),
            Some(SessionPowerAction::Shutdown)
        );
        assert_eq!(
            SessionPowerAction::parse("power-off"),
            Some(SessionPowerAction::Shutdown)
        );
        assert_eq!(
            SessionPowerAction::parse("restart"),
            Some(SessionPowerAction::Reboot)
        );
        assert_eq!(SessionPowerAction::parse("unknown"), None);

        assert!(logind_can_result_is_allowed("yes"));
        assert!(logind_can_result_is_allowed("challenge"));
        assert!(logind_can_result_is_allowed("  YES "));
        assert!(!logind_can_result_is_allowed("no"));
        assert!(!logind_can_result_is_allowed("na"));
        assert!(!logind_can_result_is_allowed(""));
    }

    #[tokio::test]
    async fn offline_power_service_records_session_actions_and_capabilities() {
        let svc = PowerService::offline();
        assert_eq!(svc.capabilities(), PowerCapabilities::all_allowed());
        assert_eq!(
            svc.probe_capabilities().await,
            PowerCapabilities::all_allowed()
        );

        let custom_caps = PowerCapabilities {
            can_suspend: true,
            can_reboot: false,
            can_poweroff: true,
        };
        svc.set_capabilities(custom_caps);
        assert_eq!(svc.capabilities(), custom_caps);
        assert_eq!(svc.probe_capabilities().await, custom_caps);

        svc.suspend().await.expect("offline suspend");
        svc.reboot().await.expect("offline reboot");
        svc.power_off().await.expect("offline shutdown");
        svc.execute_session_action(SessionPowerAction::Logout)
            .await
            .expect("offline logout");

        assert_eq!(
            svc.recorded_session_actions(),
            vec![
                SessionPowerAction::Suspend,
                SessionPowerAction::Reboot,
                SessionPowerAction::Shutdown,
                SessionPowerAction::Logout,
            ]
        );
        let drained = svc.take_recorded_session_actions();
        assert_eq!(drained.len(), 4);
        assert!(svc.recorded_session_actions().is_empty());
    }

    #[tokio::test]
    async fn with_usage_path_stays_offline_and_records_session_actions_before_start() {
        let dir = tempfile::tempdir().expect("tempdir");
        let usage_path = dir.path().join("battery/usage.json");
        let svc = PowerService::with_usage_path(usage_path);

        // Before `start()` is invoked, `with_usage_path` must stay offline and never touch
        // the host system D-Bus for Suspend/Reboot/PowerOff or capability probing.
        assert_eq!(svc.probe_capabilities().await, PowerCapabilities::default());
        svc.suspend()
            .await
            .expect("pre-start suspend records offline");
        svc.reboot()
            .await
            .expect("pre-start reboot records offline");
        svc.power_off()
            .await
            .expect("pre-start shutdown records offline");

        assert_eq!(
            svc.recorded_session_actions(),
            vec![
                SessionPowerAction::Suspend,
                SessionPowerAction::Reboot,
                SessionPowerAction::Shutdown,
            ]
        );
    }

    #[test]
    fn detects_charge_limit_thresholds_deterministically_and_reports_unsupported_on_desktop() {
        // 1. Desktop (empty power_supply dir or AC-only) => supported = false.
        let desktop = tempfile::tempdir().expect("desktop tempdir");
        fs::create_dir_all(desktop.path().join("AC")).expect("mkdir AC");
        let desk_snap = read_charge_limit_in(desktop.path(), None);
        assert!(!desk_snap.supported);
        assert!(!desk_snap.writable);
        assert!(!desk_snap.enabled);
        assert_eq!(desk_snap.percent, DEFAULT_CHARGE_LIMIT_PERCENT);
        assert_eq!(desk_snap.min_percent, MIN_CHARGE_LIMIT_PERCENT);
        assert_eq!(desk_snap.max_percent, MAX_CHARGE_LIMIT_PERCENT);
        assert!(!desk_snap.top_up_active);
        assert_eq!(desk_snap.device, None);

        // 2. Standard `charge_control_end_threshold` preferred over ThinkPad `charge_stop_threshold`
        //    and `BAT0` preferred over `BAT1`.
        let laptop = tempfile::tempdir().expect("laptop tempdir");
        let bat1 = laptop.path().join("BAT1");
        let bat0 = laptop.path().join("BAT0");
        fs::create_dir_all(&bat1).expect("mkdir BAT1");
        fs::create_dir_all(&bat0).expect("mkdir BAT0");
        fs::write(bat1.join("charge_control_end_threshold"), "90\n").expect("write BAT1");
        fs::write(bat0.join("charge_stop_threshold"), "70\n").expect("write BAT0 stop");
        fs::write(bat0.join("charge_control_end_threshold"), "80\n").expect("write BAT0 end");

        let snap = read_charge_limit_in(laptop.path(), None);
        assert!(snap.supported);
        assert!(snap.writable);
        assert!(snap.enabled);
        assert_eq!(snap.percent, 80);
        assert_eq!(snap.device.as_deref(), Some("BAT0"));

        // 3. ThinkPad `charge_stop_threshold` fallback when `charge_control_end_threshold` is absent.
        let thinkpad = tempfile::tempdir().expect("thinkpad tempdir");
        let tp_bat = thinkpad.path().join("BAT0");
        fs::create_dir_all(&tp_bat).expect("mkdir BAT0");
        fs::write(tp_bat.join("charge_stop_threshold"), "75\n").expect("write stop threshold");

        let tp_snap = read_charge_limit_in(thinkpad.path(), None);
        assert!(tp_snap.supported);
        assert!(tp_snap.writable);
        assert!(tp_snap.enabled);
        assert_eq!(tp_snap.percent, 75);
        assert_eq!(tp_snap.device.as_deref(), Some("BAT0"));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_escaping_symlinks_for_battery_and_threshold_files() {
        use std::os::unix::fs::symlink;

        let outside = tempfile::tempdir().expect("outside tempdir");
        let outside_file = outside.path().join("secret");
        fs::write(&outside_file, "80\n").expect("write outside");

        let root = tempfile::tempdir().expect("root tempdir");
        let bat0 = root.path().join("BAT0");
        fs::create_dir_all(&bat0).expect("mkdir BAT0");
        symlink(&outside_file, bat0.join("charge_control_end_threshold")).expect("symlink attr");

        let snap = read_charge_limit_in(root.path(), None);
        assert!(!snap.supported);
        assert!(write_charge_limit_in(root.path(), true, 80).is_err());

        // Symlinked BAT1 directory escaping power_supply_root must also be ignored.
        let outside_bat = outside.path().join("fake_bat");
        fs::create_dir_all(&outside_bat).expect("mkdir outside bat");
        fs::write(outside_bat.join("charge_control_end_threshold"), "80\n").expect("write");
        symlink(&outside_bat, root.path().join("BAT1")).expect("symlink bat");

        let snap2 = read_charge_limit_in(root.path(), None);
        assert!(!snap2.supported);
    }

    #[test]
    fn charge_limit_enable_disable_clamping_and_persistence_reload() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ps_root = dir.path().join("power_supply");
        let bat0 = ps_root.join("BAT0");
        fs::create_dir_all(&bat0).expect("mkdir BAT0");
        let threshold_path = bat0.join("charge_control_end_threshold");
        fs::write(&threshold_path, "100\n").expect("write initial 100");
        let state_path = dir.path().join("state/battery/charge-limit.json");

        let svc =
            PowerService::with_charge_limit_paths(None, ps_root.clone(), Some(state_path.clone()));
        let initial = svc.snapshot();
        assert!(initial.charge_limit.supported);
        assert!(initial.charge_limit.writable);
        assert!(!initial.charge_limit.enabled);
        assert_eq!(initial.charge_limit.percent, 80);
        assert!(initial.charge_limit_supported);
        assert!(!initial.charge_limit_enabled);
        assert_eq!(initial.charge_limit_percent, 80);
        assert!(!initial.top_up_active);

        // Enable with clamping below min (30 -> 50) and above max (99 -> 95).
        let low = svc.set_charge_limit(true, Some(30)).expect("enable low");
        assert!(low.enabled);
        assert_eq!(low.percent, 50);
        assert_eq!(
            fs::read_to_string(&threshold_path).expect("read").trim(),
            "50"
        );

        let high = svc.set_charge_limit(true, Some(99)).expect("enable high");
        assert!(high.enabled);
        assert_eq!(high.percent, 95);
        assert_eq!(
            fs::read_to_string(&threshold_path).expect("read").trim(),
            "95"
        );

        // Set explicit 80%, then disable -> writes 100 while preserving saved_limit_percent = 80.
        let enabled = svc.set_charge_limit(true, Some(80)).expect("enable 80");
        assert!(enabled.enabled);
        assert_eq!(enabled.percent, 80);
        assert_eq!(
            fs::read_to_string(&threshold_path).expect("read").trim(),
            "80"
        );

        let disabled = svc.set_charge_limit(false, None).expect("disable");
        assert!(!disabled.enabled);
        assert_eq!(disabled.percent, 80);
        assert_eq!(
            fs::read_to_string(&threshold_path).expect("read").trim(),
            "100"
        );

        // Verify persisted file has strict 0600 permissions on Unix.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&state_path)
                .expect("state meta")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        // Reload a brand new PowerService instance from the persisted state file.
        let reloaded =
            PowerService::with_charge_limit_paths(None, ps_root.clone(), Some(state_path.clone()));
        let reloaded_snap = reloaded.snapshot();
        assert!(reloaded_snap.charge_limit.supported);
        assert!(!reloaded_snap.charge_limit.enabled);
        assert_eq!(reloaded_snap.charge_limit.percent, 80);

        // Re-enabling without specifying percent restores saved_limit_percent (80).
        let restored = reloaded
            .set_charge_limit(true, None)
            .expect("restore saved limit");
        assert!(restored.enabled);
        assert_eq!(restored.percent, 80);
        assert_eq!(
            fs::read_to_string(&threshold_path).expect("read").trim(),
            "80"
        );
    }

    #[test]
    fn top_up_once_and_auto_rearm_on_fully_charged_and_discharging() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ps_root = dir.path().join("power_supply");
        let bat0 = ps_root.join("BAT0");
        fs::create_dir_all(&bat0).expect("mkdir BAT0");
        let threshold_path = bat0.join("charge_control_end_threshold");
        fs::write(&threshold_path, "80\n").expect("write initial 80");
        let state_path = dir.path().join("state/battery/charge-limit.json");

        let svc =
            PowerService::with_charge_limit_paths(None, ps_root.clone(), Some(state_path.clone()));
        svc.set_charge_limit(true, Some(75)).expect("set 75");

        // Trigger top-up once: writes 100 and marks top_up_active = true.
        let top_up = svc.top_up_once().expect("top_up_once");
        assert!(top_up.supported);
        assert!(top_up.enabled);
        assert!(top_up.top_up_active);
        assert_eq!(top_up.percent, 75);
        assert_eq!(
            fs::read_to_string(&threshold_path).expect("read").trim(),
            "100"
        );
        assert!(svc.snapshot().top_up_active);

        // Must NOT prematurely re-arm while still Charging or PendingCharge.
        assert!(
            svc.on_battery_state_update(BatteryState::PendingCharge)
                .expect("pending charge")
                .is_none()
        );
        assert!(
            svc.on_battery_state_update(BatteryState::Charging)
                .expect("charging")
                .is_none()
        );
        assert_eq!(
            fs::read_to_string(&threshold_path).expect("read").trim(),
            "100"
        );
        assert!(svc.snapshot().top_up_active);

        // Transition to FullyCharged auto-rearms saved 75% limit and clears top_up_active.
        let rearmed = svc
            .on_battery_state_update(BatteryState::FullyCharged)
            .expect("fully charged")
            .expect("should auto-rearm");
        assert!(rearmed.enabled);
        assert!(!rearmed.top_up_active);
        assert_eq!(rearmed.percent, 75);
        assert_eq!(
            fs::read_to_string(&threshold_path).expect("read").trim(),
            "75"
        );
        assert!(!svc.snapshot().top_up_active);

        // Trigger top-up once again, then test Discharging via apply_snapshot().
        svc.top_up_once().expect("second top_up_once");
        assert_eq!(
            fs::read_to_string(&threshold_path).expect("read").trim(),
            "100"
        );
        let applied = svc.apply_snapshot(PowerSnapshot {
            available: true,
            on_battery: true,
            battery: BatterySnapshot {
                is_present: true,
                percentage: 92.0,
                state: BatteryState::Discharging,
                ..BatterySnapshot::default()
            },
            ..PowerSnapshot::default()
        });
        assert!(applied.charge_limit.enabled);
        assert!(!applied.charge_limit.top_up_active);
        assert!(!applied.top_up_active);
        assert_eq!(applied.charge_limit.percent, 75);
        assert_eq!(
            fs::read_to_string(&threshold_path).expect("read").trim(),
            "75"
        );

        // Cancel top-up explicitly before charge finishes.
        svc.top_up_once().expect("third top_up_once");
        assert!(svc.snapshot().top_up_active);
        let canceled = svc.cancel_top_up().expect("cancel_top_up");
        assert!(canceled.enabled);
        assert!(!canceled.top_up_active);
        assert_eq!(canceled.percent, 75);
        assert_eq!(
            fs::read_to_string(&threshold_path).expect("read").trim(),
            "75"
        );
    }

    #[cfg(unix)]
    #[test]
    fn readonly_sysfs_reports_not_writable_and_returns_permission_denied() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let ps_root = dir.path().join("power_supply");
        let bat0 = ps_root.join("BAT0");
        fs::create_dir_all(&bat0).expect("mkdir BAT0");
        let threshold_path = bat0.join("charge_control_end_threshold");
        fs::write(&threshold_path, "80\n").expect("write 80");
        fs::set_permissions(&threshold_path, fs::Permissions::from_mode(0o444))
            .expect("chmod 0444");

        let state_path = dir.path().join("state/battery/charge-limit.json");
        let probed = read_charge_limit_in(&ps_root, Some(&state_path));
        assert!(probed.supported);
        assert!(!probed.writable);
        assert!(probed.enabled);
        assert_eq!(probed.percent, 80);
        // Probing writable must not truncate or alter the sysfs file.
        assert_eq!(
            fs::read_to_string(&threshold_path).expect("read").trim(),
            "80"
        );

        let svc = PowerService::with_charge_limit_paths(None, ps_root.clone(), Some(state_path));
        let err = svc
            .set_charge_limit(false, None)
            .expect_err("write to 0444 must fail");
        match err {
            ServiceError::PermissionDenied(msg) => {
                assert!(
                    msg.contains(
                        "charge_control_end_threshold requires udev rule or pkexec helper"
                    ),
                    "unexpected permission error message: {msg}"
                );
            }
            other => panic!("expected ServiceError::PermissionDenied, got {other:?}"),
        }

        let top_up_err = svc
            .top_up_once()
            .expect_err("top_up_once on 0444 must fail");
        assert!(matches!(top_up_err, ServiceError::PermissionDenied(_)));

        // Restore write bit for clean teardown.
        fs::set_permissions(&threshold_path, fs::Permissions::from_mode(0o644))
            .expect("chmod 0644");
    }

    #[test]
    fn legacy_power_snapshot_json_deserializes_with_default_charge_limit() {
        let legacy = serde_json::json!({
            "available": true,
            "on_battery": true,
            "battery": BatterySnapshot::default(),
            "power_profiles": PowerProfileSnapshot::default(),
            "usage_24h": []
        });
        let parsed: PowerSnapshot =
            serde_json::from_value(legacy).expect("legacy PowerSnapshot JSON");
        assert!(parsed.available);
        assert!(parsed.on_battery);
        assert_eq!(parsed.charge_limit, ChargeLimitSnapshot::default());
        assert!(!parsed.charge_limit_supported);
        assert!(!parsed.charge_limit_enabled);
        assert_eq!(parsed.charge_limit_percent, 0);
        assert!(!parsed.top_up_active);
    }

    #[test]
    fn top_up_once_while_already_fully_charged_or_discharging_waits_for_state_exit() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ps_root = dir.path().join("power_supply");
        let bat0 = ps_root.join("BAT0");
        fs::create_dir_all(&bat0).expect("mkdir BAT0");
        let threshold_path = bat0.join("charge_control_end_threshold");
        fs::write(&threshold_path, "80\n").expect("write initial 80");
        let state_path = dir.path().join("state/battery/charge-limit.json");

        let svc = PowerService::with_charge_limit_paths(None, ps_root.clone(), Some(state_path));

        // Seed snapshot as FullyCharged (EC halted at 80% cap).
        svc.apply_snapshot(PowerSnapshot {
            available: true,
            on_battery: false,
            battery: BatterySnapshot {
                is_present: true,
                percentage: 80.0,
                state: BatteryState::FullyCharged,
                ..BatterySnapshot::default()
            },
            ..PowerSnapshot::default()
        });

        // 1. Trigger top_up_once while already FullyCharged.
        let top = svc.top_up_once().expect("top_up_once while FullyCharged");
        assert!(top.top_up_active);
        assert_eq!(
            fs::read_to_string(&threshold_path).expect("read").trim(),
            "100"
        );

        // Repeated FullyCharged updates before EC begins charging must NOT prematurely re-arm.
        assert!(
            svc.on_battery_state_update(BatteryState::FullyCharged)
                .expect("repeated FullyCharged")
                .is_none()
        );
        assert_eq!(
            fs::read_to_string(&threshold_path).expect("read").trim(),
            "100"
        );
        assert!(svc.snapshot().top_up_active);

        // Transition FullyCharged -> Charging clears awaiting_state_exit without re-arming.
        assert!(
            svc.on_battery_state_update(BatteryState::Charging)
                .expect("Charging after top_up")
                .is_none()
        );
        assert_eq!(
            fs::read_to_string(&threshold_path).expect("read").trim(),
            "100"
        );
        assert!(svc.snapshot().top_up_active);

        // Subsequent Charging -> FullyCharged re-arms 80%.
        let rearmed = svc
            .on_battery_state_update(BatteryState::FullyCharged)
            .expect("FullyCharged after Charging")
            .expect("should re-arm");
        assert!(!rearmed.top_up_active);
        assert_eq!(rearmed.percent, 80);
        assert_eq!(
            fs::read_to_string(&threshold_path).expect("read").trim(),
            "80"
        );

        // 2. Trigger top_up_once while FullyCharged, then directly unplug (FullyCharged -> Discharging) -> re-arms!
        svc.apply_snapshot(PowerSnapshot {
            available: true,
            on_battery: false,
            battery: BatterySnapshot {
                is_present: true,
                percentage: 80.0,
                state: BatteryState::FullyCharged,
                ..BatterySnapshot::default()
            },
            ..PowerSnapshot::default()
        });
        svc.top_up_once().expect("top_up_once before unplug");
        assert_eq!(
            fs::read_to_string(&threshold_path).expect("read").trim(),
            "100"
        );
        let rearmed_unplug = svc
            .on_battery_state_update(BatteryState::Discharging)
            .expect("Discharging from FullyCharged")
            .expect("should re-arm on unplug");
        assert!(!rearmed_unplug.top_up_active);
        assert_eq!(
            fs::read_to_string(&threshold_path).expect("read").trim(),
            "80"
        );

        // 3. Trigger top_up_once while already Discharging: repeated Discharging ignored; Charging -> Discharging re-arms.
        svc.apply_snapshot(PowerSnapshot {
            available: true,
            on_battery: true,
            battery: BatterySnapshot {
                is_present: true,
                percentage: 70.0,
                state: BatteryState::Discharging,
                ..BatterySnapshot::default()
            },
            ..PowerSnapshot::default()
        });
        svc.top_up_once().expect("top_up_once while Discharging");
        assert_eq!(
            fs::read_to_string(&threshold_path).expect("read").trim(),
            "100"
        );
        assert!(
            svc.on_battery_state_update(BatteryState::Discharging)
                .expect("repeated Discharging")
                .is_none()
        );
        assert!(svc.snapshot().top_up_active);
        assert!(
            svc.on_battery_state_update(BatteryState::Charging)
                .expect("plugged in Charging")
                .is_none()
        );
        assert!(svc.snapshot().top_up_active);
        let rearmed_after_charge = svc
            .on_battery_state_update(BatteryState::Discharging)
            .expect("Discharging after Charging")
            .expect("should re-arm after Charging -> Discharging");
        assert!(!rearmed_after_charge.top_up_active);
        assert_eq!(
            fs::read_to_string(&threshold_path).expect("read").trim(),
            "80"
        );
    }

    #[cfg(unix)]
    #[test]
    fn accepts_in_root_symlinked_battery_directory() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().expect("root tempdir");
        let target_dir = root.path().join("_devices/BAT0");
        fs::create_dir_all(&target_dir).expect("mkdir _devices/BAT0");
        let threshold = target_dir.join("charge_control_end_threshold");
        fs::write(&threshold, "80\n").expect("write 80");
        symlink("_devices/BAT0", root.path().join("BAT0")).expect("symlink in-root BAT0");

        let snap = read_charge_limit_in(root.path(), None);
        assert!(snap.supported);
        assert!(snap.writable);
        assert!(snap.enabled);
        assert_eq!(snap.percent, 80);
        assert_eq!(snap.device.as_deref(), Some("BAT0"));

        let written = write_charge_limit_in(root.path(), true, 75).expect("write in-root BAT0");
        assert!(written.enabled);
        assert_eq!(written.percent, 75);
        assert_eq!(fs::read_to_string(&threshold).expect("read").trim(), "75");
    }
}
