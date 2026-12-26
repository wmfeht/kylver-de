// SPDX-License-Identifier: MIT

use std::{fs, path::Path};

use kylver_core::{LidCloseAction, PowerButtonAction};
use serde::Deserialize;
use tracing::warn;

use crate::dpms::DrmLockPowerPolicy;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogindConfig {
    pub lock_on_sleep: bool,
    pub inhibit_lid_switch: bool,
    pub inhibit_power_key: bool,
}

impl Default for LogindConfig {
    fn default() -> Self {
        Self {
            lock_on_sleep: true,
            inhibit_lid_switch: true,
            inhibit_power_key: true,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ShellConfigLogindEnvelope {
    lock: PartialLogindLockTable,
}

#[derive(Debug, Deserialize)]
#[serde(default)]
struct PartialLogindLockTable {
    lock_on_sleep: bool,
    lid_close_action: LidCloseAction,
    power_button_action: PowerButtonAction,
}

impl Default for PartialLogindLockTable {
    fn default() -> Self {
        Self {
            lock_on_sleep: true,
            lid_close_action: LidCloseAction::LockAndSuspend,
            power_button_action: PowerButtonAction::ShowPowerMenu,
        }
    }
}

impl LogindConfig {
    #[must_use]
    pub const fn from_actions(
        lock_on_sleep: bool,
        lid_close_action: LidCloseAction,
        power_button_action: PowerButtonAction,
    ) -> Self {
        Self {
            lock_on_sleep,
            inhibit_lid_switch: !matches!(lid_close_action, LidCloseAction::Ignore),
            inhibit_power_key: !matches!(power_button_action, PowerButtonAction::Ignore),
        }
    }

    pub fn from_toml_str(raw: &str) -> Result<Self, toml::de::Error> {
        let parsed: ShellConfigLogindEnvelope = toml::from_str(raw)?;
        Ok(Self::from_actions(
            parsed.lock.lock_on_sleep,
            parsed.lock.lid_close_action,
            parsed.lock.power_button_action,
        ))
    }

    #[must_use]
    pub fn load_from_path(path: &Path) -> Self {
        if !path.is_file() {
            return Self::default();
        }
        let raw = match fs::read_to_string(path) {
            Ok(content) => content,
            Err(err) => {
                warn!(
                    path = %path.display(),
                    error = %err,
                    "failed to read shell.toml for logind inhibitor policy; using defaults"
                );
                return Self::default();
            }
        };
        match Self::from_toml_str(&raw) {
            Ok(cfg) => cfg,
            Err(err) => {
                warn!(
                    path = %path.display(),
                    error = %err,
                    "failed to parse [lock] in shell.toml for logind policy; using defaults"
                );
                Self::default()
            }
        }
    }

    #[must_use]
    pub fn load_default() -> Self {
        match DrmLockPowerPolicy::default_config_path() {
            Some(path) => Self::load_from_path(&path),
            None => Self::default(),
        }
    }

    #[must_use]
    pub const fn hardware_inhibit_what(&self) -> Option<&'static str> {
        inhibit_what_string(self.inhibit_lid_switch, self.inhibit_power_key)
    }
}

#[must_use]
pub const fn inhibit_what_string(
    inhibit_lid_switch: bool,
    inhibit_power_key: bool,
) -> Option<&'static str> {
    match (inhibit_lid_switch, inhibit_power_key) {
        (true, true) => Some("handle-lid-switch:handle-power-key"),
        (true, false) => Some("handle-lid-switch"),
        (false, true) => Some("handle-power-key"),
        (false, false) => None,
    }
}
