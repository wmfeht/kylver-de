// SPDX-License-Identifier: MIT

use kylver_luau::{HostError, HostResult};
use kylver_services::polkit::SubmitOutcome;
use serde_json::{Value, json};
use zeroize::Zeroize;

use super::arguments::{extract_str, extract_str_at};
use super::{POLKIT_SUBMIT_TIMEOUT, RealHostBridge, serialize_json, service_err_to_host};

impl RealHostBridge {
    pub(super) fn handle_polkit_call(&self, method: &str, mut params: Value) -> HostResult<Value> {
        match method {
            "snapshot" | "state" | "status" => serialize_json(&self.hub.polkit().snapshot()),
            "active" => serialize_json(&self.hub.polkit().snapshot().active),
            "queue" => serialize_json(&self.hub.polkit().snapshot().queue),

            "select_identity" => self.select_identity(&params),
            "submit" | "respond" => {
                let extracted = self.extract_polkit_submit_args(&mut params);
                zeroize_json_value(&mut params);
                let (cookie, username, mut password) = extracted?;
                let res = self.try_block_on_timeout(
                    POLKIT_SUBMIT_TIMEOUT,
                    "polkit.submit",
                    self.hub
                        .polkit()
                        .submit(&cookie, &username, std::mem::take(&mut password)),
                );
                password.zeroize();
                let outcome = res?.map_err(service_err_to_host)?;
                Ok(match outcome {
                    SubmitOutcome::Succeeded => json!({
                        "ok": true,
                        "outcome": "succeeded",
                    }),
                    SubmitOutcome::NeedsInput {
                        prompt_text,
                        echo_on,
                        info_message,
                        error_message,
                    } => json!({
                        "ok": false,
                        "outcome": "needs-input",
                        "prompt_text": prompt_text,
                        "echo_on": echo_on,
                        "info_message": info_message,
                        "error_message": error_message,
                    }),
                    SubmitOutcome::Failed(msg) => json!({
                        "ok": false,
                        "outcome": "failed",
                        "error": msg,
                    }),
                    SubmitOutcome::Cancelled => json!({
                        "ok": false,
                        "outcome": "cancelled",
                    }),
                })
            }
            "retry" => {
                let cookie = extract_str(&params, &["cookie"])
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| self.hub.polkit().snapshot().active.map(|p| p.cookie));
                let started = cookie
                    .as_deref()
                    .is_some_and(|c| self.hub.polkit().restart_session(c));
                Ok(Value::Bool(started))
            }
            "cancel" => {
                let cookie = extract_str(&params, &["cookie"])
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| self.hub.polkit().snapshot().active.map(|p| p.cookie));
                let cancelled = cookie
                    .as_deref()
                    .is_some_and(|c| self.hub.polkit().cancel(c));
                Ok(Value::Bool(cancelled))
            }
            "unlock_drive" => {
                let device = extract_str_at(&params, &["device", "block_device"], 0)
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| {
                        HostError::InvalidArgument("polkit.unlock_drive requires device".to_owned())
                    })?;
                let label = extract_str_at(&params, &["label"], 1)
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(device);
                let cookie = self
                    .hub
                    .polkit()
                    .unlock_drive(device, label)
                    .map_err(service_err_to_host)?;
                Ok(Value::String(cookie))
            }
            other => Err(HostError::Unsupported(format!("service.polkit.{other}"))),
        }
    }

    fn select_identity(&self, params: &Value) -> HostResult<Value> {
        let (cookie, username) = match params {
            Value::String(u) => {
                let cookie = self
                    .hub
                    .polkit()
                    .snapshot()
                    .active
                    .map(|p| p.cookie)
                    .ok_or_else(|| {
                        HostError::InvalidArgument(
                            "polkit.select_identity requires active prompt or cookie".to_owned(),
                        )
                    })?;
                (cookie, u.as_str())
            }
            Value::Array(arr) if arr.len() == 1 => {
                let username = arr[0].as_str().ok_or_else(|| {
                    HostError::InvalidArgument(
                        "polkit.select_identity requires username".to_owned(),
                    )
                })?;
                let cookie = self
                    .hub
                    .polkit()
                    .snapshot()
                    .active
                    .map(|p| p.cookie)
                    .ok_or_else(|| {
                        HostError::InvalidArgument(
                            "polkit.select_identity requires active prompt or cookie".to_owned(),
                        )
                    })?;
                (cookie, username)
            }
            _ => {
                let cookie = extract_str_at(params, &["cookie"], 0)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| self.hub.polkit().snapshot().active.map(|p| p.cookie))
                    .ok_or_else(|| {
                        HostError::InvalidArgument(
                            "polkit.select_identity requires cookie".to_owned(),
                        )
                    })?;
                let username =
                    extract_str_at(params, &["username", "user"], 1).ok_or_else(|| {
                        HostError::InvalidArgument(
                            "polkit.select_identity requires username".to_owned(),
                        )
                    })?;
                (cookie, username)
            }
        };
        Ok(Value::Bool(
            self.hub.polkit().select_identity(&cookie, username),
        ))
    }

    fn extract_polkit_submit_args(
        &self,
        params: &mut Value,
    ) -> HostResult<(String, String, String)> {
        match params {
            Value::Object(map) => {
                let cookie = map
                    .get("cookie")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| self.hub.polkit().snapshot().active.map(|p| p.cookie))
                    .ok_or_else(|| {
                        HostError::InvalidArgument(
                            "polkit.submit requires active prompt or cookie".to_owned(),
                        )
                    })?;
                let username = map
                    .get("username")
                    .or_else(|| map.get("user"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();

                let password = take_password(map.remove("password"))?;
                Ok((cookie, username, password))
            }
            Value::Array(arr) if arr.len() >= 2 => {
                let cookie = arr[0]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| self.hub.polkit().snapshot().active.map(|p| p.cookie))
                    .ok_or_else(|| {
                        HostError::InvalidArgument("polkit.submit requires cookie".to_owned())
                    })?;

                let (username, index) = if arr.len() >= 3 {
                    (arr[1].as_str().unwrap_or("").to_owned(), 2)
                } else {
                    (String::new(), 1)
                };
                let password = take_password(Some(arr[index].take()))?;
                Ok((cookie, username, password))
            }
            Value::Array(arr) if arr.len() == 1 => self.submit_active_args(&mut arr[0]),
            Value::String(_) => self.submit_active_args(params),

            _ => Err(HostError::InvalidArgument(
                "polkit.submit requires (cookie, username?, password)".to_owned(),
            )),
        }
    }

    fn submit_active_args(&self, password: &mut Value) -> HostResult<(String, String, String)> {
        let cookie = self
            .hub
            .polkit()
            .snapshot()
            .active
            .map(|p| p.cookie)
            .ok_or_else(|| HostError::InvalidArgument("no active polkit prompt".to_owned()))?;

        Ok((cookie, String::new(), take_password(Some(password.take()))?))
    }

    pub(super) fn handle_portal_call(&self, method: &str, params: Value) -> HostResult<Value> {
        match method {
            "snapshot" | "state" | "status" => serialize_json(&self.hub.portal_picker().snapshot()),
            "active" => serialize_json(&self.hub.portal_picker().snapshot().active),
            "confirm" => {
                let (request, selected, persist) = match &params {
                    Value::Object(map) => (
                        map.get("request_id"),
                        map.get("selected_ids"),
                        map.get("persist"),
                    ),
                    Value::Array(arr) if arr.len() >= 2 => (arr.first(), arr.get(1), arr.get(2)),

                    _ => {
                        return Err(HostError::InvalidArgument(
                            "portal.confirm requires (request_id, selected_ids, persist?)"
                                .to_owned(),
                        ));
                    }
                };

                let request_id = request
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| {
                        self.hub
                            .portal_picker()
                            .snapshot()
                            .active
                            .map(|r| r.request_id)
                    })
                    .ok_or_else(|| {
                        HostError::InvalidArgument("portal.confirm requires request_id".to_owned())
                    })?;

                let selected_ids = extract_string_list(selected).ok_or_else(|| {
                    HostError::InvalidArgument("portal.confirm requires selected_ids".to_owned())
                })?;

                let persist = persist.and_then(Value::as_bool).unwrap_or(false);

                Ok(Value::Bool(self.hub.portal_picker().confirm(
                    &request_id,
                    selected_ids,
                    persist,
                )))
            }
            "cancel" => {
                let request_id = extract_str(&params, &["request_id"])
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
                Ok(Value::Bool(cancelled))
            }
            other => Err(HostError::Unsupported(format!("service.portal.{other}"))),
        }
    }
}

fn take_password(value: Option<Value>) -> HostResult<String> {
    match value {
        Some(Value::String(pw)) => Ok(pw),
        _ => Err(HostError::InvalidArgument(
            "polkit.submit requires password".to_owned(),
        )),
    }
}

fn zeroize_json_value(value: &mut Value) {
    match value {
        Value::String(s) => s.zeroize(),
        Value::Array(items) => {
            for item in items {
                zeroize_json_value(item);
            }
        }
        Value::Object(map) => {
            for v in map.values_mut() {
                zeroize_json_value(v);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

fn extract_string_list(value: Option<&Value>) -> Option<Vec<String>> {
    match value? {
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                if let Some(s) = item.as_str() {
                    out.push(s.to_owned());
                }
            }
            Some(out)
        }
        Value::String(single) => Some(vec![single.clone()]),
        _ => None,
    }
}
