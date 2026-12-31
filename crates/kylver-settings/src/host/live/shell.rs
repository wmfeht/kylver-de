// SPDX-License-Identifier: MIT

use crate::host::config_health::ConfigFileKind;
use crate::host::{HostResult, LauncherReloadStatus, LiveSettingsHost, PinnedItemSummary};
use kylver_protocol::ipc::{BarAction, ControlRequest, ControlResponse, LauncherAction};
use kylver_services::{
    AppOverrideStore, CommandHistoryStore, PinStore, ShellConfig, apply_app_overrides_to_menu_tree,
    build_kylver_menu_tree, bundled_preset_names, ensure_reload_theme_item,
};
use kylver_tokens::ThemeTone;

pub(in crate::host) fn shell_config(host: &LiveSettingsHost) -> ShellConfig {
    host.load_shell_config_tracked()
}

pub(in crate::host) fn save_shell_config(host: &LiveSettingsHost, cfg: &ShellConfig) -> HostResult {
    let Some(path) = host.service_paths.shell_config.as_deref() else {
        return Err("Could not determine shell.toml path".to_owned());
    };
    host.guard_config_write(ConfigFileKind::Shell)?;
    let base = host.last_good_shell_config().or_else(|| {
        let layers = host.service_paths.shell_config_layers();
        if layers.is_empty() {
            return None;
        }
        ShellConfig::load_layered(&layers).ok()
    });
    let system_base = (!host.service_paths.system_shell_configs.is_empty())
        .then(|| ShellConfig::load_layered(&host.service_paths.system_shell_configs).ok())
        .flatten();
    let write_res = match (base, system_base.as_ref()) {
        (Some(base), sys) => ShellConfig::save_diff_atomic_layered(path, &base, cfg, sys),
        (None, Some(sys)) => ShellConfig::save_diff_atomic_layered(path, sys, cfg, Some(sys)),
        (None, None) => cfg.save_atomic(path),
    };
    write_res.map_err(|err| format!("Failed to save shell.toml: {err}"))?;
    let _ = host.load_shell_config_tracked();
    host.update_service.apply_config(cfg.updates);
    let _ = host.send_ipc(&ControlRequest::ShellReload);
    Ok(())
}

pub(in crate::host) fn save_theme_variant(
    host: &LiveSettingsHost,
    slug: &str,
    tone: ThemeTone,
) -> HostResult {
    let Some(path) = host.service_paths.shell_config.as_deref() else {
        return Err("Could not determine shell.toml path".to_owned());
    };
    host.guard_config_write(ConfigFileKind::Shell)?;
    ShellConfig::save_theme_variant(path, slug, tone).map_err(|err| {
        format!(
            "Failed to save shell theme variant ({}): {err}",
            path.display()
        )
    })?;
    let _ = host.load_shell_config_tracked();
    // ShellReload also reloads theme.toml, which would cancel a live theme preview.
    let _ = host.shell_action("reload-shell-config", Vec::new());
    Ok(())
}

pub(in crate::host) fn launcher_provider_diagnostics(
    host: &LiveSettingsHost,
) -> kylver_services::LauncherProviderDiagnostics {
    let response = host.send_ipc(&ControlRequest::ShellDispatch {
        target: "launcher".to_owned(),
        action: "diagnostics".to_owned(),
        args: Vec::new(),
    });
    if let Ok(ControlResponse::Ok {
        data: Some(data), ..
    }) = response
        && let Ok(diag) =
            serde_json::from_value::<kylver_services::LauncherProviderDiagnostics>(data)
    {
        if let Ok(mut guard) = host.cached_launcher_diagnostics.lock() {
            *guard = diag.clone();
        }
        return diag;
    }
    host.cached_launcher_diagnostics
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default()
}

