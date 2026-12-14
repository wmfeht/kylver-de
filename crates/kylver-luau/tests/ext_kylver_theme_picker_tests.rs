//! Headless integration tests for the bundled `kylver.theme-picker` `--!strict` Luau
//! frameless 3D depth-cascade Theme Picker extension.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use kylver_luau::{
    ExtensionCapability, ExtensionKind, ExtensionManager, HostBridge, HostError, HostResult,
    IconSource, ModalChrome, ModalCtx, ModalKeyPolicy, ModalPlacement, MonitorCtx, ServiceDomain,
    SettingFieldKind, TimerSpec, UiCommand, ViewNode,
};
use serde_json::{Value, json};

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

        if domain != ServiceDomain::Theme {
            return Ok(json!({ "ok": true }));
        }

        match method {
            "list" => {
                if s.list_fail {
                    return Err(HostError::OperationFailed(
                        "simulated list failure".to_owned(),
                    ));
                }
                let mut listed = s.themes.clone();
                if s.real_preview_semantics
                    && let Some(previewed) = s.preview_slug.as_deref()
                {
                    for item in &mut listed {
                        if let Some(obj) = item.as_object_mut()
                            && obj.get("slug").and_then(Value::as_str) == Some(previewed)
                        {
                            obj.insert("deletable".to_owned(), Value::Bool(false));
                        }
                    }
                }
                Ok(Value::Array(listed))
            }
            "current" => {
                let active = s
                    .themes
                    .iter()
                    .find(|t| t.get("is_active").and_then(Value::as_bool) == Some(true))
                    .cloned()
                    .unwrap_or_else(|| json!({ "slug": "tokyo-night", "name": "Tokyo Night" }));
                Ok(json!({
                    "slug": active.get("slug").cloned().unwrap_or_else(|| json!("tokyo-night")),
                    "name": active.get("name").cloned().unwrap_or_else(|| json!("Tokyo Night")),
                    "is_light": active.get("is_light").cloned().unwrap_or(Value::Bool(false)),
                    "background": active.get("preview_path").cloned().unwrap_or(Value::Null),
                }))
            }
            "apply" => match &s.apply_outcome {
                MockOutcome::Error(msg) => Err(HostError::OperationFailed(msg.clone())),
                MockOutcome::FailTable => Ok(json!({ "ok": false, "error": "apply refused" })),
                MockOutcome::Default => {
                    if let Some(slug) = params.as_str() {
                        s.preview_slug = None;
                        for item in &mut s.themes {
                            if let Some(obj) = item.as_object_mut() {
                                let is_match =
                                    obj.get("slug").and_then(Value::as_str) == Some(slug);
                                obj.insert("is_active".to_owned(), Value::Bool(is_match));
                            }
                        }
                    }
                    Ok(json!({ "ok": true }))
                }
            },
            "preview_colors" => match &s.preview_outcome {
                MockOutcome::Error(msg) => Err(HostError::OperationFailed(msg.clone())),
                MockOutcome::FailTable => Ok(json!({ "ok": false, "error": "preview refused" })),
                MockOutcome::Default => {
                    s.preview_slug = params.as_str().map(str::to_owned);
                    Ok(json!({
                        "ok": true,
                        "previewing": !params.is_null(),
                    }))
                }
            },
            "remove" => match &s.remove_outcome {
                MockOutcome::Error(msg) => Err(HostError::OperationFailed(msg.clone())),
                MockOutcome::FailTable => Ok(json!({ "ok": false, "error": "remove refused" })),
                MockOutcome::Default => {
                    let slug = params
                        .as_str()
                        .or_else(|| params.get("slug").and_then(Value::as_str))
                        .map(str::to_owned);
                    if let Some(target_slug) = slug {
                        if s.real_preview_semantics
                            && s.preview_slug.as_deref() == Some(target_slug.as_str())
                        {
                            return Err(HostError::OperationFailed(format!(
                                "cannot delete live-previewed theme '{target_slug}'"
                            )));
                        }
                        s.themes.retain(|item| {
                            item.get("slug").and_then(Value::as_str) != Some(target_slug.as_str())
                        });
                    }
                    Ok(json!({ "ok": true }))
                }
            },
            "prefetch_thumbnails" => Ok(json!({ "ok": true })),
            _ => Ok(json!({ "ok": true })),
        }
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

fn default_themes() -> Vec<Value> {
    vec![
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
        }),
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

fn collect_image_sources<'a>(node: &'a ViewNode, out: &mut Vec<&'a str>) {
    match node {
        ViewNode::Image { source, .. } => out.push(source.as_str()),
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. }
        | ViewNode::Box { children, .. } => {
            for child in children {
                collect_image_sources(child, out);
            }
        }
        _ => {}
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
    assert!(manifest.has_kind(ExtensionKind::Bar));
    assert!(manifest.has_kind(ExtensionKind::Modal));

    // Exact minimal capability set: theme, ui, ipc, timer — strictly zero process capability!
    assert!(manifest.capabilities.contains(&ExtensionCapability::Theme));
    assert!(manifest.capabilities.contains(&ExtensionCapability::Ui));
    assert!(manifest.capabilities.contains(&ExtensionCapability::Ipc));
    assert!(manifest.capabilities.contains(&ExtensionCapability::Timer));
    assert!(
        !manifest
            .capabilities
            .contains(&ExtensionCapability::Process),
        "kylver.theme-picker must never declare process capability"
    );
    assert_eq!(manifest.capabilities.len(), 4);

    let Some(modal) = &manifest.modal else {
        panic!("kylver.theme-picker must define [modal]");
    };
    assert_eq!(modal.placement, ModalPlacement::Center);
    assert!((modal.max_width_fraction - 0.94).abs() < 0.001);
    assert!((modal.max_height_fraction - 0.85).abs() < 0.001);
    assert_eq!(modal.keys, ModalKeyPolicy::Exclusive);
    assert!(modal.backdrop_dim);
    assert!(modal.dismiss_on_outside_click);
    assert!(!modal.dismiss_on_escape);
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

    assert_eq!(
        manifest.defaults.get("diffuse_backdrop"),
        Some(&json!(true))
    );
    assert_eq!(
        manifest.defaults.get("live_preview_on_navigate"),
        Some(&json!(true))
    );
    assert!(manifest.settings_schema.iter().any(|field| {
        field.key == "diffuse_backdrop" && matches!(field.kind, SettingFieldKind::Bool)
    }));
    assert!(manifest.settings_schema.iter().any(|field| {
        field.key == "live_preview_on_navigate" && matches!(field.kind, SettingFieldKind::Bool)
    }));
}

