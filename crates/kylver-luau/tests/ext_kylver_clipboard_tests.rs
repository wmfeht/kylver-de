//! Headless integration tests for the bundled `kylver.clipboard` `--!strict` Luau
//! 680px framed-card Clipboard History modal extension.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use kylver_luau::{
    ExtensionCapability, ExtensionKind, ExtensionManager, HostBridge, HostError, HostResult,
    ModalChrome, ModalCtx, ModalKeyPolicy, MonitorCtx, ServiceDomain, SettingFieldKind, TimerSpec,
    UiCommand, ViewNode,
};
use serde_json::{Value, json};

#[derive(Debug, Default)]
struct ClipboardMockState {
    entries: Vec<Value>,
    service_calls: Vec<(ServiceDomain, String, Value)>,
    ui_commands: Vec<UiCommand>,
    ipc_targets: Vec<String>,
    scheduled_timers: Vec<(String, TimerSpec)>,
    cancelled_timers: Vec<String>,
    next_timer_seq: u64,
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
                Ok(json!({ "ok": exists, "id": id }))
            }
            "delete" => {
                if s.fail_delete {
                    return Err(HostError::OperationFailed("mock delete error".to_owned()));
                }
                let id = extract_id(&params).unwrap_or_default();
                let before = s.entries.len();
                s.entries
                    .retain(|e| e.get("id").and_then(Value::as_str) != Some(id.as_str()));
                let deleted = s.entries.len() != before;
                Ok(json!({ "ok": deleted, "deleted": deleted }))
            }
            "pin" => {
                let id = extract_id(&params).unwrap_or_default();
                let mut changed = false;
                for entry in &mut s.entries {
                    if entry.get("id").and_then(Value::as_str) == Some(id.as_str())
                        && let Some(obj) = entry.as_object_mut()
                    {
                        let was = obj.get("pinned").and_then(Value::as_bool).unwrap_or(false);
                        obj.insert("pinned".to_owned(), Value::Bool(true));
                        changed = !was;
                    }
                }
                Ok(json!({ "ok": true, "id": id, "pinned": true, "changed": changed }))
            }
            "unpin" => {
                let id = extract_id(&params).unwrap_or_default();
                let mut changed = false;
                for entry in &mut s.entries {
                    if entry.get("id").and_then(Value::as_str) == Some(id.as_str())
                        && let Some(obj) = entry.as_object_mut()
                    {
                        let was = obj.get("pinned").and_then(Value::as_bool).unwrap_or(false);
                        obj.insert("pinned".to_owned(), Value::Bool(false));
                        changed = was;
                    }
                }
                Ok(json!({ "ok": true, "id": id, "pinned": false, "changed": changed }))
            }
            "toggle_pin" => {
                let id = extract_id(&params).unwrap_or_default();
                let mut now_pinned = false;
                for entry in &mut s.entries {
                    if entry.get("id").and_then(Value::as_str) == Some(id.as_str())
                        && let Some(obj) = entry.as_object_mut()
                    {
                        let was = obj.get("pinned").and_then(Value::as_bool).unwrap_or(false);
                        now_pinned = !was;
                        obj.insert("pinned".to_owned(), Value::Bool(now_pinned));
                    }
                }
                Ok(json!({ "ok": true, "id": id, "pinned": now_pinned }))
            }
            "clear" => {
                if s.fail_clear {
                    return Err(HostError::OperationFailed("mock clear error".to_owned()));
                }
                let include_pinned = params
                    .get("include_pinned")
                    .and_then(Value::as_bool)
                    .or_else(|| params.as_bool())
                    .unwrap_or(false);
                if include_pinned {
                    s.entries.clear();
                } else {
                    s.entries
                        .retain(|e| e.get("pinned").and_then(Value::as_bool).unwrap_or(false));
                }
                Ok(json!({ "ok": true, "include_pinned": include_pinned }))
            }
            _ => Ok(json!({ "ok": true })),
        }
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

