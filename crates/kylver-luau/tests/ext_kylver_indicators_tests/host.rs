// SPDX-License-Identifier: MIT

//! Shared service state and replies for the indicator extension.

use kylver_luau::{HostError, HostResult, ServiceDomain, TimerSpec};
use serde_json::{Value, json};

use super::EXT_ID;

#[derive(Debug)]
pub(super) struct IndicatorsMockState {
    pub(super) idle_inhibited: bool,
    pub(super) dnd: bool,
    pub(super) night_light_available: bool,
    night_light_enabled: bool,
    night_light_active: bool,
    night_light_mode: String,
    night_light_effective_kelvin: u32,
    night_light_target_kelvin: u32,
    pub(super) night_light_set_mode_override: Option<String>,
    pub(super) night_light_set_kelvin_override: Option<u32>,
    pub(super) recording: bool,
    mic_active: bool,
    mic_normalized: f64,
    mic_dbfs: f64,
    pub(super) caps_lock: bool,
    use_xkb_fallback: bool,
    next_timer_id: u64,
    pub(super) service_calls: Vec<(ServiceDomain, String, Value)>,
    pub(super) notification_calls: Vec<String>,
    pub(super) registered_ipc_targets: Vec<String>,
    pub(super) scheduled_timers: Vec<(String, TimerSpec)>,
    pub(super) cancelled_timers: Vec<String>,
}

impl Default for IndicatorsMockState {
    fn default() -> Self {
        Self {
            idle_inhibited: false,
            dnd: false,
            night_light_available: true,
            night_light_enabled: false,
            night_light_active: false,
            night_light_mode: "off".to_owned(),
            night_light_effective_kelvin: 6500,
            night_light_target_kelvin: 4000,
            night_light_set_mode_override: None,
            night_light_set_kelvin_override: None,
            recording: false,
            mic_active: false,
            mic_normalized: 0.0,
            mic_dbfs: -90.0,
            caps_lock: false,
            use_xkb_fallback: false,
            next_timer_id: 0,
            service_calls: Vec::new(),
            notification_calls: Vec::new(),
            registered_ipc_targets: Vec::new(),
            scheduled_timers: Vec::new(),
            cancelled_timers: Vec::new(),
        }
    }
}

impl IndicatorsMockState {
    pub(super) fn schedule_timer(&mut self, ext_id: &str, spec: TimerSpec) -> String {
        self.next_timer_id += 1;
        let id = format!("timer-{}", self.next_timer_id);
        if ext_id == EXT_ID {
            self.scheduled_timers.push((id.clone(), spec));
        }
        id
    }

    fn idle_status(&self) -> Value {
        json!({
            "stay_awake": self.idle_inhibited,
            "inhibited": self.idle_inhibited,
            "active_inhibitors": 0,
            "app_inhibitors": []
        })
    }

    fn compositor_snapshot(&self) -> Value {
        let mut snapshot = json!({
            "wayland_display": "wayland-test",
            "active_workspace": 1,
            "active_layout": "master",
            "available_layouts": ["master"],
            "shell_connected": true,
            "theme_name": "kylver-dark",
            "roundness_percent": 100,
            "workspaces": [],
            "windows": [],
            "outputs": [],
            "panels": [],
        });
        if self.use_xkb_fallback {
            snapshot["xkb"] = json!({ "caps_lock": self.caps_lock });
        } else {
            snapshot["keyboard_locks"] = json!({ "caps_lock": self.caps_lock, "num_lock": false });
        }
        snapshot
    }

    fn night_light_status(&self) -> HostResult<Value> {
        if !self.night_light_available {
            return Err(HostError::Unsupported("night_light unavailable".to_owned()));
        }
        Ok(json!({
            "enabled": self.night_light_enabled,
            "active": self.night_light_active,
            "mode": self.night_light_mode,
            "effective_kelvin": self.night_light_effective_kelvin,
            "target_night_kelvin": self.night_light_target_kelvin,
            "hardware_ctm_active": self.night_light_active,
            "yielded_outputs": []
        }))
    }

