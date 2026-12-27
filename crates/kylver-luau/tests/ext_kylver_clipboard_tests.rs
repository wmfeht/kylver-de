// SPDX-License-Identifier: MIT

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use kylver_luau::{
    ExtensionCapability, ExtensionKind, ExtensionManager, HostBridge, HostError, HostResult,
    ModalChrome, ModalCtx, ModalKeyPolicy, MonitorCtx, ServiceDomain, SettingFieldKind, TimerSpec,
    UiCommand, ViewNode,
};
use serde_json::{Value, json};

#[path = "clipboard/clear.rs"]
mod clear;
#[path = "clipboard/images.rs"]
mod images;
#[path = "clipboard/keyboard.rs"]
mod keyboard;
#[path = "clipboard/lifecycle.rs"]
mod lifecycle;

#[derive(Debug, Default)]
struct ClipboardMockState {
    entries: Vec<Value>,
    service_calls: Vec<(ServiceDomain, String, Value)>,
    ui_commands: Vec<UiCommand>,
    ipc_targets: Vec<String>,
    scheduled_timers: Vec<(String, TimerSpec)>,
    cancelled_timers: Vec<String>,
    next_timer_seq: u64,
    target_window_alive: bool,
    pasted_entries: Vec<String>,
    copied_entries: Vec<String>,
    fail_delete: bool,
    fail_clear: bool,
}

struct ClipboardMockBridge {
    state: Mutex<ClipboardMockState>,
}