#[test]
fn carousel_navigation_depth_cascade_dot_rail_wheel_and_drag() {
    let bridge = Arc::new(ThemeMockBridge::new(default_themes()));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx();

    open_theme_picker(&mut mgr, &ctx);
    let tree = render_theme_modal(&mut mgr, &ctx);

    // Diffuse backdrop halo, stage clip_fade, and matched dot rail
    assert!(find_node_by_key(&tree, "theme-carousel-diffuse-backdrop").is_some());
    assert!(find_node_by_key(&tree, "theme-filter-pill").is_none());

    match find_node_by_key(&tree, "theme-carousel-stage") {
        Some(ViewNode::Stack { props, .. }) => {
            assert!(props.style.clip);
            assert!(props.style.clip_fade.is_some());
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

    // Verify 3D depth-cascade math across deltas 0, 1, 2, 3
    let expected_depth: [(&str, f32, f32, i32); 4] = [
        ("theme-card:tokyo-night", 1.0, 0.0, 100),
        ("theme-card:everforest-light", 0.84, 10.0, 90),
        ("theme-card:catppuccin-mocha", 0.72, 20.0, 80),
        ("theme-card:cafe-nord", 0.62, 28.0, 70),
    ];
    for (card_key, expected_scale, expected_ty, expected_z) in expected_depth {
        match find_node_by_key(&tree, card_key) {
            Some(ViewNode::Stack { props, .. }) => {
                assert_eq!(props.style.scale, Some(expected_scale));
                assert_eq!(props.style.translate_y, Some(expected_ty));
                assert_eq!(props.style.z_index, Some(expected_z));
            }
            other => panic!("expected Stack for '{card_key}', got {other:?}"),
        }
    }

    // Keyboard stepping: ArrowRight, l, Left, h, End, Home
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "ArrowRight" })));
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["selected_slug"],
        json!("everforest-light")
    );

    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "l" })));
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["selected_slug"],
        json!("catppuccin-mocha")
    );

    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "h" })));
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["selected_slug"],
        json!("everforest-light")
    );

    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "Left" })));
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["selected_slug"],
        json!("tokyo-night")
    );

    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "End" })));
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["selected_slug"],
        json!("custom-sunset")
    );

    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "Home" })));
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["selected_slug"],
        json!("tokyo-night")
    );

    // Wheel gesture steps forward & back
    if let Err(err) = mgr.dispatch_action(
        "kylver.theme-picker",
        "carousel_wheel",
        json!({ "step_x": 1 }),
    ) {
        panic!("wheel forward failed: {err}");
    }
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["selected_slug"],
        json!("everforest-light")
    );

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
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["selected_slug"],
        json!("catppuccin-mocha")
    );
}

#[test]
fn type_to_filter_utf8_backspace_and_floating_pill_visibility() {
    let bridge = Arc::new(ThemeMockBridge::new(default_themes()));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx();

    open_theme_picker(&mut mgr, &ctx);

    // Type "café" (contains 2-byte UTF-8 'é')
    for ch in ["c", "a", "f", "é"] {
        assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": ch, "text": ch })));
    }

    let st = ipc_status(&mut mgr, "kylver.theme-picker");
    assert_eq!(st["filter"], json!("café"));
    assert_eq!(st["filtered"], json!(1));
    assert_eq!(st["selected_slug"], json!("cafe-nord"));

    let filtered_tree = render_theme_modal(&mut mgr, &ctx);
    assert!(
        find_node_by_key(&filtered_tree, "theme-filter-pill").is_some(),
        "floating filter pill must appear when filter is non-empty"
    );

    // UTF-8-safe Backspace must pop the entire multi-byte 'é' cleanly leaving valid "caf"
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "Backspace" })));
    let st_after_bs = ipc_status(&mut mgr, "kylver.theme-picker");
    assert_eq!(st_after_bs["filter"], json!("caf"));
    assert_eq!(st_after_bs["filtered"], json!(1));

    // While filter is active, typing 'h' or 'l' appends to filter instead of hijacking Vim nav
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "l", "text": "l" })));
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
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "Escape" })));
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
    assert_eq!(
        bridge.theme_calls("preview_colors"),
        vec![json!("tokyo-night")],
        "clearing a filter that changes the focused entry must sync live preview"
    );
    assert!(
        bridge.ui_commands().is_empty(),
        "first Escape while filtering must clear filter without closing modal"
    );

    let cleared_tree = render_theme_modal(&mut mgr, &ctx);
    assert!(
        find_node_by_key(&cleared_tree, "theme-filter-pill").is_none(),
        "floating filter pill must hide again once filter is cleared"
    );
}

#[test]
fn card_wallpaper_preview_palette_poster_badges_swatches_and_path_traversal_rejection() {
    let themes = vec![
        json!({
            "slug": "solar-light",
            "name": "Solar Light",
            "dir": "/home/tester/.config/kylver/themes/solar-light",
            "is_user": true,
            "is_stock": false,
            "deletable": true,
            "is_active": false,
            "is_light": true,
            "preview_path": null,
            "preview_file_size": null,
            "thumbnail_path": null,
            "background_count": 0,
            "palette": sample_palette("#fdf6e3", "#eee8d5", "#268bd2")
        }),
        json!({
            "slug": "valid-dotdot-name",
            "name": "Valid DotDot Name",
            "dir": "/home/tester/.config/kylver/themes/valid-dotdot-name",
            "is_user": true,
            "is_stock": false,
            "deletable": true,
            "is_active": false,
            "is_light": false,
            "preview_path": "/home/user/.cache/kylver/thumbs/foo..bar.png",
            "preview_file_size": 250_000,
            "thumbnail_path": "/home/user/.cache/kylver/thumbs/foo..bar.png",
            "background_count": 1,
            "palette": sample_palette("#1a1b26", "#24283b", "#7aa2f7")
        }),
        json!({
            "slug": "evil-traversal",
            "name": "Evil Traversal",
            "dir": "",
            "is_user": true,
            "is_stock": false,
            "deletable": true,
            "is_active": false,
            "is_light": false,
            "preview_path": "/home/tester/../../etc/passwd",
            "preview_file_size": 1000,
            "thumbnail_path": "../secret.png",
            "background_count": 1,
            "palette": sample_palette("#111111", "#222222", "#ff0000")
        }),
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
        }),
        json!({
            "slug": "evil-remote",
            "name": "Evil Remote",
            "dir": "",
            "is_user": true,
            "is_stock": false,
            "deletable": true,
            "is_active": false,
            "is_light": false,
            "preview_path": "https://evil.example/payload.png",
            "preview_file_size": 1000,
            "thumbnail_path": "file:///etc/shadow",
            "background_count": 1,
            "palette": sample_palette("#111111", "#222222", "#00ff00")
        }),
        json!({
            "slug": "evil-control",
            "name": "Evil Control",
            "dir": "",
            "is_user": true,
            "is_stock": false,
            "deletable": true,
            "is_active": false,
            "is_light": false,
            "preview_path": "/tmp/bad\npath.png",
            "preview_file_size": 1000,
            "thumbnail_path": "//remote-host/share/img.png",
            "background_count": 1,
            "palette": sample_palette("#111111", "#222222", "#0000ff")
        }),
        json!({
            "slug": "evil-backslash",
            "name": "Evil Backslash",
            "dir": "",
            "is_user": true,
            "is_stock": false,
            "deletable": true,
            "is_active": false,
            "is_light": false,
            "preview_path": "/tmp/bad\\path.png",
            "preview_file_size": 1000,
            "thumbnail_path": "/tmp/bad\\path.png",
            "background_count": 1,
            "palette": sample_palette("#111111", "#222222", "#ff00ff")
        }),
    ];

    let bridge = Arc::new(ThemeMockBridge::new(themes));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx();

    open_theme_picker(&mut mgr, &ctx);
    let tree = render_theme_modal(&mut mgr, &ctx);

    // 1. Wallpaper preview card uses sanitized thumbnail_path, active badge, and 7 swatches
    match find_node_by_key(&tree, "theme-img:tokyo-night") {
        Some(ViewNode::Image { source, .. }) => {
            assert_eq!(source, "/cache/thumbs/tokyo-night.jpg");
        }
        other => panic!("expected sanitized Image for tokyo-night, got {other:?}"),
    }
    assert!(find_node_by_key(&tree, "theme-active-badge:tokyo-night").is_some());
    for idx in 1..=7 {
        let swatch_key = format!("theme-swatch:tokyo-night:{idx}");
        assert!(
            find_node_by_key(&tree, &swatch_key).is_some(),
            "missing swatch '{swatch_key}'"
        );
    }

    // 1b. Valid filename containing `..` inside a path segment MUST be accepted
    match find_node_by_key(&tree, "theme-img:valid-dotdot-name") {
        Some(ViewNode::Image { source, .. }) => {
            assert_eq!(source, "/home/user/.cache/kylver/thumbs/foo..bar.png");
        }
        other => panic!("expected sanitized Image for valid-dotdot-name, got {other:?}"),
    }

    // 2. Theme without wallpaper renders procedural mini-desktop palette poster + Light & Custom tags
    assert!(find_node_by_key(&tree, "theme-img:solar-light").is_none());
    assert!(find_node_by_key(&tree, "theme-poster:solar-light").is_some());
    assert!(find_node_by_key(&tree, "theme-poster-bar-chrome:solar-light").is_some());
    assert!(find_node_by_key(&tree, "theme-poster-window:solar-light").is_some());
    assert!(find_node_by_key(&tree, "theme-poster-monogram:solar-light").is_some());
    assert!(find_node_by_key(&tree, "theme-poster-bars:solar-light").is_some());
    assert!(find_node_by_key(&tree, "theme-tag-light:solar-light").is_some());
    assert!(find_node_by_key(&tree, "theme-tag-custom:solar-light").is_some());

    // 3. Malicious paths (traversal, remote scheme, file://, control bytes, UNC //, backslashes)
    //    NEVER reach ui.image
    for evil_slug in [
        "evil-traversal",
        "evil-remote",
        "evil-control",
        "evil-backslash",
    ] {
        let img_key = format!("theme-img:{evil_slug}");
        let poster_key = format!("theme-poster:{evil_slug}");
        assert!(
            find_node_by_key(&tree, &img_key).is_none(),
            "malicious path for '{evil_slug}' must never produce ui.image"
        );
        assert!(
            find_node_by_key(&tree, &poster_key).is_some(),
            "rejected path for '{evil_slug}' must fall back to mini-desktop palette poster"
        );
    }

    let mut all_images = Vec::new();
    collect_image_sources(&tree, &mut all_images);
    assert_eq!(
        all_images,
        vec![
            "/home/user/.cache/kylver/thumbs/foo..bar.png",
            "/cache/thumbs/tokyo-night.jpg",
        ]
    );

    // Verify prefetch_thumbnails also received ONLY safe local paths (accepting foo..bar.png,
    // rejecting traversal, remote schemes, control bytes, and backslashes)
    let prefetch_calls = bridge.theme_calls("prefetch_thumbnails");
    assert!(!prefetch_calls.is_empty());
    let serialized_prefetch = serde_json::to_string(&prefetch_calls).unwrap_or_default();
    assert!(serialized_prefetch.contains("/usr/share/kylver/themes/tokyo-night/bg.png"));
    assert!(serialized_prefetch.contains("/home/user/.cache/kylver/thumbs/foo..bar.png"));
    assert!(!serialized_prefetch.contains("etc/passwd"));
    assert!(!serialized_prefetch.contains("evil.example"));
    assert!(!serialized_prefetch.contains("bad\\npath"));
    assert!(!serialized_prefetch.contains("bad\\\\path"));
}

