// SPDX-License-Identifier: MIT

use serde_json::{Value, json};

use super::{MockHostState, extract_id_param};

impl MockHostState {
    pub(super) fn compositor(&mut self, method: &str, params: &Value) -> Value {
        match method {
            "snapshot" => self.compositor_snapshot(),
            "input_snapshot" => self.input_snapshot(),
            "outputs" => Self::outputs(),
            "brightness_get" => self.brightness_get(params),
            "brightness_set" => self.brightness_set(params),
            "brightness_adjust" => self.brightness_adjust(params),
            "brightness_list" => self.brightness_by_connector(),
            "night_light_get" => self.night_light_snapshot(),
            "night_light_set" => self.night_light_set(params),
            "toggle_night_light" => {
                self.night_light_enabled = !self.night_light_enabled;
                self.night_light_snapshot()
            }
            "switch_keyboard_layout" => self.switch_keyboard_layout(params),
            "set_keyboard_layout" => self.set_keyboard_layout(params),
            "workspaces" => self.workspaces(),
            "active_layout" => Value::String(self.active_layout.clone()),
            "switch_workspace" => {
                if let Some(id) = params.as_u64() {
                    self.active_workspace = id as u32;
                }
                self.compositor_snapshot()
            }
            "cycle_layout" => self.cycle_layout(),
            "set_layout" => {
                if let Some(layout) = params.as_str() {
                    self.active_layout = layout.to_owned();
                }
                self.compositor_snapshot()
            }
            _ => super::ok(),
        }
    }

    fn cycle_layout(&mut self) -> Value {
        let idx = self
            .available_layouts
            .iter()
            .position(|l| l == &self.active_layout)
            .unwrap_or(0);
        let next = (idx + 1) % self.available_layouts.len();
        self.active_layout = self.available_layouts[next].clone();
        self.compositor_snapshot()
    }

    fn brightness_get(&self, params: &Value) -> Value {
        let output = extract_id_param(params, &["output", "connector"]);
        let pct = match output.as_deref() {
            Some("eDP-1") => self.brightness_edp1,
            _ => self.brightness_dp1,
        };
        json!({ "available": true, "percent": pct, "device": "intel_backlight" })
    }

    fn brightness_set(&mut self, params: &Value) -> Value {
        let (pct, output) = if let Some(arr) = params.as_array() {
            (
                arr.first().and_then(Value::as_u64).unwrap_or(80) as u32,
                arr.get(1).and_then(Value::as_str).map(str::to_owned),
            )
        } else {
            (
                params.get("percent").and_then(Value::as_u64).unwrap_or(80) as u32,
                extract_id_param(params, &["output", "connector"]),
            )
        };
        let clamped = pct.clamp(1, 100);
        if output.as_deref() == Some("eDP-1") {
            self.brightness_edp1 = clamped;
        } else {
            self.brightness_dp1 = clamped;
        }
        json!({ "available": true, "percent": clamped, "device": "intel_backlight" })
    }

    fn brightness_adjust(&mut self, params: &Value) -> Value {
        let delta = params.get("delta").and_then(Value::as_i64).unwrap_or(5);
        let next = (i64::from(self.brightness_dp1) + delta).clamp(1, 100) as u32;
        self.brightness_dp1 = next;
        json!({ "available": true, "percent": next, "device": "intel_backlight" })
    }

    fn night_light_set(&mut self, params: &Value) -> Value {
        if let Some(enabled) = params
            .get("enabled")
            .and_then(Value::as_bool)
            .or_else(|| params.as_bool())
        {
            self.night_light_enabled = enabled;
        }
        if let Some(kelvin) = params.get("temperature_k").and_then(Value::as_u64) {
            self.night_light_kelvin = (kelvin as u32).clamp(1700, 6500);
        }
        self.night_light_snapshot()
    }

    fn switch_keyboard_layout(&mut self, params: &Value) -> Value {
        let delta = params
            .get("delta")
            .and_then(Value::as_i64)
            .or_else(|| params.as_i64())
            .unwrap_or(1);
        self.xkb_active_index = (i64::from(self.xkb_active_index) + delta).rem_euclid(2) as u32;
        self.input_snapshot()
    }

    fn set_keyboard_layout(&mut self, params: &Value) -> Value {
        if let Some(idx) = params
            .get("index")
            .and_then(Value::as_u64)
            .or_else(|| params.as_u64())
        {
            self.xkb_active_index = (idx as u32).min(1);
        }
        self.input_snapshot()
    }