fn image_entry(
    id: &str,
    path: &str,
    mime: &str,
    width: u32,
    height: u32,
    size_bytes: u64,
    pinned: bool,
) -> Value {
    json!({
        "id": id,
        "type": "image",
        "path": path,
        "mime": mime,
        "width": width,
        "height": height,
        "size_bytes": size_bytes,
        "capturedAt": "Sunday 10:05",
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

fn collect_images<'a>(node: &'a ViewNode, out: &mut Vec<&'a ViewNode>) {
    if matches!(node, ViewNode::Image { .. }) {
        out.push(node);
    }
    match node {
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. }
        | ViewNode::Box { children, .. } => {
            for child in children {
                collect_images(child, out);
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

    let Some(modal) = &manifest.modal else {
        panic!("kylver.clipboard must define [modal] spec");
    };
    assert_eq!(modal.width, Some(680.0));
    assert!((modal.max_width_fraction - 0.90).abs() < 1e-6);
    assert!((modal.max_height_fraction - 0.85).abs() < 1e-6);
    assert_eq!(modal.keys, ModalKeyPolicy::Exclusive);
    assert!(modal.backdrop_dim);
    assert!(modal.dismiss_on_outside_click);
    assert!(!modal.dismiss_on_escape);
    assert_eq!(modal.chrome, ModalChrome::Card);
    assert!(!modal.preload_on_start);

    for alias in ["clipboard", "clipboard-history", "picker.clipboard"] {
        assert_eq!(
            mgr.resolve_modal_id(alias).as_deref(),
            Some("kylver.clipboard"),
            "command alias '{alias}' must resolve to kylver.clipboard"
        );
    }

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

#[test]
fn pinned_first_ordering_fuzzy_search_ranking_and_utf8_detail_capping() {
    let long_multibyte = format!("{}🦀END", "あ".repeat(1300));
    let bridge = Arc::new(ClipboardMockBridge::new(vec![
        text_entry("subseq", "k_y_l_v_e_r fuzzy", false),
        text_entry("substr", "hello kylver workspace", false),
        text_entry("prefix", "kylver shell config", false),
        text_entry("exact", "kylver", false),
        text_entry("pinned_prefix", "kylver pinned note", true),
        text_entry("pinned_other", "alpha\x07\r\nsecond\tline\nthird", true),
        text_entry("long_utf8", &long_multibyte, false),
    ]));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = open_modal(&mut mgr);

    // Empty query: pinned entries strictly come first in stable order.
    let tree = render_modal(&mut mgr, &ctx);
    let ids = rendered_row_ids(&tree);
    assert_eq!(
        ids,
        vec![
            "pinned_prefix",
            "pinned_other",
            "subseq",
            "substr",
            "prefix",
            "exact",
            "long_utf8",
        ],
        "empty query must preserve pinned-first ordering"
    );
    assert_eq!(text_at_key(&tree, "clipboard-match-count"), Some("7 / 7"));
    assert_eq!(
        text_at_key(&tree, "clipboard-row-pin-badge:pinned_prefix"),
        Some("󰐃")
    );
    assert_eq!(
        text_at_key(&tree, "clipboard-row-preview:pinned_other"),
        Some("alpha ↵ second line"),
        "control chars and newlines must collapse into clean 2-line preview"
    );

    // Inspect long UTF-8 entry in detail pane: must truncate cleanly at 1200 chars + ellipsis.
    assert!(mgr.on_modal_key("kylver.clipboard", json!({ "key": "End" })));
    let end_tree = render_modal(&mut mgr, &ctx);
    let Some(detail_body) = text_at_key(&end_tree, "clipboard-preview-text-body") else {
        panic!("expected detail preview text body");
    };
    assert!(
        detail_body.ends_with('…'),
        "long detail text must end with ellipsis"
    );
    assert_eq!(
        detail_body.chars().count(),
        1201,
        "detail text must be capped to 1200 UTF-8 chars plus ellipsis"
    );

    // Type "kylver" to verify fuzzy search ranking:
    // exact (220) > pinned_prefix (160+25=185) > prefix (160) > substr (140-7=133) > subseq (<40).
    for ch in "kylver".chars() {
        assert!(mgr.on_modal_key(
            "kylver.clipboard",
            json!({ "key": ch.to_string(), "text": ch.to_string() })
        ));
    }
    let search_tree = render_modal(&mut mgr, &ctx);
    let ranked = rendered_row_ids(&search_tree);
    assert_eq!(
        ranked,
        vec!["exact", "pinned_prefix", "prefix", "substr", "subseq"],
        "fuzzy search must rank exact > pinned+prefix > prefix > contiguous substring > subsequence"
    );
    assert_eq!(
        text_at_key(&search_tree, "clipboard-match-count"),
        Some("5 / 7")
    );
}

#[test]
fn image_thumbnail_window_gating_and_right_pane_metadata_preview() {
    let mut entries = Vec::with_capacity(75);
    for i in 1..=75_u32 {
        entries.push(image_entry(
            &format!("img-{i}"),
            &format!("/tmp/clipboard-images/shot-{i}.png"),
            "image/png",
            1920,
            1080,
            1_572_864, // 1.5 MB
            false,
        ));
    }

    let bridge = Arc::new(ClipboardMockBridge::new(entries));
    let mut mgr = load_manager(Arc::clone(&bridge));
    if let Err(err) = mgr.on_config_changed(
        "kylver.clipboard",
        json!({ "max_visible": 80, "decode_max_px": 384 }),
    ) {
        panic!("on_config_changed failed: {err}");
    }

    let ctx = open_modal(&mut mgr);
    let tree = render_modal(&mut mgr, &ctx);

    // At selection = 1, only items 1..=29 (distance <= 28) decode thumbnails; 30..=75 are placeholders.
    let Some(list_scroll) = find_node_by_key(&tree, "clipboard-list-scroll") else {
        panic!("clipboard-list-scroll must exist");
    };
    let mut list_images = Vec::new();
    collect_images(list_scroll, &mut list_images);
    assert_eq!(
        list_images.len(),
        29,
        "at selected=1, thumbnail window [1..=29] must emit exactly 29 decoded images"
    );
    for img in &list_images {
        match img {
            ViewNode::Image {
                width,
                height,
                decode_width,
                decode_height,
                ..
            } => {
                assert_eq!(*width, Some(44.0));
                assert_eq!(*height, Some(44.0));
                assert_eq!(*decode_width, Some(64.0));
                assert_eq!(*decode_height, Some(64.0));
            }
            _ => panic!("expected ViewNode::Image"),
        }
    }
    assert!(
        find_node_by_key(list_scroll, "clipboard-thumb:img-29").is_some(),
        "item at distance 28 must render thumbnail"
    );
    assert!(
        find_node_by_key(list_scroll, "clipboard-thumb:img-30").is_none(),
        "item at distance 29 must NOT decode thumbnail"
    );
    assert!(
        find_node_by_key(list_scroll, "clipboard-thumb-placeholder:img-30").is_some(),
        "item beyond ±28 radius must render placeholder box"
    );

    // Move selection to index 38 (middle of 75 items): ±28 radius yields 57 thumbnails (< 64 pool cap).
    for _ in 0..37 {
        assert!(mgr.on_modal_key("kylver.clipboard", json!({ "key": "Down" })));
    }
    let mid_tree = render_modal(&mut mgr, &ctx);
    let Some(mid_list) = find_node_by_key(&mid_tree, "clipboard-list-scroll") else {
        panic!("clipboard-list-scroll must exist");
    };
    let mut mid_images = Vec::new();
    collect_images(mid_list, &mut mid_images);
    assert_eq!(
        mid_images.len(),
        57,
        "middle selection ±28 window must cap decoded list thumbnails to 57 (inside 64-entry pool)"
    );
    assert!(find_node_by_key(mid_list, "clipboard-thumb:img-10").is_some());
    assert!(find_node_by_key(mid_list, "clipboard-thumb:img-66").is_some());
    assert!(find_node_by_key(mid_list, "clipboard-thumb-placeholder:img-9").is_some());
    assert!(find_node_by_key(mid_list, "clipboard-thumb-placeholder:img-67").is_some());

    // Right preview pane: decode_max_px (384), WxH dimensions, MB size, and MIME type.
    let Some(preview_img) = find_node_by_key(&mid_tree, "clipboard-preview-image:img-38") else {
        panic!("right detail preview image for selected img-38 must render");
    };
    match preview_img {
        ViewNode::Image {
            decode_width,
            decode_height,
            source,
            ..
        } => {
            assert_eq!(*decode_width, Some(384.0));
            assert_eq!(*decode_height, Some(384.0));
            assert_eq!(source, "/tmp/clipboard-images/shot-38.png");
        }
        _ => panic!("expected ViewNode::Image"),
    }
    let Some(img_meta) = text_at_key(&mid_tree, "clipboard-preview-img-meta") else {
        panic!("right detail image metadata must render");
    };
    assert!(
        img_meta.contains("1920×1080"),
        "expected WxH dimensions in '{img_meta}'"
    );
    assert!(
        img_meta.contains("1.5 MB"),
        "expected formatted MB size in '{img_meta}'"
    );
    assert!(
        img_meta.contains("image/png"),
        "expected MIME type in '{img_meta}'"
    );
}

#[test]
fn pin_unpin_and_delete_via_keyboard_and_inline_buttons() {
    let bridge = Arc::new(ClipboardMockBridge::new(vec![
        text_entry("e1", "first item", false),
        text_entry("e2", "second item", false),
        text_entry("e3", "third item", false),
    ]));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = open_modal(&mut mgr);
    bridge.clear_logs();

    // Navigate with Ctrl+J to e2, then Ctrl+P to pin it.
    assert!(mgr.on_modal_key("kylver.clipboard", json!({ "key": "j", "ctrl": true })));
    assert!(mgr.on_modal_key("kylver.clipboard", json!({ "key": "p", "ctrl": true })));

    let calls = bridge.service_calls();
    assert!(
        calls.iter().any(|(dom, m, p)| {
            *dom == ServiceDomain::Clipboard && m == "toggle_pin" && p == &json!({ "id": "e2" })
        }),
        "Ctrl+P must call shell.clipboard.toggle_pin('e2'), got {calls:?}"
    );

    let after_pin = render_modal(&mut mgr, &ctx);
    assert_eq!(rendered_row_ids(&after_pin), vec!["e2", "e1", "e3"]);
    assert_eq!(
        text_at_key(&after_pin, "clipboard-row-pin-badge:e2"),
        Some("󰐃")
    );

    // Inline button toggle_pin on e3 pins e3 as well.
    if let Err(err) = mgr.dispatch_action("kylver.clipboard", "toggle_pin", json!({ "id": "e3" })) {
        panic!("toggle_pin action failed: {err}");
    }
    let after_btn_pin = render_modal(&mut mgr, &ctx);
    assert_eq!(rendered_row_ids(&after_btn_pin), vec!["e2", "e3", "e1"]);

    // Navigate to e2 (Home), press Delete to remove it.
    assert!(mgr.on_modal_key("kylver.clipboard", json!({ "key": "Home" })));
    assert!(mgr.on_modal_key("kylver.clipboard", json!({ "key": "Delete" })));
    let after_del = render_modal(&mut mgr, &ctx);
    assert_eq!(rendered_row_ids(&after_del), vec!["e3", "e1"]);
    assert!(
        bridge.service_calls().iter().any(|(dom, m, p)| {
            *dom == ServiceDomain::Clipboard && m == "delete" && p == &json!("e2")
        }),
        "Delete key must call shell.clipboard.delete('e2')"
    );

    // Inline delete button removes e1.
    if let Err(err) = mgr.dispatch_action("kylver.clipboard", "delete_entry", json!({ "id": "e1" }))
    {
        panic!("delete_entry action failed: {err}");
    }
    let after_btn_del = render_modal(&mut mgr, &ctx);
    assert_eq!(rendered_row_ids(&after_btn_del), vec!["e3"]);
}

#[test]
fn two_click_clear_preserves_pinned_or_wipes_all_and_disarms_on_escape_typing_or_timer() {
    let bridge = Arc::new(ClipboardMockBridge::new(vec![
        text_entry("p1", "pinned secret", true),
        text_entry("u1", "temp alpha", false),
        text_entry("u2", "temp beta", false),
    ]));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = open_modal(&mut mgr);
    bridge.clear_logs();

    // 1st click on Clear arms confirmation without calling clipboard.clear yet.
    if let Err(err) = mgr.dispatch_action(
        "kylver.clipboard",
        "clear",
        json!({ "include_pinned": false }),
    ) {
        panic!("clear arm action failed: {err}");
    }
    assert!(
        !bridge
            .service_calls()
            .iter()
            .any(|(d, m, _)| *d == ServiceDomain::Clipboard && m == "clear"),
        "1st click on Clear must only arm confirmation"
    );
    let armed_tree = render_modal(&mut mgr, &ctx);
    assert_eq!(
        button_label_at_key(&armed_tree, "clipboard-clear-btn"),
        Some("Confirm Clear?")
    );
    assert_eq!(
        button_label_at_key(&armed_tree, "clipboard-clear-all-btn"),
        Some("Clear All")
    );
    let timers_after_arm = bridge.scheduled_timers();
    assert_eq!(
        timers_after_arm.len(),
        1,
        "arming clear must schedule disarm timer"
    );
    let first_timer_id = timers_after_arm[0].0.clone();

    // Escape disarms confirmation and cancels the disarm timer without closing the modal.
    assert!(mgr.on_modal_key("kylver.clipboard", json!({ "key": "Escape" })));
    assert!(
        bridge.cancelled_timers().contains(&first_timer_id),
        "Escape disarm must cancel active disarm timer"
    );
    assert!(
        bridge.ui_commands().is_empty(),
        "Escape disarm must NOT close the modal"
    );
    assert_eq!(
        ipc_status(&mut mgr, "kylver.clipboard")["clear_confirm"],
        json!(false)
    );

    // Arm again, then typing a character must disarm confirmation.
    if let Err(err) = mgr.dispatch_action("kylver.clipboard", "clear", json!({})) {
        panic!("clear arm failed: {err}");
    }
    assert_eq!(
        ipc_status(&mut mgr, "kylver.clipboard")["clear_confirm"],
        json!(true)
    );
    assert!(mgr.on_modal_key("kylver.clipboard", json!({ "key": "t", "text": "t" })));
    assert_eq!(
        ipc_status(&mut mgr, "kylver.clipboard")["clear_confirm"],
        json!(false)
    );
    assert_eq!(
        ipc_status(&mut mgr, "kylver.clipboard")["query"],
        json!("t")
    );
    // Clear query for next steps.
    assert!(mgr.on_modal_key("kylver.clipboard", json!({ "key": "Escape" })));

    // Arm again, then firing disarm timer event disarms confirmation cleanly.
    if let Err(err) = mgr.dispatch_action("kylver.clipboard", "clear", json!({})) {
        panic!("clear arm failed: {err}");
    }
    let Some((timer_id, _)) = bridge.scheduled_timers().last().cloned() else {
        panic!("expected scheduled disarm timer");
    };
    let notified = mgr.deliver_event("clipboard.clear_disarm", json!({ "timer_id": timer_id }));
    assert!(notified.iter().any(|id| id == "kylver.clipboard"));
    assert_eq!(
        ipc_status(&mut mgr, "kylver.clipboard")["clear_confirm"],
        json!(false)
    );

    // 2-click Clear (preserve pinned): calls clear({ include_pinned: false }) and keeps p1.
    if let Err(err) = mgr.dispatch_action(
        "kylver.clipboard",
        "clear",
        json!({ "include_pinned": false }),
    ) {
        panic!("clear arm failed: {err}");
    }
    if let Err(err) = mgr.dispatch_action(
        "kylver.clipboard",
        "clear",
        json!({ "include_pinned": false }),
    ) {
        panic!("clear confirm failed: {err}");
    }
    assert!(
        bridge.service_calls().iter().any(|(d, m, p)| {
            *d == ServiceDomain::Clipboard
                && m == "clear"
                && p == &json!({ "include_pinned": false })
        }),
        "2-click Clear must call shell.clipboard.clear(false)"
    );
    let after_unpinned_clear = render_modal(&mut mgr, &ctx);
    assert_eq!(
        rendered_row_ids(&after_unpinned_clear),
        vec!["p1"],
        "clear(false) must preserve pinned entry p1"
    );

    // 2-click Clear All (wipes pinned too): click Clear -> click Clear All.
    bridge.clear_logs();
    if let Err(err) = mgr.dispatch_action(
        "kylver.clipboard",
        "clear",
        json!({ "include_pinned": false }),
    ) {
        panic!("clear arm failed: {err}");
    }
    if let Err(err) = mgr.dispatch_action("kylver.clipboard", "clear_all", Value::Null) {
        panic!("clear_all confirm failed: {err}");
    }
    assert!(
        bridge.service_calls().iter().any(|(d, m, p)| {
            *d == ServiceDomain::Clipboard
                && m == "clear"
                && p == &json!({ "include_pinned": true })
        }),
        "Clear All must call shell.clipboard.clear(true)"
    );
    let after_wipe = render_modal(&mut mgr, &ctx);
    assert!(rendered_row_ids(&after_wipe).is_empty());
    assert_eq!(
        text_at_key(&after_wipe, "clipboard-empty-label"),
        Some("Clipboard history is empty")
    );
}

#[test]
fn enter_copy_and_close_utf8_backspace_and_escape_state_machine() {
    let bridge = Arc::new(ClipboardMockBridge::new(vec![
        text_entry("a1", "alpha note", false),
        text_entry("b2", "café🦀 latte", false),
    ]));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let _ctx = open_modal(&mut mgr);
    bridge.clear_logs();

    // Type multi-byte UTF-8 text and test UTF-8-safe Backspace.
    assert!(mgr.on_modal_key("kylver.clipboard", json!({ "key": "c", "text": "café🦀" })));
    assert_eq!(
        ipc_status(&mut mgr, "kylver.clipboard")["query"],
        json!("café🦀")
    );
    assert!(mgr.on_modal_key("kylver.clipboard", json!({ "key": "Backspace" })));
    assert_eq!(
        ipc_status(&mut mgr, "kylver.clipboard")["query"],
        json!("café")
    );
    assert!(mgr.on_modal_key("kylver.clipboard", json!({ "key": "Backspace" })));
    assert_eq!(
        ipc_status(&mut mgr, "kylver.clipboard")["query"],
        json!("caf")
    );

    // Arm clear_confirm while query is non-empty -> 3-step Escape:
    // 1st Escape: disarms clear_confirm
    // 2nd Escape: clears query
    // 3rd Escape: closes modal with reason "escape"
    if let Err(err) = mgr.dispatch_action("kylver.clipboard", "clear", Value::Null) {
        panic!("clear arm failed: {err}");
    }
    assert!(mgr.on_modal_key("kylver.clipboard", json!({ "key": "Escape" })));
    assert_eq!(
        ipc_status(&mut mgr, "kylver.clipboard")["clear_confirm"],
        json!(false)
    );
    assert_eq!(
        ipc_status(&mut mgr, "kylver.clipboard")["query"],
        json!("caf")
    );
    assert!(bridge.ui_commands().is_empty());

    assert!(mgr.on_modal_key("kylver.clipboard", json!({ "key": "Escape" })));
    assert_eq!(ipc_status(&mut mgr, "kylver.clipboard")["query"], json!(""));
    assert!(bridge.ui_commands().is_empty());

    assert!(mgr.on_modal_key("kylver.clipboard", json!({ "key": "Escape" })));
    assert!(
        bridge.ui_commands().iter().any(|cmd| matches!(
            cmd,
            UiCommand::CloseModal { modal_id, reason }
                if modal_id.as_deref() == Some("kylver.clipboard")
                    && reason.as_deref() == Some("escape")
        )),
        "clean Escape must close modal with reason 'escape', got {:?}",
        bridge.ui_commands()
    );

    // Re-open, select b2, press Enter -> copy_entry("b2") + close_modal("kylver.clipboard", "apply").
    bridge.clear_logs();
    let _ctx2 = open_modal(&mut mgr);
    assert!(mgr.on_modal_key("kylver.clipboard", json!({ "key": "ArrowDown" })));
    assert!(mgr.on_modal_key("kylver.clipboard", json!({ "key": "Enter" })));

    assert!(
        bridge.service_calls().iter().any(|(d, m, p)| {
            *d == ServiceDomain::Clipboard && m == "copy" && p == &json!("b2")
        }),
        "Enter must invoke shell.clipboard.copy_entry('b2'), calls={:?}",
        bridge.service_calls()
    );
    assert!(
        bridge.ui_commands().iter().any(|cmd| matches!(
            cmd,
            UiCommand::CloseModal { modal_id, reason }
                if modal_id.as_deref() == Some("kylver.clipboard")
                    && reason.as_deref() == Some("apply")
        )),
        "Enter must close modal with reason 'apply', cmds={:?}",
        bridge.ui_commands()
    );
}

#[test]
fn on_close_releases_entries_cancels_timer_and_ipc_targets_work() {
    let bridge = Arc::new(ClipboardMockBridge::new(vec![
        text_entry("k1", "first", false),
        text_entry("k2", "second", false),
    ]));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let _ctx = open_modal(&mut mgr);

    // Arm clear timer, then close modal -> timer cancelled & entry refs released.
    if let Err(err) = mgr.dispatch_action("kylver.clipboard", "clear", Value::Null) {
        panic!("clear arm failed: {err}");
    }
    let Some((armed_timer_id, _)) = bridge.scheduled_timers().last().cloned() else {
        panic!("expected disarm timer");
    };
    assert_eq!(ipc_status(&mut mgr, "kylver.clipboard")["count"], json!(2));

    mgr.on_modal_close("kylver.clipboard", "escape");
    assert!(
        bridge.cancelled_timers().contains(&armed_timer_id),
        "on_close must cancel any active disarm timer"
    );
    let closed_status = ipc_status(&mut mgr, "clipboard");
    assert_eq!(closed_status["opened"], json!(false));
    assert_eq!(
        closed_status["count"],
        json!(0),
        "on_close must release entries"
    );
    assert_eq!(
        closed_status["filtered"],
        json!(0),
        "on_close must release filtered entries"
    );

    // Events while closed must NOT retain entries or trigger redraws.
    let notified = mgr.deliver_event(
        "clipboard.changed",
        json!({ "entries": [text_entry("k3", "bg update", false)] }),
    );
    assert!(
        !notified.iter().any(|id| id == "kylver.clipboard"),
        "closed clipboard modal must ignore background clipboard.changed events"
    );
    assert_eq!(ipc_status(&mut mgr, "kylver.clipboard")["count"], json!(0));

    // IPC commands via both "kylver.clipboard" and alias "clipboard".
    bridge.clear_logs();
    let open_res = match mgr.on_ipc("clipboard", "open", vec![]) {
        Ok(v) => v,
        Err(err) => panic!("ipc open failed: {err}"),
    };
    assert_eq!(open_res["ok"], json!(true));
    assert!(bridge.ui_commands().iter().any(|cmd| matches!(
        cmd,
        UiCommand::OpenModal { modal_id, .. } if modal_id == "kylver.clipboard"
    )));

    let pin_res = match mgr.on_ipc("kylver.clipboard", "pin", vec![json!("k1")]) {
        Ok(v) => v,
        Err(err) => panic!("ipc pin failed: {err}"),
    };
    assert_eq!(pin_res["ok"], json!(true));
    assert_eq!(pin_res["pinned"], json!(true));

    let unpin_res = match mgr.on_ipc("clipboard", "unpin", vec![json!("k1")]) {
        Ok(v) => v,
        Err(err) => panic!("ipc unpin failed: {err}"),
    };
    assert_eq!(unpin_res["ok"], json!(true));
    assert_eq!(unpin_res["pinned"], json!(false));

    let toggle_res = match mgr.on_ipc("kylver.clipboard", "toggle_pin", vec![json!("k2")]) {
        Ok(v) => v,
        Err(err) => panic!("ipc toggle_pin failed: {err}"),
    };
    assert_eq!(toggle_res["ok"], json!(true));
    assert_eq!(toggle_res["pinned"], json!(true));

    let del_res = match mgr.on_ipc("clipboard", "delete", vec![json!("k1")]) {
        Ok(v) => v,
        Err(err) => panic!("ipc delete failed: {err}"),
    };
    assert_eq!(del_res["ok"], json!(true));

    // IPC clear (without 'all') preserves pinned k2.
    let clear_unpinned = match mgr.on_ipc("kylver.clipboard", "clear", vec![]) {
        Ok(v) => v,
        Err(err) => panic!("ipc clear failed: {err}"),
    };
    assert_eq!(clear_unpinned["include_pinned"], json!(false));
    assert_eq!(bridge.lock_state().entries.len(), 1);

    // IPC clear all wipes pinned k2 as well.
    let clear_all = match mgr.on_ipc("clipboard", "clear", vec![json!("all")]) {
        Ok(v) => v,
        Err(err) => panic!("ipc clear all failed: {err}"),
    };
    assert_eq!(clear_all["include_pinned"], json!(true));
    assert!(bridge.lock_state().entries.is_empty());

    let close_res = match mgr.on_ipc("kylver.clipboard", "close", vec![]) {
        Ok(v) => v,
        Err(err) => panic!("ipc close failed: {err}"),
    };
    assert_eq!(close_res["ok"], json!(true));
    assert!(bridge.ui_commands().iter().any(|cmd| matches!(
        cmd,
        UiCommand::CloseModal { modal_id, reason }
            if modal_id.as_deref() == Some("kylver.clipboard") && reason.as_deref() == Some("ipc")
    )));

    // Re-open, seed an entry, arm timer, and verify destroy (via set_enabled(false)) cancels timer.
    bridge.set_entries(vec![text_entry("k9", "survive", false)]);
    let _ctx3 = open_modal(&mut mgr);
    if let Err(err) = mgr.dispatch_action("kylver.clipboard", "clear", Value::Null) {
        panic!("clear arm failed: {err}");
    }
    let Some((destroy_timer_id, _)) = bridge.scheduled_timers().last().cloned() else {
        panic!("expected scheduled timer before destroy");
    };
    if let Err(err) = mgr.set_enabled("kylver.clipboard", false) {
        panic!("set_enabled(false) failed: {err}");
    }
    assert!(
        bridge.cancelled_timers().contains(&destroy_timer_id),
        "destroy must cancel any active disarm timer"
    );
}

#[test]
fn tampered_image_paths_are_rejected_and_never_emit_view_node_image() {
    let tampered = vec![
        image_entry(
            "trav1",
            "/tmp/../etc/passwd",
            "image/png",
            100,
            100,
            1024,
            false,
        ),
        image_entry("trav2", "/..", "image/png", 100, 100, 1024, false),
        image_entry("trav3", "/tmp/dir/..", "image/png", 100, 100, 1024, false),
        image_entry(
            "rel",
            "relative/shot.png",
            "image/png",
            100,
            100,
            1024,
            false,
        ),
        image_entry("icon", "image-missing", "image/png", 100, 100, 1024, false),
        image_entry(
            "http",
            "http://evil.example/a.png",
            "image/png",
            100,
            100,
            1024,
            false,
        ),
        image_entry(
            "https",
            "https://evil.example/a.png",
            "image/png",
            100,
            100,
            1024,
            false,
        ),
        image_entry(
            "file",
            "file:///tmp/a.png",
            "image/png",
            100,
            100,
            1024,
            false,
        ),
        image_entry(
            "data",
            "data:image/png;base64,iVBORw0KGgo=",
            "image/png",
            100,
            100,
            1024,
            false,
        ),
        image_entry(
            "nul",
            "/tmp/bad\0shot.png",
            "image/png",
            100,
            100,
            1024,
            false,
        ),
        image_entry(
            "ctrl",
            "/tmp/bad\nshot.png",
            "image/png",
            100,
            100,
            1024,
            false,
        ),
        image_entry(
            "bslash",
            "/tmp/bad\\shot.png",
            "image/png",
            100,
            100,
            1024,
            false,
        ),
        image_entry("blank", "   ", "image/png", 100, 100, 1024, false),
        // Valid absolute POSIX path with double-dot in filename and surrounding whitespace.
        image_entry(
            "valid",
            "  /tmp/shot..1.png  ",
            "image/png",
            800,
            600,
            2048,
            false,
        ),
    ];
    let bridge = Arc::new(ClipboardMockBridge::new(tampered));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = open_modal(&mut mgr);

    let tree = render_modal(&mut mgr, &ctx);
    assert_eq!(
        rendered_row_ids(&tree),
        vec!["valid"],
        "only the valid sanitized local image path may survive normalization"
    );

    let mut images = Vec::new();
    collect_images(&tree, &mut images);
    assert_eq!(
        images.len(),
        2,
        "expected exactly 1 list thumbnail and 1 right-pane preview for the single valid image"
    );
    for img in images {
        match img {
            ViewNode::Image { source, .. } => {
                assert_eq!(
                    source, "/tmp/shot..1.png",
                    "every emitted ViewNode::Image must use the sanitized trimmed absolute path"
                );
            }
            _ => panic!("expected ViewNode::Image"),
        }
    }

    // Live clipboard.changed event containing ONLY tampered paths must emit zero ViewNode::Image.
    let _ = mgr.deliver_event(
        "clipboard.changed",
        json!({
            "entries": [
                image_entry("ev1", "/tmp/../secret.png", "image/png", 10, 10, 64, false),
                image_entry("ev2", "https://attacker.invalid/x.png", "image/png", 10, 10, 64, false),
                image_entry("ev3", "file:///etc/hosts", "image/png", 10, 10, 64, false)
            ]
        }),
    );
    let empty_tree = render_modal(&mut mgr, &ctx);
    let mut post_images = Vec::new();
    collect_images(&empty_tree, &mut post_images);
    assert!(
        post_images.is_empty(),
        "tampered image paths must never emit ViewNode::Image, got {post_images:?}"
    );
}

#[test]
fn stale_clear_disarm_timer_does_not_disarm_rearmed_confirmation_and_wheel_disarms() {
    let bridge = Arc::new(ClipboardMockBridge::new(vec![
        text_entry("w1", "alpha", false),
        text_entry("w2", "beta", false),
    ]));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let _ctx = open_modal(&mut mgr);

    // 1. Arm clear -> capture timer_1.
    if let Err(err) = mgr.dispatch_action("kylver.clipboard", "clear", Value::Null) {
        panic!("clear arm 1 failed: {err}");
    }
    let Some((timer_1, _)) = bridge.scheduled_timers().last().cloned() else {
        panic!("expected timer_1");
    };
    assert_eq!(
        ipc_status(&mut mgr, "kylver.clipboard")["clear_confirm"],
        json!(true)
    );

    // 2. Scroll wheel disarms clear_confirm and cancels timer_1.
    if let Err(err) = mgr.dispatch_action(
        "kylver.clipboard",
        "list_wheel",
        json!({ "step_y": -1, "direction": "down" }),
    ) {
        panic!("list_wheel failed: {err}");
    }
    assert_eq!(
        ipc_status(&mut mgr, "kylver.clipboard")["clear_confirm"],
        json!(false),
        "list_wheel must disarm clear_confirm"
    );
    assert!(
        bridge.cancelled_timers().contains(&timer_1),
        "list_wheel disarm must cancel timer_1"
    );
    assert_eq!(
        ipc_status(&mut mgr, "kylver.clipboard")["selected"],
        json!(2)
    );

    // 3. Re-arm clear -> capture timer_2.
    if let Err(err) = mgr.dispatch_action("kylver.clipboard", "clear", Value::Null) {
        panic!("clear arm 2 failed: {err}");
    }
    let Some((timer_2, _)) = bridge.scheduled_timers().last().cloned() else {
        panic!("expected timer_2");
    };
    assert_ne!(timer_1, timer_2);
    assert_eq!(
        ipc_status(&mut mgr, "kylver.clipboard")["clear_confirm"],
        json!(true)
    );

    // 4. Stale timer_1 delivery must be ignored and must NOT disarm active confirmation!
    let stale_notified =
        mgr.deliver_event("clipboard.clear_disarm", json!({ "timer_id": timer_1 }));
    assert!(
        !stale_notified.iter().any(|id| id == "kylver.clipboard"),
        "stale timer_1 must be ignored"
    );
    assert_eq!(
        ipc_status(&mut mgr, "kylver.clipboard")["clear_confirm"],
        json!(true),
        "stale timer_1 must NOT disarm active clear_confirm"
    );

    // 5. Active timer_2 disarms cleanly; duplicate delivery of timer_2 is ignored.
    let active_notified = mgr.deliver_event(
        "clipboard.clear_disarm",
        json!({ "timer_id": timer_2.clone() }),
    );
    assert!(active_notified.iter().any(|id| id == "kylver.clipboard"));
    assert_eq!(
        ipc_status(&mut mgr, "kylver.clipboard")["clear_confirm"],
        json!(false)
    );
    let dup_notified = mgr.deliver_event("clipboard.clear_disarm", json!({ "timer_id": timer_2 }));
    assert!(
        !dup_notified.iter().any(|id| id == "kylver.clipboard"),
        "duplicate timer_2 delivery must be ignored"
    );
}

#[test]
fn host_error_on_delete_and_clear_preserves_local_state_and_reports_ipc_failure() {
    let bridge = Arc::new(ClipboardMockBridge::new(vec![
        text_entry("h1", "keep one", false),
        text_entry("h2", "keep two", false),
    ]));
    {
        let mut s = bridge.lock_state();
        s.fail_delete = true;
        s.fail_clear = true;
    }

    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = open_modal(&mut mgr);

    // Delete via keyboard fails on host -> local entries must remain untouched.
    assert!(mgr.on_modal_key("kylver.clipboard", json!({ "key": "Delete" })));
    assert_eq!(
        rendered_row_ids(&render_modal(&mut mgr, &ctx)),
        vec!["h1", "h2"]
    );

    // IPC delete reports { ok = false } and preserves local entries.
    let del_res = match mgr.on_ipc("kylver.clipboard", "delete", vec![json!("h1")]) {
        Ok(v) => v,
        Err(err) => panic!("ipc delete call failed: {err}"),
    };
    assert_eq!(del_res["ok"], json!(false));
    assert_eq!(ipc_status(&mut mgr, "kylver.clipboard")["count"], json!(2));

    // 2-click clear fails on host -> local entries must remain untouched.
    if let Err(err) = mgr.dispatch_action("kylver.clipboard", "clear", Value::Null) {
        panic!("clear arm failed: {err}");
    }
    if let Err(err) = mgr.dispatch_action("kylver.clipboard", "clear", Value::Null) {
        panic!("clear confirm failed: {err}");
    }
    assert_eq!(
        rendered_row_ids(&render_modal(&mut mgr, &ctx)),
        vec!["h1", "h2"]
    );

    // IPC clear reports { ok = false } and preserves local entries.
    let clear_res = match mgr.on_ipc("kylver.clipboard", "clear", vec![json!("all")]) {
        Ok(v) => v,
        Err(err) => panic!("ipc clear call failed: {err}"),
    };
    assert_eq!(clear_res["ok"], json!(false));
    assert_eq!(ipc_status(&mut mgr, "kylver.clipboard")["count"], json!(2));
}
