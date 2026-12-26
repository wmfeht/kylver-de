// SPDX-License-Identifier: MIT

use serde::{Deserialize, Serialize};

use super::{LidCloseAction, PowerButtonAction};
use crate::idle::{DEFAULT_LOCK_SECS, DEFAULT_SCREENSAVER_SECS};

pub const MAX_IDLE_TIMEOUT_SECS: u64 = 86_400;
pub const DEFAULT_IDLE_DIM_PERCENT: u32 = 20;
pub const MIN_IDLE_DIM_PERCENT: u32 = 1;
pub const MAX_IDLE_DIM_PERCENT: u32 = 100;
pub const DEFAULT_DPMS_SECS: u64 = 300;
pub const DEFAULT_SUSPEND_SECS: u64 = 0;
pub const DEFAULT_POWER_CHARGE_LIMIT_PCT: u8 = 80;
pub const MIN_POWER_CHARGE_LIMIT_PCT: u8 = 50;
pub const MAX_POWER_CHARGE_LIMIT_PCT: u8 = 100;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct IdleConfig {
    #[serde(alias = "dim_secs")]
    pub screensaver_secs: u64,
    pub dim_percent: u32,
    #[serde(alias = "dpms_off_secs")]
    pub dpms_secs: u64,
    pub lock_secs: u64,
    pub suspend_secs: u64,
    pub suspend_on_battery_only: bool,
}

impl Default for IdleConfig {
    fn default() -> Self {
        Self {
            screensaver_secs: DEFAULT_SCREENSAVER_SECS,
            dim_percent: DEFAULT_IDLE_DIM_PERCENT,
            dpms_secs: DEFAULT_DPMS_SECS,
            lock_secs: DEFAULT_LOCK_SECS,
            suspend_secs: DEFAULT_SUSPEND_SECS,
            suspend_on_battery_only: true,
        }
    }
}

impl IdleConfig {
    #[must_use]
    pub const fn dim_secs(&self) -> u64 {
        self.screensaver_secs
    }

    pub const fn set_dim_secs(&mut self, secs: u64) {
        self.screensaver_secs = secs;
    }

    #[must_use]
    pub const fn screensaver_secs(&self) -> u64 {
        self.screensaver_secs
    }

    #[must_use]
    pub const fn dpms_off_secs(&self) -> u64 {
        self.dpms_secs
    }

    pub const fn set_dpms_off_secs(&mut self, secs: u64) {
        self.dpms_secs = secs;
    }

    #[must_use]
    pub fn normalized(mut self) -> Self {
        self.screensaver_secs = self.screensaver_secs.min(MAX_IDLE_TIMEOUT_SECS);
        self.dim_percent = self
            .dim_percent
            .clamp(MIN_IDLE_DIM_PERCENT, MAX_IDLE_DIM_PERCENT);
        self.dpms_secs = self.dpms_secs.min(MAX_IDLE_TIMEOUT_SECS);
        self.lock_secs = self.lock_secs.min(MAX_IDLE_TIMEOUT_SECS);
        self.suspend_secs = self.suspend_secs.min(MAX_IDLE_TIMEOUT_SECS);
        self
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PowerTriggerAction {
    Nothing,
    Lock,
    Suspend,
    Hibernate,
    Shutdown,
    #[default]
    Ask,
}

impl PowerTriggerAction {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Nothing => "nothing",
            Self::Lock => "lock",
            Self::Suspend => "suspend",
            Self::Hibernate => "hibernate",
            Self::Shutdown => "shutdown",
            Self::Ask => "ask",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PowerPolicyConfig {
    pub lid_close_battery: PowerTriggerAction,
    pub lid_close_ac: PowerTriggerAction,
    pub power_button: PowerTriggerAction,
    pub charge_limit_enabled: bool,
    pub charge_limit_pct: u8,
}

impl Default for PowerPolicyConfig {
    fn default() -> Self {
        Self {
            lid_close_battery: PowerTriggerAction::Suspend,
            lid_close_ac: PowerTriggerAction::Lock,
            power_button: PowerTriggerAction::Ask,
            charge_limit_enabled: false,
            charge_limit_pct: DEFAULT_POWER_CHARGE_LIMIT_PCT,
        }
    }
}

impl PowerPolicyConfig {
    #[must_use]
    pub fn normalized(mut self) -> Self {
        self.charge_limit_pct = self
            .charge_limit_pct
            .clamp(MIN_POWER_CHARGE_LIMIT_PCT, MAX_POWER_CHARGE_LIMIT_PCT);
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LockConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pam_service: Option<String>,
    #[serde(alias = "lock_before_suspend")]
    pub lock_on_sleep: bool,
    pub lock_on_vt_return: bool,
    pub allow_media_keys: bool,
    pub allow_vt_switch_while_locked: bool,
    pub show_clock: bool,
    #[serde(alias = "show_media")]
    pub show_media_widget: bool,
    pub blur_wallpaper: bool,
    pub show_power_pills: bool,
    pub lid_close_action: LidCloseAction,
    pub power_button_action: PowerButtonAction,
}

pub type LockScreenConfig = LockConfig;

impl Default for LockConfig {
    fn default() -> Self {
        Self {
            pam_service: None,
            lock_on_sleep: true,
            lock_on_vt_return: false,
            allow_media_keys: true,
            allow_vt_switch_while_locked: true,
            show_clock: true,
            show_media_widget: true,
            blur_wallpaper: true,
            show_power_pills: true,
            lid_close_action: LidCloseAction::LockAndSuspend,
            power_button_action: PowerButtonAction::ShowPowerMenu,
        }
    }
}

impl LockConfig {
    #[must_use]
    pub const fn show_media(&self) -> bool {
        self.show_media_widget
    }

    #[must_use]
    pub const fn lock_before_suspend(&self) -> bool {
        self.lock_on_sleep
    }

    #[must_use]
    pub fn normalized(mut self) -> Self {
        self.pam_service = self
            .pam_service
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        self
    }
}
