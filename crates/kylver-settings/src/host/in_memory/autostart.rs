// SPDX-License-Identifier: MIT

use crate::host::{HostResult, InMemorySettingsHost};
use kylver_services::{AutostartEntry, AutostartSource, DesktopApp, NewAutostartSpec};
use std::path::PathBuf;

pub(in crate::host) fn list_autostart(host: &InMemorySettingsHost) -> Vec<AutostartEntry> {
    host.lock().autostart.clone()
}

pub(in crate::host) fn list_installed_apps(host: &InMemorySettingsHost) -> Vec<DesktopApp> {
    host.lock().installed_apps.clone()
}

pub(in crate::host) fn set_autostart_enabled(
    host: &InMemorySettingsHost,
    id: &str,
    enabled: bool,
) -> HostResult<AutostartEntry> {
    let mut g = host.lock();
    let Some(entry) = g.autostart.iter_mut().find(|e| e.id == id) else {
        return Err(format!("Autostart entry `{id}` not found"));
    };
    entry.enabled = enabled;
    if entry.source == AutostartSource::System && !enabled {
        entry.source = AutostartSource::SystemOverridden;
        entry.desktop_path = PathBuf::from(format!("/virtual/config/autostart/{id}.desktop"));
    } else if entry.source == AutostartSource::SystemOverridden && enabled {
        entry.source = AutostartSource::System;
        entry.desktop_path = PathBuf::from(format!("/etc/xdg/autostart/{id}.desktop"));
    }
    Ok(entry.clone())
}

pub(in crate::host) fn create_autostart(
    host: &InMemorySettingsHost,
    spec: &NewAutostartSpec,
) -> HostResult<AutostartEntry> {
    let name = spec.name.trim();
    let exec = spec.exec.trim();
    if name.is_empty() || exec.is_empty() {
        return Err("Autostart name and exec must not be empty".to_owned());
    }
    let base_slug = kylver_services::launcher::slugify(name);
    let base_id = if base_slug.is_empty() {
        "custom-app".to_owned()
    } else {
        base_slug
    };
    let mut g = host.lock();
    let mut id = base_id.clone();
    let mut suffix = 2u32;
    while g.autostart.iter().any(|e| e.id == id) {
        id = format!("{base_id}-{suffix}");
        suffix = suffix.saturating_add(1);
    }
    let entry = AutostartEntry {
        desktop_path: PathBuf::from(format!("/virtual/config/autostart/{id}.desktop")),
        id,
        name: name.to_owned(),
        comment: spec.comment.trim().to_owned(),
        exec: exec.to_owned(),
        icon: spec.icon.trim().to_owned(),
        enabled: true,
        terminal: spec.terminal,
        source: AutostartSource::User,
        only_show_in: Vec::new(),
        not_show_in: Vec::new(),
    };
    g.autostart.push(entry.clone());
    g.autostart.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(entry)
}

pub(in crate::host) fn remove_autostart(host: &InMemorySettingsHost, id: &str) -> HostResult {
    let mut g = host.lock();
    let Some(pos) = g.autostart.iter().position(|e| e.id == id) else {
        return Err(format!("Autostart entry `{id}` not found"));
    };
    if g.autostart[pos].source == AutostartSource::System {
        return Err(format!(
            "Cannot delete system autostart entry `{id}`; disable it instead"
        ));
    }
    g.autostart.remove(pos);
    Ok(())
}
