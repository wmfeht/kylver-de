// SPDX-License-Identifier: MIT

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use kylver_luau::{
    ExtensionCapability, ExtensionKind, ExtensionManager, ExtensionManifest, HostBridge, HostError,
    HostResult, IconSource, ModalChrome, ModalCtx, ModalKeyPolicy, ModalPlacement, ModalSpec,
    MonitorCtx, NodeProps, ServiceDomain, SettingFieldKind, TimerSpec, UiCommand, ViewNode,
};
use serde_json::{Value, json};

#[path = "ext_kylver_theme_picker_tests/deletion.rs"]
mod deletion;
#[path = "ext_kylver_theme_picker_tests/palettes.rs"]
mod palettes;
#[path = "ext_kylver_theme_picker_tests/preview.rs"]
mod preview;
#[path = "ext_kylver_theme_picker_tests/wallpapers.rs"]
mod wallpapers;

#[derive(Debug, Clone, Default)]
enum MockOutcome {
    #[default]
    Default,
    Error(String),
    FailTable,
}

#[derive(Debug, Default)]
struct ThemeMockState {
    themes: Vec<Value>,
    service_calls: Vec<(String, ServiceDomain, String, Value)>,
    ui_commands: Vec<UiCommand>,
    scheduled_timers: Vec<(String, String, TimerSpec)>,
    cancelled_timers: Vec<(String, String)>,
    next_timer_id: u64,
    preview_slug: Option<String>,
    real_preview_semantics: bool,
    apply_outcome: MockOutcome,
    remove_outcome: MockOutcome,
    preview_outcome: MockOutcome,
    list_fail: bool,
}

struct ThemeMockBridge {
    state: Mutex<ThemeMockState>,
}