#[test]
fn live_preview_on_navigate_space_toggle_and_revert_on_escape_and_outside_click() {
    let bridge = Arc::new(ThemeMockBridge::new(default_themes()));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx();

    // 1. live_preview_on_navigate = true (default): stepping triggers preview_colors(slug)
    open_theme_picker(&mut mgr, &ctx);
    bridge.clear_records();

    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "ArrowRight" })));
    assert_eq!(
        bridge.theme_calls("preview_colors"),
        vec![json!("everforest-light")]
    );
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["preview_active"],
        json!(true)
    );

    // Escape reverts via preview_colors(null) and closes modal with reason "escape"
    bridge.clear_records();
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "Escape" })));
    assert_eq!(bridge.theme_calls("preview_colors"), vec![Value::Null]);
    assert!(bridge.ui_commands().iter().any(|cmd| {
        matches!(
            cmd,
            UiCommand::CloseModal { modal_id, reason }
                if modal_id.as_deref() == Some("kylver.theme-picker")
                    && reason.as_deref() == Some("escape")
        )
    }));

    // 2. Outside-click close: host calls on_modal_close(_, "outside_click") -> MUST revert!
    open_theme_picker(&mut mgr, &ctx);
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "ArrowRight" })));
    bridge.clear_records();

    mgr.on_modal_close("kylver.theme-picker", "outside_click");
    assert_eq!(
        bridge.theme_calls("preview_colors"),
        vec![Value::Null],
        "on_close(outside_click) must ALWAYS call preview_colors(nil) when preview_active"
    );
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["preview_active"],
        json!(false)
    );

    // 3. live_preview_on_navigate = false: stepping does NOT auto-preview, Space toggles preview
    if let Err(err) = mgr.on_config_changed(
        "kylver.theme-picker",
        json!({ "diffuse_backdrop": false, "live_preview_on_navigate": false }),
    ) {
        panic!("on_config_changed failed: {err}");
    }
    open_theme_picker(&mut mgr, &ctx);
    bridge.clear_records();

    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "ArrowRight" })));
    assert!(
        bridge.theme_calls("preview_colors").is_empty(),
        "stepping with live_preview_on_navigate=false must not auto-preview"
    );

    // Space toggles live preview ON
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "Space" })));
    assert_eq!(
        bridge.theme_calls("preview_colors"),
        vec![json!("everforest-light")]
    );

    // Space again toggles live preview OFF (reverts)
    bridge.clear_records();
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "Space" })));
    assert_eq!(bridge.theme_calls("preview_colors"), vec![Value::Null]);

    // Diffuse backdrop setting disabled hides the ambient halo
    let tree = render_theme_modal(&mut mgr, &ctx);
    assert!(find_node_by_key(&tree, "theme-carousel-diffuse-backdrop").is_none());
}

#[test]
fn enter_commits_without_revert_and_shift_enter_applies_and_keeps_open() {
    let bridge = Arc::new(ThemeMockBridge::new(default_themes()));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx();

    // Step to everforest-light (live preview activates), then press Enter to commit
    open_theme_picker(&mut mgr, &ctx);
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "ArrowRight" })));
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["preview_active"],
        json!(true)
    );
    bridge.clear_records();

    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "Enter" })));
    assert_eq!(bridge.theme_calls("apply"), vec![json!("everforest-light")]);
    assert!(bridge.ui_commands().iter().any(|cmd| {
        matches!(
            cmd,
            UiCommand::CloseModal { modal_id, reason }
                if modal_id.as_deref() == Some("kylver.theme-picker")
                    && reason.as_deref() == Some("apply")
        )
    }));

    // Subsequent host on_close("apply") MUST NOT revert preview colors!
    mgr.on_modal_close("kylver.theme-picker", "apply");
    assert!(
        bridge.theme_calls("preview_colors").is_empty(),
        "Enter commit + on_close('apply') must NEVER call preview_colors(nil)"
    );

    // Shift+Enter applies theme and keeps the modal open
    open_theme_picker(&mut mgr, &ctx);
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "ArrowRight" })));
    bridge.clear_records();

    assert!(mgr.on_modal_key(
        "kylver.theme-picker",
        json!({ "key": "Enter", "shift": true })
    ));
    assert_eq!(bridge.theme_calls("apply"), vec![json!("catppuccin-mocha")]);
    assert!(
        bridge.ui_commands().is_empty(),
        "Shift+Enter must keep modal open without CloseModal"
    );
    assert_eq!(ipc_status(&mut mgr, "theme-picker")["opened"], json!(true));
    let tree = render_theme_modal(&mut mgr, &ctx);
    assert!(
        find_node_by_key(&tree, "theme-active-badge:catppuccin-mocha").is_some(),
        "active checkmark must reflect newly applied theme while kept open"
    );
}

