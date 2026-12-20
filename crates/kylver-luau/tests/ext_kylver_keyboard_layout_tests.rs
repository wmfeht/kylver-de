// SPDX-License-Identifier: MIT

//! Integration tests for the bundled `kylver.keyboard-layout` `--!strict` Luau extension
//! (`WP-08-10`): manifest & capability validation, single-layout auto-hide & `always_show`,
//! multi-layout XKB display & live `compositor.keyboard_layout_changed` updates, Fcitx5 IME
//! precedence (`あ`/`한`/`拼`/`注`) with `accent` tint, horizontal & vertical bar rendering,
//! left/secondary click routing for both `click_action = "cycle"` and `"panel"`, `toggle_panel`
//! `res.visible` sync & multi-monitor tracking without synthetic `"primary"` keys, quick-switcher
//! popup card selection (`set_xkb_layout(0-based idx)` and `set_im(name)`), and IPC commands.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kylver_luau::{
    ActionRef, ExtensionCapability, ExtensionKind, ExtensionManager, ExtensionStatus, HostBridge,
    HostError, HostResult, MonitorCtx, PanelCtx, ServiceDomain, UiCommand, ViewNode,
};
use serde_json::{Value, json};

#[path = "keyboard_layout/bar.rs"]
mod bar;
#[path = "keyboard_layout/clicks.rs"]
mod clicks;
#[path = "keyboard_layout/ipc.rs"]
mod ipc;
#[path = "keyboard_layout/switcher.rs"]
mod switcher;

const EXT_ID: &str = "kylver.keyboard-layout";
const IPC_ALIAS: &str = "keyboard-layout";

#[derive(Clone, Debug)]
struct MockXkbLayout {
    index: u32,
    code: String,
    variant: String,
    name: String,
    short_code: String,
}

impl MockXkbLayout {
    fn new(index: u32, (code, variant): (&str, &str), name: &str, short_code: &str) -> Self {
        Self {
            index,
            code: code.to_owned(),
            variant: variant.to_owned(),
            name: name.to_owned(),
            short_code: short_code.to_owned(),
        }
    }

    fn to_json(&self) -> Value {
        json!({
            "index": self.index,
            "code": self.code,
            "variant": self.variant,
            "name": self.name,
            "short_code": self.short_code,
        })
    }
}

#[derive(Clone, Debug)]
struct MockFcitx5Im {
    name: String,
    layout: String,
    short_label: String,
    is_keyboard: bool,
}

impl MockFcitx5Im {
    fn new(name: &str, layout: &str, short_label: &str, is_keyboard: bool) -> Self {
        Self {
            name: name.to_owned(),
            layout: layout.to_owned(),
            short_label: short_label.to_owned(),
            is_keyboard,
        }
    }

    fn to_json(&self) -> Value {
        json!({
            "name": self.name,
            "layout": self.layout,
            "short_label": self.short_label,
            "is_keyboard": self.is_keyboard,
        })
    }
}

#[derive(Clone, Debug, Default)]
enum UiCommandMode {
    #[default]
    Normal,
    OkFalse,
    HostErr(String),
}

struct KeyboardMockState {
    xkb_active_index: u32,
    xkb_layouts: Vec<MockXkbLayout>,
    fcitx5_available: bool,
    fcitx5_active_im: String,
    fcitx5_short_label: String,
    fcitx5_is_ime_active: bool,
    fcitx5_ims: Vec<MockFcitx5Im>,
    compositor_calls: Vec<(String, Value)>,
    fcitx5_calls: Vec<(String, Value)>,
    ui_commands: Vec<UiCommand>,
    ui_command_mode: UiCommandMode,
    toggle_panel_visible: Option<bool>,
    open_panel_visible: Option<bool>,
    config_override: Option<Value>,
}

impl KeyboardMockState {
    fn single_layout_us() -> Self {
        Self {
            xkb_active_index: 0,
            xkb_layouts: vec![MockXkbLayout::new(0, ("us", ""), "English (US)", "US")],
            fcitx5_available: false,
            fcitx5_active_im: String::new(),
            fcitx5_short_label: String::new(),
            fcitx5_is_ime_active: false,
            fcitx5_ims: Vec::new(),
            compositor_calls: Vec::new(),
            fcitx5_calls: Vec::new(),
            ui_commands: Vec::new(),
            ui_command_mode: UiCommandMode::Normal,
            toggle_panel_visible: None,
            open_panel_visible: None,
            config_override: None,
        }
    }

    fn multi_layout_us_de_fr() -> Self {
        Self {
            xkb_active_index: 0,
            xkb_layouts: vec![
                MockXkbLayout::new(0, ("us", ""), "English (US)", "US"),
                MockXkbLayout::new(1, ("de", "nodeadkeys"), "German", "DE"),
                MockXkbLayout::new(2, ("fr", ""), "French", "FR"),
            ],
            ..Self::single_layout_us()
        }
    }