pub(in crate::host) fn pinned_items(host: &LiveSettingsHost) -> Vec<PinnedItemSummary> {
    let apps = super::autostart::list_installed_apps(host);
    let overrides = host
        .service_paths
        .app_overrides
        .as_deref()
        .map(AppOverrideStore::load_or_default)
        .unwrap_or_default();
    let store = PinStore::load_effective(host.service_paths.pins.as_deref(), &apps);
    let mut tree = build_kylver_menu_tree(&apps, bundled_preset_names());
    ensure_reload_theme_item(&mut tree);
    apply_app_overrides_to_menu_tree(&mut tree, &apps, &store, &overrides);
    store
        .resolve_entries_with_overrides(&tree, &overrides)
        .into_iter()
        .map(|pin| PinnedItemSummary {
            id: pin.id,
            label: pin.label,
            original_label: pin.original_label,
            icon_override: pin.icon_override,
            color_override: pin.color_override,
            folder_id: pin.folder_id,
            folder_name: pin.folder_name,
            available: pin.available,
        })
        .collect()
}

pub(in crate::host) fn unpin_item(host: &LiveSettingsHost, id: &str) -> HostResult {
    update_pins(host, |store| store.unpin(id))
}

pub(in crate::host) fn move_pin(host: &LiveSettingsHost, id: &str, delta: isize) -> HostResult {
    update_pins(host, |store| store.move_within_container(id, delta))
}

pub(in crate::host) fn reorder_pin(
    host: &LiveSettingsHost,
    id: &str,
    target_id: &str,
    after: bool,
) -> HostResult {
    update_pins(host, |store| {
        store.place_relative_to_item(id, target_id, after)
    })
}

fn update_pins(host: &LiveSettingsHost, mutate: impl FnOnce(&mut PinStore) -> bool) -> HostResult {
    let Some(path) = host.service_paths.pins.as_deref() else {
        return Err("Could not determine pins.toml path".to_owned());
    };
    let mut store = PinStore::load(path).map_err(|err| {
        format!(
            "Refusing to overwrite unreadable or invalid pins.toml ({}): {err}",
            path.display()
        )
    })?;
    if !store.was_loaded_from_disk() && store.entries().is_empty() {
        let apps = super::autostart::list_installed_apps(host);
        store.seed_defaults_from_apps(&apps);
    }
    if mutate(&mut store) {
        store
            .save(path)
            .map_err(|err| format!("Failed to save pins.toml: {err}"))?;
        let _ = host.send_ipc(&ControlRequest::Launcher {
            action: LauncherAction::Refresh,
            route: None,
            item_id: None,
        });
    }
    Ok(())
}

pub(in crate::host) fn reload_launcher(
    host: &LiveSettingsHost,
) -> HostResult<LauncherReloadStatus> {
    let response = host.send_ipc(&ControlRequest::ShellDispatch {
        target: "launcher".to_owned(),
        action: "refresh".to_owned(),
        args: Vec::new(),
    })?;
    parse_launcher_reload_response(response)
}

pub(super) fn parse_launcher_reload_response(
    response: ControlResponse,
) -> HostResult<LauncherReloadStatus> {
    match response {
        ControlResponse::Err { message } => Err(message),
        ControlResponse::Ok {
            data: Some(data), ..
        } => {
            if let Some(errors) = data.get("errors").and_then(serde_json::Value::as_array) {
                let messages: Vec<&str> = errors
                    .iter()
                    .filter_map(serde_json::Value::as_str)
                    .filter(|s| !s.is_empty())
                    .collect();
                if !messages.is_empty() {
                    return Err(format!("Launcher rescan failed: {}", messages.join("; ")));
                }
            }
            if data
                .get("recent_status")
                .and_then(serde_json::Value::as_str)
                == Some("unavailable")
            {
                return Err("Launcher rescan failed: could not read recently-used.xbel".to_owned());
            }
            if data.get("completed").and_then(serde_json::Value::as_bool) != Some(true) {
                return Ok(LauncherReloadStatus::Requested);
            }
            let count = |key: &str| {
                data.get(key)
                    .and_then(serde_json::Value::as_u64)
                    .and_then(|n| usize::try_from(n).ok())
                    .unwrap_or(0)
            };
            let recent = count("recent");
            let recent_status = data
                .get("recent_status")
                .and_then(serde_json::Value::as_str);
            let recent_disabled = recent_status == Some("disabled");
            let recent_empty = !recent_disabled && (recent_status == Some("empty") || recent == 0);
            Ok(LauncherReloadStatus::Completed {
                apps: count("apps"),
                windows: count("windows"),
                recent,
                recent_empty,
                recent_disabled,
            })
        }
        ControlResponse::Ok { data: None, .. } => Ok(LauncherReloadStatus::Requested),
    }
}