#[test]
fn delete_confirm_flow_for_user_themes_and_refusal_for_stock_and_active_themes() {
    let mut themes = default_themes();
    // Add an active custom user theme (even if backend marked deletable=true, must refuse!)
    themes.push(json!({
        "slug": "active-custom",
        "name": "Active Custom",
        "dir": "/home/tester/.config/kylver/themes/active-custom",
        "is_user": true,
        "is_stock": false,
        "deletable": true,
        "is_active": true,
        "is_light": false,
        "preview_path": null,
        "preview_file_size": null,
        "thumbnail_path": null,
        "background_count": 0,
        "palette": sample_palette("#1c1c28", "#2b2b3d", "#9ece6a")
    }));
    // Make tokyo-night inactive so active-custom is the active theme
    if let Some(obj) = themes[0].as_object_mut() {
        obj.insert("is_active".to_owned(), Value::Bool(false));
    }

    let bridge = Arc::new(ThemeMockBridge::new(themes));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx();

    open_theme_picker(&mut mgr, &ctx);

    // 1. Selected is active-custom (active user theme) -> Delete MUST be refused!
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["selected_slug"],
        json!("active-custom")
    );
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "Delete" })));
    assert!(ipc_status(&mut mgr, "theme-picker")["confirm_delete_slug"].is_null());
    assert!(
        find_node_by_key(&render_theme_modal(&mut mgr, &ctx), "theme-delete-confirm").is_none()
    );

    // 2. Navigate to stock theme tokyo-night -> Delete MUST be refused!
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "Home" })));
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["selected_slug"],
        json!("tokyo-night")
    );
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "Delete" })));
    assert!(ipc_status(&mut mgr, "theme-picker")["confirm_delete_slug"].is_null());

    // 3. Navigate to deletable inactive user theme cafe-nord (index 4)
    for _ in 0..3 {
        assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "ArrowRight" })));
    }
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["selected_slug"],
        json!("cafe-nord")
    );
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "Delete" })));
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["confirm_delete_slug"],
        json!("cafe-nord")
    );
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["confirm_choice"],
        json!("cancel")
    );

    // Confirm overlay renders 340px panel and respects reduce_motion
    let confirm_tree = render_theme_modal(&mut mgr, &ctx);
    match find_node_by_key(&confirm_tree, "theme-delete-confirm") {
        Some(ViewNode::Col { props, .. }) => {
            assert_eq!(props.style.width, Some(340.0));
            assert!(props.style.transition.is_some());
        }
        other => panic!("expected theme-delete-confirm Col, got {other:?}"),
    }
    let reduced_ctx = ModalCtx {
        reduce_motion: true,
        ..ctx.clone()
    };
    let reduced_tree = render_theme_modal(&mut mgr, &reduced_ctx);
    match find_node_by_key(&reduced_tree, "theme-delete-confirm") {
        Some(ViewNode::Col { props, .. }) => {
            assert!(props.style.transition.is_none());
        }
        other => panic!("expected theme-delete-confirm Col under reduce_motion, got {other:?}"),
    }

    // Pressing Enter while on default "cancel" closes overlay without calling remove
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "Enter" })));
    assert!(ipc_status(&mut mgr, "theme-picker")["confirm_delete_slug"].is_null());
    assert!(bridge.theme_calls("remove").is_empty());

    // Re-open confirm, press Right/Tab to focus "Delete", press Enter -> calls remove("cafe-nord")
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "Delete" })));
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "Tab" })));
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["confirm_choice"],
        json!("delete")
    );
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "Enter" })));

    assert_eq!(bridge.theme_calls("remove"), vec![json!("cafe-nord")]);
    assert!(ipc_status(&mut mgr, "theme-picker")["confirm_delete_slug"].is_null());
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["count"],
        json!(5),
        "removed theme must be dropped from catalog immediately"
    );
}

#[test]
fn large_image_fallback_timer_monotonic_guard_and_cleanup_on_close_and_destroy() {
    let bridge = Arc::new(ThemeMockBridge::new(default_themes()));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx();

    // Open and step to custom-sunset (4.5 MiB preview_path, no thumbnail yet) -> schedules 600ms timer
    open_theme_picker(&mut mgr, &ctx);
    let scheduled = bridge.scheduled_timers();
    assert_eq!(
        scheduled.len(),
        1,
        "large image within prefetch radius must schedule 600ms fallback timer"
    );
    let (first_timer_id, first_spec) = scheduled[0].clone();
    assert!(matches!(
        first_spec,
        TimerSpec::AfterMs { delay_ms: 600, .. }
    ));

    // Before fallback fires, large image renders palette poster (not ui.image)
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "End" })));
    let before_tree = render_theme_modal(&mut mgr, &ctx);
    assert!(find_node_by_key(&before_tree, "theme-img:custom-sunset").is_none());
    assert!(find_node_by_key(&before_tree, "theme-poster:custom-sunset").is_some());

    // Closing modal MUST cancel active fallback timer
    mgr.on_modal_close("kylver.theme-picker", "outside_click");
    assert!(
        bridge.cancelled_timers().contains(&first_timer_id),
        "on_close must cancel active fallback timer"
    );

    // Re-open -> schedules second timer; stale timer event from first_timer_id MUST be ignored!
    open_theme_picker(&mut mgr, &ctx);
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "End" })));
    let second_scheduled = bridge.scheduled_timers();
    let second_timer_id = match second_scheduled.last() {
        Some((tid, _)) => tid.clone(),
        None => panic!("expected second scheduled timer"),
    };
    assert_ne!(first_timer_id, second_timer_id);

    let _ = mgr.deliver_event(
        "theme_picker.thumb_fallback",
        json!({ "timer_id": first_timer_id }),
    );
    let after_stale = render_theme_modal(&mut mgr, &ctx);
    assert!(
        find_node_by_key(&after_stale, "theme-img:custom-sunset").is_none(),
        "stale timer_id must be ignored by monotonic timer guard"
    );

    // Valid timer_id enables direct fallback image rendering
    let _ = mgr.deliver_event(
        "theme_picker.thumb_fallback",
        json!({ "timer_id": second_timer_id }),
    );
    let after_valid = render_theme_modal(&mut mgr, &ctx);
    match find_node_by_key(&after_valid, "theme-img:custom-sunset") {
        Some(ViewNode::Image { source, .. }) => {
            assert_eq!(
                source,
                "/home/tester/.config/kylver/themes/custom-sunset/large.png"
            );
        }
        other => panic!("expected direct fallback Image after timer fired, got {other:?}"),
    }

    // Re-open with active preview + pending fallback timer, then destroy (set_enabled(false)):
    // MUST cancel active timer AND revert preview colors!
    open_theme_picker(&mut mgr, &ctx);
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "ArrowRight" })));
    let third_scheduled = bridge.scheduled_timers();
    let third_timer_id = match third_scheduled.last() {
        Some((tid, _)) => tid.clone(),
        None => panic!("expected third scheduled timer"),
    };
    bridge.clear_records();

    if let Err(err) = mgr.set_enabled("kylver.theme-picker", false) {
        panic!("set_enabled(false) failed: {err}");
    }
    assert!(
        bridge.cancelled_timers().contains(&third_timer_id),
        "destroy must cancel any active fallback timer"
    );
    assert_eq!(
        bridge.theme_calls("preview_colors"),
        vec![Value::Null],
        "destroy must revert active preview colors"
    );
}

