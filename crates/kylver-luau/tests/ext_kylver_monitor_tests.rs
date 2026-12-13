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
        Self {
            output_name: output_name.to_owned(),
            available: true,
            percent,
            backend_kind: "sysfs".to_owned(),
            device: Some(device.to_owned()),
            bus: None,
        }
    }

    fn ddc_ci(output_name: &str, percent: u32, bus: u32) -> Self {
        Self {
            output_name: output_name.to_owned(),
            available: true,
            percent,
            backend_kind: "ddc-ci".to_owned(),
            device: Some(format!("i2c-{bus}")),
            bus: Some(bus),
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
            outputs: vec![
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
                        { "width": 2880, "height": 1800, "refresh_mhz": 120_000 },
                        { "width": 2880, "height": 1800, "refresh_mhz": 60_000 },
                        { "width": 1920, "height": 1200, "refresh_mhz": 60_000 }
                    ]
                }),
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
                        { "width": 3840, "height": 2160, "refresh_mhz": 144_000 },
                        { "width": 3840, "height": 2160, "refresh_mhz": 60_000 },
                        { "width": 2560, "height": 1440, "refresh_mhz": 144_000 },
                        { "width": 1920, "height": 1080, "refresh_mhz": 60_000 }
                    ]
                }),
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
                    "available_modes": [
                        { "width": 1920, "height": 1080, "refresh_mhz": 60_000 }
                    ]
                }),
            ],
            brightness: vec![
                MockBrightness::sysfs("eDP-1", 80, "intel_backlight"),
                MockBrightness::ddc_ci("DP-1", 55, 7),
                MockBrightness::unavailable("HDMI-A-1"),
            ],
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
        if self.night_light_available
            && !self.night_light_fail_status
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
            (ServiceDomain::Compositor, "brightness_get") => {
                let target = params
                    .as_str()
                    .or_else(|| params.get("output").and_then(Value::as_str))
                    .or_else(|| params.get("connector").and_then(Value::as_str))
                    .or_else(|| params.get("name").and_then(Value::as_str));
                if let Some(name) = target {
                    if let Some(entry) = s.find_brightness(name) {
                        return Ok(entry.to_list_entry());
                    }
                    return Ok(MockBrightness::unavailable(name).to_list_entry());
                }
                if let Some(first) = s.brightness.iter().find(|b| b.available) {
                    return Ok(first.to_list_entry());
                }
                Ok(json!({ "available": false, "percent": 100 }))
            }
            (ServiceDomain::Compositor, "brightness_set") => {
                let (pct, target) = match &params {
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
                    && let Some(entry) = s.find_brightness_mut(&name)
                {
                    entry.percent = pct.min(100);
                    return Ok(entry.to_list_entry());
                }
                Ok(json!({ "available": true, "percent": pct.min(100) }))
            }
            (ServiceDomain::Compositor, "brightness_adjust") => {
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
                    && let Some(entry) = s.find_brightness_mut(&name)
                {
                    let next = (entry.percent as i32 + delta).clamp(0, 100) as u32;
                    entry.percent = next;
                    return Ok(entry.to_list_entry());
                }
                Ok(json!({ "available": true, "percent": 50 }))
            }
            (ServiceDomain::Compositor, "night_light_get" | "night_light_status") => {
                if s.night_light_fail_status {
                    return Err(HostError::Unsupported("night light unavailable".to_owned()));
                }
                Ok(s.night_light_json())
            }
            (ServiceDomain::Compositor, "toggle_night_light") => {
                s.night_light_enabled = !s.night_light_enabled;
                s.night_light_active = s.night_light_enabled;
                s.night_light_mode = if s.night_light_enabled {
                    "manual".to_owned()
                } else {
                    "off".to_owned()
                };
                Ok(json!({
                    "ok": true,
                    "enabled": s.night_light_enabled,
                    "temperature_k": s.night_light_kelvin,
                    "kelvin": s.night_light_kelvin,
                    "mode": s.night_light_mode,
                }))
            }
            (ServiceDomain::Compositor, "night_light_set" | "set_night_light") => {
                if let Some(enabled) = params.get("enabled").and_then(Value::as_bool) {
                    s.night_light_enabled = enabled;
                    s.night_light_active = enabled;
                    s.night_light_mode = if enabled {
                        "manual".to_owned()
                    } else {
                        "off".to_owned()
                    };
                }
                if let Some(k) = params
                    .get("temperature_k")
                    .or_else(|| params.get("kelvin"))
                    .and_then(Value::as_u64)
                {
                    s.night_light_kelvin = k as u32;
                }
                Ok(json!({
                    "ok": true,
                    "enabled": s.night_light_enabled,
                    "temperature_k": s.night_light_kelvin,
                    "kelvin": s.night_light_kelvin,
                    "mode": s.night_light_mode,
                }))
            }
            (ServiceDomain::Theme, "text_size") => Ok(json!(13.0)),
            (ServiceDomain::Theme, "set_text_size") => Ok(json!({ "ok": true, "base_size": 14.0 })),
            _ => Ok(json!({ "ok": true })),
        }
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
        font_scale: 1.0,
        vertical: false,
        panel_open: false,
        fullscreen: false,
        reduce_motion: false,
    }
}