impl ClipboardMockBridge {
    fn new(entries: Vec<Value>) -> Self {
        Self {
            state: Mutex::new(ClipboardMockState {
                entries,
                target_window_alive: true,
                ..ClipboardMockState::default()
            }),
        }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, ClipboardMockState> {
        match self.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn set_entries(&self, entries: Vec<Value>) {
        self.lock_state().entries = entries;
    }

    fn service_calls(&self) -> Vec<(ServiceDomain, String, Value)> {
        self.lock_state().service_calls.clone()
    }

    fn ui_commands(&self) -> Vec<UiCommand> {
        self.lock_state().ui_commands.clone()
    }

    fn clear_logs(&self) {
        let mut s = self.lock_state();
        s.service_calls.clear();
        s.ui_commands.clear();
        s.pasted_entries.clear();
        s.copied_entries.clear();
    }

    fn set_target_window_alive(&self, alive: bool) {
        self.lock_state().target_window_alive = alive;
    }

    fn pasted_entries(&self) -> Vec<String> {
        self.lock_state().pasted_entries.clone()
    }

    fn copied_entries(&self) -> Vec<String> {
        self.lock_state().copied_entries.clone()
    }

    fn scheduled_timers(&self) -> Vec<(String, TimerSpec)> {
        self.lock_state().scheduled_timers.clone()
    }

    fn cancelled_timers(&self) -> Vec<String> {
        self.lock_state().cancelled_timers.clone()
    }
}

fn extract_id(params: &Value) -> Option<String> {
    if let Some(s) = params.as_str() {
        return Some(s.to_owned());
    }
    params
        .get("id")
        .or_else(|| params.get("entry_id"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
}

impl HostBridge for ClipboardMockBridge {
    fn ui_command(&self, _ext_id: &str, command: UiCommand) -> HostResult<Value> {
        self.lock_state().ui_commands.push(command);
        Ok(json!({ "ok": true }))
    }

    fn ipc_register(&self, _ext_id: &str, target: &str) -> HostResult<()> {
        self.lock_state().ipc_targets.push(target.to_owned());
        Ok(())
    }

    fn timer_schedule(&self, ext_id: &str, spec: TimerSpec) -> HostResult<String> {
        let mut s = self.lock_state();
        s.next_timer_seq += 1;
        let tid = format!("mock-timer-{}", s.next_timer_seq);
        if ext_id == "kylver.clipboard" {
            s.scheduled_timers.push((tid.clone(), spec));
        }
        Ok(tid)
    }

    fn timer_cancel(&self, ext_id: &str, timer_id: &str) -> HostResult<bool> {
        if ext_id == "kylver.clipboard" {
            self.lock_state().cancelled_timers.push(timer_id.to_owned());
        }
        Ok(true)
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

        if domain != ServiceDomain::Clipboard {
            return Ok(json!({ "ok": true }));
        }

        match method {
            "list" => Ok(Value::Array(s.entries.clone())),
            "copy" => {
                let id = extract_id(&params).unwrap_or_default();
                let exists = s
                    .entries
                    .iter()
                    .any(|e| e.get("id").and_then(Value::as_str) == Some(id.as_str()));
                if exists {
                    s.copied_entries.push(id.clone());
                }
                Ok(json!({ "ok": exists, "id": id }))
            }
            "paste" => {
                let id = extract_id(&params).unwrap_or_default();
                let exists = s
                    .entries
                    .iter()
                    .any(|e| e.get("id").and_then(Value::as_str) == Some(id.as_str()));
                if !exists {
                    return Ok(
                        json!({ "ok": false, "pasted": false, "reason": "entry_not_found" }),
                    );
                }
                if !s.target_window_alive {
                    return Ok(json!({ "ok": false, "pasted": false, "reason": "target_gone" }));
                }
                s.pasted_entries.push(id.clone());
                Ok(json!({ "ok": true, "pasted": true, "id": id }))
            }
            "delete" => s.delete(&params),
            "pin" => Ok(s.update_pin(&params, Some(true))),
            "unpin" => Ok(s.update_pin(&params, Some(false))),
            "toggle_pin" => Ok(s.update_pin(&params, None)),
            "clear" => s.clear(&params),
            _ => Ok(json!({ "ok": true })),
        }
    }
}

impl ClipboardMockState {
    fn delete(&mut self, params: &Value) -> HostResult<Value> {
        if self.fail_delete {
            return Err(HostError::OperationFailed("mock delete error".to_owned()));
        }
        let id = extract_id(params).unwrap_or_default();
        let before = self.entries.len();
        self.entries
            .retain(|e| e.get("id").and_then(Value::as_str) != Some(id.as_str()));
        let deleted = self.entries.len() != before;
        Ok(json!({ "ok": deleted, "deleted": deleted }))
    }

    fn update_pin(&mut self, params: &Value, requested: Option<bool>) -> Value {
        let id = extract_id(params).unwrap_or_default();
        let mut pinned = requested.unwrap_or(false);
        let mut changed = false;
        for entry in &mut self.entries {
            if entry.get("id").and_then(Value::as_str) == Some(id.as_str())
                && let Some(obj) = entry.as_object_mut()
            {
                let was = obj.get("pinned").and_then(Value::as_bool).unwrap_or(false);

                pinned = requested.unwrap_or(!was);
                obj.insert("pinned".to_owned(), Value::Bool(pinned));
                changed = was != pinned;
            }
        }
        if requested.is_some() {
            json!({ "ok": true, "id": id, "pinned": pinned, "changed": changed })
        } else {
            json!({ "ok": true, "id": id, "pinned": pinned })
        }
    }

    fn clear(&mut self, params: &Value) -> HostResult<Value> {
        if self.fail_clear {
            return Err(HostError::OperationFailed("mock clear error".to_owned()));
        }
        let include_pinned = params
            .get("include_pinned")
            .and_then(Value::as_bool)
            .or_else(|| params.as_bool())
            .unwrap_or(false);
        if include_pinned {
            self.entries.clear();
        } else {
            self.entries
                .retain(|e| e.get("pinned").and_then(Value::as_bool).unwrap_or(false));
        }
        Ok(json!({ "ok": true, "include_pinned": include_pinned }))
    }
}

fn bundled_extensions_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions")
}

fn load_manager(bridge: Arc<ClipboardMockBridge>) -> ExtensionManager {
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

fn default_modal_ctx() -> ModalCtx {
    ModalCtx {
        monitor_name: "DP-1".to_owned(),
        monitor_width: 1920,
        monitor_height: 1080,
        scale: 1.0,
        font_scale: 1.0,
        corner_radius: 12.0,
        reduce_motion: false,
        is_light: false,
        args: json!({}),
        open_generation: 1,
        ..ModalCtx::default()
    }
}

fn text_entry(id: &str, text: &str, pinned: bool) -> Value {
    json!({
        "id": id,
        "type": "text",
        "text": text,
        "mime": "text/plain",
        "capturedAt": "Sunday 10:00",
        "pinned": pinned
    })
}

fn node_key(node: &ViewNode) -> Option<&str> {
    match node {
        ViewNode::Row { props, .. }
        | ViewNode::Col { props, .. }
        | ViewNode::Stack { props, .. }
        | ViewNode::Scroll { props, .. }
        | ViewNode::Grid { props, .. }
        | ViewNode::Box { props, .. }
        | ViewNode::Text { props, .. }
        | ViewNode::Icon { props, .. }
        | ViewNode::Image { props, .. }
        | ViewNode::Button { props, .. }
        | ViewNode::BarIconButton { props, .. } => props.events.key.as_deref(),
        _ => None,
    }
}

fn find_node_by_key<'a>(node: &'a ViewNode, target_key: &str) -> Option<&'a ViewNode> {
    if node_key(node) == Some(target_key) {
        return Some(node);
    }
    match node {
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. }
        | ViewNode::Box { children, .. } => {
            for child in children {
                if let Some(found) = find_node_by_key(child, target_key) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

fn collect_keys_with_prefix<'a>(node: &'a ViewNode, prefix: &str, out: &mut Vec<&'a str>) {
    if let Some(key) = node_key(node)
        && key.starts_with(prefix)
    {
        out.push(key);
    }
    match node {
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. }
        | ViewNode::Box { children, .. } => {
            for child in children {
                collect_keys_with_prefix(child, prefix, out);
            }
        }
        _ => {}
    }
}

fn text_at_key<'a>(node: &'a ViewNode, key: &str) -> Option<&'a str> {
    match find_node_by_key(node, key) {
        Some(ViewNode::Text { text, .. }) => Some(text.as_str()),
        _ => None,
    }
}

fn button_label_at_key<'a>(node: &'a ViewNode, key: &str) -> Option<&'a str> {
    match find_node_by_key(node, key) {
        Some(ViewNode::Button { label, .. }) => Some(label.as_str()),
        _ => None,
    }
}