impl ThemeMockBridge {
    fn new(themes: Vec<Value>) -> Self {
        Self {
            state: Mutex::new(ThemeMockState {
                themes,
                ..ThemeMockState::default()
            }),
        }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, ThemeMockState> {
        match self.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn theme_calls(&self, method: &str) -> Vec<Value> {
        self.lock_state()
            .service_calls
            .iter()
            .filter(|(ext, dom, m, _)| {
                ext == "kylver.theme-picker" && *dom == ServiceDomain::Theme && m == method
            })
            .map(|(_, _, _, params)| params.clone())
            .collect()
    }

    fn all_theme_calls(&self) -> Vec<(String, Value)> {
        self.lock_state()
            .service_calls
            .iter()
            .filter(|(ext, dom, _, _)| ext == "kylver.theme-picker" && *dom == ServiceDomain::Theme)
            .map(|(_, _, method, params)| (method.clone(), params.clone()))
            .collect()
    }

    fn set_real_preview_semantics(&self, enabled: bool) {
        self.lock_state().real_preview_semantics = enabled;
    }

    fn set_apply_outcome(&self, outcome: MockOutcome) {
        self.lock_state().apply_outcome = outcome;
    }

    fn set_remove_outcome(&self, outcome: MockOutcome) {
        self.lock_state().remove_outcome = outcome;
    }

    fn set_preview_outcome(&self, outcome: MockOutcome) {
        self.lock_state().preview_outcome = outcome;
    }

    fn set_list_fail(&self, fail: bool) {
        self.lock_state().list_fail = fail;
    }

    fn set_themes(&self, themes: Vec<Value>) {
        self.lock_state().themes = themes;
    }

    fn scheduled_timers(&self) -> Vec<(String, TimerSpec)> {
        self.lock_state()
            .scheduled_timers
            .iter()
            .filter(|(ext, _, _)| ext == "kylver.theme-picker")
            .map(|(_, id, spec)| (id.clone(), spec.clone()))
            .collect()
    }

    fn cancelled_timers(&self) -> Vec<String> {
        self.lock_state()
            .cancelled_timers
            .iter()
            .filter(|(ext, _)| ext == "kylver.theme-picker")
            .map(|(_, id)| id.clone())
            .collect()
    }

    fn ui_commands(&self) -> Vec<UiCommand> {
        self.lock_state().ui_commands.clone()
    }

    fn clear_records(&self) {
        let mut s = self.lock_state();
        s.service_calls.clear();
        s.ui_commands.clear();
        s.scheduled_timers.clear();
        s.cancelled_timers.clear();
    }
}

impl HostBridge for ThemeMockBridge {
    fn ui_command(&self, _ext_id: &str, command: UiCommand) -> HostResult<Value> {
        self.lock_state().ui_commands.push(command);
        Ok(json!({ "ok": true }))
    }

    fn timer_schedule(&self, ext_id: &str, spec: TimerSpec) -> HostResult<String> {
        let mut s = self.lock_state();
        s.next_timer_id = s.next_timer_id.wrapping_add(1);
        let id = format!("mock-timer-{}-{ext_id}", s.next_timer_id);
        s.scheduled_timers
            .push((ext_id.to_owned(), id.clone(), spec));
        Ok(id)
    }

    fn timer_cancel(&self, ext_id: &str, timer_id: &str) -> HostResult<bool> {
        let mut s = self.lock_state();
        s.cancelled_timers
            .push((ext_id.to_owned(), timer_id.to_owned()));
        Ok(true)
    }

    fn service_call(
        &self,
        ext_id: &str,
        domain: ServiceDomain,
        method: &str,
        params: Value,
    ) -> HostResult<Value> {
        let mut s = self.lock_state();
        s.service_calls
            .push((ext_id.to_owned(), domain, method.to_owned(), params.clone()));
        s.dispatch(domain, method, &params)
    }
}

impl ThemeMockState {
    fn dispatch(
        &mut self,
        domain: ServiceDomain,
        method: &str,
        params: &Value,
    ) -> HostResult<Value> {
        if domain != ServiceDomain::Theme {
            return Ok(json!({ "ok": true }));
        }

        match method {
            "list" => self.list(),
            "current" => Ok(self.current()),
            "apply" => self.apply(params),
            "preview_colors" => self.preview_colors(params),
            "remove" => self.remove(params),
            _ => Ok(json!({ "ok": true })),
        }
    }

    fn list(&self) -> HostResult<Value> {
        if self.list_fail {
            return Err(HostError::OperationFailed(
                "simulated list failure".to_owned(),
            ));
        }
        let mut listed = self.themes.clone();
        if self.real_preview_semantics
            && let Some(previewed) = self.preview_slug.as_deref()
        {
            for obj in listed.iter_mut().filter_map(Value::as_object_mut) {
                if obj.get("slug").and_then(Value::as_str) == Some(previewed) {
                    obj.insert("deletable".to_owned(), Value::Bool(false));
                }
            }
        }
        Ok(Value::Array(listed))
    }

    fn current(&self) -> Value {
        let active = self
            .themes
            .iter()
            .find(|t| t.get("is_active").and_then(Value::as_bool) == Some(true))
            .cloned()
            .unwrap_or_else(|| json!({ "slug": "tokyo-night", "name": "Tokyo Night" }));
        json!({
            "slug": active.get("slug").cloned().unwrap_or_else(|| json!("tokyo-night")),
            "name": active.get("name").cloned().unwrap_or_else(|| json!("Tokyo Night")),
            "is_light": active.get("is_light").cloned().unwrap_or(Value::Bool(false)),
            "background": active.get("preview_path").cloned().unwrap_or(Value::Null),
        })
    }

    fn apply(&mut self, params: &Value) -> HostResult<Value> {
        match &self.apply_outcome {
            MockOutcome::Error(msg) => return Err(HostError::OperationFailed(msg.clone())),
            MockOutcome::FailTable => return Ok(json!({ "ok": false, "error": "apply refused" })),
            MockOutcome::Default => {}
        }
        if let Some(slug) = params.as_str() {
            self.preview_slug = None;
            for obj in self.themes.iter_mut().filter_map(Value::as_object_mut) {
                let is_match = obj.get("slug").and_then(Value::as_str) == Some(slug);
                obj.insert("is_active".to_owned(), Value::Bool(is_match));
            }
        }
        Ok(json!({ "ok": true }))
    }

    fn preview_colors(&mut self, params: &Value) -> HostResult<Value> {
        match &self.preview_outcome {
            MockOutcome::Error(msg) => Err(HostError::OperationFailed(msg.clone())),
            MockOutcome::FailTable => Ok(json!({ "ok": false, "error": "preview refused" })),
            MockOutcome::Default => {
                self.preview_slug = params.as_str().map(str::to_owned);
                Ok(json!({ "ok": true, "previewing": !params.is_null() }))
            }
        }
    }

    fn remove(&mut self, params: &Value) -> HostResult<Value> {
        match &self.remove_outcome {
            MockOutcome::Error(msg) => return Err(HostError::OperationFailed(msg.clone())),
            MockOutcome::FailTable => return Ok(json!({ "ok": false, "error": "remove refused" })),
            MockOutcome::Default => {}
        }
        let slug = params
            .as_str()
            .or_else(|| params.get("slug").and_then(Value::as_str));
        if let Some(target_slug) = slug {
            if self.real_preview_semantics && self.preview_slug.as_deref() == Some(target_slug) {
                return Err(HostError::OperationFailed(format!(
                    "cannot delete live-previewed theme '{target_slug}'"
                )));
            }
            self.themes
                .retain(|item| item.get("slug").and_then(Value::as_str) != Some(target_slug));
        }
        Ok(json!({ "ok": true }))
    }
}

fn sample_palette(bg: &str, lighter: &str, accent: &str) -> Value {
    json!({
        "background": bg,
        "dark_background": "#161722",
        "darker_background": "#12131c",
        "lighter_background": lighter,
        "foreground": "#c0caf5",
        "accent": accent,
        "selection": "#33467c",
        "muted": "#565f89",
        "red": "#f7768e",
        "orange": "#ff9e64",
        "yellow": "#e0af68",
        "green": "#9ece6a",
        "cyan": "#7dcfff",
        "blue": "#7aa2f7",
        "magenta": "#bb9af7"
    })
}

fn tokyo_night() -> Value {
    json!({
        "slug": "tokyo-night",
        "name": "Tokyo Night",
        "dir": "",
        "is_user": false,
        "is_stock": true,
        "deletable": false,
        "is_active": true,
        "is_light": false,
        "preview_path": "/usr/share/kylver/themes/tokyo-night/bg.png",
        "preview_file_size": 450_000,
        "thumbnail_path": "/cache/thumbs/tokyo-night.jpg",
        "background_count": 1,
        "palette": sample_palette("#1a1b26", "#24283b", "#7aa2f7")
    })
}

fn default_themes() -> Vec<Value> {
    vec![
        tokyo_night(),
        json!({
            "slug": "everforest-light",
            "name": "Everforest Light",
            "dir": "",
            "is_user": false,
            "is_stock": true,
            "deletable": false,
            "is_active": false,
            "is_light": true,
            "preview_path": null,
            "preview_file_size": null,
            "thumbnail_path": null,
            "background_count": 0,
            "palette": sample_palette("#fdf6e3", "#f4f0d9", "#8da101")
        }),
        json!({
            "slug": "catppuccin-mocha",
            "name": "Catppuccin Mocha",
            "dir": "",
            "is_user": false,
            "is_stock": true,
            "deletable": false,
            "is_active": false,
            "is_light": false,
            "preview_path": "/usr/share/kylver/themes/catppuccin-mocha/wall.png",
            "preview_file_size": 320_000,
            "thumbnail_path": null,
            "background_count": 1,
            "palette": sample_palette("#1e1e2e", "#313244", "#cba6f7")
        }),
        json!({
            "slug": "cafe-nord",
            "name": "Café Nord",
            "dir": "/home/tester/.config/kylver/themes/cafe-nord",
            "is_user": true,
            "is_stock": false,
            "deletable": true,
            "is_active": false,
            "is_light": false,
            "preview_path": null,
            "preview_file_size": null,
            "thumbnail_path": null,
            "background_count": 0,
            "palette": sample_palette("#2e3440", "#3b4252", "#88c0d0")
        }),
        json!({
            "slug": "custom-sunset",
            "name": "Custom Sunset",
            "dir": "/home/tester/.config/kylver/themes/custom-sunset",
            "is_user": true,
            "is_stock": false,
            "deletable": true,
            "is_active": false,
            "is_light": false,
            "preview_path": "/home/tester/.config/kylver/themes/custom-sunset/large.png",
            "preview_file_size": 4_500_000,
            "thumbnail_path": null,
            "background_count": 1,
            "palette": sample_palette("#211a26", "#33263b", "#ff9e64")
        }),
    ]
}

fn bundled_extensions_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions")
}

fn load_manager(bridge: Arc<ThemeMockBridge>) -> ExtensionManager {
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

fn open_theme_picker(mgr: &mut ExtensionManager, ctx: &ModalCtx) {
    match mgr.on_modal_open("kylver.theme-picker", json!({}), ctx) {
        Some(outcome) => assert!(!outcome.cancel, "theme picker open must not cancel"),
        None => panic!("failed to open theme picker: on_modal_open returned None"),
    }
}

fn render_theme_modal(mgr: &mut ExtensionManager, ctx: &ModalCtx) -> ViewNode {
    match mgr.render_modal("kylver.theme-picker", ctx) {
        Some(node) => node,
        None => panic!("kylver.theme-picker must render a modal ViewNode"),
    }
}

fn ipc_status(mgr: &mut ExtensionManager, target: &str) -> Value {
    match mgr.on_ipc(target, "status", Vec::new()) {
        Ok(val) => val,
        Err(err) => panic!("IPC status on '{target}' failed: {err}"),
    }
}

#[track_caller]
fn press(mgr: &mut ExtensionManager, key: &str) {
    assert!(
        mgr.on_modal_key("kylver.theme-picker", json!({ "key": key })),
        "unhandled key: {key}"
    );
}

#[track_caller]
fn assert_selected(mgr: &mut ExtensionManager, slug: &str) {
    assert_eq!(
        ipc_status(mgr, "theme-picker")["selected_slug"],
        json!(slug)
    );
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

fn collect_texts<'a>(node: &'a ViewNode, out: &mut Vec<&'a str>) {
    match node {
        ViewNode::Text { text, .. } => out.push(text.as_str()),
        ViewNode::Button { label, .. } => out.push(label.as_str()),
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. }
        | ViewNode::Box { children, .. } => {
            for child in children {
                collect_texts(child, out);
            }
        }
        _ => {}
    }
}

#[test]
fn manifest_schema_capabilities_modal_commands_and_settings_are_exact() {
    let bridge = Arc::new(ThemeMockBridge::new(default_themes()));
    let mgr = load_manager(bridge);

    let Some(manifest) = mgr.extension_manifest("kylver.theme-picker") else {
        panic!("kylver.theme-picker manifest must be discovered");
    };
    assert_eq!(manifest.id, "kylver.theme-picker");
    assert_eq!(manifest.name, "Theme Picker");
    assert_eq!(manifest.entry, "init.luau");
    assert_picker_capabilities(manifest);

    let Some(modal) = &manifest.modal else {
        panic!("kylver.theme-picker must define [modal]");
    };
    assert_carousel_layout(modal);
    assert_eq!(modal.keys, ModalKeyPolicy::Exclusive);
    assert_backdrop_and_dismissal(modal);
    assert_eq!(modal.chrome, ModalChrome::Frameless);
    assert!(modal.preload_on_start);
    assert_eq!(
        modal.commands,
        vec![
            "picker.theme".to_owned(),
            "theme-picker".to_owned(),
            "themes".to_owned(),
        ]
    );
    for cmd in ["picker.theme", "theme-picker", "themes"] {
        assert_eq!(
            mgr.resolve_modal_id(cmd).as_deref(),
            Some("kylver.theme-picker"),
            "modal command '{cmd}' must resolve to kylver.theme-picker"
        );
    }
    assert_picker_settings(manifest);
}

fn assert_picker_capabilities(manifest: &ExtensionManifest) {
    assert!(manifest.has_kind(ExtensionKind::Bar));
    assert!(manifest.has_kind(ExtensionKind::Modal));

    for capability in [
        ExtensionCapability::Theme,
        ExtensionCapability::Ui,
        ExtensionCapability::Ipc,
        ExtensionCapability::Timer,
    ] {
        assert!(
            manifest.capabilities.contains(&capability),
            "missing {capability:?}"
        );
    }
    assert!(
        !manifest
            .capabilities
            .contains(&ExtensionCapability::Process),
        "kylver.theme-picker must never declare process capability"
    );
    assert_eq!(manifest.capabilities.len(), 4);
}

fn assert_carousel_layout(modal: &ModalSpec) {
    assert_eq!(modal.placement, ModalPlacement::Center);
    assert!((modal.max_width_fraction - 0.94).abs() < 0.001);
    assert!((modal.max_height_fraction - 0.85).abs() < 0.001);
}

fn assert_backdrop_and_dismissal(modal: &ModalSpec) {
    assert!(modal.backdrop_dim);
    assert!(modal.dismiss_on_outside_click);
    assert!(!modal.dismiss_on_escape);
}

fn assert_picker_settings(manifest: &ExtensionManifest) {
    assert_eq!(
        manifest.defaults.get("diffuse_backdrop"),
        Some(&json!(true))
    );
    assert_eq!(
        manifest.defaults.get("live_preview_on_navigate"),
        Some(&json!(true))
    );
    for key in ["diffuse_backdrop", "live_preview_on_navigate"] {
        assert!(
            manifest
                .settings_schema
                .iter()
                .any(|field| { field.key == key && matches!(field.kind, SettingFieldKind::Bool) }),
            "missing boolean setting: {key}"
        );
    }
}

#[test]
fn carousel_navigation_depth_cascade_dot_rail_wheel_and_drag() {
    let bridge = Arc::new(ThemeMockBridge::new(default_themes()));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx();

    open_theme_picker(&mut mgr, &ctx);
    let tree = render_theme_modal(&mut mgr, &ctx);

    // Diffuse backdrop halo, always-visible search field, stage clip_fade, and matched dot rail
    assert!(find_node_by_key(&tree, "theme-carousel-diffuse-backdrop").is_some());
    assert!(find_node_by_key(&tree, "theme-filter-pill").is_some());
    assert!(find_node_by_key(&tree, "theme-filter-placeholder").is_some());
    assert!(find_node_by_key(&tree, "theme-filter-clear").is_none());
    assert!(find_node_by_key(&tree, "theme-nav-prev").is_some());
    assert!(find_node_by_key(&tree, "theme-nav-next").is_some());

    let mut initial_texts = Vec::new();
    collect_texts(&tree, &mut initial_texts);
    for expected in [
        "Type to search themes",
        "1 of 5",
        "Browse",
        "Apply",
        "Cancel",
    ] {
        assert!(
            initial_texts.contains(&expected),
            "missing discoverable text {expected:?}: {initial_texts:?}"
        );
    }

    match find_node_by_key(&tree, "theme-carousel-stage") {
        Some(ViewNode::Stack { props, .. }) => {
            assert_stage_clipping(props);
            assert!(props.events.on_wheel.is_some());
            assert!(props.events.on_drag.is_some());
        }
        other => panic!("expected theme-carousel-stage Stack, got {other:?}"),
    }

    match find_node_by_key(&tree, "theme-dot-active") {
        Some(ViewNode::Box { props, .. }) => {
            assert_eq!(
                props.style.matched_id.as_deref(),
                Some("theme-carousel-dot")
            );
            assert!(props.style.matched_in_place);
        }
        other => panic!("expected theme-dot-active Box, got {other:?}"),
    }

    assert_depth_cascade(&tree);
    for (key, slug) in [
        ("ArrowRight", "everforest-light"),
        ("l", "catppuccin-mocha"),
        ("h", "everforest-light"),
        ("Left", "tokyo-night"),
        ("End", "custom-sunset"),
        ("Home", "tokyo-night"),
    ] {
        press(&mut mgr, key);
        assert_selected(&mut mgr, slug);
    }
    navigate_by_wheel_and_drag(&mut mgr);
}

fn assert_stage_clipping(props: &NodeProps) {
    assert!(props.style.clip);
    assert!(props.style.clip_fade.is_some());
}

fn assert_depth_cascade(tree: &ViewNode) {
    let expected_depth: [(&str, f32, f32, i32); 4] = [
        ("theme-card:tokyo-night", 1.0, 0.0, 100),
        ("theme-card:everforest-light", 0.84, 10.0, 90),
        ("theme-card:catppuccin-mocha", 0.72, 20.0, 80),
        ("theme-card:cafe-nord", 0.62, 28.0, 70),
    ];
    for (card_key, expected_scale, expected_ty, expected_z) in expected_depth {
        match find_node_by_key(tree, card_key) {
            Some(ViewNode::Stack { props, .. }) => {
                assert_eq!(props.style.scale, Some(expected_scale));
                assert_eq!(props.style.translate_y, Some(expected_ty));
                assert_eq!(props.style.z_index, Some(expected_z));
            }
            other => panic!("expected Stack for '{card_key}', got {other:?}"),
        }
    }
}

fn navigate_by_wheel_and_drag(mgr: &mut ExtensionManager) {
    if let Err(err) = mgr.dispatch_action(
        "kylver.theme-picker",
        "carousel_wheel",
        json!({ "step_x": 1 }),
    ) {
        panic!("wheel forward failed: {err}");
    }
    assert_selected(mgr, "everforest-light");

    // Drag gesture moves selection left (positive offset -> next card) and up finalizes
    if let Err(err) = mgr.dispatch_action(
        "kylver.theme-picker",
        "carousel_drag",
        json!({ "phase": "down" }),
    ) {
        panic!("drag down failed: {err}");
    }
    if let Err(err) = mgr.dispatch_action(
        "kylver.theme-picker",
        "carousel_drag",
        json!({ "phase": "move", "dx": -180 }),
    ) {
        panic!("drag move failed: {err}");
    }
    if let Err(err) = mgr.dispatch_action(
        "kylver.theme-picker",
        "carousel_drag",
        json!({ "phase": "up", "cancelled": false }),
    ) {
        panic!("drag up failed: {err}");
    }
    assert_selected(mgr, "catppuccin-mocha");
}

#[test]
fn type_to_filter_utf8_backspace_and_floating_pill_visibility() {
    let bridge = Arc::new(ThemeMockBridge::new(default_themes()));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx();

    open_theme_picker(&mut mgr, &ctx);

    // Type "café" (contains 2-byte UTF-8 'é')
    type_filter(&mut mgr, &["c", "a", "f", "é"]);

    let st = ipc_status(&mut mgr, "kylver.theme-picker");
    assert_eq!(st["filter"], json!("café"));
    assert_eq!(st["filtered"], json!(1));
    assert_eq!(st["selected_slug"], json!("cafe-nord"));

    let filtered_tree = render_theme_modal(&mut mgr, &ctx);
    assert_search_field_state(&filtered_tree, true, "1 of 1");

    // UTF-8-safe Backspace must pop the entire multi-byte 'é' cleanly leaving valid "caf"
    press(&mut mgr, "Backspace");
    let st_after_bs = ipc_status(&mut mgr, "kylver.theme-picker");
    assert_eq!(st_after_bs["filter"], json!("caf"));
    assert_eq!(st_after_bs["filtered"], json!(1));

    // While filter is active, typing 'h' or 'l' appends to filter instead of hijacking Vim nav
    type_filter(&mut mgr, &["l"]);
    assert_eq!(
        ipc_status(&mut mgr, "kylver.theme-picker")["filter"],
        json!("cafl")
    );
    assert_eq!(
        ipc_status(&mut mgr, "kylver.theme-picker")["filtered"],
        json!(0)
    );
    let empty_tree = render_theme_modal(&mut mgr, &ctx);
    let mut empty_texts = Vec::new();
    collect_texts(&empty_tree, &mut empty_texts);
    assert!(empty_texts.contains(&"No matching themes"));

    // First Escape clears the filter without closing the modal and syncs live preview
    // because clearing the 0-match filter restores focus to active theme `tokyo-night`
    bridge.clear_records();
    press(&mut mgr, "Escape");
    assert_eq!(
        ipc_status(&mut mgr, "kylver.theme-picker")["filter"],
        json!("")
    );
    assert_eq!(
        ipc_status(&mut mgr, "kylver.theme-picker")["filtered"],
        json!(5)
    );
    assert_eq!(
        ipc_status(&mut mgr, "kylver.theme-picker")["selected_slug"],
        json!("tokyo-night")
    );
    assert_filter_clear_effects(&bridge);

    let cleared_tree = render_theme_modal(&mut mgr, &ctx);
    assert_search_field_state(&cleared_tree, false, "1 of 5");
}

fn assert_search_field_state(tree: &ViewNode, has_query: bool, expected_count: &str) {
    assert!(find_node_by_key(tree, "theme-filter-pill").is_some());
    assert_eq!(
        find_node_by_key(tree, "theme-filter-placeholder").is_none(),
        has_query
    );
    assert_eq!(
        find_node_by_key(tree, "theme-filter-clear").is_some(),
        has_query
    );
    let mut texts = Vec::new();
    collect_texts(tree, &mut texts);
    assert!(texts.contains(&expected_count));
    let expected_esc = if has_query { "Clear search" } else { "Cancel" };
    let forbidden_esc = if has_query { "Cancel" } else { "Clear search" };
    assert!(texts.contains(&expected_esc));
    assert!(!texts.contains(&forbidden_esc));
}

fn assert_nav_enabled(tree: &ViewNode, prev_enabled: bool, next_enabled: bool) {
    assert!(matches!(
        find_node_by_key(tree, "theme-nav-prev"),
        Some(ViewNode::Box { props, .. }) if props.events.on_press.is_some() == prev_enabled
    ));
    assert!(matches!(
        find_node_by_key(tree, "theme-nav-next"),
        Some(ViewNode::Box { props, .. }) if props.events.on_press.is_some() == next_enabled
    ));
}

fn assert_zero_match_and_escape_flow(
    mgr: &mut ExtensionManager,
    bridge: &ThemeMockBridge,
    ctx: &ModalCtx,
) {
    type_filter(mgr, &["z", "z", "z"]);
    let zero_tree = render_theme_modal(mgr, ctx);
    assert!(find_node_by_key(&zero_tree, "theme-empty-clear").is_some());
    assert_nav_enabled(&zero_tree, false, false);
    let mut zero_texts = Vec::new();
    collect_texts(&zero_tree, &mut zero_texts);
    assert!(zero_texts.contains(&"0 of 0"));
    assert!(zero_texts.contains(&"No matching themes"));
    assert!(zero_texts.contains(&"Clear search"));
    press(mgr, "Enter");
    assert!(bridge.ui_commands().is_empty());
    assert!(bridge.theme_calls("apply").is_empty());

    bridge.clear_records();
    press(mgr, "Escape");
    assert_eq!(ipc_status(mgr, "theme-picker")["filter"], json!(""));
    assert_eq!(ipc_status(mgr, "theme-picker")["filtered"], json!(5));
    assert!(bridge.ui_commands().is_empty());

    press(mgr, "Escape");
    assert_closed(bridge, "escape");
}

#[test]
fn nav_buttons_clear_actions_and_confirm_isolation_stay_distinct() {
    let bridge = Arc::new(ThemeMockBridge::new(default_themes()));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx();

    open_theme_picker(&mut mgr, &ctx);
    bridge.clear_records();
    assert_nav_enabled(&render_theme_modal(&mut mgr, &ctx), false, true);

    for _ in 0..3 {
        mgr.dispatch_action("kylver.theme-picker", "next_card", Value::Null)
            .expect("next_card");
    }
    assert_selected(&mut mgr, "cafe-nord");

    type_filter(&mut mgr, &["c", "a", "f"]);
    assert_eq!(ipc_status(&mut mgr, "theme-picker")["filter"], json!("caf"));
    press(&mut mgr, "Delete");
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["confirm_delete_slug"],
        json!("cafe-nord")
    );
    for ignored in ["clear_filter", "prev_card"] {
        mgr.dispatch_action("kylver.theme-picker", ignored, Value::Null)
            .expect("ignored action");
    }
    assert_eq!(ipc_status(&mut mgr, "theme-picker")["filter"], json!("caf"));
    assert_selected(&mut mgr, "cafe-nord");

