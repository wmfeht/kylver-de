// SPDX-License-Identifier: MIT

use crate::host::{ConfigFileKind, HostResult, InMemorySettingsHost, InputConfigSnapshot};
use kylver_tokens::InputConfig;

pub(in crate::host) fn load_input_config(host: &InMemorySettingsHost) -> InputConfigSnapshot {
    host.lock().input_config.clone()
}

pub(in crate::host) fn save_input_config(
    host: &InMemorySettingsHost,
    config: &InputConfig,
) -> HostResult {
    let mut g = host.lock();
    g.guard_config_write(ConfigFileKind::Input)?;
    g.input_config.config = config.clone().normalized();
    Ok(())
}