#[test]
fn bar_widget_horizontal_vertical_and_ipc_targets() {
    let bridge = Arc::new(ThemeMockBridge::new(default_themes()));
    let mut mgr = load_manager(Arc::clone(&bridge));

    let horiz_ctx = MonitorCtx {
        monitor_name: "DP-1".to_owned(),
        vertical: false,
        ..MonitorCtx::default()
    };
    let vert_ctx = MonitorCtx {
        monitor_name: "DP-1".to_owned(),
        vertical: true,
        ..MonitorCtx::default()
    };

    for (monitor_ctx, expect_vertical) in [(&horiz_ctx, false), (&vert_ctx, true)] {
        let Some(node) = mgr.render_bar("kylver.theme-picker", monitor_ctx) else {
            panic!("render_bar must return a ViewNode");
        };
        let props = match (&node, expect_vertical) {
            (ViewNode::Row { props, .. }, false) | (ViewNode::Col { props, .. }, true) => props,
            (other, _) => panic!(
                "expected {} container for render_bar (vertical={expect_vertical}), got {other:?}",
                if expect_vertical { "Col" } else { "Row" }
            ),
        };
        assert_eq!(props.events.key.as_deref(), Some("theme-picker-bar-widget"));
        assert_eq!(
            props.events.tooltip.as_deref(),
            Some("Theme Picker — Tokyo Night")
        );
        assert!(props.events.on_press.is_some());

        match find_node_by_key(&node, "theme-picker-bar-icon") {
            Some(ViewNode::Icon {
                source: IconSource::Glyph(glyph),
                ..
            }) => assert_eq!(glyph, "󰏘"),
            other => panic!("expected palette glyph icon in bar widget, got {other:?}"),
        }
        match find_node_by_key(&node, "theme-picker-bar-swatch") {
            Some(ViewNode::Row { props, .. }) => {
                assert_eq!(props.style.bg.as_deref(), Some("#1a1b26"));
            }
            other => panic!("expected bar swatch pill Row, got {other:?}"),
        }
        match find_node_by_key(&node, "theme-picker-bar-swatch-accent") {
            Some(ViewNode::Box { props, .. }) => {
                assert_eq!(props.style.bg.as_deref(), Some("#7aa2f7"));
            }
            other => panic!("expected bar swatch accent Box, got {other:?}"),
        }
        match find_node_by_key(&node, "theme-picker-bar-swatch-fg") {
            Some(ViewNode::Box { props, .. }) => {
                assert_eq!(props.style.bg.as_deref(), Some("#c0caf5"));
            }
            other => panic!("expected bar swatch fg Box, got {other:?}"),
        }
    }

    // Both IPC targets ("kylver.theme-picker" and "theme-picker") handle open, status, close
    for target in ["kylver.theme-picker", "theme-picker"] {
        bridge.clear_records();
        let open_res = match mgr.on_ipc(target, "open", vec![json!({ "filter": "tokyo" })]) {
            Ok(v) => v,
            Err(err) => panic!("IPC open on '{target}' failed: {err}"),
        };
        assert_eq!(open_res["ok"], json!(true));
        assert!(bridge.ui_commands().iter().any(|cmd| {
            matches!(
                cmd,
                UiCommand::OpenModal { modal_id, .. } if modal_id == "kylver.theme-picker"
            )
        }));

        let status_res = ipc_status(&mut mgr, target);
        assert_eq!(status_res["ok"], json!(true));
        assert_eq!(status_res["count"], json!(5));

        bridge.clear_records();
        let close_res = match mgr.on_ipc(target, "close", Vec::new()) {
            Ok(v) => v,
            Err(err) => panic!("IPC close on '{target}' failed: {err}"),
        };
        assert_eq!(close_res["ok"], json!(true));
        assert!(bridge.ui_commands().iter().any(|cmd| {
            matches!(
                cmd,
                UiCommand::CloseModal { modal_id, reason }
                    if modal_id.as_deref() == Some("kylver.theme-picker")
                        && reason.as_deref() == Some("ipc")
            )
        }));
    }
}