fn node_props(node: &ViewNode) -> Option<&NodeProps> {
    match node {
        ViewNode::Row { props, .. }
        | ViewNode::Col { props, .. }
        | ViewNode::Stack { props, .. }
        | ViewNode::Spacer { props, .. }
        | ViewNode::Scroll { props, .. }
        | ViewNode::Grid { props, .. }
        | ViewNode::Box { props, .. }
        | ViewNode::BarIconButton { props, .. }
        | ViewNode::Text { props, .. }
        | ViewNode::Icon { props, .. }
        | ViewNode::Marquee { props, .. }
        | ViewNode::Image { props, .. }
        | ViewNode::Dot { props, .. }
        | ViewNode::Button { props, .. }
        | ViewNode::Toggle { props, .. }
        | ViewNode::Slider { props, .. }
        | ViewNode::Dropdown { props, .. }
        | ViewNode::Segmented { props, .. }
        | ViewNode::TextField { props, .. }
        | ViewNode::NumberField { props, .. }
        | ViewNode::Progress { props, .. }
        | ViewNode::PanelHero { props, .. }
        | ViewNode::SectionHeader { props, .. }
        | ViewNode::Separator { props, .. }
        | ViewNode::MenuRow { props, .. }
        | ViewNode::Canvas { props, .. } => Some(props),
    }
}

fn walk_nodes<'a>(node: &'a ViewNode, f: &mut impl FnMut(&'a ViewNode)) {
    f(node);
    match node {
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. }
        | ViewNode::Box { children, .. } => {
            for child in children {
                walk_nodes(child, f);
            }
        }
        ViewNode::SectionHeader {
            trailing: Some(t), ..
        }
        | ViewNode::PanelHero {
            trailing: Some(t), ..
        } => {
            walk_nodes(t, f);
        }
        _ => {}
    }
}

fn collect_texts(node: &ViewNode) -> Vec<String> {
    let mut out = Vec::new();
    walk_nodes(node, &mut |n| match n {
        ViewNode::Text { text, .. } | ViewNode::Marquee { text, .. } => out.push(text.clone()),
        ViewNode::Button { label, .. } => out.push(label.clone()),
        ViewNode::Toggle {
            label, description, ..
        } => {
            out.push(label.clone());
            if let Some(desc) = description {
                out.push(desc.clone());
            }
        }
        ViewNode::SectionHeader { title, .. } => out.push(title.clone()),
        ViewNode::PanelHero {
            title, subtitle, ..
        } => {
            out.push(title.clone());
            if let Some(sub) = subtitle {
                out.push(sub.clone());
            }
        }
        ViewNode::MenuRow { label, .. } => out.push(label.clone()),
        ViewNode::Segmented { options, .. } => {
            for opt in options {
                out.push(opt.label.clone());
            }
        }
        _ => {}
    });
    out
}

fn has_key(node: &ViewNode, target_key: &str) -> bool {
    let mut found = false;
    walk_nodes(node, &mut |n| {
        if node_props(n).and_then(|p| p.events.key.as_deref()) == Some(target_key) {
            found = true;
        }
    });
    found
}

#[derive(Debug)]
struct SliderSnapshot {
    min: f64,
    max: f64,
    step: Option<f64>,
    value: f64,
    unit: Option<String>,
    ticks: Vec<SliderTick>,
    on_commit: Option<ActionRef>,
}

fn find_slider(node: &ViewNode, target_key: &str) -> Option<SliderSnapshot> {
    let mut result = None;
    walk_nodes(node, &mut |n| {
        if let ViewNode::Slider {
            props,
            min,
            max,
            step,
            value,
            unit,
            ticks,
            on_commit,
            ..
        } = n
            && props.events.key.as_deref() == Some(target_key)
        {
            result = Some(SliderSnapshot {
                min: *min,
                max: *max,
                step: *step,
                value: *value,
                unit: unit.clone(),
                ticks: ticks.clone(),
                on_commit: on_commit.clone(),
            });
        }
    });
    result
}

