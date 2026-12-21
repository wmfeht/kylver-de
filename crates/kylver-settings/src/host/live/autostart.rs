// SPDX-License-Identifier: MIT

use crate::host::{HostResult, LiveSettingsHost};
use kylver_services::launcher::apps::{load_desktop_apps, load_desktop_apps_from};
use kylver_services::{
    AutostartEntry, DesktopApp, NewAutostartSpec, create_autostart_entry,
    create_autostart_entry_in, list_autostart_entries, list_autostart_entries_in,
    remove_autostart_entry, remove_autostart_entry_in, set_autostart_enabled_in,
};

pub(in crate::host) fn list_autostart(host: &LiveSettingsHost) -> Vec<AutostartEntry> {
    if host.isolated_paths {
        let (user_dir, system_dirs) = host.autostart_dirs_isolated();
        list_autostart_entries_in(&user_dir, &system_dirs)
    } else {
        list_autostart_entries()
    }
}

pub(in crate::host) fn list_installed_apps(host: &LiveSettingsHost) -> Vec<DesktopApp> {
    if host.isolated_paths {
        load_desktop_apps_from(&host.service_paths.app_dirs, None)
    } else {
        load_desktop_apps(None)
    }
}

pub(in crate::host) fn set_autostart_enabled(
    host: &LiveSettingsHost,
    id: &str,
    enabled: bool,
) -> HostResult<AutostartEntry> {
    let res = if host.isolated_paths {
        let (user_dir, system_dirs) = host.autostart_dirs_isolated();
        set_autostart_enabled_in(&user_dir, &system_dirs, id, enabled)
    } else {
        kylver_services::set_autostart_enabled(id, enabled)
    };
    res.map_err(|err| err.to_string())
}

pub(in crate::host) fn create_autostart(
    host: &LiveSettingsHost,
    spec: &NewAutostartSpec,
) -> HostResult<AutostartEntry> {
    let res = if host.isolated_paths {
        let (user_dir, _) = host.autostart_dirs_isolated();
        create_autostart_entry_in(&user_dir, spec)
    } else {
        create_autostart_entry(spec)
    };
    res.map_err(|err| err.to_string())
}

pub(in crate::host) fn remove_autostart(host: &LiveSettingsHost, id: &str) -> HostResult {
    let res = if host.isolated_paths {
        let (user_dir, system_dirs) = host.autostart_dirs_isolated();
        remove_autostart_entry_in(&user_dir, &system_dirs, id)
    } else {
        remove_autostart_entry(id)
    };
    res.map_err(|err| err.to_string())
}