    fn toggle_night_light(&mut self) -> Value {
        self.night_light_available = true;
        self.night_light_enabled = !self.night_light_enabled;
        self.night_light_active = self.night_light_enabled;
        self.night_light_mode = if self.night_light_enabled {
            "manual".to_owned()
        } else {
            "off".to_owned()
        };
        self.night_light_reply()
    }

    fn set_night_light(&mut self, params: &Value) -> Value {
        self.night_light_available = true;
        if let Some(enabled) = params.get("enabled").and_then(Value::as_bool) {
            self.night_light_enabled = enabled;
            self.night_light_active = enabled;
        }
        if let Some(k) = self.night_light_set_kelvin_override {
            self.night_light_target_kelvin = k.clamp(1700, 6500);
        } else if let Some(k) = params
            .get("kelvin")
            .or_else(|| params.get("temperature_k"))
            .and_then(Value::as_u64)
            && k > 0
        {
            self.night_light_target_kelvin = (k as u32).clamp(1700, 6500);
        }
        self.night_light_mode = if self.night_light_enabled {
            self.night_light_set_mode_override
                .clone()
                .unwrap_or_else(|| "manual".to_owned())
        } else {
            "off".to_owned()
        };
        self.night_light_reply()
    }

    fn night_light_reply(&mut self) -> Value {
        self.night_light_effective_kelvin = if self.night_light_enabled {
            self.night_light_target_kelvin
        } else {
            6500
        };
        json!({
            "ok": true,
            "enabled": self.night_light_enabled,
            "temperature_k": self.night_light_target_kelvin,
            "kelvin": self.night_light_target_kelvin,
            "mode": self.night_light_mode
        })
    }

    pub(super) fn dispatch(
        &mut self,
        domain: ServiceDomain,
        method: &str,
        params: &Value,
    ) -> HostResult<Value> {
        match (domain, method) {
            (ServiceDomain::Idle, "status") => Ok(self.idle_status()),
            (ServiceDomain::Idle, "is_inhibited") => Ok(Value::Bool(self.idle_inhibited)),
            (ServiceDomain::Idle, "toggle" | "toggle_stay_awake") => {
                self.idle_inhibited = !self.idle_inhibited;
                Ok(self.idle_status())
            }
            (ServiceDomain::Idle, "set_inhibited" | "set_stay_awake") => {
                if let Some(val) = params.as_bool() {
                    self.idle_inhibited = val;
                } else if let Some(val) = params.get("inhibited").and_then(Value::as_bool) {
                    self.idle_inhibited = val;
                }
                Ok(self.idle_status())
            }
            (ServiceDomain::Compositor, "snapshot") => Ok(self.compositor_snapshot()),
            (ServiceDomain::Compositor, "night_light_get" | "night_light_status") => {
                self.night_light_status()
            }
            (ServiceDomain::Compositor, "toggle_night_light") => Ok(self.toggle_night_light()),
            (ServiceDomain::Compositor, "night_light_set" | "set_night_light") => {
                Ok(self.set_night_light(params))
            }
            (ServiceDomain::Capture, "status") => Ok(json!({
                "status": {
                    "recording": self.recording,
                    "audio": "mic",
                    "fps": 60,
                    "include_cursor": true,
                    "elapsed_ms": 0,
                    "frames_written": 0
                },
                "recent": []
            })),
            (ServiceDomain::Capture, "record_stop") => {
                self.recording = false;
                Ok(json!({ "ok": true }))
            }
            (ServiceDomain::Capture, "open_overlay") => Ok(json!({ "ok": true })),
            (ServiceDomain::PipeWire, "peak_level") => Ok(json!({
                "active": self.mic_active,
                "dbfs": self.mic_dbfs,
                "normalized": self.mic_normalized
            })),
            _ => Ok(json!({ "ok": true })),
        }
    }
}