#[test]
fn delete_live_previewed_user_theme_under_real_theme_service_semantics_and_confirm_reconciliation()
{
    let mut themes = default_themes();
    // Add a non-deletable custom user theme (e.g., symlinked user theme) that must NEVER be deletable
    // even when live-previewed.
    themes.push(json!({
        "slug": "symlink-custom",
        "name": "Symlink Custom",
        "dir": "/home/tester/.config/kylver/themes/symlink-custom",
        "is_user": true,
        "is_stock": false,
        "deletable": false,
        "is_active": false,
        "is_light": false,
        "preview_path": null,
        "preview_file_size": null,
        "thumbnail_path": null,
        "background_count": 0,
        "palette": sample_palette("#181825", "#262638", "#f38ba8")
    }));

    let bridge = Arc::new(ThemeMockBridge::new(themes.clone()));
    bridge.set_real_preview_semantics(true);
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx();

    open_theme_picker(&mut mgr, &ctx);

    // 1. Navigate to non-deletable user theme `symlink-custom` (index 6 via End)
    //    `preview_colors("symlink-custom")` runs + `"theme.changed"` reloads catalog.
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "End" })));
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["selected_slug"],
        json!("symlink-custom")
    );
    let _ = mgr.deliver_event("theme.changed", json!({ "slug": "symlink-custom" }));
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "Delete" })));
    assert!(
        ipc_status(&mut mgr, "theme-picker")["confirm_delete_slug"].is_null(),
        "non-deletable user theme must never open delete confirm even while previewed"
    );

    // 2. Navigate to deletable user theme `cafe-nord` (step left twice from index 6 -> 4)
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "ArrowLeft" })));
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "ArrowLeft" })));
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["selected_slug"],
        json!("cafe-nord")
    );
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["preview_active"],
        json!(true)
    );
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["preview_slug"],
        json!("cafe-nord")
    );

    // Real ThemeService emits "theme.changed" when preview_colors("cafe-nord") runs,
    // causing theme.list() to return deletable=false for "cafe-nord" while previewed.
    let _ = mgr.deliver_event("theme.changed", json!({ "slug": "cafe-nord" }));

    // Pressing Delete MUST still open confirm for live-previewed deletable user theme!
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "Delete" })));
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["confirm_delete_slug"],
        json!("cafe-nord")
    );

    // A subsequent "theme.changed" while still previewed & inactive keeps confirm open
    let _ = mgr.deliver_event("theme.changed", json!({ "slug": "cafe-nord" }));
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["confirm_delete_slug"],
        json!("cafe-nord")
    );

    // Confirming delete MUST revert preview BEFORE calling remove("cafe-nord") so real ThemeService accepts it!
    bridge.clear_records();
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "Tab" })));
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "Enter" })));

    let calls = bridge.all_theme_calls();
    let revert_pos = calls
        .iter()
        .position(|(m, p)| m == "preview_colors" && p.is_null());
    let remove_pos = calls
        .iter()
        .position(|(m, p)| m == "remove" && *p == json!("cafe-nord"));
    assert!(
        matches!((revert_pos, remove_pos), (Some(rev), Some(rem)) if rev < rem),
        "preview_colors(null) must run strictly before remove('cafe-nord'); got {calls:?}"
    );
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["preview_active"],
        json!(false)
    );
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["count"],
        json!(5),
        "cafe-nord must be removed cleanly from catalog"
    );

    // 3. Reconcile confirm_delete on external theme.changed / theme.catalog_changed:
    //    Open confirm on `custom-sunset`, then make `custom-sunset` active externally -> confirm MUST dismiss!
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["selected_slug"],
        json!("custom-sunset")
    );
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "Delete" })));
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["confirm_delete_slug"],
        json!("custom-sunset")
    );

    let mut mutated_active = themes.clone();
    mutated_active.retain(|t| t.get("slug").and_then(Value::as_str) != Some("cafe-nord"));
    for item in &mut mutated_active {
        if let Some(obj) = item.as_object_mut() {
            let is_sunset = obj.get("slug").and_then(Value::as_str) == Some("custom-sunset");
            obj.insert("is_active".to_owned(), Value::Bool(is_sunset));
            if is_sunset {
                obj.insert("deletable".to_owned(), Value::Bool(false));
            }
        }
    }
    bridge.set_themes(mutated_active);
    let _ = mgr.deliver_event("theme.changed", json!({ "slug": "custom-sunset" }));
    assert!(
        ipc_status(&mut mgr, "theme-picker")["confirm_delete_slug"].is_null(),
        "confirm overlay must dismiss when target becomes active"
    );

    // Restore `custom-sunset` inactive, re-open confirm, then remove it externally -> confirm MUST dismiss!
    let mut restored = themes;
    restored.retain(|t| t.get("slug").and_then(Value::as_str) != Some("cafe-nord"));
    bridge.set_themes(restored.clone());
    let _ = mgr.deliver_event("theme.catalog_changed", json!({}));
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "Delete" })));
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["confirm_delete_slug"],
        json!("custom-sunset")
    );

    restored.retain(|t| t.get("slug").and_then(Value::as_str) != Some("custom-sunset"));
    bridge.set_themes(restored);
    let _ = mgr.deliver_event("theme.catalog_changed", json!({}));
    assert!(
        ipc_status(&mut mgr, "theme-picker")["confirm_delete_slug"].is_null(),
        "confirm overlay must dismiss when target disappears from catalog"
    );
}

#[test]
fn failed_remove_preserves_catalog_and_closes_confirm_cleanly() {
    let bridge = Arc::new(ThemeMockBridge::new(default_themes()));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx();

    open_theme_picker(&mut mgr, &ctx);
    // Navigate to deletable user theme `cafe-nord` (index 4)
    for _ in 0..3 {
        assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "ArrowRight" })));
    }
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["selected_slug"],
        json!("cafe-nord")
    );

    // Case 1: shell.theme.remove returns Err AND subsequent list() also fails -> keep prior state.themes!
    bridge.set_remove_outcome(MockOutcome::Error("permission denied".to_owned()));
    bridge.set_list_fail(true);
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "Delete" })));
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "Tab" })));
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "Enter" })));

    let st_err = ipc_status(&mut mgr, "theme-picker");
    assert!(
        st_err["confirm_delete_slug"].is_null(),
        "confirm overlay must close cleanly after remove Err"
    );
    assert_eq!(st_err["confirm_choice"], json!("cancel"));
    assert_eq!(
        st_err["count"],
        json!(5),
        "failed remove + failed list must keep prior catalog intact"
    );
    assert_eq!(st_err["filtered"], json!(5));
    assert_eq!(st_err["selected_slug"], json!("cafe-nord"));

    // Case 2: shell.theme.remove returns { ok = false } with working list() -> theme stays intact!
    bridge.set_list_fail(false);
    bridge.set_remove_outcome(MockOutcome::FailTable);
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "Delete" })));
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "Tab" })));
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "Enter" })));

    let st_fail = ipc_status(&mut mgr, "theme-picker");
    assert!(
        st_fail["confirm_delete_slug"].is_null(),
        "confirm overlay must close cleanly after remove returning ok=false"
    );
    assert_eq!(st_fail["confirm_choice"], json!("cancel"));
    assert_eq!(
        st_fail["count"],
        json!(5),
        "remove returning ok=false must not strip target from state.themes"
    );
    assert_eq!(st_fail["filtered"], json!(5));
    assert_eq!(st_fail["selected_slug"], json!("cafe-nord"));
}

#[test]
fn failed_apply_preserves_preview_and_active_badge_for_clean_revert() {
    let bridge = Arc::new(ThemeMockBridge::new(default_themes()));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx();

    // Case 1: apply returns Err -> keeps modal open, keeps preview_active=true, keeps active badge on tokyo-night
    open_theme_picker(&mut mgr, &ctx);
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "ArrowRight" })));
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["selected_slug"],
        json!("everforest-light")
    );
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["preview_active"],
        json!(true)
    );

    bridge.set_apply_outcome(MockOutcome::Error("theme write failed".to_owned()));
    bridge.clear_records();
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "Enter" })));

    let st_err = ipc_status(&mut mgr, "theme-picker");
    assert_eq!(st_err["opened"], json!(true));
    assert_eq!(st_err["preview_active"], json!(true));
    assert_eq!(st_err["preview_slug"], json!("everforest-light"));
    assert!(
        bridge.ui_commands().is_empty(),
        "failed apply must not close modal"
    );
    let tree_err = render_theme_modal(&mut mgr, &ctx);
    assert!(find_node_by_key(&tree_err, "theme-active-badge:tokyo-night").is_some());
    assert!(find_node_by_key(&tree_err, "theme-active-badge:everforest-light").is_none());

    // Subsequent Escape MUST revert preview cleanly!
    bridge.clear_records();
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "Escape" })));
    assert_eq!(
        bridge.theme_calls("preview_colors"),
        vec![Value::Null],
        "Escape after failed apply must revert live preview"
    );

    // Case 2: apply returns { ok = false } -> keeps preview_active=true so on_close reverts cleanly
    open_theme_picker(&mut mgr, &ctx);
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "ArrowRight" })));
    bridge.set_apply_outcome(MockOutcome::FailTable);
    bridge.clear_records();
    assert!(mgr.on_modal_key(
        "kylver.theme-picker",
        json!({ "key": "Enter", "shift": true })
    ));

    let st_fail = ipc_status(&mut mgr, "theme-picker");
    assert_eq!(st_fail["opened"], json!(true));
    assert_eq!(st_fail["preview_active"], json!(true));
    assert_eq!(st_fail["preview_slug"], json!("everforest-light"));
    assert!(bridge.ui_commands().is_empty());
    let tree_fail = render_theme_modal(&mut mgr, &ctx);
    assert!(find_node_by_key(&tree_fail, "theme-active-badge:tokyo-night").is_some());
    assert!(find_node_by_key(&tree_fail, "theme-active-badge:everforest-light").is_none());

    bridge.clear_records();
    mgr.on_modal_close("kylver.theme-picker", "outside_click");
    assert_eq!(
        bridge.theme_calls("preview_colors"),
        vec![Value::Null],
        "on_close after failed apply must revert live preview"
    );
}

