// SPDX-License-Identifier: MIT

use super::*;

const FULL_CHARGE_THRESHOLD_PERCENT: u8 = 100;
pub(super) const SYSFS_POWER_SUPPLY_ROOT: &str = "/sys/class/power_supply";
const CHARGE_CONTROL_END_THRESHOLD: &str = "charge_control_end_threshold";
const CHARGE_STOP_THRESHOLD: &str = "charge_stop_threshold";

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

pub(super) struct ChargeLimitController {
    power_supply_root: Option<PathBuf>,
    state_path: Option<PathBuf>,
    state: PersistedChargeLimitState,
    awaiting_state_exit: Option<BatteryState>,
}

impl ChargeLimitController {
    pub(super) fn new(power_supply_root: Option<PathBuf>, state_path: Option<PathBuf>) -> Self {
        let state_exists = state_path.as_deref().is_some_and(Path::is_file);
        let mut state = state_path
            .as_deref()
            .map(PersistedChargeLimitState::load)
            .unwrap_or_default();
        if let Some(root) = power_supply_root.as_deref() {
            let probed = read_charge_limit_with_state(root, &state);
            if probed.enforcing_limit() {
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

    pub(super) fn read_snapshot(&mut self) -> Option<ChargeLimitSnapshot> {
        let root = self.power_supply_root.as_deref()?;
        let snap = read_charge_limit_with_state(root, &self.state);
        if snap.enforcing_limit() && self.state.top_up_active {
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

impl ChargeLimitSnapshot {
    fn enforcing_limit(&self) -> bool {
        self.supported && self.enabled && !self.top_up_active
    }
}

impl PowerSnapshot {
    fn matches_charge_limit(&self, limit: &ChargeLimitSnapshot) -> bool {
        self.charge_limit == *limit
            && self.charge_limit_supported == limit.supported
            && self.charge_limit_enabled == limit.enabled
            && self.charge_limit_percent == limit.percent
            && self.top_up_active == limit.top_up_active
    }
}

impl PowerService {
    pub(super) fn initialize_charge_limit(&self) {
        let limit = {
            let mut cl = self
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
            self.update_snapshot_charge_limit(limit);
        }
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
            if guard.matches_charge_limit(&limit) {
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
}