    pub(crate) fn compositor_snapshot(&self) -> Value {
        json!({
            "wayland_display": "wayland-test",
            "active_workspace": self.active_workspace,
            "active_layout": self.active_layout,
            "available_layouts": self.available_layouts,
            "focused_window_id": 1,
            "shell_connected": true,
            "theme_name": self.active_theme,
            "roundness_percent": 100,
            "workspaces": self.workspaces(),
            "windows": [
                {
                    "id": 1,
                    "app_id": "foot",
                    "title": "Terminal",
                    "workspace_id": self.active_workspace,
                    "focused": true,
                    "floating": false,
                    "fullscreen": false
                }
            ],
            "outputs": Self::outputs(),
            "brightness_by_connector": self.brightness_by_connector(),
            "night_light": self.night_light_snapshot(),
            "input": self.input_snapshot(),
            "keyboard_locks": {
                "caps_lock": self.caps_lock,
                "num_lock": false
            },
            "panels": [],
            "compositor_fps": 144,
            "compositor_cpu_tenths": 34
        })
    }

    fn workspaces(&self) -> Value {
        json!([
            {
                "id": 1,
                "name": "1",
                "layout_id": if self.active_workspace == 1 { self.active_layout.as_str() } else { "master" },
                "window_count": 2,
                "active": self.active_workspace == 1,
                "urgent": false
            },
            {
                "id": 2,
                "name": "2",
                "layout_id": if self.active_workspace == 2 { self.active_layout.as_str() } else { "dwindle" },
                "window_count": 1,
                "active": self.active_workspace == 2,
                "urgent": false
            },
            {
                "id": 6,
                "name": "6",
                "layout_id": "scroll",
                "window_count": 1,
                "active": self.active_workspace == 6,
                "urgent": true
            }
        ])
    }

    fn outputs() -> Value {
        json!([
            {
                "name": "DP-1",
                "width": 2560,
                "height": 1440,
                "refresh_mhz": 144_000,
                "scale_120": 120,
                "focused": true,
                "x": 0,
                "y": 0,
                "transform": 0,
                "physical_width_mm": 600,
                "physical_height_mm": 340,
                "internal": false,
                "description": "Studio Display DP-1",
                "available_modes": [
                    { "width": 2560, "height": 1440, "refresh_mhz": 144_000 },
                    { "width": 2560, "height": 1440, "refresh_mhz": 60_000 },
                    { "width": 1920, "height": 1080, "refresh_mhz": 144_000 }
                ]
            }
        ])
    }

    fn brightness_by_connector(&self) -> Value {
        json!({
            "DP-1": {
                "connector": "DP-1",
                "available": true,
                "percent": self.brightness_dp1,
                "backend": { "kind": "ddc-ci", "bus": 7 }
            },
            "eDP-1": {
                "connector": "eDP-1",
                "available": true,
                "percent": self.brightness_edp1,
                "backend": { "kind": "sysfs", "device": "intel_backlight" }
            }
        })
    }

    fn input_snapshot(&self) -> Value {
        let layouts = [
            (0u32, "us", "", "English (US)", "US"),
            (1u32, "de", "", "German", "DE"),
        ];
        let active = layouts
            .get(self.xkb_active_index as usize)
            .copied()
            .unwrap_or(layouts[0]);
        json!({
            "keyboard": {
                "active_index": active.0,
                "active_name": active.3,
                "active_short_code": active.4,
                "layouts": layouts.iter().map(|(idx, code, variant, name, short)| {
                    json!({
                        "index": idx,
                        "code": code,
                        "variant": variant,
                        "name": name,
                        "short_code": short
                    })
                }).collect::<Vec<_>>(),
                "model": "",
                "options": "grp:win_space_toggle",
                "repeat_delay": 300,
                "repeat_rate": 35
            },
            "cursor": { "theme": "default", "size": 24 },
            "devices": []
        })
    }

    fn night_light_snapshot(&self) -> Value {
        json!({
            "enabled": self.night_light_enabled,
            "active": self.night_light_enabled,
            "mode": if self.night_light_enabled { "manual" } else { "off" },
            "effective_kelvin": if self.night_light_enabled { self.night_light_kelvin } else { 6500 },
            "target_night_kelvin": self.night_light_kelvin,
            "hardware_ctm_active": self.night_light_enabled,
            "yielded_outputs": []
        })
    }
}
