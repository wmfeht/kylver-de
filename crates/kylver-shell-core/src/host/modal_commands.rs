// SPDX-License-Identifier: MIT

//! Polkit, drive unlock and portal picker IPC.

use kylver_services::polkit::PolkitPromptKind;

use super::transport::HostTransport;
use super::{
    CommandResult, HostRuntime, POLKIT_MODAL_EXTENSION_ID, PORTAL_PICKER_MODAL_EXTENSION_ID,
};

impl<T: HostTransport> HostRuntime<T> {
    pub(super) fn handle_polkit_command(
        &mut self,
        action: &str,
        args: &[String],
    ) -> Result<serde_json::Value, String> {
        match action {
            "unlockDrive" | "unlock_drive" | "unlock-drive" => self.unlock_drive(args),
            "status" | "state" | "snapshot" => {
                let snapshot = self.hub.polkit().snapshot();
                Ok(
                    serde_json::json!({"registered": snapshot.registered, "queue_len": snapshot.queue.len()}),
                )
            }
            "cancel" => {
                let cookie = args
                    .first()
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| self.hub.polkit().snapshot().active.map(|p| p.cookie));
                let cancelled = cookie
                    .as_deref()
                    .is_some_and(|c| self.hub.polkit().cancel(c));
                Ok(serde_json::json!({
                    "cancelled": cancelled,
                }))
            }
            "open" | "show" => self.show_polkit(),
            "close" | "hide" => {
                self.auto_modal()
                    .close(POLKIT_MODAL_EXTENSION_ID, "command", |_| true);
                Ok(serde_json::json!({
                    "modal_id": POLKIT_MODAL_EXTENSION_ID,
                    "visible": false,
                }))
            }
            other => {
                if let Some(ext_arc) = &self.extensions {
                    let json_args: Vec<serde_json::Value> = args
                        .iter()
                        .map(|a| serde_json::Value::String(a.clone()))
                        .collect();
                    let mut mgr = ext_arc
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if mgr.extension_manifest(POLKIT_MODAL_EXTENSION_ID).is_some() {
                        return mgr
                            .on_ipc(POLKIT_MODAL_EXTENSION_ID, other, json_args)
                            .map_err(|err| err.to_string());
                    }
                }
                Err(format!("unknown polkit command `{other}`"))
            }
        }
    }

    fn unlock_drive(&self, args: &[String]) -> CommandResult {
        let device = args
            .first()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "polkit unlockDrive requires <device> [label]".to_owned())?;
        let label = args
            .get(1)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or(device);
        let cookie = self
            .hub
            .polkit()
            .unlock_drive(device, label)
            .map_err(|err| err.to_string())?;
        if !self.active_modal.is_active(POLKIT_MODAL_EXTENSION_ID) {
            let modal_args = serde_json::json!({
                "mode": "drive_unlock",
                "cookie": cookie,
                "device": device,
                "label": label,
                "message": format!("Unlock {label}"),
            });
            self.auto_modal()
                .open(POLKIT_MODAL_EXTENSION_ID, modal_args, |h| {
                    h.polkit().snapshot().active.is_some()
                });
        }
        Ok(serde_json::json!({
            "ok": true,
            "cookie": cookie,
            "device": device,
            "label": label,
        }))
    }

    fn show_polkit(&self) -> CommandResult {
        let modal_args = self
            .hub
            .polkit()
            .snapshot()
            .active
            .map(|active| match active.kind {
                PolkitPromptKind::DriveUnlock { device, label } => serde_json::json!({
                    "mode": "drive_unlock",
                    "cookie": active.cookie,
                    "action_id": active.action_id,
                    "message": active.message,
                    "device": device,
                    "label": label,
                }),
                PolkitPromptKind::Polkit => serde_json::json!({
                    "mode": "polkit",
                    "cookie": active.cookie,
                    "action_id": active.action_id,
                    "message": active.message,
                }),
            })
            .unwrap_or_else(|| serde_json::json!({}));
        self.auto_modal()
            .open(POLKIT_MODAL_EXTENSION_ID, modal_args, |_| true);
        Ok(serde_json::json!({
            "modal_id": POLKIT_MODAL_EXTENSION_ID,
            "visible": true,
        }))
    }

    pub(super) fn handle_portal_picker_command(
        &mut self,
        action: &str,
        args: &[String],
    ) -> Result<serde_json::Value, String> {
        match action {
            "status" | "state" | "snapshot" => {
                Ok(serde_json::json!({"queue_len": self.hub.portal_picker().snapshot().queue_len}))
            }
            "cancel" => {
                let request_id = args
                    .first()
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| {
                        self.hub
                            .portal_picker()
                            .snapshot()
                            .active
                            .map(|r| r.request_id)
                    });
                let cancelled = request_id
                    .as_deref()
                    .is_some_and(|id| self.hub.portal_picker().cancel(id));
                Ok(serde_json::json!({
                    "cancelled": cancelled,
                }))
            }

            "open" | "show" => self.show_picker(),
            "close" | "hide" => {
                self.auto_modal()
                    .close(PORTAL_PICKER_MODAL_EXTENSION_ID, "command", |_| true);
                Ok(serde_json::json!({
                    "modal_id": PORTAL_PICKER_MODAL_EXTENSION_ID,
                    "visible": false,
                }))
            }
            other => Err(format!("unknown portal-picker command `{other}`")),
        }
    }

    fn show_picker(&self) -> CommandResult {
        let modal_args = self
            .hub
            .portal_picker()
            .snapshot()
            .active
            .map(|active| {
                serde_json::json!({
                    "request_id": active.request_id,
                    "app_id": active.app_id,
                    "allow_monitors": active.allow_monitors,
                    "allow_windows": active.allow_windows,
                    "multiple": active.multiple,
                    "allow_persist": active.allow_persist,
                    "cursor_mode": active.cursor_mode,
                })
            })
            .unwrap_or_else(|| serde_json::json!({}));
        self.auto_modal()
            .open(PORTAL_PICKER_MODAL_EXTENSION_ID, modal_args, |_| true);
        Ok(serde_json::json!({
            "modal_id": PORTAL_PICKER_MODAL_EXTENSION_ID,
            "visible": true,
        }))
    }
}