    fn xkb_snapshot(&self) -> Value {
        let active = self
            .xkb_layouts
            .iter()
            .find(|l| l.index == self.xkb_active_index)
            .or_else(|| self.xkb_layouts.first());
        let (active_name, active_short_code) = match active {
            Some(entry) => (entry.name.as_str(), entry.short_code.as_str()),
            None => ("", ""),
        };
        let layouts: Vec<Value> = self
            .xkb_layouts
            .iter()
            .map(MockXkbLayout::to_json)
            .collect();
        json!({
            "active_index": self.xkb_active_index,
            "active_name": active_name,
            "active_short_code": active_short_code,
            "layouts": layouts,
            "model": "",
            "options": "grp:win_space_toggle",
            "repeat_delay": 300,
            "repeat_rate": 35,
        })
    }

    fn compositor_snapshot(&self) -> Value {
        json!({
            "wayland_display": "wayland-test",
            "active_workspace": 1,
            "active_layout": "master",
            "available_layouts": ["master", "dwindle"],
            "shell_connected": true,
            "theme_name": "kylver-dark",
            "roundness_percent": 100,
            "workspaces": [],
            "windows": [],
            "outputs": [],
            "panels": [],
            "input": {
                "keyboard": self.xkb_snapshot(),
                "cursor": { "theme": "Adwaita", "size": 24 },
                "devices": [],
            }
        })
    }

    fn fcitx5_snapshot(&self) -> Value {
        let items: Vec<Value> = self.fcitx5_ims.iter().map(MockFcitx5Im::to_json).collect();
        json!({
            "available": self.fcitx5_available,
            "active_im": self.fcitx5_active_im,
            "short_label": self.fcitx5_short_label,
            "is_ime_active": self.fcitx5_is_ime_active,
            "groups": if items.is_empty() {
                json!([])
            } else {
                json!([{
                    "name": "Default",
                    "default_layout": "us",
                    "default_im": "keyboard-us",
                    "items": items.clone(),
                }])
            },
            "input_methods": items,
        })
    }

    fn apply_fcitx5_im(&mut self, name: &str) {
        self.fcitx5_active_im = name.to_owned();
        if let Some(found) = self.fcitx5_ims.iter().find(|im| im.name == name) {
            self.fcitx5_short_label = found.short_label.clone();
            self.fcitx5_is_ime_active = !found.is_keyboard;
        } else {
            self.fcitx5_is_ime_active = !name.to_ascii_lowercase().starts_with("keyboard-");
            self.fcitx5_short_label = match name.to_ascii_lowercase().as_str() {
                "mozc" => "あ".to_owned(),
                "hangul" => "한".to_owned(),
                "pinyin" | "rime" => "拼".to_owned(),
                "chewing" => "注".to_owned(),
                _ => "IM".to_owned(),
            };
        }
    }
}

struct KeyboardMockBridge {
    state: Mutex<KeyboardMockState>,
}

impl KeyboardMockBridge {
    fn new(state: KeyboardMockState) -> Self {
        Self {
            state: Mutex::new(state),
        }
    }

    fn with_state<R>(&self, f: impl FnOnce(&mut KeyboardMockState) -> R) -> R {
        match self.state.lock() {
            Ok(mut guard) => f(&mut guard),
            Err(poisoned) => f(&mut poisoned.into_inner()),
        }
    }
}

impl HostBridge for KeyboardMockBridge {
    fn config_get(&self, ext_id: &str) -> HostResult<Value> {
        self.with_state(|s| {
            if ext_id == EXT_ID
                && let Some(cfg) = &s.config_override
            {
                return Ok(cfg.clone());
            }
            Ok(json!({}))
        })
    }

    fn ui_command(&self, ext_id: &str, command: UiCommand) -> HostResult<Value> {
        if ext_id != EXT_ID {
            return Ok(json!({ "ok": true }));
        }
        self.with_state(|s| {
            let visible = match command {
                UiCommand::TogglePanel { .. } => s.toggle_panel_visible,
                UiCommand::OpenPanel { .. } => s.open_panel_visible,
                _ => None,
            };
            s.ui_commands.push(command);
            match &s.ui_command_mode {
                UiCommandMode::Normal => {
                    if let Some(v) = visible {
                        Ok(json!({ "ok": true, "visible": v }))
                    } else {
                        Ok(json!({ "ok": true }))
                    }
                }
                UiCommandMode::OkFalse => Ok(json!({ "ok": false })),
                UiCommandMode::HostErr(msg) => Err(HostError::OperationFailed(msg.clone())),
            }
        })
    }

