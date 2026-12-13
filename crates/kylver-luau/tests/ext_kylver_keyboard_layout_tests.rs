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
    fn new(index: u32, code: &str, variant: &str, name: &str, short_code: &str) -> Self {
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
            xkb_layouts: vec![MockXkbLayout::new(0, "us", "", "English (US)", "US")],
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
                MockXkbLayout::new(0, "us", "", "English (US)", "US"),
                MockXkbLayout::new(1, "de", "nodeadkeys", "German", "DE"),
                MockXkbLayout::new(2, "fr", "", "French", "FR"),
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
            ServiceDomain::Compositor => {
                s.compositor_calls.push((method.to_owned(), params.clone()));
                match method {
                    "snapshot" | "status" | "read" => Ok(s.compositor_snapshot()),
                    "input_snapshot" => Ok(json!({
                        "keyboard": s.xkb_snapshot(),
                        "cursor": { "theme": "Adwaita", "size": 24 },
                        "devices": [],
                    })),
                    "switch_keyboard_layout" | "cycle_xkb_layout" => {
                        let delta = params
                            .as_i64()
                            .or_else(|| params.get("delta").and_then(Value::as_i64))
                            .unwrap_or(1);
                        if !s.xkb_layouts.is_empty() {
                            let len = s.xkb_layouts.len() as i64;
                            let cur = i64::from(s.xkb_active_index);
                            let next = (cur + delta).rem_euclid(len) as u32;
                            s.xkb_active_index = next;
                        }
                        Ok(json!({ "ok": true, "delta": delta }))
                    }
                    "set_keyboard_layout" | "set_xkb_layout" => {
                        let idx = params
                            .as_u64()
                            .or_else(|| params.get("index").and_then(Value::as_u64))
                            .ok_or_else(|| {
                                HostError::InvalidArgument(
                                    "set_keyboard_layout requires non-negative index".to_owned(),
                                )
                            })?;
                        s.xkb_active_index = idx as u32;
                        Ok(json!({ "ok": true, "index": idx }))
                    }
                    other => Err(HostError::Unsupported(format!(
                        "service.compositor.{other}"
                    ))),
                }
            }
            ServiceDomain::Fcitx5 => {
                s.fcitx5_calls.push((method.to_owned(), params.clone()));
                match method {
                    "status" | "state" | "snapshot" | "read" => Ok(s.fcitx5_snapshot()),
                    "cycle" => {
                        if !s.fcitx5_ims.is_empty() {
                            let pos = s
                                .fcitx5_ims
                                .iter()
                                .position(|im| im.name == s.fcitx5_active_im)
                                .unwrap_or(0);
                            let next_idx = (pos + 1) % s.fcitx5_ims.len();
                            let next_name = s.fcitx5_ims[next_idx].name.clone();
                            s.apply_fcitx5_im(&next_name);
                        }
                        Ok(s.fcitx5_snapshot())
                    }
                    "set_current_im" | "set_im" => {
                        let name = params
                            .as_str()
                            .or_else(|| params.get("name").and_then(Value::as_str))
                            .ok_or_else(|| {
                                HostError::InvalidArgument("set_im requires string name".to_owned())
                            })?
                            .to_owned();
                        s.apply_fcitx5_im(&name);
                        Ok(s.fcitx5_snapshot())
                    }
                    other => Err(HostError::Unsupported(format!("service.fcitx5.{other}"))),
                }
            }
            _ => Ok(json!({ "ok": true })),
        })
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

#[derive(Debug)]
struct MenuRowSnapshot {
    key: Option<String>,
    label: String,
    subtitle: Option<String>,
    trailing_text: Option<String>,
    checked: bool,
    color: Option<String>,
    on_press: Option<ActionRef>,
}

fn collect_menu_rows(node: &ViewNode, out: &mut Vec<MenuRowSnapshot>) {
    match node {
        ViewNode::MenuRow {
            props,
            label,
            subtitle,
            trailing_text,
            checked,
            ..
        } => {
            out.push(MenuRowSnapshot {
                key: props.events.key.clone(),
                label: label.clone(),
                subtitle: subtitle.clone(),
                trailing_text: trailing_text.clone(),
                checked: *checked,
                color: props.style.color.clone(),
                on_press: props.events.on_press.clone(),
            });
        }
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. }
        | ViewNode::Box { children, .. } => {
            for child in children {
                collect_menu_rows(child, out);
            }
        }
        ViewNode::PanelHero { trailing, .. } | ViewNode::SectionHeader { trailing, .. } => {
            if let Some(tr) = trailing {
                collect_menu_rows(tr, out);
            }
        }
        _ => {}
    }
}

fn collect_section_titles(node: &ViewNode, out: &mut Vec<String>) {
    match node {
        ViewNode::SectionHeader { title, .. } => out.push(title.clone()),
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. }
        | ViewNode::Box { children, .. } => {
            for child in children {
                collect_section_titles(child, out);
            }
        }
        _ => {}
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

    let _ = render_bar_some(&mut mgr, &monitor_ctx("DP-1", false, false));
    let _ = render_panel_some(&mut mgr);
    let woken = mgr.tick_timers(Instant::now() + Duration::from_secs(3600));
    assert!(
        woken.iter().all(|id| id != EXT_ID),
        "kylver.keyboard-layout must register zero idle timers, woken: {woken:?}"
    );
    assert_zero_runtime_errors(&mgr);
}

