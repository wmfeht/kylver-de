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

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct PartialLogindLockTable {
    lock_on_sleep: Option<bool>,
    lid_close_action: Option<LidCloseAction>,
    power_button_action: Option<PowerButtonAction>,
}

impl PartialLogindLockTable {
    fn apply_onto(self, cfg: &mut LogindConfig) {
        if let Some(lock_on_sleep) = self.lock_on_sleep {
            cfg.lock_on_sleep = lock_on_sleep;
        }
        if let Some(lid_close_action) = self.lid_close_action {
            cfg.inhibit_lid_switch = !matches!(lid_close_action, LidCloseAction::Ignore);
        }
        if let Some(power_button_action) = self.power_button_action {
            cfg.inhibit_power_key = !matches!(power_button_action, PowerButtonAction::Ignore);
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
        let mut cfg = Self::default();
        parsed.lock.apply_onto(&mut cfg);
        Ok(cfg)
    }

    fn apply_layer(&mut self, path: &Path) {
        if !path.is_file() {
            return;
        }
        let raw = match fs::read_to_string(path) {
            Ok(content) => content,
            Err(err) => {
                warn!(
                    path = %path.display(),
                    error = %err,
                    "failed to read config for logind inhibitor policy; keeping prior layer"
                );
                return;
            }
        };
        match toml::from_str::<ShellConfigLogindEnvelope>(&raw) {
            Ok(parsed) => parsed.lock.apply_onto(self),
            Err(err) => {
                warn!(
                    path = %path.display(),
                    error = %err,
                    "failed to parse [lock] for logind policy; keeping prior layer"
                );
            }
        }
    }

    #[must_use]
    pub fn load_from_path(path: &Path) -> Self {
        let mut cfg = Self::default();
        cfg.apply_layer(path);
        cfg
    }

    #[must_use]
    pub fn load_layered(paths: &[std::path::PathBuf]) -> Self {
        let mut cfg = Self::default();
        for path in paths {
            cfg.apply_layer(path);
        }
        cfg
    }

    #[must_use]
    pub fn load_default() -> Self {
        Self::load_layered(&DrmLockPowerPolicy::default_config_paths())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logind_config_layers_shell_and_kylver_toml() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let shell_toml = tmp.path().join("shell.toml");
        let kylver_toml = tmp.path().join("kylver.toml");
        let paths = [shell_toml.clone(), kylver_toml.clone()];

        std::fs::write(
            &shell_toml,
            "[lock]\nlock_on_sleep = false\npower_button_action = \"ignore\"\n",
        )
        .expect("write shell.toml");
        std::fs::write(&kylver_toml, "[lock]\nlid_close_action = \"ignore\"\n")
            .expect("write kylver.toml");

        let cfg = LogindConfig::load_layered(&paths);
        assert!(!cfg.lock_on_sleep);
        assert!(!cfg.inhibit_lid_switch);
        assert!(!cfg.inhibit_power_key);
    }
}
