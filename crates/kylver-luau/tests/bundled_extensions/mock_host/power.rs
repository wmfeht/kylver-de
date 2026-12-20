// SPDX-License-Identifier: MIT

use serde_json::{Value, json};

use super::MockHostState;

impl MockHostState {
    pub(super) fn power(&mut self, method: &str, params: &Value) -> Value {
        match method {
            "state" => self.power_snapshot(),
            "capabilities" => json!({
                "can_lock": true,
                "can_suspend": true,
                "can_hibernate": false,
                "can_reboot": true,
                "can_poweroff": true,
                "can_logout": true
            }),
            "profiles" => json!(["power-saver", "balanced", "performance"]),
            "active_profile" => Value::String(self.active_profile.clone()),
            "set_profile" => {
                if let Some(prof) = params.as_str() {
                    self.active_profile = prof.to_owned();
                }
                json!({ "ok": true, "active_profile": self.active_profile })
            }
            "set_charge_limit" => self.set_charge_limit(params),
            "top_up_once" | "cancel_top_up" => {
                self.top_up_active = method == "top_up_once";
                self.power_snapshot()
            }
            _ => super::ok(),
        }
    }

    fn set_charge_limit(&mut self, params: &Value) -> Value {
        if let Some(enabled) = params
            .get(0)
            .or_else(|| params.get("enabled"))
            .and_then(Value::as_bool)
        {
            self.charge_limit_enabled = enabled;
        }
        if let Some(pct) = params
            .get(1)
            .or_else(|| params.get("percent"))
            .and_then(Value::as_u64)
        {
            self.charge_limit_percent = pct as u32;
        }
        self.power_snapshot()
    }

    pub(crate) fn power_snapshot(&self) -> Value {
        json!({
            "available": true,
            "on_battery": true,
            "battery": {
                "is_present": true,
                "percentage": 78.0,
                "state": "discharging",
                "time_to_empty": 14_400,
                "time_to_full": 0,
                "energy": 46.8,
                "energy_rate": 11.7,
                "energy_full": 60.0,
                "energy_full_design": 62.5,
                "capacity": 96.0
            },
            "power_profiles": {
                "available": true,
                "active_profile": self.active_profile,
                "profiles": ["power-saver", "balanced", "performance"]
            },
            "charge_limit": {
                "supported": self.charge_limit_supported,
                "writable": self.charge_limit_writable,
                "enabled": self.charge_limit_enabled,
                "percent": self.charge_limit_percent,
                "min_percent": 50,
                "max_percent": 95,
                "top_up_active": self.top_up_active,
                "device": if self.charge_limit_supported { Value::String("BAT0".to_owned()) } else { Value::Null }
            },
            "charge_limit_supported": self.charge_limit_supported,
            "charge_limit_enabled": self.charge_limit_enabled,
            "charge_limit_percent": self.charge_limit_percent,
            "top_up_active": self.top_up_active,
            "usage_24h": [
                {
                    "hour_epoch": 1_765_340_400,
                    "avg_percentage": 92.0,
                    "min_percentage": 90.0,
                    "max_percentage": 95.0,
                    "charging": true,
                    "sample_count": 4
                },
                {
                    "hour_epoch": 1_765_344_000,
                    "avg_percentage": 85.0,
                    "min_percentage": 82.0,
                    "max_percentage": 89.0,
                    "charging": false,
                    "sample_count": 6
                },
                {
                    "hour_epoch": 1_765_347_600,
                    "avg_percentage": 78.0,
                    "min_percentage": 76.0,
                    "max_percentage": 81.0,
                    "charging": false,
                    "sample_count": 5
                }
            ]
        })
    }
}
