// SPDX-License-Identifier: MIT

//! Luau-facing JSON shapes for service snapshots.

use kylver_luau::{HostResult, ServiceDomain};
use kylver_services::{ShellSnapshot, ThemeService};
use serde_json::{Value, json};

use super::serialize_json;

/// Serializes one [`ServiceDomain`] from `snap` into a Luau-friendly JSON snapshot.
///
/// # Errors
/// Returns [`kylver_luau::HostError`] if JSON serialization fails.
pub fn snapshot_domain_to_json(snap: &ShellSnapshot, domain: ServiceDomain) -> HostResult<Value> {
    match domain {
        ServiceDomain::Compositor => Ok(compositor_snapshot(snap)),

        ServiceDomain::Theme => Ok(json!({
            "preset": snap.theme.active_preset,
            "revision": snap.theme.revision,
            "tokens": snap.theme.tokens,
            "available_presets": ThemeService::available_presets(),
        })),
        ServiceDomain::Clock => Ok(json!({
            "time_short": snap.clock.time_short,
            "time_seconds": snap.clock.time_seconds,
            "date_short": snap.clock.date_short,
            "date_iso": snap.clock.date_iso,
            "unix_seconds": snap.clock.unix_seconds,
        })),
        ServiceDomain::Config => serialize_json(&snap.config),

        ServiceDomain::Launcher => Ok(launcher_snapshot(snap)),

        ServiceDomain::Tray => Ok(json!({
            "items": snap.tray.items_json(),
            "count": snap.tray.items.len(),
            "available": snap.tray.available,
        })),
        ServiceDomain::Media => serialize_json(&snap.media),
        ServiceDomain::Network => serialize_json(&snap.network),
        ServiceDomain::Power => serialize_json(&snap.power),
        ServiceDomain::PipeWire => serialize_json(&snap.pipewire),
        ServiceDomain::Idle => idle_snapshot(snap, &snap.idle),
        ServiceDomain::Fcitx5 => serialize_json(&snap.fcitx5),
        ServiceDomain::Bluetooth => serialize_json(&snap.bluetooth),
        ServiceDomain::Clipboard => Ok(json!({
            "entries": &*snap.clipboard,
            "count": snap.clipboard.len(),
        })),
        ServiceDomain::Notifications => serialize_json(&*snap.notifications),
        ServiceDomain::Capture => serialize_json(&snap.capture),
        ServiceDomain::Polkit => serialize_json(&snap.polkit),
        ServiceDomain::Portal => serialize_json(&snap.portal_picker),
        ServiceDomain::Lock => Ok(json!({
            "locked": snap.compositor.raw().locked,
            "secure": false,
            "dpms_on": snap.compositor.raw().dpms_on,
        })),
    }
}

/// Add only active app labels to both idle.changed and live shell.idle.status().
pub(super) fn idle_snapshot(
    snap: &ShellSnapshot,
    idle: &impl serde::Serialize,
) -> HostResult<Value> {
    let mut value = serialize_json(idle)?;
    value["wayland_inhibitors"] = json!(snap.compositor.raw().wayland_inhibitors);
    Ok(value)
}

fn compositor_snapshot(snap: &ShellSnapshot) -> Value {
    json!({

                "connected": snap.compositor.is_connected(),
                "wayland_display": snap.compositor.wayland_display(),
                "workspace_count": if snap.compositor.is_connected() {
                    snap.compositor.workspace_count()
                } else {
                    kylver_services::clamp_workspace_count(snap.config.workspace_count)
                },
                "workspace_switching": snap.compositor.workspace_switching().as_str(),
                "workspaces": snap.compositor.workspaces(),
                "active_workspace": snap.compositor.active_workspace(),
                "outputs": snap.compositor.outputs(),
                "focused_output": snap.compositor.focused_output(),
                "windows": snap.compositor.visible_windows(),
                "active_window": snap.compositor.focused_window(),
                "active_layout": snap.compositor.active_layout(),
                "active_layout_icon": snap.compositor.active_layout_icon(),
                "available_layouts": snap.compositor.available_layouts(),
                "panels": snap.compositor.panels(),
                "theme_name": snap.compositor.theme_name(),
                "compositor_fps": snap.compositor.compositor_fps(),
                "compositor_cpu_tenths": snap.compositor.compositor_cpu_tenths(),
                "night_light": snap.compositor.raw().night_light,
                "brightness_by_connector": snap.brightness_by_connector,
                "monitor": snap.monitor,
                "input": snap.compositor.raw().input,
                "keyboard_locks": snap.compositor.raw().keyboard_locks,

    })
}

fn launcher_snapshot(snap: &ShellSnapshot) -> Value {
    let apps: Vec<Value> = snap
        .launcher
        .apps
        .iter()
        .map(|app| {
            json!({
                "id": app.id,
                "desktop_id": app.desktop_id,
                "name": app.name,
                "generic_name": app.generic_name,
                "comment": app.comment,
                "exec": app.exec,
                "icon_name": app.icon_name,
                "icon_path": app.icon_path,
                "terminal": app.terminal,
                "categories": app.categories,
            })
        })
        .collect();
    let open_windows: Vec<Value> = snap
        .launcher
        .open_windows
        .iter()
        .map(|w| {
            json!({
                "window_id": w.window_id,
                "app_id": w.app_id,
                "title": w.title,
                "workspace_id": w.workspace_id,
                "focused": w.focused,
                "floating": w.floating,
            })
        })
        .collect();
    let recent_files: Vec<Value> = snap
        .launcher
        .recent_files
        .iter()
        .map(|r| {
            json!({
                "name": r.name,
                "path": r.path,
                "parent_display": r.parent_display,
                "is_dir": r.is_dir,
                "modified_unix": r.modified_unix,
                "relative_time": r.relative_time,
            })
        })
        .collect();

    json!({

                    "apps": apps,
                    "open_windows": open_windows,
                    "recent_files": recent_files,
                    "pins": snap.launcher.pins.ids(),

    })
}