#[test]
fn auto_hide_single_layout_and_always_show_override() {
    let bridge = Arc::new(KeyboardMockBridge::new(
        KeyboardMockState::single_layout_us(),
    ));
    let mut mgr = load_manager(bridge);
    let ctx = monitor_ctx("DP-1", false, false);

    // 1. Single XKB layout + Fcitx5 unavailable -> auto-hide (None).
    assert!(
        mgr.render_bar(EXT_ID, &ctx).is_none(),
        "single-layout setup without Fcitx5 must auto-hide by default"
    );

    // 2. Fcitx5 available with only 1 IM -> still auto-hidden.
    let _ = mgr.deliver_event(
        "fcitx5.changed",
        json!({
            "available": true,
            "active_im": "keyboard-us",
            "short_label": "US",
            "is_ime_active": false,
            "input_methods": [
                { "name": "keyboard-us", "layout": "us", "short_label": "US", "is_keyboard": true }
            ]
        }),
    );
    assert!(
        mgr.render_bar(EXT_ID, &ctx).is_none(),
        "single-layout setup with only 1 Fcitx5 IM must remain hidden"
    );

    // 3. Enabling `always_show = true` makes the single-layout indicator visible.
    config_changed_ok(&mut mgr, json!({ "always_show": true }));
    let bar = render_bar_some(&mut mgr, &ctx);
    match &bar {
        ViewNode::BarIconButton { label, color, .. } => {
            assert_eq!(label.as_deref(), Some("US"));
            assert_eq!(color.as_deref(), Some("bar.fg"));
        }
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    // 4. Disabling `always_show` hides it again.
    config_changed_ok(&mut mgr, json!({ "always_show": false }));
    assert!(mgr.render_bar(EXT_ID, &ctx).is_none());

    // 5. Adding a second Fcitx5 IM unhides even with a single XKB layout.
    let _ = mgr.deliver_event(
        "fcitx5.changed",
        json!({
            "available": true,
            "active_im": "keyboard-us",
            "short_label": "US",
            "is_ime_active": false,
            "input_methods": [
                { "name": "keyboard-us", "layout": "us", "short_label": "US", "is_keyboard": true },
                { "name": "mozc", "layout": "", "short_label": "あ", "is_keyboard": false }
            ]
        }),
    );
    let visible_bar = render_bar_some(&mut mgr, &ctx);
    match &visible_bar {
        ViewNode::BarIconButton { label, .. } => {
            assert_eq!(label.as_deref(), Some("US"));
        }
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    assert_zero_runtime_errors(&mgr);
}

#[test]
fn multi_layout_xkb_live_updates_fallback_codes_and_orientations() {
    let bridge = Arc::new(KeyboardMockBridge::new(
        KeyboardMockState::multi_layout_us_de_fr(),
    ));
    let mut mgr = load_manager(bridge);
    let horiz_ctx = monitor_ctx("DP-1", false, false);
    let vert_ctx = monitor_ctx("DP-1", true, false);

    // Initial render shows US with descriptive tooltip.
    let bar_us = render_bar_some(&mut mgr, &horiz_ctx);
    match &bar_us {
        ViewNode::BarIconButton {
            props,
            label,
            color,
            ..
        } => {
            assert_eq!(label.as_deref(), Some("US"));
            assert_eq!(color.as_deref(), Some("bar.fg"));
            let tooltip = props.events.tooltip.as_deref().unwrap_or("");
            assert!(
                tooltip.contains("English (US)") && tooltip.contains("Click to cycle"),
                "unexpected tooltip: {tooltip}"
            );
        }
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    // Live `compositor.keyboard_layout_changed` switches directly to DE.
    let touched = mgr.deliver_event(
        "compositor.keyboard_layout_changed",
        json!({
            "active_index": 1,
            "active_name": "German",
            "active_short_code": "DE",
            "layouts": [
                { "index": 0, "code": "us", "variant": "", "name": "English (US)", "short_code": "US" },
                { "index": 1, "code": "de", "variant": "nodeadkeys", "name": "German", "short_code": "DE" },
                { "index": 2, "code": "fr", "variant": "", "name": "French", "short_code": "FR" }
            ]
        }),
    );
    assert!(
        touched.iter().any(|id| id == EXT_ID),
        "compositor.keyboard_layout_changed must notify {EXT_ID}"
    );

    let bar_de = render_bar_some(&mut mgr, &horiz_ctx);
    match &bar_de {
        ViewNode::BarIconButton {
            props,
            label,
            color,
            ..
        } => {
            assert_eq!(label.as_deref(), Some("DE"));
            assert_eq!(color.as_deref(), Some("bar.fg"));
            let tooltip = props.events.tooltip.as_deref().unwrap_or("");
            assert!(tooltip.contains("German"), "unexpected tooltip: {tooltip}");
        }
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    // Fallback short-code normalization when `active_short_code` is empty (Japanese -> JP).
    let _ = mgr.deliver_event(
        "compositor.keyboard_layout_changed",
        json!({
            "active_index": 2,
            "active_name": "Japanese",
            "active_short_code": "",
            "layouts": [
                { "index": 0, "code": "", "variant": "", "name": "English (US)", "short_code": "" },
                { "index": 1, "code": "", "variant": "", "name": "French", "short_code": "" },
                { "index": 2, "code": "", "variant": "", "name": "Japanese", "short_code": "" }
            ]
        }),
    );
    let bar_jp = render_bar_some(&mut mgr, &horiz_ctx);
    match &bar_jp {
        ViewNode::BarIconButton { label, .. } => {
            assert_eq!(label.as_deref(), Some("JP"));
        }
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    // Fallback `snap.xkb` via `compositor.changed` updates cleanly to FR.
    let _ = mgr.deliver_event(
        "compositor.changed",
        json!({
            "xkb": {
                "active_index": 1,
                "active_name": "French",
                "active_short_code": "",
                "layouts": [
                    { "index": 0, "code": "us", "variant": "", "name": "English (US)", "short_code": "US" },
                    { "index": 1, "code": "fr", "variant": "", "name": "French", "short_code": "FR" }
                ]
            }
        }),
    );

    // Vertical orientation renders compact dimensions and font_size = 10.
    let bar_vert = render_bar_some(&mut mgr, &vert_ctx);
    match &bar_vert {
        ViewNode::BarIconButton { props, label, .. } => {
            assert_eq!(label.as_deref(), Some("FR"));
            assert_eq!(props.style.font_size, Some(10.0));
            assert_eq!(props.style.height, Some(24.0));
            assert_eq!(props.style.width, Some(30.0));
        }
        other => panic!("expected vertical BarIconButton, got {other:?}"),
    }

    assert_zero_runtime_errors(&mgr);
}

#[test]
fn fcitx5_ime_precedence_accent_tint_and_fallback_to_xkb() {
    let mut state = KeyboardMockState::multi_layout_us_de_fr();
    state.xkb_active_index = 1; // DE active underneath
    state.fcitx5_available = true;
    state.fcitx5_ims = vec![
        MockFcitx5Im::new("keyboard-us", "us", "US", true),
        MockFcitx5Im::new("mozc", "", "あ", false),
        MockFcitx5Im::new("hangul", "", "한", false),
        MockFcitx5Im::new("pinyin", "", "拼", false),
        MockFcitx5Im::new("chewing", "", "注", false),
    ];
    state.apply_fcitx5_im("mozc");

    let bridge = Arc::new(KeyboardMockBridge::new(state));
    let mut mgr = load_manager(bridge);
    let ctx = monitor_ctx("DP-1", false, false);

    // 1. Mozc active -> "あ" with accent tint.
    let bar_mozc = render_bar_some(&mut mgr, &ctx);
    match &bar_mozc {
        ViewNode::BarIconButton {
            props,
            label,
            color,
            ..
        } => {
            assert_eq!(label.as_deref(), Some("あ"));
            assert_eq!(color.as_deref(), Some("accent"));
            let tooltip = props.events.tooltip.as_deref().unwrap_or("");
            assert!(tooltip.contains("Mozc"), "expected Mozc tooltip: {tooltip}");
        }
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    // 2. Hangul -> "한" with accent tint.
    let _ = mgr.deliver_event(
        "fcitx5.changed",
        json!({
            "available": true,
            "active_im": "hangul",
            "short_label": "한",
            "is_ime_active": true
        }),
    );
    match render_bar_some(&mut mgr, &ctx) {
        ViewNode::BarIconButton { label, color, .. } => {
            assert_eq!(label.as_deref(), Some("한"));
            assert_eq!(color.as_deref(), Some("accent"));
        }
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    // 3. Pinyin (even with empty short_label -> falls back to built-in glyph "拼") with accent tint.
    let _ = mgr.deliver_event(
        "fcitx5.changed",
        json!({
            "available": true,
            "active_im": "pinyin",
            "short_label": "",
            "is_ime_active": true
        }),
    );
    match render_bar_some(&mut mgr, &ctx) {
        ViewNode::BarIconButton { label, color, .. } => {
            assert_eq!(label.as_deref(), Some("拼"));
            assert_eq!(color.as_deref(), Some("accent"));
        }
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    // 4. Chewing -> "注" with accent tint.
    let _ = mgr.deliver_event(
        "fcitx5.changed",
        json!({
            "available": true,
            "active_im": "chewing",
            "short_label": "注",
            "is_ime_active": true
        }),
    );
    match render_bar_some(&mut mgr, &ctx) {
        ViewNode::BarIconButton { label, color, .. } => {
            assert_eq!(label.as_deref(), Some("注"));
            assert_eq!(color.as_deref(), Some("accent"));
        }
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    // 5. Switching to raw keyboard IM (`is_ime_active = false`) falls back to XKB (`DE`) with `bar.fg`.
    let _ = mgr.deliver_event(
        "fcitx5.changed",
        json!({
            "available": true,
            "active_im": "keyboard-us",
            "short_label": "US",
            "is_ime_active": false
        }),
    );
    match render_bar_some(&mut mgr, &ctx) {
        ViewNode::BarIconButton { label, color, .. } => {
            assert_eq!(label.as_deref(), Some("DE"));
            assert_eq!(color.as_deref(), Some("bar.fg"));
        }
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    assert_zero_runtime_errors(&mgr);
}

#[test]
fn click_routing_cycle_vs_panel_and_toggle_panel_visibility_sync() {
    // Part A: XKB-only multi-layout with default `click_action = "cycle"`.
    let bridge = Arc::new(KeyboardMockBridge::new(
        KeyboardMockState::multi_layout_us_de_fr(),
    ));
    let mut mgr = load_manager(bridge.clone());
    let ctx = monitor_ctx("DP-1", false, false);

    let bar = render_bar_some(&mut mgr, &ctx);
    let (on_press, on_secondary) = match &bar {
        ViewNode::BarIconButton { props, .. } => (
            props.events.on_press.clone(),
            props.events.on_secondary_press.clone(),
        ),
        other => panic!("expected BarIconButton, got {other:?}"),
    };

    // Left-click cycles XKB layout when Fcitx5 has <= 1 IM.
    match &on_press {
        Some(action_ref) => dispatch_action_ref(&mut mgr, action_ref),
        None => panic!("expected on_press action"),
    }
    bridge.with_state(|s| {
        assert!(
            s.compositor_calls
                .iter()
                .any(|(m, _)| m == "switch_keyboard_layout"),
            "left-click in cycle mode must invoke cycle_xkb_layout: {:?}",
            s.compositor_calls
        );
        assert!(
            s.ui_commands.is_empty(),
            "left-click in cycle mode must not open panel"
        );
    });

    // Secondary-click toggles quick-switcher popup and syncs `panel_open` from `res.visible`.
    bridge.with_state(|s| s.toggle_panel_visible = Some(true));
    match &on_secondary {
        Some(action_ref) => dispatch_action_ref(&mut mgr, action_ref),
        None => panic!("expected on_secondary_press action"),
    }
    bridge.with_state(|s| {
        assert!(
            matches!(
                s.ui_commands.last(),
                Some(UiCommand::TogglePanel { panel_id, monitor })
                    if panel_id.as_deref() == Some(EXT_ID) && monitor.as_deref() == Some("DP-1")
            ),
            "secondary-click in cycle mode must toggle panel on DP-1: {:?}",
            s.ui_commands
        );
    });
    let st_open = ipc_ok(&mut mgr, EXT_ID, "status", Vec::new());
    assert_eq!(
        st_open.get("panel_open").and_then(Value::as_bool),
        Some(true)
    );

    // Host reports visible = false on next toggle -> `panel_open` syncs to false.
    bridge.with_state(|s| s.toggle_panel_visible = Some(false));
    match &on_secondary {
        Some(action_ref) => dispatch_action_ref(&mut mgr, action_ref),
        None => panic!("expected on_secondary_press action"),
    }
    let st_closed = ipc_ok(&mut mgr, EXT_ID, "status", Vec::new());
    assert_eq!(
        st_closed.get("panel_open").and_then(Value::as_bool),
        Some(false)
    );

    // Part B: Switch to `click_action = "panel"` via config change.
    config_changed_ok(&mut mgr, json!({ "click_action": "panel" }));
    bridge.with_state(|s| {
        s.compositor_calls.clear();
        s.ui_commands.clear();
        s.toggle_panel_visible = Some(true);
    });

    let bar_panel_mode = render_bar_some(&mut mgr, &ctx);
    let (panel_press, panel_secondary, tooltip) = match &bar_panel_mode {
        ViewNode::BarIconButton { props, .. } => (
            props.events.on_press.clone(),
            props.events.on_secondary_press.clone(),
            props.events.tooltip.clone().unwrap_or_default(),
        ),
        other => panic!("expected BarIconButton, got {other:?}"),
    };
    assert!(
        tooltip.contains("Click for switcher") && tooltip.contains("Right-click to cycle"),
        "tooltip should reflect panel click_action: {tooltip}"
    );

    // Left-click now opens panel.
    match &panel_press {
        Some(action_ref) => dispatch_action_ref(&mut mgr, action_ref),
        None => panic!("expected on_press action in panel mode"),
    }
    bridge.with_state(|s| {
        assert!(matches!(
            s.ui_commands.last(),
            Some(UiCommand::TogglePanel { panel_id, .. }) if panel_id.as_deref() == Some(EXT_ID)
        ));
        assert!(
            s.compositor_calls.is_empty(),
            "left-click in panel mode must not cycle XKB"
        );
    });

    // Secondary-click now cycles!
    match &panel_secondary {
        Some(action_ref) => dispatch_action_ref(&mut mgr, action_ref),
        None => panic!("expected on_secondary_press action in panel mode"),
    }
    bridge.with_state(|s| {
        assert!(
            s.compositor_calls
                .iter()
                .any(|(m, _)| m == "switch_keyboard_layout"),
            "secondary-click in panel mode must cycle layout"
        );
    });

    // Verify no synthetic "primary" key leaks: toggle without monitor -> render DP-1 open -> DP-1 closed clears panel_open.
    bridge.with_state(|s| s.toggle_panel_visible = Some(true));
    dispatch_action_ok(&mut mgr, "toggle_panel", Value::Null);
    let _ = render_bar_some(&mut mgr, &monitor_ctx("DP-1", false, true));
    let _ = render_bar_some(&mut mgr, &monitor_ctx("DP-1", false, false));
    let st_after_close = ipc_ok(&mut mgr, EXT_ID, "status", Vec::new());
    assert_eq!(
        st_after_close.get("panel_open").and_then(Value::as_bool),
        Some(false),
        "panel_open must clear cleanly when all real monitors report panel_open = false"
    );

    // Part C: When Fcitx5 has > 1 IM, cycle routes to `shell.fcitx5.cycle()`, while middle-click cycles XKB directly.
    let _ = mgr.deliver_event(
        "fcitx5.changed",
        json!({
            "available": true,
            "active_im": "keyboard-us",
            "short_label": "US",
            "is_ime_active": false,
            "input_methods": [
                { "name": "keyboard-us", "layout": "us", "short_label": "US", "is_keyboard": true },
                { "name": "mozc", "layout": "", "short_label": "あ", "is_keyboard": false }
            ]
        }),
    );
    bridge.with_state(|s| {
        s.fcitx5_available = true;
        s.fcitx5_ims = vec![
            MockFcitx5Im::new("keyboard-us", "us", "US", true),
            MockFcitx5Im::new("mozc", "", "あ", false),
        ];
        s.apply_fcitx5_im("keyboard-us");
        s.compositor_calls.clear();
        s.fcitx5_calls.clear();
    });

    config_changed_ok(&mut mgr, json!({ "click_action": "cycle" }));
    let bar_fcitx = render_bar_some(&mut mgr, &ctx);
    let (fcitx_press, fcitx_middle) = match &bar_fcitx {
        ViewNode::BarIconButton { props, .. } => (
            props.events.on_press.clone(),
            props.events.on_middle_press.clone(),
        ),
        other => panic!("expected BarIconButton, got {other:?}"),
    };

    match &fcitx_press {
        Some(action_ref) => dispatch_action_ref(&mut mgr, action_ref),
        None => panic!("expected on_press"),
    }
    bridge.with_state(|s| {
        assert!(
            s.fcitx5_calls.iter().any(|(m, _)| m == "cycle"),
            "left-click with multi-IM Fcitx5 must call fcitx5.cycle: {:?}",
            s.fcitx5_calls
        );
        assert!(
            s.compositor_calls.is_empty(),
            "left-click with multi-IM Fcitx5 must not cycle XKB"
        );
    });

    // Cycling switched Fcitx5 to mozc -> bar now displays "あ" with accent tint.
    match render_bar_some(&mut mgr, &ctx) {
        ViewNode::BarIconButton { label, color, .. } => {
            assert_eq!(label.as_deref(), Some("あ"));
            assert_eq!(color.as_deref(), Some("accent"));
        }
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    // Middle-click cycles XKB directly.
    match &fcitx_middle {
        Some(action_ref) => dispatch_action_ref(&mut mgr, action_ref),
        None => panic!("expected on_middle_press"),
    }
    bridge.with_state(|s| {
        assert!(
            s.compositor_calls
                .iter()
                .any(|(m, _)| m == "switch_keyboard_layout"),
            "middle-click must cycle XKB directly"
        );
    });

    assert_zero_runtime_errors(&mgr);
}

#[test]
fn quick_switcher_panel_lists_and_selects_xkb_and_fcitx5() {
    let bridge = Arc::new(KeyboardMockBridge::new(
        KeyboardMockState::multi_layout_us_de_fr(),
    ));
    let mut mgr = load_manager(bridge.clone());

    // 1. Without Fcitx5, panel shows only Keyboard Layouts section.
    let panel_xkb_only = render_panel_some(&mut mgr);
    let mut sections = Vec::new();
    collect_section_titles(&panel_xkb_only, &mut sections);
    assert_eq!(sections, vec!["Keyboard Layouts".to_owned()]);

    let mut rows = Vec::new();
    collect_menu_rows(&panel_xkb_only, &mut rows);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].label, "English (US)");
    assert_eq!(rows[0].trailing_text.as_deref(), Some("US"));
    assert!(rows[0].checked);
    assert_eq!(rows[1].label, "German");
    assert_eq!(rows[1].subtitle.as_deref(), Some("de (nodeadkeys)"));
    assert_eq!(rows[1].trailing_text.as_deref(), Some("DE"));
    assert!(!rows[1].checked);
    assert_eq!(rows[2].label, "French");
    assert_eq!(rows[2].trailing_text.as_deref(), Some("FR"));
    assert!(!rows[2].checked);

    // Clicking German row invokes `set_xkb_layout(1)` (0-based index -> `set_keyboard_layout` with 1).
    match &rows[1].on_press {
        Some(action_ref) => dispatch_action_ref(&mut mgr, action_ref),
        None => panic!("expected German menu_row on_press"),
    }
    bridge.with_state(|s| {
        assert!(
            s.compositor_calls
                .iter()
                .any(|(m, p)| m == "set_keyboard_layout" && *p == json!(1)),
            "clicking German must call set_xkb_layout(1): {:?}",
            s.compositor_calls
        );
    });

    // Re-rendering panel shows German checked now.
    let panel_after_de = render_panel_some(&mut mgr);
    let mut rows_de = Vec::new();
    collect_menu_rows(&panel_after_de, &mut rows_de);
    assert!(!rows_de[0].checked);
    assert!(rows_de[1].checked);
    assert!(!rows_de[2].checked);

    // 2. Enable Fcitx5 with configured IMs -> `Input Methods (Fcitx5)` section appears.
    bridge.with_state(|s| {
        s.fcitx5_available = true;
        s.fcitx5_ims = vec![
            MockFcitx5Im::new("keyboard-us", "us", "US", true),
            MockFcitx5Im::new("mozc", "", "あ", false),
            MockFcitx5Im::new("hangul", "", "한", false),
        ];
        s.apply_fcitx5_im("keyboard-us");
    });
    let fcitx_snap = bridge.with_state(|s| s.fcitx5_snapshot());
    let _ = mgr.deliver_event("fcitx5.changed", fcitx_snap);

    let panel_both = render_panel_some(&mut mgr);
    let mut sections_both = Vec::new();
    collect_section_titles(&panel_both, &mut sections_both);
    assert_eq!(
        sections_both,
        vec![
            "Keyboard Layouts".to_owned(),
            "Input Methods (Fcitx5)".to_owned(),
        ]
    );

    let mut rows_both = Vec::new();
    collect_menu_rows(&panel_both, &mut rows_both);
    assert_eq!(rows_both.len(), 6);

    let mozc_row = rows_both
        .iter()
        .find(|r| r.key.as_deref() == Some("kbd-fcitx5-row:mozc"));
    let mozc = match mozc_row {
        Some(r) => r,
        None => panic!("expected Mozc row in panel: {rows_both:?}"),
    };
    assert_eq!(mozc.label, "Mozc");
    assert_eq!(mozc.trailing_text.as_deref(), Some("あ"));
    assert!(!mozc.checked);

    // Clicking Mozc invokes `shell.fcitx5.set_im("mozc")` -> `ServiceDomain::Fcitx5` `"set_current_im"`.
    match &mozc.on_press {
        Some(action_ref) => dispatch_action_ref(&mut mgr, action_ref),
        None => panic!("expected Mozc menu_row on_press"),
    }
    bridge.with_state(|s| {
        assert!(
            s.fcitx5_calls
                .iter()
                .any(|(m, p)| m == "set_current_im" && *p == json!("mozc")),
            "clicking Mozc must invoke fcitx5.set_im(\"mozc\"): {:?}",
            s.fcitx5_calls
        );
    });

    // Re-rendering panel shows Mozc checked with accent color.
    let panel_after_mozc = render_panel_some(&mut mgr);
    let mut rows_after_mozc = Vec::new();
    collect_menu_rows(&panel_after_mozc, &mut rows_after_mozc);
    let mozc_after = rows_after_mozc
        .iter()
        .find(|r| r.key.as_deref() == Some("kbd-fcitx5-row:mozc"));
    match mozc_after {
        Some(r) => {
            assert!(r.checked);
            assert_eq!(r.color.as_deref(), Some("accent"));
        }
        None => panic!("expected Mozc row after selection"),
    }

    assert_zero_runtime_errors(&mgr);
}

#[test]
fn ipc_commands_and_strict_argument_validation() {
    let mut state = KeyboardMockState::multi_layout_us_de_fr();
    state.fcitx5_available = true;
    state.fcitx5_ims = vec![
        MockFcitx5Im::new("keyboard-us", "us", "US", true),
        MockFcitx5Im::new("mozc", "", "あ", false),
    ];
    state.apply_fcitx5_im("keyboard-us");

    let bridge = Arc::new(KeyboardMockBridge::new(state));
    let mut mgr = load_manager(bridge.clone());

    // 1. `status` works via both canonical ID and `"keyboard-layout"` alias.
    let st_main = ipc_ok(&mut mgr, EXT_ID, "status", Vec::new());
    let st_alias = ipc_ok(&mut mgr, IPC_ALIAS, "status", Vec::new());
    assert_eq!(st_main, st_alias);
    assert_eq!(st_main.get("ok").and_then(Value::as_bool), Some(true));
    assert_eq!(st_main.get("visible").and_then(Value::as_bool), Some(true));
    assert_eq!(st_main.get("label").and_then(Value::as_str), Some("US"));
    assert_eq!(
        st_main
            .get("xkb")
            .and_then(|x| x.get("layout_count"))
            .and_then(Value::as_u64),
        Some(3)
    );
    assert_eq!(
        st_main
            .get("fcitx5")
            .and_then(|f| f.get("im_count"))
            .and_then(Value::as_u64),
        Some(2)
    );

    // 2. `set_layout` accepts valid 0-based integers (numeric or string) and rejects invalid values strictly.
    bridge.with_state(|s| s.compositor_calls.clear());
    for bad in [
        vec![],
        vec![json!(-1)],
        vec![json!("-1")],
        vec![json!(1.5)],
        vec![json!("1.5")],
        vec![json!("de")],
        vec![json!("")],
        vec![json!(true)],
    ] {
        let res = ipc_ok(&mut mgr, EXT_ID, "set_layout", bad.clone());
        assert_eq!(
            res.get("ok").and_then(Value::as_bool),
            Some(false),
            "invalid set_layout args {bad:?} must be rejected: {res:?}"
        );
    }
    bridge.with_state(|s| {
        assert!(
            s.compositor_calls.is_empty(),
            "rejected set_layout calls must not dispatch to compositor: {:?}",
            s.compositor_calls
        );
    });

    let set_num = ipc_ok(&mut mgr, EXT_ID, "set_layout", vec![json!(2)]);
    assert_eq!(set_num.get("ok").and_then(Value::as_bool), Some(true));
    assert_eq!(
        set_num.get("active_short_code").and_then(Value::as_str),
        Some("FR")
    );

    let set_str = ipc_ok(&mut mgr, IPC_ALIAS, "set_layout", vec![json!("1")]);
    assert_eq!(set_str.get("ok").and_then(Value::as_bool), Some(true));
    assert_eq!(
        set_str.get("active_short_code").and_then(Value::as_str),
        Some("DE")
    );

    bridge.with_state(|s| {
        assert!(
            s.compositor_calls
                .iter()
                .any(|(m, p)| m == "set_keyboard_layout" && *p == json!(2))
        );
        assert!(
            s.compositor_calls
                .iter()
                .any(|(m, p)| m == "set_keyboard_layout" && *p == json!(1))
        );
    });

    // 3. `set_im` accepts non-empty string and rejects empty/non-string without dispatching.
    bridge.with_state(|s| s.fcitx5_calls.clear());
    for bad_im in [vec![], vec![json!("")], vec![json!("   ")], vec![json!(42)]] {
        let res = ipc_ok(&mut mgr, EXT_ID, "set_im", bad_im.clone());
        assert_eq!(
            res.get("ok").and_then(Value::as_bool),
            Some(false),
            "invalid set_im args {bad_im:?} must be rejected: {res:?}"
        );
    }
    bridge.with_state(|s| {
        assert!(
            s.fcitx5_calls.is_empty(),
            "rejected set_im calls must not dispatch to fcitx5"
        );
    });

    let set_im_res = ipc_ok(&mut mgr, IPC_ALIAS, "set_im", vec![json!("mozc")]);
    assert_eq!(set_im_res.get("ok").and_then(Value::as_bool), Some(true));
    assert_eq!(
        set_im_res.get("active_im").and_then(Value::as_str),
        Some("mozc")
    );
    assert_eq!(
        set_im_res.get("short_label").and_then(Value::as_str),
        Some("あ")
    );

    // 4. `cycle` cycles Fcitx5 when multi-IM available, and `"xkb"` targets XKB explicitly.
    let cycle_res = ipc_ok(&mut mgr, EXT_ID, "cycle", Vec::new());
    assert_eq!(cycle_res.get("ok").and_then(Value::as_bool), Some(true));
    assert_eq!(
        cycle_res.get("backend").and_then(Value::as_str),
        Some("fcitx5")
    );

    let cycle_xkb_res = ipc_ok(&mut mgr, EXT_ID, "cycle", vec![json!("xkb")]);
    assert_eq!(cycle_xkb_res.get("ok").and_then(Value::as_bool), Some(true));
    assert_eq!(
        cycle_xkb_res.get("backend").and_then(Value::as_str),
        Some("xkb")
    );

    // 5. `open`, `close`, `toggle` dispatch expected UI commands and update `panel_open`.
    bridge.with_state(|s| {
        s.ui_commands.clear();
        s.open_panel_visible = Some(true);
        s.toggle_panel_visible = Some(false);
    });
    let open_res = ipc_ok(&mut mgr, IPC_ALIAS, "open", vec![json!("DP-1")]);
    assert_eq!(open_res.get("visible").and_then(Value::as_bool), Some(true));

    let toggle_res = ipc_ok(&mut mgr, IPC_ALIAS, "toggle", vec![json!("DP-1")]);
    assert_eq!(
        toggle_res.get("visible").and_then(Value::as_bool),
        Some(false)
    );

    let close_res = ipc_ok(&mut mgr, EXT_ID, "close", Vec::new());
    assert_eq!(
        close_res.get("visible").and_then(Value::as_bool),
        Some(false)
    );

    bridge.with_state(|s| {
        assert!(matches!(
            s.ui_commands.first(),
            Some(UiCommand::OpenPanel { panel_id, monitor })
                if panel_id.as_deref() == Some(EXT_ID) && monitor.as_deref() == Some("DP-1")
        ));
        assert!(matches!(
            s.ui_commands.get(1),
            Some(UiCommand::TogglePanel { panel_id, monitor })
                if panel_id.as_deref() == Some(EXT_ID) && monitor.as_deref() == Some("DP-1")
        ));
        assert!(matches!(
            s.ui_commands.get(2),
            Some(UiCommand::ClosePanel { panel_id }) if panel_id.as_deref() == Some(EXT_ID)
        ));
    });

    // 6. Unknown action returns `ok = false`.
    let unknown_res = ipc_ok(&mut mgr, EXT_ID, "nonexistent", Vec::new());
    assert_eq!(unknown_res.get("ok").and_then(Value::as_bool), Some(false));

    assert_zero_runtime_errors(&mgr);
}

#[test]
fn panel_commands_do_not_mutate_state_on_host_error_or_ok_false() {
    let bridge = Arc::new(KeyboardMockBridge::new(
        KeyboardMockState::multi_layout_us_de_fr(),
    ));
    let mut mgr = load_manager(bridge.clone());

    // 1. While closed, host errors on open/toggle leave `panel_open == false` and return `ok = false`.
    bridge.with_state(|s| {
        s.ui_command_mode = UiCommandMode::HostErr("panel host unavailable".to_owned());
    });
    let open_err = ipc_ok(&mut mgr, EXT_ID, "open", vec![json!("DP-1")]);
    assert_eq!(open_err.get("ok").and_then(Value::as_bool), Some(false));
    assert_eq!(
        open_err.get("visible").and_then(Value::as_bool),
        Some(false)
    );
    assert_eq!(open_err.get("open").and_then(Value::as_bool), Some(false));

    let toggle_err = ipc_ok(&mut mgr, EXT_ID, "toggle", vec![json!("DP-1")]);
    assert_eq!(toggle_err.get("ok").and_then(Value::as_bool), Some(false));
    assert_eq!(
        toggle_err.get("visible").and_then(Value::as_bool),
        Some(false)
    );

    dispatch_action_ok(&mut mgr, "toggle_panel", json!({ "monitor": "DP-1" }));
    let st_after_err = ipc_ok(&mut mgr, EXT_ID, "status", Vec::new());
    assert_eq!(
        st_after_err.get("panel_open").and_then(Value::as_bool),
        Some(false)
    );

    // 2. While closed, `{ ok: false }` on open/toggle leaves `panel_open == false` and returns `ok = false`.
    bridge.with_state(|s| {
        s.ui_command_mode = UiCommandMode::OkFalse;
    });
    let open_false = ipc_ok(&mut mgr, EXT_ID, "open", vec![json!("DP-1")]);
    assert_eq!(open_false.get("ok").and_then(Value::as_bool), Some(false));
    assert_eq!(
        open_false.get("visible").and_then(Value::as_bool),
        Some(false)
    );

    let toggle_false = ipc_ok(&mut mgr, EXT_ID, "toggle", vec![json!("DP-1")]);
    assert_eq!(toggle_false.get("ok").and_then(Value::as_bool), Some(false));
    assert_eq!(
        toggle_false.get("visible").and_then(Value::as_bool),
        Some(false)
    );

    // 3. Open cleanly on DP-1 so `panel_open == true` and `panel_open_by_monitor["DP-1"] == true`.
    bridge.with_state(|s| {
        s.ui_command_mode = UiCommandMode::Normal;
        s.open_panel_visible = Some(true);
    });
    let open_ok = ipc_ok(&mut mgr, EXT_ID, "open", vec![json!("DP-1")]);
    assert_eq!(open_ok.get("ok").and_then(Value::as_bool), Some(true));
    assert_eq!(open_ok.get("visible").and_then(Value::as_bool), Some(true));

    // 4. Host error on `close` and `toggle` leaves `panel_open == true` AND preserves DP-1 monitor tracking.
    bridge.with_state(|s| {
        s.ui_command_mode = UiCommandMode::HostErr("close failed".to_owned());
    });
    let close_err = ipc_ok(&mut mgr, EXT_ID, "close", Vec::new());
    assert_eq!(close_err.get("ok").and_then(Value::as_bool), Some(false));
    assert_eq!(
        close_err.get("visible").and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(close_err.get("open").and_then(Value::as_bool), Some(true));

    let toggle_close_err = ipc_ok(&mut mgr, EXT_ID, "toggle", vec![json!("DP-1")]);
    assert_eq!(
        toggle_close_err.get("ok").and_then(Value::as_bool),
        Some(false)
    );
    assert_eq!(
        toggle_close_err.get("visible").and_then(Value::as_bool),
        Some(true)
    );

    // Rendering DP-2 with panel_open = false must still keep panel_open == true (DP-1 entry intact).
    let _ = render_bar_some(&mut mgr, &monitor_ctx("DP-2", false, false));
    let st_still_open = ipc_ok(&mut mgr, EXT_ID, "status", Vec::new());
    assert_eq!(
        st_still_open.get("panel_open").and_then(Value::as_bool),
        Some(true),
        "failed close/toggle must not wipe panel_open_by_monitor[DP-1]"
    );

    // 5. `{ ok: false }` on `close` and `toggle` also leaves `panel_open == true` and DP-1 tracking intact.
    bridge.with_state(|s| {
        s.ui_command_mode = UiCommandMode::OkFalse;
    });
    let close_false = ipc_ok(&mut mgr, EXT_ID, "close", Vec::new());
    assert_eq!(close_false.get("ok").and_then(Value::as_bool), Some(false));
    assert_eq!(
        close_false.get("visible").and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(close_false.get("open").and_then(Value::as_bool), Some(true));

    let toggle_close_false = ipc_ok(&mut mgr, EXT_ID, "toggle", vec![json!("DP-1")]);
    assert_eq!(
        toggle_close_false.get("ok").and_then(Value::as_bool),
        Some(false)
    );
    assert_eq!(
        toggle_close_false.get("visible").and_then(Value::as_bool),
        Some(true)
    );

    let _ = render_bar_some(&mut mgr, &monitor_ctx("DP-2", false, false));
    let st_still_open_2 = ipc_ok(&mut mgr, EXT_ID, "status", Vec::new());
    assert_eq!(
        st_still_open_2.get("panel_open").and_then(Value::as_bool),
        Some(true)
    );

    // 6. Normal close succeeds and flips `panel_open` to false.
    bridge.with_state(|s| {
        s.ui_command_mode = UiCommandMode::Normal;
    });
    let close_ok = ipc_ok(&mut mgr, EXT_ID, "close", Vec::new());
    assert_eq!(close_ok.get("ok").and_then(Value::as_bool), Some(true));
    assert_eq!(
        close_ok.get("visible").and_then(Value::as_bool),
        Some(false)
    );
    assert_eq!(close_ok.get("open").and_then(Value::as_bool), Some(false));

    assert_zero_runtime_errors(&mgr);
}

#[test]
fn out_of_range_set_layout_preserves_checked_panel_row_when_layouts_populated() {
    let bridge = Arc::new(KeyboardMockBridge::new(
        KeyboardMockState::multi_layout_us_de_fr(),
    ));
    let mut mgr = load_manager(bridge);

    // Select valid layout 1 (DE).
    let set_de = ipc_ok(&mut mgr, EXT_ID, "set_layout", vec![json!(1)]);
    assert_eq!(set_de.get("ok").and_then(Value::as_bool), Some(true));
    assert_eq!(set_de.get("active_index").and_then(Value::as_u64), Some(1));

    // Out-of-range IPC `set_layout 99` must NOT overwrite `active_index` or uncheck all panel rows.
    let set_oor = ipc_ok(&mut mgr, EXT_ID, "set_layout", vec![json!(99)]);
    assert_eq!(set_oor.get("ok").and_then(Value::as_bool), Some(true));
    assert_eq!(
        set_oor.get("active_index").and_then(Value::as_u64),
        Some(1),
        "out-of-range set_layout must not optimistically clobber active_index when layouts are known"
    );

    let panel = render_panel_some(&mut mgr);
    let mut rows = Vec::new();
    collect_menu_rows(&panel, &mut rows);
    assert_eq!(rows.len(), 3);
    assert!(!rows[0].checked);
    assert!(
        rows[1].checked,
        "German row must remain checked after out-of-range set_layout"
    );
    assert!(!rows[2].checked);

    assert_zero_runtime_errors(&mgr);
}
