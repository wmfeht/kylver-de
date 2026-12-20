// SPDX-License-Identifier: MIT

use crate::host::{ExtensionHealth, ExtensionSettingsDescriptor, HostResult, InMemorySettingsHost};
use serde_json::Value;

pub(in crate::host) fn list_extensions(
    host: &InMemorySettingsHost,
) -> Vec<ExtensionSettingsDescriptor> {
    host.lock().extensions.clone()
}

pub(in crate::host) fn set_extension_enabled(
    host: &InMemorySettingsHost,
    id: &str,
    enabled: bool,
) -> HostResult {
    let mut g = host.lock();
    g.shell_config.extensions.set_disabled(id, !enabled);
    if let Some(ext) = g.extensions.iter_mut().find(|e| e.id == id) {
        ext.enabled = enabled;
        ext.health = if enabled {
            ExtensionHealth::Active
        } else {
            ExtensionHealth::Disabled
        };
    }
    Ok(())
}

pub(in crate::host) fn reload_extension(host: &InMemorySettingsHost, id: &str) -> HostResult {
    let mut g = host.lock();
    g.extension_reloads.push(id.to_owned());
    Ok(())
}

pub(in crate::host) fn update_extension_setting(
    host: &InMemorySettingsHost,
    id: &str,
    key: &str,
    value: Value,
) -> HostResult {
    let mut g = host.lock();
    let _ = g
        .shell_config
        .extensions
        .set_extension_setting(id, key, value.clone());
    if let Some(ext) = g.extensions.iter_mut().find(|e| e.id == id) {
        if !ext.values.is_object() {
            ext.values = Value::Object(serde_json::Map::new());
        }
        if let Some(map) = ext.values.as_object_mut() {
            map.insert(key.to_owned(), value);
        }
    }
    Ok(())
}
