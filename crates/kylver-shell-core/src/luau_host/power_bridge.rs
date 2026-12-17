// SPDX-License-Identifier: MIT

//! Power profiles, charge thresholds and session actions.

use kylver_luau::{HostError, HostResult, ServiceDomain};
use kylver_services::{ServiceError, SessionPowerAction};
use serde_json::{Value, json};

use super::arguments::{extract_str, extract_str_at, parse_json_strict_u32};
use super::{
    FAST_BRIDGE_OP_TIMEOUT, RealHostBridge, serialize_json, service_err_to_host,
    snapshot_domain_to_json,
};
use crate::surface::ShellAction;

impl RealHostBridge {
    pub(super) fn handle_power_call(&self, method: &str, params: Value) -> HostResult<Value> {
        let snap = self.hub.snapshot();
        match method {
            "snapshot" | "status" | "read" | "state" => {
                snapshot_domain_to_json(&snap, ServiceDomain::Power)
            }
            "capabilities" => serialize_json(&self.hub.power().capabilities()),
            "set_charge_limit" => self.set_charge_limit(&params),
            "top_up_once" => self.update_charge_limit(
                "power.top_up_once",
                "top_up_once",
                kylver_services::PowerService::top_up_once,
            ),
            "cancel_top_up" => self.update_charge_limit(
                "power.cancel_top_up",
                "cancel_top_up",
                kylver_services::PowerService::cancel_top_up,
            ),
            "session_action" => self.session_action(&params),
            "profiles" => serialize_json(&snap.power.power_profiles.profiles),
            "active_profile" => Ok(json!(snap.power.power_profiles.active_profile)),
            "set_profile" => {
                let profile = extract_str(&params, &["profile", "name"]).ok_or_else(|| {
                    HostError::InvalidArgument("power.set_profile requires profile name".to_owned())
                })?;
                self.try_block_on(self.hub.power().set_power_profile(profile))?
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": true, "profile": profile }))
            }
            other => Err(HostError::Unsupported(format!("service.power.{other}"))),
        }
    }

    fn set_charge_limit(&self, params: &Value) -> HostResult<Value> {
        let (enabled, percent) = parse_power_charge_limit_params(params)?;
        self.update_charge_limit("power.set_charge_limit", "charge limit", move |power| {
            power.set_charge_limit(enabled, percent)
        })
    }

    fn update_charge_limit(
        &self,
        operation: &'static str,
        task: &str,
        update: impl FnOnce(
            &kylver_services::PowerService,
        ) -> Result<kylver_services::ChargeLimitSnapshot, ServiceError>
        + Send
        + 'static,
    ) -> HostResult<Value> {
        let power = self.hub.power().clone();
        let updated = self
            .try_block_on_timeout(
                FAST_BRIDGE_OP_TIMEOUT,
                operation,
                self.hub.spawn_blocking(move || update(&power)),
            )?
            .map_err(|err| HostError::OperationFailed(format!("power {task} task failed: {err}")))?
            .map_err(service_err_to_host)?;
        self.hub.sync_service_snapshots();
        Ok(charge_limit_response_json(&updated))
    }

    fn session_action(&self, params: &Value) -> HostResult<Value> {
        let raw_action =
            extract_str_at(params, &["action", "kind", "name"], 0).ok_or_else(|| {
                HostError::InvalidArgument("power.session_action requires action string".to_owned())
            })?;
        let action = SessionPowerAction::parse(raw_action).ok_or_else(|| {
                    HostError::InvalidArgument(format!(
                        "power.session_action unsupported action `{raw_action}` (expected lock, logout, suspend, reboot, or shutdown)"
                    ))
                })?;
        let raw_skip = match params {
            Value::Object(map) => map.get("skip_confirm"),
            Value::Array(arr) => arr.get(1),
            _ => None,
        };
        let skip_confirm = match raw_skip {
            None | Some(Value::Null) => false,
            Some(Value::Bool(b)) => *b,
            Some(other) => {
                return Err(HostError::InvalidArgument(format!(
                    "power.session_action expects optional boolean `skip_confirm`, got {other}"
                )));
            }
        };
        if skip_confirm {
            self.dispatcher
                .dispatch(ShellAction::ExecuteSessionAction(action));
        } else {
            self.dispatcher.dispatch(ShellAction::RequestSessionAction {
                action,
                skip_confirm: false,
            });
        }
        Ok(json!({
            "ok": true,
            "action": action.as_str(),
            "skip_confirm": skip_confirm,
        }))
    }
}

fn charge_limit_response_json(limit: &kylver_services::ChargeLimitSnapshot) -> Value {
    json!({
        "ok": true,
        "charge_limit": limit,
        "supported": limit.supported,
        "writable": limit.writable,
        "enabled": limit.enabled,
        "percent": limit.percent,
        "top_up_active": limit.top_up_active,
        "device": limit.device,
    })
}

fn parse_power_charge_limit_params(params: &Value) -> HostResult<(bool, Option<u8>)> {
    let (raw_enabled, raw_percent) = match params {
        Value::Bool(_) => (params, None),
        Value::Array(arr) => {
            let enabled = arr.first().ok_or_else(|| {
                HostError::InvalidArgument(
                    "power.set_charge_limit requires boolean `enabled`".to_owned(),
                )
            })?;
            let pct = arr.get(1).filter(|v| !v.is_null());
            (enabled, pct)
        }
        Value::Object(map) => {
            let enabled = map.get("enabled").ok_or_else(|| {
                HostError::InvalidArgument(
                    "power.set_charge_limit requires boolean `enabled`".to_owned(),
                )
            })?;
            let pct = map.get("percent").filter(|v| !v.is_null());
            (enabled, pct)
        }
        _ => {
            return Err(HostError::InvalidArgument(
                "power.set_charge_limit requires boolean `enabled` and optional `percent` (50..=95)"
                    .to_owned(),
            ));
        }
    };
    let enabled = raw_enabled.as_bool().ok_or_else(|| {
        HostError::InvalidArgument(format!(
            "power.set_charge_limit expects boolean `enabled`, got {raw_enabled}"
        ))
    })?;
    let percent = match raw_percent {
        None => None,
        Some(v) => {
            let parsed = parse_json_strict_u32(v, "power.set_charge_limit percent")?;
            if !(u32::from(kylver_services::MIN_CHARGE_LIMIT_PERCENT)
                ..=u32::from(kylver_services::MAX_CHARGE_LIMIT_PERCENT))
                .contains(&parsed)
            {
                return Err(HostError::InvalidArgument(format!(
                    "power.set_charge_limit percent must be in {}..={}, got {parsed}",
                    kylver_services::MIN_CHARGE_LIMIT_PERCENT,
                    kylver_services::MAX_CHARGE_LIMIT_PERCENT
                )));
            }
            Some(parsed as u8)
        }
    };
    Ok((enabled, percent))
}