pub(in crate::host) fn set_bar_visible(host: &LiveSettingsHost, visible: bool) -> HostResult {
    let action = if visible {
        BarAction::Show
    } else {
        BarAction::Hide
    };
    match host.send_ipc(&ControlRequest::Bar { action })? {
        ControlResponse::Ok { .. } => {
            if let Ok(mut guard) = host.cached_bar_hidden.lock() {
                *guard = !visible;
            }
            Ok(())
        }
        ControlResponse::Err { message } => Err(message),
    }
}

pub(in crate::host) fn clear_command_history(host: &LiveSettingsHost) -> HostResult {
    match host.dispatch_shell_settings("clear-command-history", Vec::new()) {
        Ok(_) => Ok(()),
        Err(ipc_err) => {
            if let Some(path) = host.service_paths.command_history.as_deref() {
                let mut store = CommandHistoryStore::default();
                store
                    .clear_and_save_to_path(path)
                    .map_err(|err| format!("Failed to clear command history: {err}"))?;
                Ok(())
            } else {
                Err(ipc_err)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_launcher_reload_response_distinguishes_requested_empty_and_disabled() {
        assert_eq!(
            parse_launcher_reload_response(ControlResponse::ok("Dispatched launcher refresh"))
                .expect("ack ok"),
            LauncherReloadStatus::Requested
        );
        assert_eq!(
            parse_launcher_reload_response(ControlResponse::ok_data(
                "ok",
                serde_json::json!({
                    "completed": true,
                    "apps": 0,
                    "windows": 0,
                    "recent": 0,
                    "recent_status": "empty",
                })
            ))
            .expect("empty completed ok"),
            LauncherReloadStatus::Completed {
                apps: 0,
                windows: 0,
                recent: 0,
                recent_empty: true,
                recent_disabled: false,
            }
        );
        assert_eq!(
            parse_launcher_reload_response(ControlResponse::ok_data(
                "ok",
                serde_json::json!({
                    "completed": true,
                    "apps": 3,
                    "windows": 1,
                    "recent": 0,
                    "recent_status": "disabled",
                })
            ))
            .expect("disabled completed ok"),
            LauncherReloadStatus::Completed {
                apps: 3,
                windows: 1,
                recent: 0,
                recent_empty: false,
                recent_disabled: true,
            }
        );
    }

    #[test]
    fn parse_launcher_reload_response_reports_rescan_and_ipc_failures() {
        assert!(
            parse_launcher_reload_response(ControlResponse::ok_data(
                "ok",
                serde_json::json!({
                    "completed": true,
                    "recent_status": "unavailable",
                })
            ))
            .is_err()
        );
        assert!(
            parse_launcher_reload_response(ControlResponse::ok_data(
                "ok",
                serde_json::json!({
                    "completed": true,
                    "errors": ["bad pins.toml"],
                })
            ))
            .is_err()
        );
        assert!(
            parse_launcher_reload_response(ControlResponse::err("kylver-shell is not connected"))
                .is_err()
        );
    }

    #[test]
    fn update_pins_refuses_to_overwrite_malformed_pins_toml() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = kylver_services::ServicePaths::in_dir(dir.path());
        let pins_path = paths.pins.clone().expect("pins path");
        std::fs::create_dir_all(pins_path.parent().expect("parent")).expect("mkdir");
        let broken = "entries = [{\n";
        std::fs::write(&pins_path, broken).expect("write malformed pins.toml");

        let host = LiveSettingsHost::with_service_paths(
            paths,
            None,
            dir.path().join("missing.sock"),
            None,
        );
        let err = unpin_item(&host, "foo.desktop")
            .expect_err("must refuse overwriting malformed pins.toml");
        assert!(err.contains("pins.toml"), "{err}");
        assert_eq!(
            std::fs::read_to_string(&pins_path).expect("read pins.toml"),
            broken
        );
    }
}
