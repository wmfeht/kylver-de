// SPDX-License-Identifier: MIT

//! HUD, tooltip, clipboard and extension-specific UI operations.

use kylver_luau::{HostResult, OverlayInputMode};
use kylver_services::io_host;
use kylver_services::notifications::{IncomingNotification, NotificationUrgency};
use serde_json::{Value, json};

use super::arguments::extract_str;
use super::{LUAU_HUD_SURFACE_ID, RealHostBridge, service_err_to_host};
use crate::surface::ShellAction;

impl RealHostBridge {
    pub(super) fn set_overlay(&self, visible: bool) -> HostResult<Value> {
        self.dispatcher.dispatch(ShellAction::SetPanelVisibility {
            id: LUAU_HUD_SURFACE_ID.to_owned(),
            visible,
        });
        self.dispatcher.dispatch(ShellAction::RequestRedraw);
        Ok(json!({ "visible": visible }))
    }

    pub(super) fn set_input_mode(&self, mode: OverlayInputMode) -> HostResult<Value> {
        *self
            .hud_input_mode
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = mode;
        self.dispatcher.dispatch(ShellAction::RequestRedraw);
        Ok(json!({ "ok": true }))
    }

    pub(super) fn read_clipboard(&self) -> HostResult<Value> {
        if self.offline_io_sandbox {
            let latest = self
                .hub
                .clipboard()
                .list()
                .into_iter()
                .find_map(|entry| entry.text)
                .unwrap_or_default();
            return Ok(json!(latest));
        }
        let text = self
            .try_block_on(io_host::clipboard_read())?
            .map_err(service_err_to_host)?;
        Ok(json!(text))
    }

    pub(super) fn show_tooltip(&self, ext_id: &str, text: String) -> HostResult<Value> {
        self.dispatcher.dispatch(ShellAction::ShowTooltip {
            owner: ext_id.to_owned(),
            text,
            anchor_rect: None,
            monitor_name: None,
            monitor_global_id: None,
            is_panel: false,
        });
        Ok(json!({ "ok": true }))
    }

    pub(super) fn hide_tooltip(&self, ext_id: &str) -> HostResult<Value> {
        self.dispatcher.dispatch(ShellAction::HideTooltip {
            owner: Some(ext_id.to_owned()),
        });
        Ok(json!({ "ok": true }))
    }

    pub(super) fn custom_command(
        &self,
        ext_id: &str,
        name: &str,
        payload: Value,
    ) -> HostResult<Value> {
        match name {
            "open_settings" => {
                let page = extract_str(&payload, &["page"])
                    .map(str::trim)
                    .filter(|p| !p.is_empty())
                    .map(str::to_owned);
                self.dispatcher.dispatch(ShellAction::OpenSettings(page));
                Ok(json!({ "ok": true }))
            }
            "request_redraw" => {
                self.dispatcher.dispatch(ShellAction::RequestRedraw);
                Ok(json!({ "ok": true }))
            }
            "show_toast" | "toast" => {
                let summary = extract_str(&payload, &["summary", "title", "message"])
                    .unwrap_or("Kylver")
                    .to_owned();
                let body = extract_str(&payload, &["body", "detail"])
                    .unwrap_or("")
                    .to_owned();
                let app_name = extract_str(&payload, &["app_name", "app"])
                    .unwrap_or(ext_id)
                    .to_owned();
                let urgency = match extract_str(&payload, &["urgency"]).unwrap_or("normal") {
                    "low" => NotificationUrgency::Low,
                    "critical" => NotificationUrgency::Critical,
                    _ => NotificationUrgency::Normal,
                };
                let incoming = IncomingNotification {
                    app_name,
                    summary,
                    body,
                    urgency,
                    expire_timeout: -1,
                    ..IncomingNotification::default()
                };
                let outcome = self.hub.notifications().ingest(incoming);
                self.dispatcher.dispatch(ShellAction::RequestRedraw);
                Ok(json!({ "ok": true, "id": outcome.id }))
            }
            _ => Ok(json!({ "ok": true, "custom": name })),
        }
    }
}