#[test]
fn failed_preview_does_not_mark_preview_active_and_reopen_reverts_lingering_preview() {
    let bridge = Arc::new(ThemeMockBridge::new(default_themes()));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx();

    // 1. Failed preview_colors (Err and { ok = false }) must NOT set preview_active = true
    open_theme_picker(&mut mgr, &ctx);
    bridge.set_preview_outcome(MockOutcome::Error("preview unavailable".to_owned()));
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "ArrowRight" })));
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["preview_active"],
        json!(false)
    );
    assert!(ipc_status(&mut mgr, "theme-picker")["preview_slug"].is_null());

    bridge.set_preview_outcome(MockOutcome::FailTable);
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "ArrowRight" })));
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["preview_active"],
        json!(false)
    );
    assert!(ipc_status(&mut mgr, "theme-picker")["preview_slug"].is_null());

    // 2. Defensively revert lingering preview on on_open re-entry without prior on_close
    bridge.set_preview_outcome(MockOutcome::Default);
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "ArrowRight" })));
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["preview_active"],
        json!(true)
    );

    bridge.clear_records();
    open_theme_picker(&mut mgr, &ctx);
    assert_eq!(
        bridge.theme_calls("preview_colors"),
        vec![Value::Null],
        "on_open re-entry must defensively revert any lingering preview"
    );
    assert_eq!(
        ipc_status(&mut mgr, "theme-picker")["preview_active"],
        json!(false)
    );
}

#[test]
fn theme_cards_and_bar_swatch_reflect_exact_dark_light_and_custom_palettes() {
    let themes = vec![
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
            "palette": {
                "background": "#1a1b26",
                "dark_background": "#16161e",
                "darker_background": "#101118",
                "lighter_background": "#292e42",
                "foreground": "#c0caf5",
                "accent": "#7aa2f7",
                "selection": "#33467c",
                "muted": "#8890b0",
                "red": "#f7768e",
                "orange": "#ee927a",
                "yellow": "#e0af68",
                "green": "#9ece6a",
                "cyan": "#8ab6b8",
                "blue": "#7aa2f7",
                "magenta": "#b68cc4"
            }
        }),
        json!({
            "slug": "kylver-light",
            "name": "Kylver Light",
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
            "palette": {
                "background": "#f5f7fa",
                "dark_background": "#e1e5eb",
                "darker_background": "#ced4de",
                "lighter_background": "#ffffff",
                "foreground": "#1e293b",
                "accent": "#2563eb",
                "selection": "#bcccf5",
                "muted": "#64748b",
                "red": "#dc2626",
                "orange": "#d25814",
                "yellow": "#ca8a04",
                "green": "#16a34a",
                "cyan": "#1e80a2",
                "blue": "#2563eb",
                "magenta": "#7d458c"
            }
        }),
        json!({
            "slug": "my-sunset",
            "name": "My Sunset",
            "dir": "/home/tester/.config/kylver/themes",
            "is_user": true,
            "is_stock": false,
            "deletable": true,
            "is_active": false,
            "is_light": false,
            "preview_path": null,
            "preview_file_size": null,
            "thumbnail_path": null,
            "background_count": 0,
            "palette": {
                "background": "#1c1418",
                "dark_background": "#150f12",
                "darker_background": "#100b0d",
                "lighter_background": "#2f2229",
                "foreground": "#f5e6d3",
                "accent": "#e87a5d",
                "selection": "#55322b",
                "muted": "#a88f86",
                "red": "#e05a6d",
                "orange": "#ea8b54",
                "yellow": "#f2c14e",
                "green": "#7bc47f",
                "cyan": "#b49e6d",
                "blue": "#e87a5d",
                "magenta": "#e46b65"
            }
        }),
    ];

    let bridge = Arc::new(ThemeMockBridge::new(themes));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx();
    let bar_ctx = MonitorCtx {
        monitor_name: "DP-1".to_owned(),
        vertical: false,
        ..MonitorCtx::default()
    };

    open_theme_picker(&mut mgr, &ctx);
    let tree = render_theme_modal(&mut mgr, &ctx);

    let expected_cards: &[(&str, &str, &str, [&str; 9])] = &[
        (
            "tokyo-night",
            "#1a1b26",
            "#c0caf5",
            [
                "#1a1b26", "#292e42", "#c0caf5", "#7aa2f7", "#f7768e", "#e0af68", "#9ece6a",
                "#8ab6b8", "#b68cc4",
            ],
        ),
        (
            "kylver-light",
            "#f5f7fa",
            "#1e293b",
            [
                "#f5f7fa", "#ffffff", "#1e293b", "#2563eb", "#dc2626", "#ca8a04", "#16a34a",
                "#1e80a2", "#7d458c",
            ],
        ),
        (
            "my-sunset",
            "#1c1418",
            "#f5e6d3",
            [
                "#1c1418", "#2f2229", "#f5e6d3", "#e87a5d", "#e05a6d", "#f2c14e", "#7bc47f",
                "#b49e6d", "#e46b65",
            ],
        ),
    ];

    for (slug, exp_bg, exp_fg, exp_swatches) in expected_cards {
        let footer_key = format!("theme-footer:{slug}");
        match find_node_by_key(&tree, &footer_key) {
            Some(ViewNode::Col { props, .. }) => {
                assert_eq!(
                    props.style.bg.as_deref(),
                    Some(*exp_bg),
                    "footer bg mismatch for {slug}"
                );
            }
            other => panic!("expected footer Col '{footer_key}', got {other:?}"),
        }

        let name_key = format!("theme-name:{slug}");
        match find_node_by_key(&tree, &name_key) {
            Some(ViewNode::Text { props, .. }) => {
                assert_eq!(
                    props.style.color.as_deref(),
                    Some(*exp_fg),
                    "theme name fg mismatch for {slug}"
                );
            }
            other => panic!("expected theme name Text '{name_key}', got {other:?}"),
        }

        for (i, exp_hex) in exp_swatches.iter().enumerate() {
            let swatch_key = format!("theme-swatch:{slug}:{}", i + 1);
            match find_node_by_key(&tree, &swatch_key) {
                Some(ViewNode::Box { props, .. }) => {
                    assert_eq!(
                        props.style.bg.as_deref(),
                        Some(*exp_hex),
                        "swatch {swatch_key} bg mismatch"
                    );
                    assert!(
                        props.style.border_color.is_some(),
                        "swatch {swatch_key} must carry a contrast border"
                    );
                }
                other => panic!("expected swatch Box '{swatch_key}', got {other:?}"),
            }
        }
    }

    // Live-previewing the light theme updates the bar swatch preview to Kylver Light's palette.
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "ArrowRight" })));
    let bar_light = mgr
        .render_bar("kylver.theme-picker", &bar_ctx)
        .expect("bar node during light preview");
    match find_node_by_key(&bar_light, "theme-picker-bar-swatch") {
        Some(ViewNode::Row { props, .. }) => {
            assert_eq!(props.style.bg.as_deref(), Some("#f5f7fa"));
        }
        other => panic!("expected light bar swatch Row, got {other:?}"),
    }
    match find_node_by_key(&bar_light, "theme-picker-bar-swatch-accent") {
        Some(ViewNode::Box { props, .. }) => {
            assert_eq!(props.style.bg.as_deref(), Some("#2563eb"));
        }
        other => panic!("expected light bar accent Box, got {other:?}"),
    }
    match find_node_by_key(&bar_light, "theme-picker-bar-swatch-fg") {
        Some(ViewNode::Box { props, .. }) => {
            assert_eq!(props.style.bg.as_deref(), Some("#1e293b"));
        }
        other => panic!("expected light bar fg Box, got {other:?}"),
    }

    // Stepping to custom user theme updates bar swatch to My Sunset; Escape reverts to Tokyo Night.
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "ArrowRight" })));
    let bar_custom = mgr
        .render_bar("kylver.theme-picker", &bar_ctx)
        .expect("bar node during custom preview");
    match find_node_by_key(&bar_custom, "theme-picker-bar-swatch") {
        Some(ViewNode::Row { props, .. }) => {
            assert_eq!(props.style.bg.as_deref(), Some("#1c1418"));
        }
        other => panic!("expected custom bar swatch Row, got {other:?}"),
    }
    match find_node_by_key(&bar_custom, "theme-picker-bar-swatch-accent") {
        Some(ViewNode::Box { props, .. }) => {
            assert_eq!(props.style.bg.as_deref(), Some("#e87a5d"));
        }
        other => panic!("expected custom bar accent Box, got {other:?}"),
    }

    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "Escape" })));
    let bar_reverted = mgr
        .render_bar("kylver.theme-picker", &bar_ctx)
        .expect("bar node after revert");
    match find_node_by_key(&bar_reverted, "theme-picker-bar-swatch") {
        Some(ViewNode::Row { props, .. }) => {
            assert_eq!(props.style.bg.as_deref(), Some("#1a1b26"));
        }
        other => panic!("expected reverted bar swatch Row, got {other:?}"),
    }
}

