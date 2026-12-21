// SPDX-License-Identifier: MIT

use kylver_luau::KeybindOverrides;
use kylver_services::ShellConfig;
use kylver_tokens::{InputConfig, ThemeTone};

use crate::host::{
    ConfigFileKind, ConfigFileStatus, ConfigHealth, HostResult, InMemorySettingsHost,
    default_bar_layout,
};

pub(in crate::host) fn config_health(host: &InMemorySettingsHost) -> ConfigHealth {
    host.lock().config_health.clone()
}

pub(in crate::host) fn backup_and_reset_config(
    host: &InMemorySettingsHost,
    kind: ConfigFileKind,
) -> HostResult<String> {
    let mut g = host.lock();
    g.backup_reset_calls.push(kind);
    match kind {
        ConfigFileKind::Shell => {
            g.shell_config = ShellConfig::default();
            g.shell_config.bar.layout = Some(default_bar_layout());
        }
        ConfigFileKind::Keybinds => {
            g.keybinds = KeybindOverrides::default();
        }
        ConfigFileKind::Input => {
            g.input_config.config = InputConfig::default();
        }
        ConfigFileKind::Sync => {
            g.sync_enabled = true;
            g.sync_auto = true;
            g.sync_global_tone = ThemeTone::Default;
        }
    }
    g.config_health.set(kind, ConfigFileStatus::Ok);
    Ok(format!(
        "Backed up {} to /virtual/config/kylver/{}.bak-test and reset to defaults",
        kind.file_name(),
        kind.file_name()
    ))
}
