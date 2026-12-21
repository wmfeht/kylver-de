// SPDX-License-Identifier: MIT

//! Integration tests for the bundled `kylver.monitor` `--!strict` Luau extension:
//! Night Light toggle/slider clamping/presets, per-monitor sysfs + DDC/CI brightness,
//! compact multi-monitor brightness list, bar scroll-wheel `brightness_adjust`,
//! reactive `monitor.changed` / `compositor.changed` & `toggle_panel` state sync,
//! and regression checks for resolution/refresh/scale/rotation/layout-map behavior.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use kylver_luau::{
    ActionRef, ExtensionManager, HostBridge, HostError, HostResult, MonitorCtx, NodeProps,
    PanelCtx, ServiceDomain, SliderTick, UiCommand, ViewNode,
};
use serde_json::{Value, json};

#[path = "monitor/brightness.rs"]
mod brightness;
#[path = "monitor/night_light.rs"]
mod night_light;
#[path = "monitor/panel.rs"]
mod panel;
#[path = "monitor/view.rs"]
mod view;

use view::{collect_texts, find_button_on_press, find_slider, find_toggle, has_key, node_props};

fn mode(width: u32, height: u32, refresh_mhz: u32) -> Value {
    json!({ "width": width, "height": height, "refresh_mhz": refresh_mhz })
}

fn laptop() -> Value {
    json!({
        "name": "eDP-1",
        "description": "Built-in Laptop",
        "internal": true,
        "focused": true,
        "enabled": true,
        "width": 2880,
        "height": 1800,
        "refresh_mhz": 120_000,
        "scale_120": 180,
        "x": 0,
        "y": 0,
        "transform": 0,
        "physical_width_mm": 302,
        "physical_height_mm": 189,
        "gamma_controlled": false,
        "available_modes": [
            mode(2880, 1800, 120_000),
            mode(2880, 1800, 60_000),
            mode(1920, 1200, 60_000)
        ]
    })
}

fn studio_display() -> Value {
    json!({
        "name": "DP-1",
        "description": "Studio Display 4K",
        "internal": false,
        "focused": false,
        "enabled": true,
        "width": 3840,
        "height": 2160,
        "refresh_mhz": 144_000,
        "scale_120": 150,
        "x": 1920,
        "y": 0,
        "transform": 0,
        "physical_width_mm": 600,
        "physical_height_mm": 340,
        "gamma_controlled": false,
        "available_modes": [
            mode(3840, 2160, 144_000),
            mode(3840, 2160, 60_000),
            mode(2560, 1440, 144_000),
            mode(1920, 1080, 60_000)
        ]
    })
}

fn projector() -> Value {
    json!({
        "name": "HDMI-A-1",
        "description": "Projector No-DDC",
        "internal": false,
        "focused": false,
        "enabled": true,
        "width": 1920,
        "height": 1080,
        "refresh_mhz": 60_000,
        "scale_120": 120,
        "x": 4480,
        "y": 0,
        "transform": 0,
        "gamma_controlled": false,
        "available_modes": [mode(1920, 1080, 60_000)]
    })
}

#[derive(Clone, Debug)]
struct MockBrightness {
    output_name: String,
    available: bool,
    percent: u32,
    backend_kind: String,
    device: Option<String>,
    bus: Option<u32>,
}

impl MockBrightness {
    fn sysfs(output_name: &str, percent: u32, device: &str) -> Self {
        Self::controllable(output_name, percent, device.to_owned(), None)
    }

    fn ddc_ci(output_name: &str, percent: u32, bus: u32) -> Self {
        Self::controllable(output_name, percent, format!("i2c-{bus}"), Some(bus))
    }

    fn controllable(output_name: &str, percent: u32, device: String, bus: Option<u32>) -> Self {
        Self {
            output_name: output_name.to_owned(),
            available: true,
            percent,
            backend_kind: if bus.is_some() { "ddc-ci" } else { "sysfs" }.to_owned(),
            device: Some(device),
            bus,
        }
    }

    fn unavailable(output_name: &str) -> Self {
        Self {
            output_name: output_name.to_owned(),
            available: false,
            percent: 100,
            backend_kind: "unavailable".to_owned(),
            device: None,
            bus: None,
        }
    }