    fn service_call(
        &self,
        ext_id: &str,
        domain: ServiceDomain,
        method: &str,
        params: Value,
    ) -> HostResult<Value> {
        if ext_id != EXT_ID {
            return Ok(json!({ "ok": true }));
        }
        self.with_state(|s| match domain {
            ServiceDomain::Compositor => s.compositor_call(method, &params),
            ServiceDomain::Fcitx5 => s.fcitx5_call(method, &params),
            _ => Ok(json!({ "ok": true })),
        })
    }
}

impl KeyboardMockState {
    fn compositor_call(&mut self, method: &str, params: &Value) -> HostResult<Value> {
        self.compositor_calls
            .push((method.to_owned(), params.clone()));
        match method {
            "snapshot" | "status" | "read" => Ok(self.compositor_snapshot()),
            "input_snapshot" => Ok(json!({
                "keyboard": self.xkb_snapshot(),
                "cursor": { "theme": "Adwaita", "size": 24 },
                "devices": [],
            })),
            "switch_keyboard_layout" | "cycle_xkb_layout" => self.cycle_layout(params),
            "set_keyboard_layout" | "set_xkb_layout" => {
                let idx = params
                    .as_u64()
                    .or_else(|| params.get("index").and_then(Value::as_u64))
                    .ok_or_else(|| {
                        HostError::InvalidArgument(
                            "set_keyboard_layout requires non-negative index".to_owned(),
                        )
                    })?;
                self.xkb_active_index = idx as u32;
                Ok(json!({ "ok": true, "index": idx }))
            }
            other => Err(HostError::Unsupported(format!(
                "service.compositor.{other}"
            ))),
        }
    }

    fn cycle_layout(&mut self, params: &Value) -> HostResult<Value> {
        let delta = params
            .as_i64()
            .or_else(|| params.get("delta").and_then(Value::as_i64))
            .unwrap_or(1);
        if !self.xkb_layouts.is_empty() {
            let len = self.xkb_layouts.len() as i64;
            let cur = i64::from(self.xkb_active_index);
            let next = (cur + delta).rem_euclid(len) as u32;
            self.xkb_active_index = next;
        }
        Ok(json!({ "ok": true, "delta": delta }))
    }

    fn fcitx5_call(&mut self, method: &str, params: &Value) -> HostResult<Value> {
        self.fcitx5_calls.push((method.to_owned(), params.clone()));
        match method {
            "status" | "state" | "snapshot" | "read" => Ok(self.fcitx5_snapshot()),
            "cycle" => {
                if !self.fcitx5_ims.is_empty() {
                    let pos = self
                        .fcitx5_ims
                        .iter()
                        .position(|im| im.name == self.fcitx5_active_im)
                        .unwrap_or(0);
                    let next_idx = (pos + 1) % self.fcitx5_ims.len();
                    let next_name = self.fcitx5_ims[next_idx].name.clone();
                    self.apply_fcitx5_im(&next_name);
                }
                Ok(self.fcitx5_snapshot())
            }
            "set_current_im" | "set_im" => {
                let name = params
                    .as_str()
                    .or_else(|| params.get("name").and_then(Value::as_str))
                    .ok_or_else(|| {
                        HostError::InvalidArgument("set_im requires string name".to_owned())
                    })?
                    .to_owned();
                self.apply_fcitx5_im(&name);
                Ok(self.fcitx5_snapshot())
            }
            other => Err(HostError::Unsupported(format!("service.fcitx5.{other}"))),
        }
    }
}

fn bundled_extensions_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions")
}

fn load_manager(bridge: Arc<KeyboardMockBridge>) -> ExtensionManager {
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
    assert_eq!(
        mgr.extension_status(EXT_ID),
        Some(&ExtensionStatus::Active),
        "kylver.keyboard-layout must be Active after load"
    );
    mgr
}

fn assert_zero_runtime_errors(mgr: &ExtensionManager) {
    match mgr.diagnostics(EXT_ID) {
        Some(diag) => {
            assert_eq!(
                diag.errors, 0,
                "kylver.keyboard-layout recorded runtime errors: {diag:?}"
            );
        }
        None => panic!("missing diagnostics for {EXT_ID}"),
    }
}

fn monitor_ctx(name: &str, vertical: bool, panel_open: bool) -> MonitorCtx {
    MonitorCtx {
        monitor_name: name.to_owned(),
        width: 2560,
        height: 1440,
        scale: 1.0,
        bar_position: if vertical { "left" } else { "top" }.to_owned(),
        bar_thickness: if vertical { 36.0 } else { 32.0 },
        available_bar_span: None,
        font_scale: 1.0,
        vertical,
        panel_open,
        fullscreen: false,
        reduce_motion: false,
    }
}

