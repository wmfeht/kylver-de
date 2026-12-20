// SPDX-License-Identifier: MIT

use super::*;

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

    const fn earlier_timeout(candidate: u64, current: u64) -> bool {
        candidate > 0 && (current == 0 || candidate < current)
    }

    pub(super) fn timers_changed(&self, next: &Self) -> bool {
        self.enabled != next.enabled
            || self.screensaver_secs != next.screensaver_secs
            || self.dpms_secs != next.dpms_secs
            || self.lock_secs != next.lock_secs
            || self.suspend_secs != next.suspend_secs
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
            if Self::earlier_timeout(val, best) {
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