#[derive(Debug)]
struct ToggleSnapshot {
    label: String,
    description: Option<String>,
    checked: bool,
    on_change: Option<ActionRef>,
}

fn find_toggle(node: &ViewNode, target_key: &str) -> Option<ToggleSnapshot> {
    let mut result = None;
    walk_nodes(node, &mut |n| {
        if let ViewNode::Toggle {
            props,
            label,
            description,
            checked,
            on_change,
            ..
        } = n
            && props.events.key.as_deref() == Some(target_key)
        {
            result = Some(ToggleSnapshot {
                label: label.clone(),
                description: description.clone(),
                checked: *checked,
                on_change: on_change.clone(),
            });
        }
    });
    result
}

fn find_button_on_press(
    node: &ViewNode,
    target_key: &str,
) -> Option<(String, bool, Option<ActionRef>)> {
    let mut result = None;
    walk_nodes(node, &mut |n| {
        if let ViewNode::Button {
            props,
            label,
            active,
            ..
        } = n
            && props.events.key.as_deref() == Some(target_key)
        {
            result = Some((label.clone(), *active, props.events.on_press.clone()));
        }
    });
    result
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

#[test]
fn night_light_hidden_when_unavailable() {
    let mut state = MonitorMockState::mixed_three_outputs();
    state.night_light_available = false;
    state.night_light_fail_status = true;
    let bridge = Arc::new(MonitorMockBridge::new(state));
    let mut mgr = load_monitor_extension(Arc::clone(&bridge));

    let panel = render_panel_or_panic(&mut mgr, "eDP-1");
    assert!(
        !has_key(&panel, "night_light_section"),
        "Night Light section must be hidden when night_light_status fails"
    );
    assert!(
        !has_key(&panel, "night_light_toggle"),
        "Night Light toggle must be hidden when unavailable"
    );

    // Reactive `monitor.changed` with `night_light_enabled: false` (default MonitorSnapshot)
    // must NOT unhide Night Light while still updating `display_backlight`.
    let _ = mgr.deliver_event(
        "monitor.changed",
        json!({
            "display_backlight": {
                "available": true,
                "percent": 65,
                "device": "intel_backlight"
            },
            "kbd_backlight": {
                "available": false,
                "percent": 0
            },
            "night_light_enabled": false,
            "night_light_kelvin": 4000
        }),
    );
    let panel_after_mon = render_panel_or_panic(&mut mgr, "eDP-1");
    assert!(
        !has_key(&panel_after_mon, "night_light_section"),
        "monitor.changed with night_light_enabled=false must NOT unhide unavailable Night Light"
    );
    let Some(edp_after_mon) = find_slider(&panel_after_mon, "brightness_slider:eDP-1") else {
        panic!("expected eDP-1 brightness slider after monitor.changed");
    };
    assert_eq!(edp_after_mon.value, 65.0);

    // Reactive `compositor.changed` carrying `monitor` with `night_light_enabled: false`
    // must also keep Night Light hidden while applying `display_backlight`.
    let _ = mgr.deliver_event(
        "compositor.changed",
        json!({
            "monitor": {
                "display_backlight": {
                    "available": true,
                    "percent": 60,
                    "device": "intel_backlight"
                },
                "kbd_backlight": {
                    "available": false,
                    "percent": 0
                },
                "night_light_enabled": false,
                "night_light_kelvin": 4000
            }
        }),
    );
    let panel_after_comp = render_panel_or_panic(&mut mgr, "eDP-1");
    assert!(
        !has_key(&panel_after_comp, "night_light_section"),
        "compositor.changed with monitor.night_light_enabled=false must NOT unhide unavailable Night Light"
    );
    let Some(edp_after_comp) = find_slider(&panel_after_comp, "brightness_slider:eDP-1") else {
        panic!("expected eDP-1 brightness slider after compositor.changed");
    };
    assert_eq!(edp_after_comp.value, 60.0);

    // Explicit `available: false` payload also keeps Night Light hidden.
    let mut state_explicit = MonitorMockState::mixed_three_outputs();
    state_explicit.night_light_available = false;
    state_explicit.night_light_fail_status = false;
    let bridge_explicit = Arc::new(MonitorMockBridge::new(state_explicit));
    let mut mgr_explicit = load_monitor_extension(Arc::clone(&bridge_explicit));
    let panel_explicit = render_panel_or_panic(&mut mgr_explicit, "eDP-1");
    assert!(
        !has_key(&panel_explicit, "night_light_section"),
        "Night Light section must be hidden when status reports available=false"
    );
}

#[test]
fn night_light_toggle_slider_clamping_and_presets() {
    let bridge = Arc::new(MonitorMockBridge::new(
        MonitorMockState::mixed_three_outputs(),
    ));
    let mut mgr = load_monitor_extension(Arc::clone(&bridge));

    // Initially Night Light is available & disabled: toggle shows, slider & presets stay collapsed.
    let panel_off = render_panel_or_panic(&mut mgr, "eDP-1");
    let Some(toggle_off) = find_toggle(&panel_off, "night_light_toggle") else {
        panic!("expected night_light_toggle when night_light_available=true");
    };
    assert_eq!(toggle_off.label, "Night Light");
    assert!(!toggle_off.checked);
    assert_eq!(toggle_off.description.as_deref(), Some("Off · 6500K"));
    assert_eq!(
        toggle_off.on_change.as_ref().map(|a| a.handler.as_str()),
        Some("toggle_night_light")
    );
    assert!(
        !has_key(&panel_off, "night_light_temp_slider"),
        "temperature slider should only render when Night Light is enabled"
    );
    assert!(
        !has_key(&panel_off, "night_light_presets"),
        "preset pills should only render when Night Light is enabled"
    );

    // Toggle Night Light ON via `toggle_night_light` -> invokes shell.compositor.toggle_night_light().
    bridge.clear_records();
    dispatch_or_panic(&mut mgr, "toggle_night_light", json!({ "checked": true }));
    {
        let s = bridge.lock_state();
        assert!(
            s.service_calls.iter().any(|(dom, method, _)| {
                *dom == ServiceDomain::Compositor && method == "toggle_night_light"
            }),
            "toggle_night_light action must invoke shell.compositor.toggle_night_light()"
        );
    }

    // Panel now renders slider (2500..=6500, step 100, unit K, ticks 3000K..6500K) + 3 preset pills.
    let panel_on = render_panel_or_panic(&mut mgr, "eDP-1");
    let Some(slider) = find_slider(&panel_on, "night_light_temp_slider") else {
        panic!("expected night_light_temp_slider when Night Light is enabled");
    };
    assert_eq!(slider.min, 2500.0);
    assert_eq!(slider.max, 6500.0);
    assert_eq!(slider.step, Some(100.0));
    assert_eq!(slider.value, 4000.0);
    assert_eq!(slider.unit.as_deref(), Some("K"));
    let tick_values: Vec<f64> = slider.ticks.iter().map(|t| t.value).collect();
    assert_eq!(tick_values, vec![3000.0, 4000.0, 5000.0, 6500.0]);

    for (key, expected_label, expected_k) in [
        ("night_light_preset:3500", "Warm 3500K", 3500_i64),
        ("night_light_preset:4500", "Balanced 4500K", 4500_i64),
        ("night_light_preset:6500", "Day 6500K", 6500_i64),
    ] {
        let Some((label, _active, on_press)) = find_button_on_press(&panel_on, key) else {
            panic!("expected quick preset pill {key}");
        };
        assert_eq!(label, expected_label);
        let Some(action) = on_press else {
            panic!("expected on_press action on {key}");
        };
        assert_eq!(action.handler, "set_night_light_preset");
        assert_eq!(
            action
                .payload
                .as_ref()
                .and_then(|p| p.get("temperature_k"))
                .and_then(Value::as_i64),
            Some(expected_k)
        );
    }

    // Slider Kelvin clamping: below 2500 -> 2500, above 6500 -> 6500, fractional -> 100K step.
    bridge.clear_records();
    dispatch_or_panic(
        &mut mgr,
        "night_light_temp_commit",
        json!({ "value": 1200 }),
    );
    dispatch_or_panic(
        &mut mgr,
        "night_light_temp_commit",
        json!({ "value": 9100 }),
    );
    dispatch_or_panic(
        &mut mgr,
        "night_light_temp_commit",
        json!({ "value": 3760 }),
    );
    {
        let s = bridge.lock_state();
        let temps: Vec<(bool, u64)> = s
            .service_calls
            .iter()
            .filter(|(dom, method, _)| {
                *dom == ServiceDomain::Compositor && method == "night_light_set"
            })
            .filter_map(|(_, _, p)| {
                Some((
                    p.get("enabled")?.as_bool()?,
                    p.get("temperature_k")?.as_u64()?,
                ))
            })
            .collect();
        assert_eq!(
            temps,
            vec![(true, 2500), (true, 6500), (true, 3800)],
            "Kelvin slider commits must strictly clamp to 2500..=6500 in 100K steps"
        );
    }

    // Quick preset pills invoke set_night_light({ enabled = true, temperature_k = k }).
    bridge.clear_records();
    for preset_k in [3500_u64, 4500_u64, 6500_u64] {
        dispatch_or_panic(
            &mut mgr,
            "set_night_light_preset",
            json!({ "temperature_k": preset_k }),
        );
    }
    {
        let s = bridge.lock_state();
        let preset_calls: Vec<(bool, u64)> = s
            .service_calls
            .iter()
            .filter(|(dom, method, _)| {
                *dom == ServiceDomain::Compositor && method == "night_light_set"
            })
            .filter_map(|(_, _, p)| {
                Some((
                    p.get("enabled")?.as_bool()?,
                    p.get("temperature_k")?.as_u64()?,
                ))
            })
            .collect();
        assert_eq!(
            preset_calls,
            vec![(true, 3500), (true, 4500), (true, 6500)],
            "preset pills must call set_night_light with exact Kelvin"
        );
    }

    // Toggle Night Light OFF collapses slider & presets again.
    dispatch_or_panic(&mut mgr, "toggle_night_light", json!({ "checked": false }));
    let panel_off_again = render_panel_or_panic(&mut mgr, "eDP-1");
    assert!(!has_key(&panel_off_again, "night_light_temp_slider"));
    assert!(!has_key(&panel_off_again, "night_light_presets"));
}

#[test]
fn per_monitor_brightness_mixed_sysfs_ddc_and_multi_monitor_list() {
    let bridge = Arc::new(MonitorMockBridge::new(
        MonitorMockState::mixed_three_outputs(),
    ));
    let mut mgr = load_monitor_extension(Arc::clone(&bridge));

    // Verify brightness_list() was queried during init.
    {
        let s = bridge.lock_state();
        assert!(
            s.service_calls.iter().any(|(dom, method, _)| {
                *dom == ServiceDomain::Compositor && method == "brightness_list"
            }),
            "init() must hydrate brightness_by_output via shell.compositor.brightness_list()"
        );
    }

    // 1. eDP-1 (internal sysfs) selected: shows selected slider + Internal tag + multi-monitor list.
    let panel_edp = render_panel_or_panic(&mut mgr, "eDP-1");
    let edp_texts = collect_texts(&panel_edp);
    assert!(
        edp_texts.iter().any(|t| t == "Brightness"),
        "expected 'Brightness' header for eDP-1, got {edp_texts:?}"
    );
    assert!(
        edp_texts.iter().any(|t| t == "Internal"),
        "expected 'Internal' backend tag for sysfs monitor, got {edp_texts:?}"
    );
    let Some(edp_slider) = find_slider(&panel_edp, "brightness_slider:eDP-1") else {
        panic!("expected brightness_slider:eDP-1");
    };
    assert_eq!(edp_slider.min, 0.0);
    assert_eq!(edp_slider.max, 100.0);
    assert_eq!(edp_slider.value, 80.0);

    // Compact multi-monitor brightness list appears since 2 outputs (eDP-1, DP-1) are available.
    assert!(
        has_key(&panel_edp, "multi_monitor_brightness_section"),
        "expected compact multi-monitor brightness list when >= 2 outputs are available"
    );
    assert!(has_key(&panel_edp, "multi_brightness_slider:eDP-1"));
    assert!(has_key(&panel_edp, "multi_brightness_slider:DP-1"));
    assert!(
        !has_key(&panel_edp, "multi_brightness_slider:HDMI-A-1"),
        "unavailable HDMI-A-1 must not appear in multi-monitor brightness list"
    );
    let Some(multi_dp) = find_slider(&panel_edp, "multi_brightness_slider:DP-1") else {
        panic!("expected multi_brightness_slider:DP-1");
    };
    assert_eq!(multi_dp.value, 55.0);
    assert_eq!(
        multi_dp.on_commit.as_ref().map(|a| a.handler.as_str()),
        Some("output_brightness_commit")
    );
    assert_eq!(
        multi_dp
            .on_commit
            .as_ref()
            .and_then(|a| a.payload.as_ref())
            .and_then(|p| p.get("output"))
            .and_then(Value::as_str),
        Some("DP-1")
    );

    // 2. Multi-monitor list dispatches brightness_set({ output = name, percent = pct }) strictly clamped 0..=100.
    bridge.clear_records();
    dispatch_or_panic(
        &mut mgr,
        "output_brightness_commit",
        json!({ "output": "DP-1", "value": 38.4 }),
    );
    dispatch_or_panic(
        &mut mgr,
        "output_brightness_commit",
        json!({ "output": "eDP-1", "value": 135 }),
    );
    dispatch_or_panic(
        &mut mgr,
        "output_brightness_commit",
        json!({ "output": "DP-1", "value": -12 }),
    );
    {
        let s = bridge.lock_state();
        let set_calls: Vec<(String, u64)> = s
            .service_calls
            .iter()
            .filter(|(dom, method, _)| {
                *dom == ServiceDomain::Compositor && method == "brightness_set"
            })
            .filter_map(|(_, _, p)| {
                Some((
                    p.get("output")?.as_str()?.to_owned(),
                    p.get("percent")?.as_u64()?,
                ))
            })
            .collect();
        assert_eq!(
            set_calls,
            vec![
                ("DP-1".to_owned(), 38),
                ("eDP-1".to_owned(), 100),
                ("DP-1".to_owned(), 0),
            ],
            "multi-monitor brightness sliders must emit strict integer 0..=100 payloads"
        );
    }

    // 3. Select DP-1 (external DDC/CI) -> shows 'Brightness · DDC/CI' slider.
    dispatch_or_panic(&mut mgr, "select_monitor", json!({ "index": 2 }));
    let panel_dp = render_panel_or_panic(&mut mgr, "DP-1");
    let dp_texts = collect_texts(&panel_dp);
    assert!(
        dp_texts.iter().any(|t| t == "Brightness · DDC/CI"),
        "expected 'Brightness · DDC/CI' header for external DDC/CI display, got {dp_texts:?}"
    );
    assert!(has_key(&panel_dp, "brightness_slider:DP-1"));

    // 4. Select HDMI-A-1 (unavailable) -> selected monitor brightness slider is hidden cleanly.
    dispatch_or_panic(&mut mgr, "select_monitor", json!({ "index": 3 }));
    let panel_hdmi = render_panel_or_panic(&mut mgr, "HDMI-A-1");
    assert!(
        !has_key(&panel_hdmi, "brightness_slider:HDMI-A-1"),
        "unavailable monitor must hide its selected brightness slider"
    );
    let hdmi_texts = collect_texts(&panel_hdmi);
    assert!(
        !hdmi_texts.iter().any(|t| t.starts_with("Brightness")),
        "unavailable monitor must not display a Brightness header, got {hdmi_texts:?}"
    );
}

#[test]
fn brightness_hidden_when_ddc_unavailable_and_multi_list_hidden_with_single_controllable() {
    // Case A: Single monitor with DDC/CI unavailable -> no brightness controls at all.
    let mut state_none = MonitorMockState::mixed_three_outputs();
    state_none.outputs = vec![state_none.outputs[2].clone()];
    state_none.brightness = vec![MockBrightness::unavailable("HDMI-A-1")];
    let bridge_none = Arc::new(MonitorMockBridge::new(state_none));
    let mut mgr_none = load_monitor_extension(Arc::clone(&bridge_none));

    let panel_none = render_panel_or_panic(&mut mgr_none, "HDMI-A-1");
    assert!(!has_key(&panel_none, "brightness_slider:HDMI-A-1"));
    assert!(!has_key(&panel_none, "multi_monitor_brightness_section"));

    // Case B: 2 monitors where only 1 (eDP-1) is controllable -> single slider on eDP-1, NO multi-monitor list.
    let mut state_one = MonitorMockState::mixed_three_outputs();
    state_one.outputs = vec![state_one.outputs[0].clone(), state_one.outputs[2].clone()];
    state_one.brightness = vec![
        MockBrightness::sysfs("eDP-1", 72, "intel_backlight"),
        MockBrightness::unavailable("HDMI-A-1"),
    ];
    let bridge_one = Arc::new(MonitorMockBridge::new(state_one));
    let mut mgr_one = load_monitor_extension(Arc::clone(&bridge_one));

    let panel_edp = render_panel_or_panic(&mut mgr_one, "eDP-1");
    assert!(has_key(&panel_edp, "brightness_slider:eDP-1"));
    assert!(
        !has_key(&panel_edp, "multi_monitor_brightness_section"),
        "multi-monitor brightness list must stay hidden when fewer than 2 outputs are controllable"
    );
}

#[test]
fn bar_scroll_wheel_targets_bar_monitor_and_skips_unavailable() {
    let bridge = Arc::new(MonitorMockBridge::new(
        MonitorMockState::mixed_three_outputs(),
    ));
    let mut mgr = load_monitor_extension(Arc::clone(&bridge));

    // Render bar on DP-1 -> verify bar icon button binds output="DP-1" in on_wheel and monitor="DP-1" in on_press.
    let bar_dp = render_bar_or_panic(&mut mgr, "DP-1");
    let Some(bar_props) = node_props(&bar_dp) else {
        panic!("expected props on bar_icon_button");
    };
    let Some(wheel_action) = &bar_props.events.on_wheel else {
        panic!("expected on_wheel on bar_icon_button");
    };
    assert_eq!(wheel_action.handler, "bar_wheel");
    assert_eq!(
        wheel_action
            .payload
            .as_ref()
            .and_then(|p| p.get("output"))
            .and_then(Value::as_str),
        Some("DP-1")
    );
    let Some(press_action) = &bar_props.events.on_press else {
        panic!("expected on_press on bar_icon_button");
    };
    assert_eq!(press_action.handler, "toggle_panel");
    assert_eq!(
        press_action
            .payload
            .as_ref()
            .and_then(|p| p.get("monitor"))
            .and_then(Value::as_str),
        Some("DP-1")
    );

    // Scroll up/down on DP-1, double-step up on eDP-1, and scroll on unavailable HDMI-A-1 (ignored).
    bridge.clear_records();
    dispatch_or_panic(
        &mut mgr,
        "bar_wheel",
        json!({ "output": "DP-1", "direction": "up", "steps_y": 1 }),
    );
    dispatch_or_panic(
        &mut mgr,
        "bar_wheel",
        json!({ "output": "DP-1", "direction": "down", "steps_y": -1 }),
    );
    dispatch_or_panic(
        &mut mgr,
        "bar_wheel",
        json!({ "output": "eDP-1", "direction": "up", "steps_y": 2 }),
    );
    dispatch_or_panic(
        &mut mgr,
        "bar_wheel",
        json!({ "output": "HDMI-A-1", "direction": "up", "steps_y": 1 }),
    );

    let s = bridge.lock_state();
    let adjust_calls: Vec<(String, i64)> = s
        .service_calls
        .iter()
        .filter(|(dom, method, _)| {
            *dom == ServiceDomain::Compositor && method == "brightness_adjust"
        })
        .filter_map(|(_, _, p)| {
            Some((
                p.get("output")?.as_str()?.to_owned(),
                p.get("delta")?.as_i64()?,
            ))
        })
        .collect();
    assert_eq!(
        adjust_calls,
        vec![
            ("DP-1".to_owned(), 5),
            ("DP-1".to_owned(), -5),
            ("eDP-1".to_owned(), 10),
        ],
        "bar scroll wheel must dispatch brightness_adjust({{ output, delta }}) only for controllable outputs"
    );
}

#[test]
fn monitor_changed_and_toggle_panel_sync_state() {
    let bridge = Arc::new(MonitorMockBridge::new(
        MonitorMockState::mixed_three_outputs(),
    ));
    let mut mgr = load_monitor_extension(Arc::clone(&bridge));

    // Reactive `monitor.changed` updates sysfs brightness & Night Light without clobbering DDC/CI.
    let _ = mgr.deliver_event(
        "monitor.changed",
        json!({
            "display_backlight": {
                "available": true,
                "percent": 44,
                "device": "intel_backlight"
            },
            "kbd_backlight": {
                "available": false,
                "percent": 0
            },
            "night_light_enabled": true,
            "night_light_kelvin": 3200
        }),
    );

    let panel = render_panel_or_panic(&mut mgr, "eDP-1");
    let Some(edp_slider) = find_slider(&panel, "brightness_slider:eDP-1") else {
        panic!("expected eDP-1 brightness slider after monitor.changed");
    };
    assert_eq!(edp_slider.value, 44.0);
    let Some(dp_multi) = find_slider(&panel, "multi_brightness_slider:DP-1") else {
        panic!("expected DP-1 multi-monitor slider after monitor.changed");
    };
    assert_eq!(
        dp_multi.value, 55.0,
        "display_backlight update must not overwrite external DDC/CI brightness"
    );
    let Some(nl_slider) = find_slider(&panel, "night_light_temp_slider") else {
        panic!("expected Night Light slider enabled after monitor.changed");
    };
    assert_eq!(nl_slider.value, 3200.0);

    // toggle_panel & on_ipc("toggle") sync panel_open from res.visible returned by shell.ui.toggle_panel.
    bridge.clear_records();
    let ipc_open = match mgr.on_ipc("kylver.monitor", "toggle", vec![json!("DP-1")]) {
        Ok(val) => val,
        Err(err) => panic!("on_ipc(toggle) failed: {err}"),
    };
    assert_eq!(ipc_open.get("ok"), Some(&json!(true)));
    assert_eq!(ipc_open.get("visible"), Some(&json!(true)));

    let ipc_close = match mgr.on_ipc("kylver.monitor", "toggle", vec![]) {
        Ok(val) => val,
        Err(err) => panic!("second on_ipc(toggle) failed: {err}"),
    };
    assert_eq!(ipc_close.get("visible"), Some(&json!(false)));

    dispatch_or_panic(&mut mgr, "toggle_panel", json!({ "monitor": "eDP-1" }));
    let s = bridge.lock_state();
    assert_eq!(
        s.ui_commands
            .iter()
            .filter(|cmd| matches!(cmd, UiCommand::TogglePanel { .. }))
            .count(),
        3
    );
}

#[test]
fn existing_resolution_refresh_scale_rotation_and_layout_map_regression_free() {
    let bridge = Arc::new(MonitorMockBridge::new(
        MonitorMockState::mixed_three_outputs(),
    ));
    let mut mgr = load_monitor_extension(Arc::clone(&bridge));

    // Verify all existing C03 panel sections remain rendered cleanly.
    let panel = render_panel_or_panic(&mut mgr, "eDP-1");
    let texts = collect_texts(&panel);
    for expected in [
        "Built-in Laptop",
        "Text Size",
        "Scale",
        "Resolution",
        "Refresh Rate",
        "Display Enabled",
        "Extend",
        "Mirror",
        "Arrangement",
    ] {
        assert!(
            texts.iter().any(|t| t == expected),
            "expected C03 section '{expected}' in panel, got {texts:?}"
        );
    }
    assert!(has_key(&panel, "monitor_layout_canvas"));

    // Open rotation menu via keyboard 'r' and verify rotation menu renders; Escape closes menu first.
    dispatch_or_panic(&mut mgr, "panel_key", json!({ "key": "r", "ctrl": false }));
    let panel_rot = render_panel_or_panic(&mut mgr, "eDP-1");
    assert!(has_key(&panel_rot, "rotation_menu"));

    bridge.clear_records();
    dispatch_or_panic(
        &mut mgr,
        "set_resolution",
        json!({ "width": 1920, "height": 1200 }),
    );
    dispatch_or_panic(&mut mgr, "set_refresh", json!({ "refresh_mhz": 60_000 }));
    dispatch_or_panic(&mut mgr, "set_scale", json!({ "scale_120": 150 }));
    dispatch_or_panic(&mut mgr, "set_rotation", json!({ "transform": 1 }));
    dispatch_or_panic(
        &mut mgr,
        "layout_drag",
        json!({ "phase": "start", "x": 40, "y": 60 }),
    );
    dispatch_or_panic(
        &mut mgr,
        "layout_drag",
        json!({ "phase": "move", "dx": 20, "dy": 0 }),
    );
    dispatch_or_panic(
        &mut mgr,
        "layout_drag",
        json!({ "phase": "end", "dx": 20, "dy": 0 }),
    );
    dispatch_or_panic(
        &mut mgr,
        "panel_key",
        json!({ "key": "escape", "ctrl": false }),
    );

    let s = bridge.lock_state();
    assert!(s.service_calls.iter().any(|(dom, method, p)| {
        *dom == ServiceDomain::Compositor
            && method == "set_monitor"
            && p.get("width") == Some(&json!(1920))
            && p.get("height") == Some(&json!(1200))
    }));
    assert!(s.service_calls.iter().any(|(dom, method, p)| {
        *dom == ServiceDomain::Compositor
            && method == "set_monitor"
            && p.get("refresh_mhz") == Some(&json!(60_000))
    }));
    assert!(s.service_calls.iter().any(|(dom, method, p)| {
        *dom == ServiceDomain::Compositor
            && method == "set_monitor"
            && p.get("scale_120") == Some(&json!(150))
    }));
    assert!(s.service_calls.iter().any(|(dom, method, p)| {
        *dom == ServiceDomain::Compositor
            && method == "set_monitor"
            && p.get("transform") == Some(&json!(1))
    }));
    assert!(s.service_calls.iter().any(|(dom, method, p)| {
        *dom == ServiceDomain::Compositor
            && method == "set_monitor"
            && p.get("x").is_some()
            && p.get("y").is_some()
    }));
    assert!(
        s.ui_commands
            .iter()
            .any(|cmd| matches!(cmd, UiCommand::ClosePanel { .. })),
        "Escape when rotation menu is closed must close the monitor panel"
    );
}