    fn to_list_entry(&self) -> Value {
        let backend = match self.backend_kind.as_str() {
            "sysfs" => json!({
                "kind": "sysfs",
                "device": self.device.clone().unwrap_or_else(|| "intel_backlight".to_owned()),
            }),
            "ddc-ci" => json!({
                "kind": "ddc-ci",
                "bus": self.bus.unwrap_or(7),
            }),
            _ => json!({ "kind": "unavailable" }),
        };
        let mut obj = json!({
            "output_name": self.output_name,
            "connector": self.output_name,
            "available": self.available,
            "percent": self.percent,
            "backend": backend,
        });
        if let Some(dev) = &self.device
            && let Some(map) = obj.as_object_mut()
        {
            map.insert("device".to_owned(), Value::String(dev.clone()));
        }
        obj
    }
}

struct MonitorMockState {
    outputs: Vec<Value>,
    brightness: Vec<MockBrightness>,
    brightness_fail_set: Option<String>,
    night_light_available: bool,
    night_light_fail_status: bool,
    night_light_enabled: bool,
    night_light_active: bool,
    night_light_mode: String,
    night_light_kelvin: u32,
    toggle_panel_visible: bool,
    service_calls: Vec<(ServiceDomain, String, Value)>,
    ui_commands: Vec<UiCommand>,
}

impl MonitorMockState {
    fn mixed_three_outputs() -> Self {
        Self {
            outputs: vec![laptop(), studio_display(), projector()],
            brightness: vec![
                MockBrightness::sysfs("eDP-1", 80, "intel_backlight"),
                MockBrightness::ddc_ci("DP-1", 55, 7),
                MockBrightness::unavailable("HDMI-A-1"),
            ],
            brightness_fail_set: None,
            night_light_available: true,
            night_light_fail_status: false,
            night_light_enabled: false,
            night_light_active: false,
            night_light_mode: "off".to_owned(),
            night_light_kelvin: 4000,
            toggle_panel_visible: false,
            service_calls: Vec::new(),
            ui_commands: Vec::new(),
        }
    }

    fn can_report_night_light(&self) -> bool {
        self.night_light_available && !self.night_light_fail_status
    }

    fn compositor_snapshot(&self) -> Value {
        let mut by_conn = serde_json::Map::new();
        for entry in &self.brightness {
            by_conn.insert(entry.output_name.clone(), entry.to_list_entry());
        }
        let mut snap = json!({
            "wayland_display": "wayland-test-monitor",
            "active_workspace": 1,
            "active_layout": "dwindle",
            "available_layouts": ["dwindle", "master"],
            "shell_connected": true,
            "theme_name": "catppuccin",
            "roundness_percent": 100,
            "workspaces": [],
            "windows": [],
            "outputs": self.outputs,
            "panels": [],
            "brightness_by_connector": Value::Object(by_conn),
        });
        if self.can_report_night_light()
            && let Some(map) = snap.as_object_mut()
        {
            map.insert("night_light".to_owned(), self.night_light_json());
        }
        snap
    }

    fn night_light_json(&self) -> Value {
        json!({
            "available": self.night_light_available,
            "enabled": self.night_light_enabled,
            "active": self.night_light_active,
            "mode": self.night_light_mode,
            "effective_kelvin": if self.night_light_active { self.night_light_kelvin } else { 6500 },
            "target_night_kelvin": self.night_light_kelvin,
            "hardware_ctm_active": self.night_light_active,
            "yielded_outputs": []
        })
    }

    fn find_brightness_mut(&mut self, output: &str) -> Option<&mut MockBrightness> {
        self.brightness.iter_mut().find(|b| b.output_name == output)
    }

    fn find_brightness(&self, output: &str) -> Option<&MockBrightness> {
        self.brightness.iter().find(|b| b.output_name == output)
    }
}

struct MonitorMockBridge {
    state: Mutex<MonitorMockState>,
}

impl MonitorMockBridge {
    fn new(state: MonitorMockState) -> Self {
        Self {
            state: Mutex::new(state),
        }
    }

