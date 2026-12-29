// SPDX-License-Identifier: MIT

use crate::host::{
    ExtensionHealth, ExtensionSettingsDescriptor, HostResult, KylverSettingsHost, LiveSettingsHost,
    default_bar_layout, format_theme_display_name, parse_shell_extensions_payload,
};
use serde_json::Value;

pub(in crate::host) fn list_extensions(
    host: &LiveSettingsHost,
) -> Vec<ExtensionSettingsDescriptor> {
    if let Ok(Some(data)) = host.dispatch_shell_settings("list-extensions", Vec::new())
        && let Some(parsed) = parse_shell_extensions_payload(&data, &host.config_root())
    {
        return parsed;
    }
    // Fallback: synthesize lightweight descriptors from shell.toml so the Bar zone builder
    // stays useful even if `kylver-shell` IPC is offline.
    let cfg = host.shell_config();
    let layout = cfg.bar.layout.unwrap_or_else(default_bar_layout);
    let mut ids = Vec::new();
    for zone in kylver_services::BarZone::ALL {
        for id in layout.zone(zone) {
            if !ids.contains(id) {
                ids.push(id.clone());
            }
        }
    }
    ids.into_iter()
        .map(|id| {
            let enabled = !cfg.extensions.is_disabled(&id);
            let short = id.strip_prefix("kylver.").unwrap_or(&id);
            let bundled_dir = LiveSettingsHost::find_bundled_subdir("extensions", &id);
            let core =
                kylver_luau::ExtensionManifest::from_file(&bundled_dir.join("manifest.toml"))
                    .is_ok_and(|manifest| manifest.core);
            ExtensionSettingsDescriptor {
                name: format_theme_display_name(short),
                version: "0.1.0".to_owned(),
                description: "Kylver shell extension".to_owned(),
                enabled,
                is_bar_widget: true,
                core,
                health: if enabled {
                    ExtensionHealth::Configured
                } else {
                    ExtensionHealth::Disabled
                },
                settings_schema: Vec::new(),
                values: cfg.extensions.extension_settings_json(&id),
                bundled_dir: Some(bundled_dir),
                user_dir: Some(host.config_root().join("extensions").join(&id)),
                entry_file: "init.luau".to_owned(),
                id,
            }
        })
        .collect()
}

pub(in crate::host) fn set_extension_enabled(
    host: &LiveSettingsHost,
    id: &str,
    enabled: bool,
) -> HostResult {
    let mut cfg = host.shell_config();
    cfg.extensions.set_disabled(id, !enabled);
    host.save_shell_config(&cfg)?;
    let _ = host.dispatch_shell_settings(
        "set-extension-enabled",
        vec![id.to_owned(), enabled.to_string()],
    );
    Ok(())
}

pub(in crate::host) fn reload_extension(host: &LiveSettingsHost, id: &str) -> HostResult {
    host.shell_action("reload-extension", vec![id.to_owned()])
}

pub(in crate::host) fn update_extension_setting(
    host: &LiveSettingsHost,
    id: &str,
    key: &str,
    value: Value,
) -> HostResult {
    let mut cfg = host.shell_config();
    let _ = cfg.extensions.set_extension_setting(id, key, value.clone());
    host.save_shell_config(&cfg)?;
    let encoded = serde_json::to_string(&value).unwrap_or_else(|_| "null".to_owned());
    let _ = host.dispatch_shell_settings(
        "update-extension-setting",
        vec![id.to_owned(), key.to_owned(), encoded],
    );
    Ok(())
}
