// SPDX-License-Identifier: MIT

use std::sync::Arc;

use kylver_protocol::ipc::PanelSummary;

use crate::luau_host::sync_shell_config_to_extensions;

use super::transport::HostTransport;
use super::{CommandResult, HostRuntime};

impl<T: HostTransport> HostRuntime<T> {
    pub(super) fn handle_builtin_shell_command(
        &mut self,
        action: &str,
        args: &[String],
    ) -> Result<serde_json::Value, String> {
        match action {
            "list" => self.list_panels(),
            "show" => {
                let id = args
                    .first()
                    .ok_or_else(|| "missing panel_id argument for `show`".to_owned())?;
                if !self.panels.contains_key(id) {
                    return Err(format!("unknown shell panel `{id}`"));
                }
                self.set_panel_visibility(id, true);
                Ok(serde_json::json!({ "panel_id": id, "visible": true }))
            }
            "hide" => {
                let id = args
                    .first()
                    .ok_or_else(|| "missing panel_id argument for `hide`".to_owned())?;
                if !self.panels.contains_key(id) {
                    return Err(format!("unknown shell panel `{id}`"));
                }
                self.set_panel_visibility(id, false);
                Ok(serde_json::json!({ "panel_id": id, "visible": false }))
            }
            "toggle" => {
                let id = args
                    .first()
                    .ok_or_else(|| "missing panel_id argument for `toggle`".to_owned())?;
                let current = self
                    .panels
                    .get(id)
                    .ok_or_else(|| format!("unknown shell panel `{id}`"))?
                    .driver
                    .is_visible();
                self.set_panel_visibility(id, !current);
                Ok(serde_json::json!({ "panel_id": id, "visible": !current }))
            }
            "reload" => {
                let cfg = self.hub.reload_config();
                let _ = self.hub.reload_theme();
                self.hub.refresh_launcher();
                self.hub.request_monitor_brightness_refresh(true);
                if let Some(ext_arc) = &self.extensions {
                    let mut mgr = ext_arc
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    sync_shell_config_to_extensions(&mut mgr, &cfg);
                }
                if let Some(ref on_reload) = self.on_reload {
                    on_reload();
                }
                self.apply_service_snapshot(Arc::new(self.hub.snapshot()));
                self.refresh_visible_panels();
                Ok(serde_json::json!({ "reloaded": true }))
            }
            other => Err(format!("unknown shell command `{other}`")),
        }
    }

    fn list_panels(&self) -> CommandResult {
        let summaries: Vec<PanelSummary> = self
            .panels
            .values()
            .filter(|panel| !panel.driver.is_protected())
            .map(|panel| {
                let spec = panel.driver.spec();
                PanelSummary {
                    panel_id: panel.panel_id.clone(),
                    role: spec.role.as_str().to_owned(),
                    layer: spec.layer.as_str().to_owned(),
                    output_name: panel.output.as_ref().map(|o| o.connector_name.clone()),
                    visible: panel.driver.is_visible(),
                    width: panel.logical_size.0.round().max(0.0) as u32,
                    height: panel.logical_size.1.round().max(0.0) as u32,
                }
            })
            .collect();
        serde_json::to_value(summaries).map_err(|err| err.to_string())
    }
}
