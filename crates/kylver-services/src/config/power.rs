// SPDX-License-Identifier: MIT

use serde::{Deserialize, Serialize};

use super::{LidCloseAction, PowerButtonAction};
use crate::idle::{DEFAULT_LOCK_SECS, DEFAULT_SCREENSAVER_SECS};

/// Maximum configurable idle timeout in seconds (24 hours).
pub const MAX_IDLE_TIMEOUT_SECS: u64 = 86_400;
/// Default dimmed screen brightness percentage during idle dimming (`1..=100`).
pub const DEFAULT_IDLE_DIM_PERCENT: u32 = 20;
/// Minimum allowed idle dim brightness percentage (`1..=100`).
pub const MIN_IDLE_DIM_PERCENT: u32 = 1;
/// Maximum allowed idle dim brightness percentage (`1..=100`).
pub const MAX_IDLE_DIM_PERCENT: u32 = 100;
/// Default DPMS output power-off timeout in seconds (`0` disables).
pub const DEFAULT_DPMS_SECS: u64 = 300;
/// Default automatic system suspend timeout in seconds (`0` disables).
pub const DEFAULT_SUSPEND_SECS: u64 = 0;
/// Default battery charge threshold percentage (`50..=100`).
pub const DEFAULT_POWER_CHARGE_LIMIT_PCT: u8 = 80;
/// Minimum allowed battery charge threshold percentage (`50..=100`).
pub const MIN_POWER_CHARGE_LIMIT_PCT: u8 = 50;
/// Maximum allowed battery charge threshold percentage (`50..=100`).
pub const MAX_POWER_CHARGE_LIMIT_PCT: u8 = 100;

/// `[idle]` section of `~/.config/kylver/shell.toml`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct IdleConfig {
    /// Screensaver/dim timeout in seconds (`0` disables, clamped `0..=86400`; accepts `dim_secs`
    /// alias).
    #[serde(alias = "dim_secs")]
    pub screensaver_secs: u64,
    /// Target screen brightness percentage during idle dimming (`1..=100`, default `20`).
    pub dim_percent: u32,
    /// Display power-off (DPMS) timeout in seconds (`0` disables, clamped `0..=86400`, default
    /// `300`; accepts `dpms_off_secs` alias).
    #[serde(alias = "dpms_off_secs")]
    pub dpms_secs: u64,
    /// Screen lock timeout in seconds (`0` disables, clamped `0..=86400`, default `300`).
    pub lock_secs: u64,
    /// Automatic system suspend timeout in seconds (`0` disables, clamped `0..=86400`, default
    /// `0`).
    pub suspend_secs: u64,
    /// Restrict automatic idle suspend to battery power only (default `true`).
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
    /// Returns the dim/screensaver stage timeout in seconds (`0` disables).
    #[must_use]
    pub const fn dim_secs(&self) -> u64 {
        self.screensaver_secs
    }

    /// Updates the dim/screensaver stage timeout in seconds (`0` disables).
    pub const fn set_dim_secs(&mut self, secs: u64) {
        self.screensaver_secs = secs;
    }

    /// Returns the legacy screensaver stage timeout in seconds (alias for [`Self::dim_secs`]).
    #[must_use]
    pub const fn screensaver_secs(&self) -> u64 {
        self.screensaver_secs
    }

    /// Returns the DPMS output power-off stage timeout in seconds (`0` disables).
    #[must_use]
    pub const fn dpms_off_secs(&self) -> u64 {
        self.dpms_secs
    }

    /// Updates the DPMS output power-off stage timeout in seconds (`0` disables).
    pub const fn set_dpms_off_secs(&mut self, secs: u64) {
        self.dpms_secs = secs;
    }

    /// Returns a normalized copy with timeouts clamped to `0..=86400` seconds and `dim_percent`
    /// clamped to `1..=100`.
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

/// Action triggered by a hardware power event (lid close or power button) under `[power]`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PowerTriggerAction {
    /// Take no action.
    Nothing,
    /// Lock the active desktop session.
    Lock,
    /// Suspend the machine to RAM.
    Suspend,
    /// Hibernate the machine to disk.
    Hibernate,
    /// Shut down the machine cleanly.
    Shutdown,
    /// Prompt the user with the interactive power menu.
    #[default]
    Ask,
}

