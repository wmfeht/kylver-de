// SPDX-License-Identifier: MIT

use super::{ExtensionsConfig, LauncherConfig, ShellConfig};

pub const POWER_CONFIRM_EXTENSION_IDS: [&str; 2] = ["kylver.menu-dialog", "kylver.power"];
pub const POWER_CONFIRM_SETTING_KEY: &str = "confirm_power_actions";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PowerConfirmPolicy {
    pub enabled: bool,
    pub launcher_enabled: bool,
    pub extension_overrides: Vec<(String, bool)>,
    pub has_conflict: bool,
}

impl PowerConfirmPolicy {
    #[must_use]
    pub fn from_launcher(launcher: &LauncherConfig) -> Self {
        Self::from_launcher_and_overrides(launcher.confirm_power_actions, &[])
    }

    #[must_use]
    pub fn from_launcher_and_overrides(
        launcher_enabled: bool,
        extension_overrides: &[(String, bool)],
    ) -> Self {
        // Require confirmation whenever any source enables it so disagreement never skips the modal.
        let enabled = launcher_enabled || extension_overrides.iter().any(|(_, value)| *value);
        let has_conflict = extension_overrides
            .iter()
            .any(|(_, value)| *value != launcher_enabled);
        Self {
            enabled,
            launcher_enabled,
            extension_overrides: extension_overrides.to_vec(),
            has_conflict,
        }
    }

    #[must_use]
    pub fn conflicting_extensions(&self) -> Vec<(&str, bool)> {
        self.extension_overrides
            .iter()
            .filter(|(_, value)| *value != self.launcher_enabled)
            .map(|(id, value)| (id.as_str(), *value))
            .collect()
    }
}

#[must_use]
pub fn power_confirm_extension_overrides(extensions: &ExtensionsConfig) -> Vec<(String, bool)> {
    let mut overrides = Vec::new();
    for ext_id in POWER_CONFIRM_EXTENSION_IDS {
        if let Some(enabled) = extensions
            .extension_settings(ext_id)
            .and_then(|table| table.get(POWER_CONFIRM_SETTING_KEY))
            .and_then(toml::Value::as_bool)
        {
            overrides.push((ext_id.to_owned(), enabled));
        }
    }
    overrides
}

impl ShellConfig {
    #[must_use]
    pub fn power_confirm_policy(&self) -> PowerConfirmPolicy {
        let overrides = power_confirm_extension_overrides(&self.extensions);
        PowerConfirmPolicy::from_launcher_and_overrides(
            self.launcher.confirm_power_actions,
            &overrides,
        )
    }

    pub fn set_confirm_power_actions(&mut self, enabled: bool) {
        self.launcher.confirm_power_actions = enabled;
        for ext_id in POWER_CONFIRM_EXTENSION_IDS {
            let _ = self.extensions.set_extension_setting(
                ext_id,
                POWER_CONFIRM_SETTING_KEY,
                serde_json::Value::Null,
            );
        }
    }
}