fn button_variant_at_key(node: &ViewNode, key: &str) -> Option<kylver_luau::ButtonVariant> {
    match find_node_by_key(node, key) {
        Some(ViewNode::Button { variant, .. }) => Some(*variant),
        _ => None,
    }
}

fn rendered_row_ids(node: &ViewNode) -> Vec<String> {
    let mut keys = Vec::new();
    collect_keys_with_prefix(node, "clipboard-row:", &mut keys);
    keys.into_iter()
        .filter_map(|k| {
            let mut parts = k.splitn(3, ':');
            let _prefix = parts.next()?;
            let _idx = parts.next()?;
            let id = parts.next()?;
            Some(id.to_owned())
        })
        .collect()
}

fn open_modal(mgr: &mut ExtensionManager) -> ModalCtx {
    let ctx = default_modal_ctx();
    let Some(outcome) = mgr.on_modal_open("kylver.clipboard", json!({}), &ctx) else {
        panic!("kylver.clipboard on_modal_open returned None");
    };
    assert!(!outcome.cancel, "clipboard modal must not cancel open");
    ctx
}

fn render_modal(mgr: &mut ExtensionManager, ctx: &ModalCtx) -> ViewNode {
    match mgr.render_modal("kylver.clipboard", ctx) {
        Some(tree) => tree,
        None => panic!("kylver.clipboard render_modal must return ViewNode"),
    }
}

fn ipc_status(mgr: &mut ExtensionManager, target: &str) -> Value {
    match mgr.on_ipc(target, "status", vec![]) {
        Ok(val) => val,
        Err(err) => panic!("ipc status on '{target}' failed: {err}"),
    }
}

