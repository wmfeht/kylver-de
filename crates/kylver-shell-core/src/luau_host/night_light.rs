// SPDX-License-Identifier: MIT

//! Night Light state, partial updates and toggle semantics.

use kylver_luau::HostResult;
use kylver_protocol::ipc::NightLightSnapshot;
use kylver_services::ShellSnapshot;
use serde_json::{Value, json};

use super::arguments::{extract_bool_at, extract_str, parse_json_strict_u32};
use super::{RealHostBridge, serialize_json};
use crate::surface::ShellAction;

pub(super) fn status(snap: &ShellSnapshot) -> HostResult<Value> {
    let current = current_night_light_snapshot(snap);
    serialize_json(&current)
}

impl RealHostBridge {
    pub(super) fn set_night_light(
        &self,
        snap: &ShellSnapshot,
        params: &Value,
    ) -> HostResult<Value> {
        let current = current_night_light_snapshot(snap);
        let mode_opt = extract_str(params, &["mode"])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let enabled =
            extract_bool_at(params, &["enabled"], 0).unwrap_or(match mode_opt.as_deref() {
                Some("off") => false,
                Some("manual" | "schedule" | "solar" | "auto-solar") => true,
                _ => current.enabled,
            });

        let temperature_k = temperature(params)?;

        let mode = mode_opt.unwrap_or_default();
        self.dispatcher.dispatch(ShellAction::SetNightLight {
            enabled,
            temperature_k,
            mode: mode.clone(),
        });
        let monitor_snap = self.hub.set_night_light(enabled, temperature_k);
        let reported_temp = if temperature_k == 0 {
            current.target_night_kelvin
        } else {
            temperature_k
        };

        let reported_mode = if mode.is_empty() {
            default_mode(enabled, current.mode)
        } else {
            mode
        };

        Ok(json!({
            "ok": true,
            "enabled": enabled,
            "temperature_k": reported_temp,
            "kelvin": monitor_snap.night_light_kelvin,
            "mode": reported_mode,
        }))
    }

    pub(super) fn toggle_night_light(&self, snap: &ShellSnapshot) -> HostResult<Value> {
        let current = current_night_light_snapshot(snap);
        let next_enabled = !current.enabled;

        let mode = if next_enabled {
            default_mode(true, current.mode)
        } else {
            "off".to_owned()
        };

        self.dispatcher.dispatch(ShellAction::SetNightLight {
            enabled: next_enabled,
            temperature_k: 0,
            mode: mode.clone(),
        });
        let monitor_snap = self.hub.set_night_light(next_enabled, 0);
        Ok(json!({
            "ok": true,
            "enabled": next_enabled,
            "temperature_k": current.target_night_kelvin,
            "kelvin": monitor_snap.night_light_kelvin,
            "mode": mode,
        }))
    }
}

fn default_mode(enabled: bool, mode: String) -> String {
    let inactive = mode.is_empty() || mode == "off";
    if enabled && inactive {
        "manual".to_owned()
    } else {
        mode
    }
}

fn temperature(params: &Value) -> HostResult<u32> {
    let raw_kelvin_opt = match params {
        Value::Array(arr) => arr.get(1).filter(|v| !v.is_null()),
        Value::Object(map) => [
            "temperature_k",
            "temperature",
            "temp",
            "kelvin",
            "target_night_kelvin",
        ]
        .iter()
        .find_map(|key| map.get(*key).filter(|v| !v.is_null())),
        _ => None,
    };
    let temperature_k = match raw_kelvin_opt {
        None => 0,
        Some(raw_k) => {
            let parsed = parse_json_strict_u32(raw_k, "night_light_set kelvin")?;
            if parsed == 0 {
                0
            } else {
                parsed.clamp(1700, 6500)
            }
        }
    };

    Ok(temperature_k)
}

fn current_night_light_snapshot(snap: &ShellSnapshot) -> NightLightSnapshot {
    snap.compositor
        .raw()
        .night_light
        .clone()
        .unwrap_or_else(|| NightLightSnapshot {
            enabled: snap.monitor.night_light_enabled,
            active: snap.monitor.night_light_enabled,
            mode: if snap.monitor.night_light_enabled {
                "manual".to_owned()
            } else {
                "off".to_owned()
            },
            effective_kelvin: if snap.monitor.night_light_enabled {
                snap.monitor.night_light_kelvin
            } else {
                NightLightSnapshot::default().effective_kelvin
            },
            target_night_kelvin: snap.monitor.night_light_kelvin,
            ..NightLightSnapshot::default()
        })
}
