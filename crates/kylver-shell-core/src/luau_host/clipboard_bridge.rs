// SPDX-License-Identifier: MIT

//! Clipboard history, pinning and host clipboard writes.

use kylver_luau::{HostError, HostResult, ServiceDomain};
use kylver_services::io_host;
use serde_json::{Value, json};

use super::arguments::extract_str;
use super::{RealHostBridge, serialize_json, service_err_to_host, snapshot_domain_to_json};

impl RealHostBridge {
    pub(super) fn handle_clipboard_call(&self, method: &str, params: Value) -> HostResult<Value> {
        match method {
            "snapshot" | "status" | "read" => {
                let snap = self.hub.snapshot();
                snapshot_domain_to_json(&snap, ServiceDomain::Clipboard)
            }
            "list" => serialize_json(&self.hub.clipboard().list()),
            "copy" => {
                if let Some(id) = extract_str(&params, &["id", "entry_id"]) {
                    if self.offline_io_sandbox {
                        let exists = self.hub.clipboard().list().iter().any(|e| e.id == id);
                        return Ok(json!({ "ok": exists, "id": id }));
                    }
                    self.hub
                        .clipboard()
                        .copy_entry(id)
                        .map_err(service_err_to_host)?;
                    Ok(json!({ "ok": true, "id": id }))
                } else if let Some(text) = extract_str(&params, &["text", "content"]) {
                    self.copy_clipboard_text(text)?;
                    Ok(json!({ "ok": true }))
                } else {
                    Err(HostError::InvalidArgument(
                        "clipboard.copy requires `id` or `text`".to_owned(),
                    ))
                }
            }
            "delete" => {
                let id = extract_str(&params, &["id", "entry_id"]).ok_or_else(|| {
                    HostError::InvalidArgument("clipboard.delete requires id".to_owned())
                })?;
                let removed = self
                    .hub
                    .clipboard()
                    .delete_entry(id)
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": removed, "deleted": removed }))
            }

            "pin" | "unpin" => self.set_pin(&params, method),
            "toggle_pin" => {
                let id = extract_str(&params, &["id", "entry_id"])
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        HostError::InvalidArgument("clipboard.toggle_pin requires id".to_owned())
                    })?;
                let pinned = self
                    .hub
                    .clipboard()
                    .toggle_pin(id)
                    .map_err(service_err_to_host)?;
                Ok(json!({
                    "ok": true,
                    "id": id,
                    "pinned": pinned,
                }))
            }
            "clear" => {
                let include_pinned = parse_clipboard_clear_include_pinned_json(&params)?;
                self.hub
                    .clipboard()
                    .clear_with_options(include_pinned)
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": true, "include_pinned": include_pinned }))
            }
            other => Err(HostError::Unsupported(format!("service.clipboard.{other}"))),
        }
    }

    fn set_pin(&self, params: &Value, method: &str) -> HostResult<Value> {
        let pinned = method == "pin";

        let id = extract_str(params, &["id", "entry_id"])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| HostError::InvalidArgument(format!("clipboard.{method} requires id")))?;
        let changed = self
            .hub
            .clipboard()
            .set_pinned(id, pinned)
            .map_err(service_err_to_host)?;
        Ok(json!({
            "ok": true,
            "id": id,
            "pinned": pinned,
            "changed": changed,
        }))
    }

    pub(super) fn copy_clipboard_text(&self, text: &str) -> HostResult<()> {
        let _ = self.hub.clipboard().record_text(text, &["text/plain"]);
        if self.offline_io_sandbox {
            return Ok(());
        }
        let owned = text.to_owned();
        self.try_block_on(async move { io_host::clipboard_copy(&owned).await })?
            .map_err(service_err_to_host)
    }
}

fn parse_clipboard_clear_include_pinned_json(params: &Value) -> HostResult<bool> {
    match params {
        Value::Null => Ok(false),
        Value::Bool(b) => Ok(*b),
        Value::Array(arr) => match arr.first() {
            None | Some(Value::Null) => Ok(false),
            Some(Value::Bool(b)) => Ok(*b),
            Some(other) => Err(HostError::InvalidArgument(format!(
                "clipboard.clear expects optional boolean `include_pinned`, got {other}"
            ))),
        },
        Value::Object(map) => match map.get("include_pinned") {
            None | Some(Value::Null) => Ok(false),
            Some(Value::Bool(b)) => Ok(*b),
            Some(other) => Err(HostError::InvalidArgument(format!(
                "clipboard.clear expects optional boolean `include_pinned`, got {other}"
            ))),
        },
        other => Err(HostError::InvalidArgument(format!(
            "clipboard.clear expects optional boolean `include_pinned`, got {other}"
        ))),
    }
}
