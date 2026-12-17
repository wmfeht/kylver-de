// SPDX-License-Identifier: MIT

use super::*;

#[derive(Clone, Copy, Debug)]
pub(super) struct MockCapabilities {
    pub(super) can_suspend: bool,
    pub(super) can_reboot: bool,
    pub(super) can_poweroff: bool,
}

impl Default for MockCapabilities {
    fn default() -> Self {
        Self {
            can_suspend: true,
            can_reboot: true,
            can_poweroff: true,
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct MockChargeLimit {
    supported: bool,
    writable: bool,
    enabled: bool,
    percent: u8,
    min_percent: u8,
    max_percent: u8,
    top_up_active: bool,
    device: Option<String>,
}

impl Default for MockChargeLimit {
    fn default() -> Self {
        Self {
            supported: false,
            writable: false,
            enabled: false,
            percent: 80,
            min_percent: 50,
            max_percent: 95,
            top_up_active: false,
            device: None,
        }
    }
}

impl MockChargeLimit {
    pub(super) fn read_only() -> Self {
        Self {
            writable: false,
            enabled: true,
            ..Self::writable()
        }
    }

    pub(super) fn writable() -> Self {
        Self {
            supported: true,
            writable: true,
            device: Some("BAT0".to_owned()),
            ..Self::default()
        }
    }

    fn apply_settings(&mut self, params: &Value) {
        let (enabled, percent) = match params {
            Value::Array(args) => (args.first(), args.get(1)),
            Value::Object(args) => (args.get("enabled"), args.get("percent")),
            _ => return,
        };
        if let Some(enabled) = enabled.and_then(Value::as_bool) {
            self.enabled = enabled;
            if !enabled {
                self.top_up_active = false;
            }
        }
        if let Some(pct) = percent
            .and_then(Value::as_u64)
            .and_then(|v| u8::try_from(v).ok())
        {
            self.percent = pct.clamp(self.min_percent, self.max_percent);
        }
    }

    fn write_response(&self) -> Value {
        json!({
            "ok": true,
            "charge_limit": self.to_json(),
            "supported": self.supported,
            "writable": self.writable,
            "enabled": self.enabled,
            "percent": self.percent,
            "top_up_active": self.top_up_active,
            "device": self.device,
        })
    }

    fn to_json(&self) -> Value {
        json!({
            "supported": self.supported,
            "writable": self.writable,
            "enabled": self.enabled,
            "percent": self.percent,
            "min_percent": self.min_percent,
            "max_percent": self.max_percent,
            "top_up_active": self.top_up_active,
            "device": self.device,
        })
    }
}

pub(super) struct PowerMockState {
    pub(super) battery_present: bool,
    profiles_available: bool,
    active_profile: String,
    profiles: Vec<String>,
    charge_limit: Option<MockChargeLimit>,
    pub(super) charge_limit_error: Option<String>,
    pub(super) capabilities: MockCapabilities,
    fail_capabilities_query: bool,
    pub(super) toggle_panel_visible: Option<bool>,
    pub(super) service_calls: Vec<(ServiceDomain, String, Value)>,
    pub(super) ui_commands: Vec<UiCommand>,
    pub(super) process_calls: Vec<String>,
}

impl Default for PowerMockState {
    fn default() -> Self {
        Self {
            battery_present: true,
            profiles_available: true,
            active_profile: "balanced".to_owned(),
            profiles: vec![
                "power-saver".to_owned(),
                "balanced".to_owned(),
                "performance".to_owned(),
            ],
            charge_limit: None,
            charge_limit_error: None,
            capabilities: MockCapabilities::default(),
            fail_capabilities_query: false,
            toggle_panel_visible: None,
            service_calls: Vec::new(),
            ui_commands: Vec::new(),
            process_calls: Vec::new(),
        }
    }
}

impl PowerMockState {
    pub(super) fn power_call(&mut self, method: &str, params: &Value) -> HostResult<Value> {
        match method {
            "state" => Ok(self.snapshot()),
            "profiles" => Ok(json!(self.profiles)),
            "active_profile" => Ok(Value::String(self.active_profile.clone())),
            "set_charge_limit" => self.update_charge_limit(|limit| limit.apply_settings(params)),
            "top_up_once" => self.update_charge_limit(|limit| limit.top_up_active = true),
            "cancel_top_up" => self.update_charge_limit(|limit| limit.top_up_active = false),
            "capabilities" => self.session_capabilities(),
            "session_action" => Ok(json!({ "ok": true, "dispatched": params })),
            _ => Ok(json!({ "ok": true })),
        }
    }

    fn snapshot(&self) -> Value {
        let mut payload = json!({
            "available": self.battery_present || self.profiles_available,
            "on_battery": self.battery_present,
            "battery": {
                "is_present": self.battery_present,
                "percentage": if self.battery_present { 74.0 } else { 0.0 },
                "state": if self.battery_present { "discharging" } else { "unknown" },
                "time_to_empty": if self.battery_present { 14_400 } else { 0 },
                "time_to_full": 0,
                "energy": 44.0,
                "energy_rate": 8.5,
                "energy_full": 60.0,
                "energy_full_design": 62.0,
                "capacity": 96.8
            },
            "power_profiles": {
                "available": self.profiles_available,
                "active_profile": self.active_profile,
                "profiles": self.profiles
            },
            "usage_24h": [],
        });
        if let Some(obj) = payload.as_object_mut() {
            if let Some(cl) = &self.charge_limit {
                obj.insert("charge_limit".to_owned(), cl.to_json());
                obj.insert(
                    "charge_limit_supported".to_owned(),
                    Value::Bool(cl.supported),
                );
                obj.insert("charge_limit_enabled".to_owned(), Value::Bool(cl.enabled));
                obj.insert("charge_limit_percent".to_owned(), json!(cl.percent));
                obj.insert("top_up_active".to_owned(), Value::Bool(cl.top_up_active));
            } else {
                obj.insert("charge_limit_enabled".to_owned(), Value::Bool(false));
                obj.insert("charge_limit_percent".to_owned(), json!(80));
            }
        }
        payload
    }

    fn update_charge_limit(
        &mut self,
        update: impl FnOnce(&mut MockChargeLimit),
    ) -> HostResult<Value> {
        if let Some(err_msg) = &self.charge_limit_error {
            return Err(HostError::OperationFailed(err_msg.clone()));
        }
        let Some(limit) = &mut self.charge_limit else {
            return Ok(json!({ "ok": true }));
        };
        update(limit);
        Ok(limit.write_response())
    }

    fn session_capabilities(&self) -> HostResult<Value> {
        if self.fail_capabilities_query {
            return Err(HostError::Unsupported("power.capabilities".to_owned()));
        }
        Ok(json!({
            "can_suspend": self.capabilities.can_suspend,
            "can_reboot": self.capabilities.can_reboot,
            "can_poweroff": self.capabilities.can_poweroff,
        }))
    }
}

#[derive(Default)]
pub(super) struct PowerMockBridge {
    state: Mutex<PowerMockState>,
}

impl PowerMockBridge {
    pub(super) fn with_capabilities(capabilities: MockCapabilities) -> Self {
        Self {
            state: Mutex::new(PowerMockState {
                capabilities,
                ..PowerMockState::default()
            }),
        }
    }

    pub(super) fn with_failing_capabilities() -> Self {
        Self {
            state: Mutex::new(PowerMockState {
                fail_capabilities_query: true,
                ..PowerMockState::default()
            }),
        }
    }

    pub(super) fn with_charge_limit(charge_limit: MockChargeLimit) -> Self {
        Self {
            state: Mutex::new(PowerMockState {
                charge_limit: Some(charge_limit),
                ..PowerMockState::default()
            }),
        }
    }

    pub(super) fn desktop_without_battery_or_profiles() -> Self {
        Self {
            state: Mutex::new(PowerMockState {
                battery_present: false,
                profiles_available: false,
                active_profile: String::new(),
                profiles: Vec::new(),
                charge_limit: Some(MockChargeLimit::default()),
                ..PowerMockState::default()
            }),
        }
    }

    pub(super) fn lock_state(&self) -> std::sync::MutexGuard<'_, PowerMockState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(super) fn clear_records(&self) {
        let mut s = self.lock_state();
        s.service_calls.clear();
        s.ui_commands.clear();
        s.process_calls.clear();
    }
}
