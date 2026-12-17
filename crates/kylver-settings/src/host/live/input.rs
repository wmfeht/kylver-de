// SPDX-License-Identifier: MIT

use crate::host::{
    HostResult, InputConfigSnapshot, LiveSettingsHost, discover_cursor_themes,
    discover_cursor_themes_in,
};
use kylver_protocol::ipc::{ControlRequest, ControlResponse, InputCommand, InputSnapshot};
use kylver_tokens::InputConfig;
use std::path::Path;

use crate::host::theme_ops::write_file_atomic;

pub(in crate::host) fn load_input_config(host: &LiveSettingsHost) -> InputConfigSnapshot {
    let store = host.input_config_store();
    let config = store.snapshot().config;
    let available_cursor_themes = if host.isolated_paths {
        discover_cursor_themes_in(&host.service_paths.icon_dirs)
    } else {
        discover_cursor_themes()
    };

    let mut active_layout_index = 0;
    let mut connected_devices = Vec::new();
    if let Ok(ControlResponse::Ok {
        data: Some(val), ..
    }) = host.send_ipc(&ControlRequest::Input {
        command: InputCommand::Status,
    }) && let Ok(input_snap) = serde_json::from_value::<InputSnapshot>(val)
    {
        active_layout_index = input_snap.keyboard.active_index;
        connected_devices = input_snap.devices;
    } else if let Some(status) = host.query_compositor_status() {
        active_layout_index = status.input.keyboard.active_index;
        connected_devices = status.input.devices;
    }

    InputConfigSnapshot {
        config,
        available_cursor_themes,
        active_layout_index,
        connected_devices,
    }
}

pub(in crate::host) fn save_input_config(
    host: &LiveSettingsHost,
    config: &InputConfig,
) -> HostResult {
    let normalized = config.clone().normalized();
    let store = host.input_config_store();
    let Some(user_path) = store.user_path().map(Path::to_path_buf) else {
        return Err("Could not determine input.toml path".to_owned());
    };
    let toml_body = normalized
        .to_toml_string_pretty()
        .map_err(|err| format!("Failed to serialize input.toml: {err}"))?;
    write_file_atomic(&user_path, toml_body.as_bytes())
        .map_err(|err| format!("Failed to save input.toml: {err}"))?;
    let _ = host.send_ipc(&ControlRequest::Input {
        command: InputCommand::Reload,
    });
    Ok(())
}