    fn lock_state(&self) -> MutexGuard<'_, MonitorMockState> {
        self.state
            .lock()
            .unwrap_or_else(|err| panic!("failed to lock monitor mock state: {err}"))
    }

    fn clear_records(&self) {
        let mut s = self.lock_state();
        s.service_calls.clear();
        s.ui_commands.clear();
    }
}

impl HostBridge for MonitorMockBridge {
    fn ui_command(&self, _ext_id: &str, command: UiCommand) -> HostResult<Value> {
        let mut s = self.lock_state();
        let response = match &command {
            UiCommand::TogglePanel { .. } => {
                s.toggle_panel_visible = !s.toggle_panel_visible;
                json!({ "ok": true, "visible": s.toggle_panel_visible })
            }
            UiCommand::ClosePanel { .. } => {
                s.toggle_panel_visible = false;
                json!({ "ok": true, "visible": false })
            }
            _ => json!({ "ok": true }),
        };
        s.ui_commands.push(command);
        Ok(response)
    }

    fn service_call(
        &self,
        _ext_id: &str,
        domain: ServiceDomain,
        method: &str,
        params: Value,
    ) -> HostResult<Value> {
        let mut s = self.lock_state();
        s.service_calls
            .push((domain, method.to_owned(), params.clone()));

        match (domain, method) {
            (ServiceDomain::Compositor, "snapshot") => Ok(s.compositor_snapshot()),
            (ServiceDomain::Compositor, "outputs") => Ok(Value::Array(s.outputs.clone())),
            (ServiceDomain::Compositor, "set_monitor") => Ok(json!({ "ok": true })),
            (ServiceDomain::Compositor, "brightness_list") => Ok(Value::Array(
                s.brightness
                    .iter()
                    .map(MockBrightness::to_list_entry)
                    .collect(),
            )),
            (ServiceDomain::Compositor, "brightness_get") => Ok(s.brightness_get(&params)),
            (ServiceDomain::Compositor, "brightness_set") => {
                if let Some(err) = s.brightness_fail_set.clone() {
                    return Err(HostError::Unsupported(err));
                }
                Ok(s.brightness_set(&params))
            }
            (ServiceDomain::Compositor, "brightness_adjust") => Ok(s.brightness_adjust(&params)),
            (ServiceDomain::Compositor, "night_light_get" | "night_light_status") => {
                if s.night_light_fail_status {
                    return Err(HostError::Unsupported("night light unavailable".to_owned()));
                }
                Ok(s.night_light_json())
            }
            (ServiceDomain::Compositor, "toggle_night_light") => {
                let enabled = !s.night_light_enabled;
                s.enable_night_light(enabled);
                Ok(s.night_light_reply())
            }
            (ServiceDomain::Compositor, "night_light_set" | "set_night_light") => {
                s.set_night_light(&params);
                Ok(s.night_light_reply())
            }
            (ServiceDomain::Theme, "text_size") => Ok(json!(13.0)),
            (ServiceDomain::Theme, "set_text_size") => Ok(json!({ "ok": true, "base_size": 14.0 })),
            _ => Ok(json!({ "ok": true })),
        }
    }
}

impl MonitorMockState {
    fn brightness_get(&self, params: &Value) -> Value {
        let target = params
            .as_str()
            .or_else(|| params.get("output").and_then(Value::as_str))
            .or_else(|| params.get("connector").and_then(Value::as_str))
            .or_else(|| params.get("name").and_then(Value::as_str));
        if let Some(name) = target {
            if let Some(entry) = self.find_brightness(name) {
                return entry.to_list_entry();
            }
            return MockBrightness::unavailable(name).to_list_entry();
        }
        if let Some(first) = self.brightness.iter().find(|b| b.available) {
            return first.to_list_entry();
        }
        json!({ "available": false, "percent": 100 })
    }

    fn brightness_set(&mut self, params: &Value) -> Value {
        let (pct, target) = match params {
            Value::Object(map) => (
                map.get("percent")
                    .or_else(|| map.get("value"))
                    .and_then(Value::as_u64)
                    .unwrap_or(100) as u32,
                map.get("output")
                    .or_else(|| map.get("connector"))
                    .or_else(|| map.get("monitor"))
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            ),
            Value::Array(arr) => (
                arr.first().and_then(Value::as_u64).unwrap_or(100) as u32,
                arr.get(1).and_then(Value::as_str).map(str::to_owned),
            ),
            Value::Number(n) => (n.as_u64().unwrap_or(100) as u32, None),
            _ => (100, None),
        };
        if let Some(name) = target
            && let Some(entry) = self.find_brightness_mut(&name)
        {
            entry.percent = pct.min(100);
            return entry.to_list_entry();
        }
        json!({ "available": true, "percent": pct.min(100) })
    }

