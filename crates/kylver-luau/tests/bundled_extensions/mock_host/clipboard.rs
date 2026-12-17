// SPDX-License-Identifier: MIT

use serde_json::{Value, json};

use super::{MockHostState, extract_id_param};

impl MockHostState {
    pub(super) fn clipboard(&mut self, method: &str, params: &Value) -> Value {
        match method {
            "list" => Value::Array(self.clipboard_entries.clone()),
            "pin" | "unpin" | "toggle_pin" => self.pin(method, params),
            "delete" | "remove" => {
                if let Some(id) = extract_id_param(params, &["id", "entry_id"]) {
                    self.clipboard_entries
                        .retain(|e| e.get("id").and_then(Value::as_str) != Some(id.as_str()));
                }
                super::ok()
            }
            "clear" => {
                let include_pinned = params
                    .get("include_pinned")
                    .and_then(Value::as_bool)
                    .or_else(|| params.as_bool())
                    .unwrap_or(false);
                if include_pinned {
                    self.clipboard_entries.clear();
                } else {
                    self.clipboard_entries
                        .retain(|e| e.get("pinned").and_then(Value::as_bool).unwrap_or(false));
                }
                json!({ "ok": true, "include_pinned": include_pinned })
            }
            _ => super::ok(),
        }
    }

    fn pin(&mut self, method: &str, params: &Value) -> Value {
        let mut pinned = method == "pin";
        if let Some(id) = extract_id_param(params, &["id", "entry_id"]) {
            for entry in &mut self.clipboard_entries {
                if entry.get("id").and_then(Value::as_str) != Some(id.as_str()) {
                    continue;
                }
                if method == "toggle_pin" {
                    pinned = !entry
                        .get("pinned")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                }
                entry["pinned"] = Value::Bool(pinned);
            }
        }
        json!({ "ok": true, "pinned": pinned })
    }
}