fn default_panel_ctx() -> PanelCtx {
    PanelCtx {
        monitor_name: "DP-1".to_owned(),
        panel_id: Some(EXT_ID.to_owned()),
        width: 260.0,
        max_height: 380.0,
        font_scale: 1.0,
        reduce_motion: false,
    }
}

fn render_bar_some(mgr: &mut ExtensionManager, ctx: &MonitorCtx) -> ViewNode {
    match mgr.render_bar(EXT_ID, ctx) {
        Some(node) => node,
        None => panic!("expected render_bar to return Some(ViewNode), got None"),
    }
}

fn render_panel_some(mgr: &mut ExtensionManager) -> ViewNode {
    match mgr.render_panel(EXT_ID, &default_panel_ctx()) {
        Some(node) => node,
        None => panic!("expected render_panel to return Some(ViewNode), got None"),
    }
}

fn dispatch_action_ok(mgr: &mut ExtensionManager, action: &str, payload: Value) {
    if let Err(err) = mgr.dispatch_action(EXT_ID, action, payload) {
        panic!("dispatch_action({action}) failed: {err:?}");
    }
}

fn dispatch_action_ref(mgr: &mut ExtensionManager, action_ref: &ActionRef) {
    dispatch_action_ok(
        mgr,
        action_ref.handler.as_str(),
        action_ref.payload.clone().unwrap_or(Value::Null),
    );
}

fn ipc_ok(mgr: &mut ExtensionManager, target: &str, action: &str, args: Vec<Value>) -> Value {
    match mgr.on_ipc(target, action, args) {
        Ok(val) => val,
        Err(err) => panic!("on_ipc({target}, {action}) failed: {err:?}"),
    }
}

fn config_changed_ok(mgr: &mut ExtensionManager, new_config: Value) {
    if let Err(err) = mgr.on_config_changed(EXT_ID, new_config) {
        panic!("on_config_changed failed: {err:?}");
    }
}

#[test]
fn manifest_capabilities_schema_and_zero_timers() {
    let bridge = Arc::new(KeyboardMockBridge::new(
        KeyboardMockState::multi_layout_us_de_fr(),
    ));
    let mut mgr = load_manager(bridge);

    let manifest = match mgr.extension_manifest(EXT_ID) {
        Some(m) => m,
        None => panic!("expected manifest for {EXT_ID}"),
    };

    assert_eq!(manifest.id, EXT_ID);
    assert_eq!(manifest.name, "Keyboard Layout");
    assert_eq!(manifest.version, "1.0.0");
    check_kinds_and_capabilities(manifest);

    check_schema(manifest);

    let _ = render_bar_some(&mut mgr, &monitor_ctx("DP-1", false, false));
    let _ = render_panel_some(&mut mgr);
    let woken = mgr.tick_timers(Instant::now() + Duration::from_secs(3600));
    assert!(
        woken.iter().all(|id| id != EXT_ID),
        "kylver.keyboard-layout must register zero idle timers, woken: {woken:?}"
    );
    assert_zero_runtime_errors(&mgr);
}

fn check_kinds_and_capabilities(manifest: &kylver_luau::ExtensionManifest) {
    assert!(manifest.has_kind(ExtensionKind::Bar));
    assert!(manifest.has_kind(ExtensionKind::Panel));

    assert!(manifest.has_capability(ExtensionCapability::Compositor));
    assert!(manifest.has_capability(ExtensionCapability::Fcitx5));
    assert!(manifest.has_capability(ExtensionCapability::Ui));
    assert!(manifest.has_capability(ExtensionCapability::Ipc));
    assert!(
        !manifest.has_capability(ExtensionCapability::Process),
        "kylver.keyboard-layout MUST NOT request process capability"
    );
    assert!(
        !manifest.has_capability(ExtensionCapability::Timer),
        "kylver.keyboard-layout MUST NOT request timer capability"
    );
}

fn check_schema(manifest: &kylver_luau::ExtensionManifest) {
    assert_eq!(
        manifest.defaults.get("section").and_then(Value::as_str),
        Some("right")
    );
    assert_eq!(
        manifest.defaults.get("priority").and_then(Value::as_i64),
        Some(-18)
    );
    assert_eq!(
        manifest
            .defaults
            .get("always_show")
            .and_then(Value::as_bool),
        Some(false)
    );
    assert_eq!(
        manifest
            .defaults
            .get("click_action")
            .and_then(Value::as_str),
        Some("cycle")
    );

    let schema_keys: Vec<&str> = manifest
        .settings_schema
        .iter()
        .map(|s| s.key.as_str())
        .collect();
    assert!(schema_keys.contains(&"always_show"));
    assert!(schema_keys.contains(&"click_action"));
}
