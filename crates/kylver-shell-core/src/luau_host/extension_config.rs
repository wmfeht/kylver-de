// SPDX-License-Identifier: MIT

//! Synchronize enabled extensions before delivering their settings.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

use kylver_luau::{ExtensionManager, ExtensionStatus};
use kylver_services::{ExtensionsConfig, ShellConfig};
use serde_json::Value;

use super::LOG_TARGET;

pub type RuntimeExtensionConfigs = Arc<Mutex<HashMap<String, serde_json::Map<String, Value>>>>;

pub(crate) fn clock_requires_second_ticks(
    config: &ShellConfig,
    clock_override: Option<&serde_json::Map<String, Value>>,
) -> bool {
    let clock_mounted =
        kylver_services::is_bar_widget_mounted("kylver.clock", true, config.bar.layout.as_ref())
            && !config.extensions.is_disabled("kylver.clock");
    if clock_mounted {
        let mut merged = config.extensions.extension_settings_json("kylver.clock");
        if let (Value::Object(base), Some(overrides)) = (&mut merged, clock_override) {
            base.extend(overrides.iter().map(|(k, v)| (k.clone(), v.clone())));
        }
        let show_seconds = merged
            .get("show_seconds")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let has_sec_fmt = merged
            .get("format")
            .and_then(Value::as_str)
            .is_some_and(|fmt| fmt.contains("%S"));
        return show_seconds || has_sec_fmt;
    }
    config.bar.show_clock && config.bar.position.is_horizontal()
}

#[derive(Clone, Copy)]
enum Source {
    Startup,
    Reload,
}

fn sync_enabled(mgr: &mut ExtensionManager, config: &ExtensionsConfig, source: Source) -> bool {
    let disabled: BTreeSet<String> = config
        .disabled
        .iter()
        .map(|id| id.trim())
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .collect();
    mgr.set_disabled_ids(&disabled);
    let mut changed = false;
    for ext in &mgr.list_extensions() {
        let enable = !config.is_disabled(&ext.id);
        if enable == matches!(ext.status, ExtensionStatus::Disabled) {
            changed |= set_enabled(mgr, &ext.id, enable, source);
        }
    }
    changed
}

fn set_enabled(mgr: &mut ExtensionManager, id: &str, enable: bool, source: Source) -> bool {
    let Err(err) = mgr.set_enabled(id, enable) else {
        return true;
    };
    match (source, enable) {
        (Source::Startup, true) => {
            tracing::warn!(target: LOG_TARGET, ext_id = %id, error = %err, "failed to re-enable extension from shell.toml")
        }
        (Source::Startup, false) => {
            tracing::warn!(target: LOG_TARGET, ext_id = %id, error = %err, "failed to disable extension from shell.toml")
        }
        (Source::Reload, true) => {
            tracing::warn!(target: LOG_TARGET, ext_id = %id, error = %err, "failed to enable extension on shell.toml reload")
        }
        (Source::Reload, false) => {
            tracing::warn!(target: LOG_TARGET, ext_id = %id, error = %err, "failed to disable extension on shell.toml reload")
        }
    }
    false
}

fn notify_settings(mgr: &mut ExtensionManager, id: &str, settings: Value, source: Source) -> bool {
    let Err(err) = mgr.on_config_changed(id, settings) else {
        return true;
    };
    match source {
        Source::Startup => {
            tracing::warn!(target: LOG_TARGET, ext_id = %id, error = %err, "failed to apply persisted extension settings")
        }
        Source::Reload => {
            tracing::warn!(target: LOG_TARGET, ext_id = %id, error = %err, "failed to notify extension of shell.toml setting update")
        }
    }
    false
}

/// Applies persisted `shell.toml` `[extensions]` enable/disable state and per-extension setting
/// overrides to `mgr` (used on startup and full shell reload).
///
/// Returns `true` if any extension state or config changed.
pub fn sync_extensions_config(mgr: &mut ExtensionManager, ext_cfg: &ExtensionsConfig) -> bool {
    let mut changed = sync_enabled(mgr, ext_cfg, Source::Startup);

    for ext in mgr.list_extensions() {
        if !matches!(ext.status, ExtensionStatus::Active) {
            continue;
        }
        let settings_json = ext_cfg.extension_settings_json(&ext.id);
        if settings_json.as_object().is_some_and(|map| !map.is_empty()) {
            changed |= notify_settings(mgr, &ext.id, settings_json, Source::Startup);
        }
    }
    changed
}

/// Extension ID of the bundled native workspace strip widget.
pub const WORKSPACES_EXTENSION_ID: &str = "kylver.workspaces";

/// Builds the effective JSON config payload delivered to extension `ext_id` on startup, reload,
/// or `shell.toml` updates.
///
/// For [`WORKSPACES_EXTENSION_ID`], injects top-level `workspace_count` from [`ShellConfig`] so
/// the unified workspace count setting drives the bar strip live alongside extension-local
/// preferences (such as `show_layout_badge`).
#[must_use]
pub fn extension_effective_config_json(shell_cfg: &ShellConfig, ext_id: &str) -> Value {
    let mut val = shell_cfg.extensions.extension_settings_json(ext_id);
    if ext_id == WORKSPACES_EXTENSION_ID
        && let Value::Object(ref mut map) = val
    {
        map.insert(
            "workspace_count".to_owned(),
            Value::from(kylver_services::clamp_workspace_count(
                shell_cfg.workspace_count,
            )),
        );
    }
    val
}

/// Applies full [`ShellConfig`] extension enablement, per-extension overrides, and top-level
/// `workspace_count` synchronization to `mgr`.
pub fn sync_shell_config_to_extensions(
    mgr: &mut ExtensionManager,
    shell_cfg: &ShellConfig,
) -> bool {
    let mut changed = sync_extensions_config(mgr, &shell_cfg.extensions);
    if mgr.list_extensions().iter().any(|ext| {
        ext.id == WORKSPACES_EXTENSION_ID && matches!(ext.status, ExtensionStatus::Active)
    }) {
        let ws_cfg = extension_effective_config_json(shell_cfg, WORKSPACES_EXTENSION_ID);
        if let Err(err) = mgr.on_config_changed(WORKSPACES_EXTENSION_ID, ws_cfg) {
            tracing::warn!(target: LOG_TARGET,
                ext_id = WORKSPACES_EXTENSION_ID,
                error = %err,
                "failed to sync workspace_count into kylver.workspaces"
            );
        } else {
            changed = true;
        }
    }
    changed
}

pub(super) fn sync_enabled_and_collect_changes(
    mgr: &mut ExtensionManager,
    prev_cfg: &ShellConfig,
    next_cfg: &ShellConfig,
) -> (bool, Vec<(kylver_luau::ExtensionHandle, Value)>) {
    let prev = &prev_cfg.extensions;
    let next = &next_cfg.extensions;
    let ws_count_changed = kylver_services::clamp_workspace_count(prev_cfg.workspace_count)
        != kylver_services::clamp_workspace_count(next_cfg.workspace_count);
    if prev == next && !ws_count_changed {
        return (false, Vec::new());
    }

    let changed = sync_enabled(mgr, next, Source::Reload);
    let mut updates = Vec::new();
    for handle in mgr.extension_handles() {
        if !matches!(handle.status(), ExtensionStatus::Active) {
            continue;
        }
        let id = handle.id();
        let prev_val = extension_effective_config_json(prev_cfg, id);
        let next_val = extension_effective_config_json(next_cfg, id);
        if prev_val != next_val {
            updates.push((handle, next_val));
        }
    }
    (changed, updates)
}