    press(&mut mgr, "Escape");
    assert!(ipc_status(&mut mgr, "theme-picker")["confirm_delete_slug"].is_null());
    assert_eq!(ipc_status(&mut mgr, "theme-picker")["filter"], json!("caf"));
    assert!(bridge.ui_commands().is_empty());

    mgr.dispatch_action("kylver.theme-picker", "clear_filter", Value::Null)
        .expect("clear_filter after confirm closed");
    assert_eq!(ipc_status(&mut mgr, "theme-picker")["filter"], json!(""));
    assert_selected(&mut mgr, "cafe-nord");
    assert!(bridge.ui_commands().is_empty());

    mgr.dispatch_action("kylver.theme-picker", "prev_card", Value::Null)
        .expect("prev_card");
    assert_selected(&mut mgr, "catppuccin-mocha");

    assert_zero_match_and_escape_flow(&mut mgr, &bridge, &ctx);
}

fn type_filter(mgr: &mut ExtensionManager, chars: &[&str]) {
    for ch in chars {
        assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": ch, "text": ch })));
    }
}

fn assert_filter_clear_effects(bridge: &ThemeMockBridge) {
    assert_eq!(
        bridge.theme_calls("preview_colors"),
        vec![json!("tokyo-night")],
        "clearing a filter that changes the focused entry must sync live preview"
    );
    assert!(
        bridge.ui_commands().is_empty(),
        "first Escape while filtering must clear filter without closing modal"
    );
}

fn assert_closed(bridge: &ThemeMockBridge, expected: &str) {
    assert!(
        bridge.ui_commands().iter().any(|cmd| {
            matches!(
                cmd,
                UiCommand::CloseModal { modal_id, reason }
                    if modal_id.as_deref() == Some("kylver.theme-picker")
                        && reason.as_deref() == Some(expected)
            )
        }),
        "expected close reason: {expected}"
    );
}