    fn brightness_adjust(&mut self, params: &Value) -> Value {
        let delta = params
            .get("delta")
            .and_then(Value::as_i64)
            .or_else(|| params.as_array().and_then(|a| a.first()?.as_i64()))
            .unwrap_or(0) as i32;
        let target = params
            .get("output")
            .or_else(|| params.get("connector"))
            .or_else(|| params.get("monitor"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        if let Some(name) = target
            && let Some(entry) = self.find_brightness_mut(&name)
        {
            let next = (entry.percent as i32 + delta).clamp(0, 100) as u32;
            entry.percent = next;
            return entry.to_list_entry();
        }
        json!({ "available": true, "percent": 50 })
    }

    fn enable_night_light(&mut self, enabled: bool) {
        self.night_light_enabled = enabled;
        self.night_light_active = enabled;
        self.night_light_mode = if enabled {
            "manual".to_owned()
        } else {
            "off".to_owned()
        };
    }

    fn set_night_light(&mut self, params: &Value) {
        if let Some(enabled) = params.get("enabled").and_then(Value::as_bool) {
            self.enable_night_light(enabled);
        }
        if let Some(k) = params
            .get("temperature_k")
            .or_else(|| params.get("kelvin"))
            .and_then(Value::as_u64)
        {
            self.night_light_kelvin = k as u32;
        }
    }

    fn night_light_reply(&self) -> Value {
        json!({
            "ok": true,
            "enabled": self.night_light_enabled,
            "temperature_k": self.night_light_kelvin,
            "kelvin": self.night_light_kelvin,
            "mode": self.night_light_mode,
        })
    }
}

fn bundled_extensions_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("extensions")
}

fn load_monitor_extension(bridge: Arc<MonitorMockBridge>) -> ExtensionManager {
    let mut mgr = ExtensionManager::with_dirs(
        bridge as Arc<dyn HostBridge>,
        Some(bundled_extensions_dir()),
        None,
    );
    let errs = mgr.discover_and_load();
    assert!(
        errs.is_empty(),
        "bundled extensions must load cleanly: {errs:?}"
    );
    mgr
}

fn default_panel_ctx(monitor_name: &str) -> PanelCtx {
    PanelCtx {
        panel_id: Some("kylver.monitor".to_owned()),
        monitor_name: monitor_name.to_owned(),
        width: 340.0,
        max_height: 820.0,
        font_scale: 1.0,
        reduce_motion: false,
    }
}

fn default_monitor_ctx(monitor_name: &str) -> MonitorCtx {
    MonitorCtx {
        monitor_name: monitor_name.to_owned(),
        width: 1920,
        height: 1080,
        scale: 1.0,
        bar_position: "top".to_owned(),
        bar_thickness: 32.0,
        available_bar_span: None,
        font_scale: 1.0,
        vertical: false,
        panel_open: false,
        fullscreen: false,
        reduce_motion: false,
    }
}

fn render_panel_or_panic(mgr: &mut ExtensionManager, monitor_name: &str) -> ViewNode {
    match mgr.render_panel("kylver.monitor", &default_panel_ctx(monitor_name)) {
        Some(node) => node,
        None => panic!("kylver.monitor render_panel returned None"),
    }
}

fn render_bar_or_panic(mgr: &mut ExtensionManager, monitor_name: &str) -> ViewNode {
    match mgr.render_bar("kylver.monitor", &default_monitor_ctx(monitor_name)) {
        Some(node) => node,
        None => panic!("kylver.monitor render_bar returned None"),
    }
}

fn dispatch_or_panic(mgr: &mut ExtensionManager, action_id: &str, payload: Value) {
    if let Err(err) = mgr.on_action("kylver.monitor", action_id, payload) {
        panic!("kylver.monitor on_action({action_id}) failed: {err}");
    }
}
