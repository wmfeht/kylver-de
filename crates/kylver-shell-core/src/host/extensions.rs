// SPDX-License-Identifier: MIT

//! Inspect, persist and apply Luau extension settings.

use std::sync::{Arc, Mutex};

use kylver_luau::{ExtensionKind, ExtensionManager, ExtensionStatus, ManifestSource};

use crate::luau_host::{
    LUAU_MODAL_SURFACE_ID, LUAU_PANEL_SURFACE_ID, extension_effective_config_json,
};

use super::settings::parse_bool_arg;
use super::transport::HostTransport;
use super::{CommandResult, HostRuntime};

impl<T: HostTransport> HostRuntime<T> {
    pub(super) fn list_extensions(&self) -> CommandResult {
        let Some(ext_arc) = &self.extensions else {
            return Ok(serde_json::Value::Array(Vec::new()));
        };
        let shell_cfg = self.hub.snapshot().config;
        let summaries = {
            let mgr = ext_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            mgr.list_extensions()
        };
        let items: Vec<serde_json::Value> = summaries
            .into_iter()
            .map(|ext| {
                let source = match ext.source {
                    ManifestSource::Bundled => "bundled",
                    ManifestSource::User => "user",
                };
                let (enabled, status, error_message, error_traceback) = match &ext.status {
                    ExtensionStatus::Active => (true, "active", None, None),
                    ExtensionStatus::Disabled => (false, "disabled", None, None),
                    ExtensionStatus::Error { message, traceback } => (
                        true,
                        "error",
                        Some(message.clone()),
                        (!traceback.is_empty()).then(|| traceback.clone()),
                    ),
                };
                let mut values = ext.manifest.defaults.clone();
                if let serde_json::Value::Object(overrides) =
                    shell_cfg.extensions.extension_settings_json(&ext.id)
                {
                    for (k, v) in overrides {
                        values.insert(k, v);
                    }
                }
                serde_json::json!({
                    "id": ext.id,
                    "name": ext.manifest.name,
                    "version": ext.manifest.version,
                    "description": ext.manifest.description,
                    "is_bar_widget": ext.manifest.has_kind(ExtensionKind::Bar),
                    "source": source,
                    "dir_path": ext.dir.to_string_lossy().into_owned(),
                    "entry_file": ext.manifest.entry,
                    "enabled": enabled,
                    "status": status,
                    "error_message": error_message,
                    "error_traceback": error_traceback,
                    "schema": ext.manifest.settings_schema,
                    "values": values,
                })
            })
            .collect();
        Ok(serde_json::Value::Array(items))
    }

    pub(super) fn set_extension_enabled(&mut self, args: &[String]) -> CommandResult {
        let ext_id = args
            .first()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                "set-extension-enabled requires [ext_id, \"true\"|\"false\"]".to_owned()
            })?;
        let enabled = parse_bool_arg(args.get(1).map(String::as_str)).ok_or_else(|| {
            "set-extension-enabled requires boolean second argument (\"true\" or \"false\")"
                .to_owned()
        })?;
        let ext_arc = self.extension_manager(ext_id)?;
        let updated_cfg = self
            .hub
            .update_config(|cfg| {
                cfg.extensions.set_disabled(ext_id, !enabled);
            })
            .map_err(|err| format!("failed to persist shell.toml: {err}"))?;
        let reenabled_handle = {
            let mut mgr = ext_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            mgr.set_enabled(ext_id, enabled)
                .map_err(|err| err.to_string())?;
            if enabled {
                mgr.extension_handle(ext_id)
            } else {
                None
            }
        };
        if let Some(handle) = reenabled_handle {
            let persisted = extension_effective_config_json(&updated_cfg, ext_id);
            if persisted.as_object().is_some_and(|m| !m.is_empty()) {
                let _ = handle.on_config_changed(persisted);
            }
        }
        if !enabled {
            self.dismiss_disabled(ext_id);
        }
        self.refresh_visible_panels();
        Ok(serde_json::json!({ "ok": true }))
    }

    fn dismiss_disabled(&mut self, ext_id: &str) {
        let dismissed_popup = self
            .popups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .dismiss_if_owner(ext_id);
        if dismissed_popup {
            self.set_panel_visibility(LUAU_PANEL_SURFACE_ID, false);
        }
        if self.active_modal.clear_if_ext(ext_id) {
            self.set_panel_visibility(LUAU_MODAL_SURFACE_ID, false);
        }
    }

    fn extension_manager(&self, ext_id: &str) -> Result<Arc<Mutex<ExtensionManager>>, String> {
        let ext_arc = self
            .extensions
            .as_ref()
            .ok_or_else(|| "extension manager is not available".to_owned())?
            .clone();
        {
            let mgr = ext_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if mgr.extension_manifest(ext_id).is_none() {
                return Err(format!("unknown extension `{ext_id}`"));
            }
        }
        Ok(ext_arc)
    }

    pub(super) fn reload_extension(&mut self, args: &[String]) -> CommandResult {
        let ext_id = args
            .first()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "reload-extension requires [ext_id]".to_owned())?;
        let ext_arc = self
            .extensions
            .as_ref()
            .ok_or_else(|| "extension manager is not available".to_owned())?
            .clone();
        let reloaded_handle = {
            let mut mgr = ext_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            mgr.reload_extension(ext_id)
                .map_err(|err| err.to_string())?;
            let shell_cfg = self.hub.snapshot().config;
            if shell_cfg.extensions.is_disabled(ext_id) {
                let _ = mgr.set_enabled(ext_id, false);
                None
            } else {
                mgr.extension_handle(ext_id)
                    .map(|h| (h, extension_effective_config_json(&shell_cfg, ext_id)))
            }
        };
        if let Some((handle, persisted)) = reloaded_handle
            && persisted.as_object().is_some_and(|m| !m.is_empty())
        {
            let _ = handle.on_config_changed(persisted);
        }
        self.refresh_visible_panels();
        Ok(serde_json::json!({ "ok": true }))
    }

    pub(super) fn update_extension_setting(&mut self, args: &[String]) -> CommandResult {
        let ext_id = args
            .first()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                "update-extension-setting requires [ext_id, key, json_value]".to_owned()
            })?;
        let key = args
            .get(1)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "update-extension-setting requires non-empty setting key".to_owned())?;
        let raw_json = args.get(2).ok_or_else(|| {
            "update-extension-setting requires JSON value string argument".to_owned()
        })?;
        let parsed_val: serde_json::Value = serde_json::from_str(raw_json)
            .map_err(|err| format!("invalid JSON setting value `{raw_json}`: {err}"))?;
        let ext_arc = self.extension_manager(ext_id)?;
        let updated_cfg = self
            .hub
            .update_config(|cfg| {
                let _ = cfg
                    .extensions
                    .set_extension_setting(ext_id, key, parsed_val.clone());
            })
            .map_err(|err| format!("failed to persist shell.toml: {err}"))?;
        let new_settings = extension_effective_config_json(&updated_cfg, ext_id);
        let handle = {
            let mgr = ext_arc
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            mgr.extension_handle(ext_id)
                .ok_or_else(|| format!("unknown extension `{ext_id}`"))?
        };
        handle
            .on_config_changed(new_settings)
            .map_err(|err| err.to_string())?;
        self.refresh_visible_panels();
        Ok(serde_json::json!({ "ok": true }))
    }
}