#[test]
fn manifest_metadata_capabilities_schema_aliases_and_bar_button() {
    let bridge = Arc::new(ClipboardMockBridge::new(vec![]));
    let mut mgr = load_manager(Arc::clone(&bridge));

    let Some(manifest) = mgr.extension_manifest("kylver.clipboard") else {
        panic!("kylver.clipboard manifest must be loaded");
    };
    check_kinds_and_capabilities(manifest);

    check_modal_policy(manifest);

    for alias in ["clipboard", "clipboard-history", "picker.clipboard"] {
        assert_eq!(
            mgr.resolve_modal_id(alias).as_deref(),
            Some("kylver.clipboard"),
            "command alias '{alias}' must resolve to kylver.clipboard"
        );
    }

    check_settings(manifest);

    // Horizontal & vertical bar button rendering.
    let horiz_ctx = MonitorCtx {
        monitor_name: "DP-1".to_owned(),
        vertical: false,
        ..MonitorCtx::default()
    };
    let Some(horiz_bar) = mgr.render_bar("kylver.clipboard", &horiz_ctx) else {
        panic!("render_bar must return BarIconButton on horizontal bar");
    };
    match horiz_bar {
        ViewNode::BarIconButton { props, active, .. } => {
            assert_eq!(props.events.key.as_deref(), Some("clipboard-bar-widget"));
            assert_eq!(
                props.events.tooltip.as_deref(),
                Some("Clipboard History (Mod+Shift+V)")
            );
            assert!(!active);
        }
        other => panic!("expected BarIconButton, got {other:?}"),
    }

    let vert_ctx = MonitorCtx {
        monitor_name: "DP-1".to_owned(),
        vertical: true,
        ..MonitorCtx::default()
    };
    let Some(vert_bar) = mgr.render_bar("kylver.clipboard", &vert_ctx) else {
        panic!("render_bar must return BarIconButton on vertical bar");
    };
    assert!(matches!(vert_bar, ViewNode::BarIconButton { .. }));
}

fn check_kinds_and_capabilities(manifest: &kylver_luau::ExtensionManifest) {
    assert!(manifest.has_kind(ExtensionKind::Bar));
    assert!(manifest.has_kind(ExtensionKind::Modal));
    assert!(manifest.has_capability(ExtensionCapability::Clipboard));
    assert!(manifest.has_capability(ExtensionCapability::Timer));
    assert!(manifest.has_capability(ExtensionCapability::Ui));
    assert!(manifest.has_capability(ExtensionCapability::Ipc));
    assert!(
        !manifest.has_capability(ExtensionCapability::Process),
        "kylver.clipboard must declare ZERO process capability"
    );
}

fn check_modal_policy(manifest: &kylver_luau::ExtensionManifest) {
    let Some(modal) = &manifest.modal else {
        panic!("kylver.clipboard must define [modal] spec");
    };
    assert_eq!(modal.width, Some(760.0));
    assert!((modal.max_width_fraction - 0.90).abs() < 1e-6);
    assert!((modal.max_height_fraction - 0.85).abs() < 1e-6);
    assert_eq!(modal.keys, ModalKeyPolicy::Exclusive);
    assert!(modal.backdrop_dim);
    assert!(modal.dismiss_on_outside_click);
    assert!(!modal.dismiss_on_escape);
    assert_eq!(modal.chrome, ModalChrome::Card);
    assert_eq!(modal.card_padding, Some(0.0));
    assert!(!modal.preload_on_start);
}

fn check_settings(manifest: &kylver_luau::ExtensionManifest) {
    assert_eq!(manifest.defaults.get("max_visible"), Some(&json!(50)));
    assert_eq!(manifest.defaults.get("decode_max_px"), Some(&json!(320)));

    let max_vis_field = manifest
        .settings_schema
        .iter()
        .find(|f| f.key == "max_visible");
    assert!(
        matches!(
            max_vis_field.map(|f| &f.kind),
            Some(SettingFieldKind::Int {
                min: Some(10),
                max: Some(200),
                step: Some(10),
                ..
            })
        ),
        "max_visible setting schema must be int 10..=200 step 10: {max_vis_field:?}"
    );

    let decode_field = manifest
        .settings_schema
        .iter()
        .find(|f| f.key == "decode_max_px");
    assert!(
        matches!(
            decode_field.map(|f| &f.kind),
            Some(SettingFieldKind::Int {
                min: Some(128),
                max: Some(512),
                step: Some(32),
                ..
            })
        ),
        "decode_max_px setting schema must be int 128..=512 step 32: {decode_field:?}"
    );
}