impl PowerTriggerAction {
    /// Returns the canonical kebab-case config/wire representation.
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

/// `[power]` section of `~/.config/kylver/shell.toml`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PowerPolicyConfig {
    /// Action triggered when the laptop lid closes on battery power (default
    /// [`PowerTriggerAction::Suspend`]).
    pub lid_close_battery: PowerTriggerAction,
    /// Action triggered when the laptop lid closes on AC power (default
    /// [`PowerTriggerAction::Lock`]).
    pub lid_close_ac: PowerTriggerAction,
    /// Action triggered when the hardware power button is pressed (default
    /// [`PowerTriggerAction::Ask`]).
    pub power_button: PowerTriggerAction,
    /// Whether battery charge threshold limiting is enabled (default `false`).
    pub charge_limit_enabled: bool,
    /// Battery charge threshold percentage (`50..=100`, default `80`).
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
    /// Returns a normalized copy with `charge_limit_pct` clamped into `50..=100`.
    #[must_use]
    pub fn normalized(mut self) -> Self {
        self.charge_limit_pct = self
            .charge_limit_pct
            .clamp(MIN_POWER_CHARGE_LIMIT_PCT, MAX_POWER_CHARGE_LIMIT_PCT);
        self
    }
}

/// `[lock]` section of `~/.config/kylver/shell.toml`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LockConfig {
    /// Optional explicit Linux-PAM service name override (defaults to `None`, which auto-resolves
    /// `kylver-lock` then `login`). Blank strings normalize to `None`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pam_service: Option<String>,
    /// Lock the session automatically before system suspend (`PrepareForSleep`, default `true`;
    /// accepts `lock_before_suspend` alias).
    #[serde(alias = "lock_before_suspend")]
    pub lock_on_sleep: bool,
    /// Lock the session immediately when returning from another Linux VT (default `false`).
    pub lock_on_vt_return: bool,
    /// Allow hardware media and brightness keys (`XF86Audio*`, `XF86MonBrightness*`) while locked
    /// (default `true`).
    pub allow_media_keys: bool,
    /// Allow `Ctrl+Alt+F1..F12` VT switching while locked (default `true`).
    pub allow_vt_switch_while_locked: bool,
    /// Show the clock widget on the built-in lock screen (default `true`).
    pub show_clock: bool,
    /// Show the MPRIS now-playing media widget on the built-in lock screen (default `true`;
    /// accepts `show_media` alias).
    #[serde(alias = "show_media")]
    pub show_media_widget: bool,
    /// Blur the desktop wallpaper behind the built-in lock screen (default `true`).
    pub blur_wallpaper: bool,
    /// Show suspend/reboot/shutdown action pills on the built-in lock screen (default `true`).
    pub show_power_pills: bool,
    /// Action triggered when a laptop lid is closed (default [`LidCloseAction::LockAndSuspend`]).
    pub lid_close_action: LidCloseAction,
    /// Action triggered when the hardware power button is pressed (default
    /// [`PowerButtonAction::ShowPowerMenu`]).
    pub power_button_action: PowerButtonAction,
}

/// Alias for [`LockConfig`] matching Component 09 lock-screen settings terminology.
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
    /// Returns whether the lock screen shows the MPRIS media widget (alias for
    /// [`Self::show_media_widget`]).
    #[must_use]
    pub const fn show_media(&self) -> bool {
        self.show_media_widget
    }

    /// Returns whether the session locks automatically before suspend (alias for
    /// [`Self::lock_on_sleep`]).
    #[must_use]
    pub const fn lock_before_suspend(&self) -> bool {
        self.lock_on_sleep
    }

    /// Returns a normalized copy with `pam_service` trimmed and blank strings collapsed to `None`.
    #[must_use]
    pub fn normalized(mut self) -> Self {
        self.pam_service = self
            .pam_service
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        self
    }
}
