// SPDX-License-Identifier: MIT

use crate::host::config_health::ConfigFileKind;
use crate::host::{HostResult, LiveSettingsHost, PinnedItemSummary, format_theme_display_name};
use kylver_protocol::ipc::{BarAction, ControlRequest, ControlResponse, LauncherAction};
use kylver_services::{CommandHistoryStore, PinEntry, PinStore, ShellConfig};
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
    let write_res = match base {
        Some(base) => ShellConfig::save_diff_atomic(path, &base, cfg),
        None => cfg.save_atomic(path),
    };
    write_res.map_err(|err| format!("Failed to save shell.toml: {err}"))?;
    let _ = host.load_shell_config_tracked();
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

pub(in crate::host) fn pinned_items(host: &LiveSettingsHost) -> Vec<PinnedItemSummary> {
    let store = host
        .service_paths
        .pins
        .as_deref()
        .map(PinStore::load_or_default)
        .unwrap_or_default();
    let mut out = Vec::new();
    for entry in store.entries() {
        match entry {
            PinEntry::Item { id, label } => {
                let display = label
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| format_pin_label(id));
                out.push(PinnedItemSummary {
                    id: id.clone(),
                    label: display,
                    folder_id: None,
                    folder_name: None,
                });
            }
            PinEntry::Folder {
                id: folder_id,
                name,
                items,
                ..
            } => {
                for child in items {
                    let display = child
                        .label
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| format_pin_label(&child.id));
                    out.push(PinnedItemSummary {
                        id: child.id.clone(),
                        label: display,
                        folder_id: Some(folder_id.clone()),
                        folder_name: Some(name.clone()),
                    });
                }
            }
        }
    }
    out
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
    let mut store = PinStore::load_or_default(path);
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

pub(in crate::host) fn reload_launcher(host: &LiveSettingsHost) -> HostResult {
    match host.send_ipc(&ControlRequest::Launcher {
        action: LauncherAction::Refresh,
        route: None,
        item_id: None,
    })? {
        ControlResponse::Ok { .. } => Ok(()),
        ControlResponse::Err { message } => Err(message),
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

fn format_pin_label(id: &str) -> String {
    let tail = id.rsplit('.').next().unwrap_or(id);
    format_theme_display_name(tail)
}