#[test]
fn malformed_and_missing_palette_strings_fall_back_cleanly_for_dark_and_light_themes() {
    let themes = vec![
        json!({
            "slug": "bad-dark",
            "name": "Bad Dark",
            "dir": "",
            "is_user": true,
            "is_stock": false,
            "deletable": true,
            "is_active": true,
            "is_light": false,
            "preview_path": "/usr/share/kylver/themes/bad-dark/bg.png",
            "preview_file_size": 100_000,
            "thumbnail_path": "/cache/thumbs/bad-dark.jpg",
            "background_count": 1,
            "palette": {
                "background": "   ",
                "foreground": "not-a-hex",
                "accent": "#zzzzzz",
                "lighter_background": "#12345",
                "red": "#€",
                "yellow": "rgb(1,2,3)",
                "green": "  #9ece6a  "
            }
        }),
        json!({
            "slug": "bad-light",
            "name": "Bad Light",
            "dir": "",
            "is_user": true,
            "is_stock": false,
            "deletable": true,
            "is_active": false,
            "is_light": true,
            "preview_path": null,
            "preview_file_size": null,
            "thumbnail_path": null,
            "background_count": 0,
            "palette": {
                "background": "#😀",
                "foreground": "   ",
                "accent": "bad"
            }
        }),
    ];

    let bridge = Arc::new(ThemeMockBridge::new(themes));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx();
    let bar_ctx = MonitorCtx {
        monitor_name: "DP-1".to_owned(),
        vertical: false,
        ..MonitorCtx::default()
    };

    open_theme_picker(&mut mgr, &ctx);
    let tree = render_theme_modal(&mut mgr, &ctx);

    // Dark theme malformed fields fall back to distinct dark defaults; trimmed valid hex is preserved.
    match find_node_by_key(&tree, "theme-footer:bad-dark") {
        Some(ViewNode::Col { props, .. }) => {
            assert_eq!(props.style.bg.as_deref(), Some("#1a1b26"));
        }
        other => panic!("expected bad-dark footer Col, got {other:?}"),
    }
    match find_node_by_key(&tree, "theme-name:bad-dark") {
        Some(ViewNode::Text { props, .. }) => {
            assert_eq!(props.style.color.as_deref(), Some("#c0caf5"));
        }
        other => panic!("expected bad-dark name Text, got {other:?}"),
    }
    match find_node_by_key(&tree, "theme-img:bad-dark") {
        Some(ViewNode::Image { placeholder_bg, .. }) => {
            assert_eq!(placeholder_bg.as_deref(), Some("#1a1b26"));
        }
        other => panic!("expected bad-dark Image, got {other:?}"),
    }
    // Swatch 7 is `green` which had valid surrounding-whitespace hex "  #9ece6a  " -> trimmed "#9ece6a".
    match find_node_by_key(&tree, "theme-swatch:bad-dark:7") {
        Some(ViewNode::Box { props, .. }) => {
            assert_eq!(props.style.bg.as_deref(), Some("#9ece6a"));
        }
        other => panic!("expected trimmed green swatch Box, got {other:?}"),
    }

    // Light theme malformed/missing fields fall back to distinct light defaults (never dark defaults).
    match find_node_by_key(&tree, "theme-footer:bad-light") {
        Some(ViewNode::Col { props, .. }) => {
            assert_eq!(props.style.bg.as_deref(), Some("#f5f7fa"));
        }
        other => panic!("expected bad-light footer Col, got {other:?}"),
    }
    match find_node_by_key(&tree, "theme-name:bad-light") {
        Some(ViewNode::Text { props, .. }) => {
            assert_eq!(props.style.color.as_deref(), Some("#1f2937"));
        }
        other => panic!("expected bad-light name Text, got {other:?}"),
    }
    match find_node_by_key(&tree, "theme-swatch:bad-light:4") {
        Some(ViewNode::Box { props, .. }) => {
            assert_eq!(props.style.bg.as_deref(), Some("#2563eb"));
        }
        other => panic!("expected bad-light fallback accent swatch Box, got {other:?}"),
    }

    // Bar swatch falls back cleanly to distinct dark/light defaults too.
    let bar_dark = mgr
        .render_bar("kylver.theme-picker", &bar_ctx)
        .expect("bar node for bad-dark");
    match find_node_by_key(&bar_dark, "theme-picker-bar-swatch") {
        Some(ViewNode::Row { props, .. }) => {
            assert_eq!(props.style.bg.as_deref(), Some("#1a1b26"));
        }
        other => panic!("expected bad-dark bar swatch Row, got {other:?}"),
    }
    match find_node_by_key(&bar_dark, "theme-picker-bar-swatch-fg") {
        Some(ViewNode::Box { props, .. }) => {
            assert_eq!(props.style.bg.as_deref(), Some("#c0caf5"));
        }
        other => panic!("expected bad-dark bar fg Box, got {other:?}"),
    }

    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "ArrowRight" })));
    let bar_light = mgr
        .render_bar("kylver.theme-picker", &bar_ctx)
        .expect("bar node for bad-light preview");
    match find_node_by_key(&bar_light, "theme-picker-bar-swatch") {
        Some(ViewNode::Row { props, .. }) => {
            assert_eq!(props.style.bg.as_deref(), Some("#f5f7fa"));
        }
        other => panic!("expected bad-light bar swatch Row, got {other:?}"),
    }
    match find_node_by_key(&bar_light, "theme-picker-bar-swatch-fg") {
        Some(ViewNode::Box { props, .. }) => {
            assert_eq!(props.style.bg.as_deref(), Some("#1f2937"));
        }
        other => panic!("expected bad-light bar fg Box, got {other:?}"),
    }
}
