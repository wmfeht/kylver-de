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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdleMonitorConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(
        default = "default_screensaver_secs",
        alias = "screensaver",
        alias = "dim_secs"
    )]
    pub screensaver_secs: u64,
    #[serde(default = "default_dim_percent")]
    pub dim_percent: u32,
    #[serde(default = "default_dpms_secs", alias = "dpms", alias = "dpms_off_secs")]
    pub dpms_secs: u64,
    #[serde(default = "default_lock_secs", alias = "lock")]
    pub lock_secs: u64,
    #[serde(default = "default_suspend_secs", alias = "suspend")]
    pub suspend_secs: u64,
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

    pub fn from_json(raw: &str) -> Result<Self, ServiceError> {
        Ok(serde_json::from_str(raw)?)
    }

    #[must_use]
    pub fn timeout_ms(secs: u64) -> Option<u32> {
        if secs == 0 {
            return None;
        }
        let ms = secs.saturating_mul(1_000);
        Some(u32::try_from(ms).unwrap_or(u32::MAX))
    }

    #[must_use]
    pub const fn timeout_secs(&self, kind: IdleNotificationKind) -> u64 {
        match kind {
            IdleNotificationKind::Dim => self.screensaver_secs,
            IdleNotificationKind::Dpms => self.dpms_secs,
            IdleNotificationKind::Lock => self.lock_secs,
            IdleNotificationKind::Suspend => self.suspend_secs,
        }
    }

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

    #[must_use]
    pub const fn delay_after_first_idle(timeout_secs: u64, first_idle_secs: u64) -> u64 {
        if timeout_secs == 0 {
            return 0;
        }
        timeout_secs.saturating_sub(first_idle_secs)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppInhibitor {
    pub app: String,
    pub reason: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IdleTimersStatus {
    pub idle_monitor_rearm: bool,
    pub screensaver: bool,
    #[serde(default)]
    pub dpms: bool,
    pub lock: bool,
    #[serde(default)]
    pub suspend: bool,
    pub screensaver_launch_grace: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IdleProcessesStatus {
    pub screensaver: bool,
    pub lock: bool,
    pub wake: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IdleMonitorStatus {
    pub enabled: bool,
    pub stay_awake: bool,
    pub stay_awake_state_loaded: bool,
    pub stay_awake_state_path: String,
    pub app_inhibitors: Vec<AppInhibitor>,
    pub idle: bool,
    pub in_idle_cycle: bool,
    pub screensaver_started: bool,
    #[serde(default)]
    pub dimmed: bool,
    #[serde(default)]
    pub dpms_off: bool,
    #[serde(default)]
    pub locked: bool,
    pub screensaver: u64,
    #[serde(default)]
    pub dpms_secs: u64,
    pub lock: u64,
    #[serde(default)]
    pub suspend_secs: u64,
    #[serde(default)]
    pub dim_percent: u32,
    #[serde(default)]
    pub suspend_on_battery_only: bool,
    #[serde(default)]
    pub on_battery: bool,
    pub screensaver_delay: u64,
    pub lock_delay: u64,
    pub timers: IdleTimersStatus,
    pub processes: IdleProcessesStatus,
    pub last_event: String,
    pub last_event_at: String,
}

impl IdleMonitorStatus {
    pub fn to_json(&self) -> Result<String, ServiceError> {
        Ok(serde_json::to_string(self)?)
    }

    #[must_use]
    pub const fn is_inhibited(&self) -> bool {
        !self.enabled
    }
}
