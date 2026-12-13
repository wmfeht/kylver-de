//! Headless integration tests for the bundled `kylver.theme-picker` `--!strict` Luau
//! frameless 3D depth-cascade Theme Picker extension.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use kylver_luau::{
    ExtensionCapability, ExtensionKind, ExtensionManager, HostBridge, HostResult, ModalChrome,
    ModalCtx, ModalKeyPolicy, ModalPlacement, MonitorCtx, ServiceDomain, SettingFieldKind,
    TimerSpec, UiCommand, ViewNode,
};
use serde_json::{Value, json};

#[derive(Debug, Default)]
struct ThemeMockState {
    themes: Vec<Value>,
    service_calls: Vec<(String, ServiceDomain, String, Value)>,
    ui_commands: Vec<UiCommand>,
    scheduled_timers: Vec<(String, String, TimerSpec)>,
    cancelled_timers: Vec<(String, String)>,
    next_timer_id: u64,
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
            "list" => Ok(Value::Array(s.themes.clone())),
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
            "apply" => {
                if let Some(slug) = params.as_str() {
                    for item in &mut s.themes {
                        if let Some(obj) = item.as_object_mut() {
                            let is_match = obj.get("slug").and_then(Value::as_str) == Some(slug);
                            obj.insert("is_active".to_owned(), Value::Bool(is_match));
                        }
                    }
                }
                Ok(json!({ "ok": true }))
            }
            "preview_colors" => Ok(json!({
                "ok": true,
                "previewing": !params.is_null(),
            })),
            "remove" => {
                let slug = params
                    .as_str()
                    .or_else(|| params.get("slug").and_then(Value::as_str))
                    .map(str::to_owned);
                if let Some(target_slug) = slug {
                    s.themes.retain(|item| {
                        item.get("slug").and_then(Value::as_str) != Some(target_slug.as_str())
                    });
                }
                Ok(json!({ "ok": true }))
            }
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

    // First Escape clears the filter without closing the modal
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

    // 2. Theme without wallpaper renders procedural mini-desktop palette poster + Light & Custom tags
    assert!(find_node_by_key(&tree, "theme-img:solar-light").is_none());
    assert!(find_node_by_key(&tree, "theme-poster:solar-light").is_some());
    assert!(find_node_by_key(&tree, "theme-poster-bar-chrome:solar-light").is_some());
    assert!(find_node_by_key(&tree, "theme-poster-window:solar-light").is_some());
    assert!(find_node_by_key(&tree, "theme-poster-monogram:solar-light").is_some());
    assert!(find_node_by_key(&tree, "theme-poster-bars:solar-light").is_some());
    assert!(find_node_by_key(&tree, "theme-tag-light:solar-light").is_some());
    assert!(find_node_by_key(&tree, "theme-tag-custom:solar-light").is_some());

    // 3. Malicious paths (traversal, remote scheme, file://, control bytes, UNC //) NEVER reach ui.image
    for evil_slug in ["evil-traversal", "evil-remote", "evil-control"] {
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
    assert_eq!(all_images, vec!["/cache/thumbs/tokyo-night.jpg"]);

    // Verify prefetch_thumbnails also received ONLY the safe local path
    let prefetch_calls = bridge.theme_calls("prefetch_thumbnails");
    assert!(!prefetch_calls.is_empty());
    let serialized_prefetch = serde_json::to_string(&prefetch_calls).unwrap_or_default();
    assert!(serialized_prefetch.contains("/usr/share/kylver/themes/tokyo-night/bg.png"));
    assert!(!serialized_prefetch.contains("etc/passwd"));
    assert!(!serialized_prefetch.contains("evil.example"));
    assert!(!serialized_prefetch.contains("bad\\npath"));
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

    for monitor_ctx in [&horiz_ctx, &vert_ctx] {
        match mgr.render_bar("kylver.theme-picker", monitor_ctx) {
            Some(ViewNode::BarIconButton { props, glyph, .. }) => {
                assert_eq!(props.events.key.as_deref(), Some("theme-picker-bar-widget"));
                assert_eq!(glyph.as_deref(), Some("󰏘"));
                assert!(props.events.on_press.is_some());
            }
            other => panic!("expected BarIconButton for render_bar, got {other:?}"),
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
