// SPDX-License-Identifier: MIT

use kylver_luau::NoopHostBridge;
use kylver_services::ServiceHub;
use kylver_shell_core::{ComponentPanelDriver, PanelDriver};
use tempfile::TempDir;

use super::*;

mod layout_plan;
mod tray;

#[test]
fn luau_bar_extensions_returns_empty_hook_and_falls_back_when_no_extensions_loaded() {
    let mgr = Arc::new(Mutex::new(ExtensionManager::new(Arc::new(NoopHostBridge))));
    let anchors = Arc::new(BarAnchorRegistry::new());
    let composer = LuauBarExtensions::new(mgr, anchors, ShellDispatcher::noop());
    assert!(!composer.has_bar_extensions());

    let hub = ServiceHub::offline();
    let snap = Arc::new(hub.snapshot());
    let ctx = SurfaceContext::new("bar:DP-1", snap, None, (1280.0, 30.0), 1.0, true);
    let look = KylverLook::default();
    let hook = composer.right_indicators_hook();
    assert!(hook(&ctx, &look, BarEdge::Top, BarMetrics::from_look(&look)).is_empty());

    let bar = LuauStatusBar::new("bar:DP-1", composer);
    let mut driver = ComponentPanelDriver::new(Box::new(bar), ctx, ShellDispatcher::noop())
        .expect("create luau status bar driver");
    let meta = driver
        .step_frame(0.0, &ShellDispatcher::noop())
        .expect("step fallback bar")
        .expect("initial commit");
    assert!(meta.instance_count > 0);
}

#[test]
fn luau_bar_extensions_renders_loaded_bar_extension_and_captures_anchor() {
    let tmp = TempDir::new().expect("tempdir");
    let ext_dir = tmp.path().join("hello-bar");
    std::fs::create_dir_all(&ext_dir).expect("mkdir");
    std::fs::write(
        ext_dir.join("manifest.toml"),
        r#"
id = "test.hello"
name = "Hello"
version = "0.1.0"
kinds = ["bar"]
[defaults]
section = "right"
"#,
    )
    .expect("write manifest");
    std::fs::write(
        ext_dir.join("init.luau"),
        r#"
local ext = {}
function ext.render_bar(_state, _ctx)
    return ui.text("Hello Bar")
end
return ext
"#,
    )
    .expect("write script");

    let mut mgr = ExtensionManager::with_dirs(
        Arc::new(NoopHostBridge),
        Some(tmp.path().to_path_buf()),
        None,
    );
    let errs = mgr.discover_and_load();
    assert!(errs.is_empty(), "unexpected load errors: {errs:?}");

    let mgr = Arc::new(Mutex::new(mgr));
    let anchors = Arc::new(BarAnchorRegistry::new());
    let composer = LuauBarExtensions::new(mgr, Arc::clone(&anchors), ShellDispatcher::noop());
    assert!(composer.has_bar_extensions());

    let hub = ServiceHub::offline();
    let snap = Arc::new(hub.snapshot());
    let ctx = SurfaceContext::new("bar:DP-1", snap, None, (1280.0, 30.0), 1.0, true);
    let bar = LuauStatusBar::new("bar:DP-1", composer);
    let mut driver = ComponentPanelDriver::new(Box::new(bar), ctx, ShellDispatcher::noop())
        .expect("create driver");
    let meta = driver
        .step_frame(0.0, &ShellDispatcher::noop())
        .expect("step frame")
        .expect("commit");
    assert!(meta.instance_count > 0);
    // Second step delivers Rune `on_layout` callbacks after initial layout pass.
    let _ = driver
        .step_frame(1.0 / 60.0, &ShellDispatcher::noop())
        .expect("second step for on_layout");
    assert!(
        anchors.any_for_owner("test.hello").is_some(),
        "bar extension must record anchor rect into BarAnchorRegistry"
    );
}

#[test]
fn right_indicators_hook_excludes_left_and_center_bar_extensions() {
    let tmp = TempDir::new().expect("tempdir");
    for (id, section) in [
        ("test.left", "left"),
        ("test.center", "center"),
        ("test.right", "right"),
    ] {
        let ext_dir = tmp.path().join(id);
        std::fs::create_dir_all(&ext_dir).expect("mkdir");
        std::fs::write(
            ext_dir.join("manifest.toml"),
            format!(
                r#"
id = "{id}"
name = "{id}"
version = "0.1.0"
kinds = ["bar"]
[defaults]
section = "{section}"
"#
            ),
        )
        .expect("write manifest");
        std::fs::write(
            ext_dir.join("init.luau"),
            r#"
local ext = {}
function ext.render_bar(_state, _ctx)
    return ui.text("widget")
end
return ext
"#,
        )
        .expect("write script");
    }

    let mut mgr = ExtensionManager::with_dirs(
        Arc::new(NoopHostBridge),
        Some(tmp.path().to_path_buf()),
        None,
    );
    assert!(mgr.discover_and_load().is_empty());

    let mgr = Arc::new(Mutex::new(mgr));
    let anchors = Arc::new(BarAnchorRegistry::new());
    let composer = LuauBarExtensions::new(mgr, anchors, ShellDispatcher::noop());

    let hub = ServiceHub::offline();
    let snap = Arc::new(hub.snapshot());
    let ctx = SurfaceContext::new("bar:DP-1", snap, None, (1280.0, 30.0), 1.0, true);
    let look = KylverLook::default();
    let hook = composer.right_indicators_hook();
    let rendered = hook(&ctx, &look, BarEdge::Top, BarMetrics::from_look(&look));
    assert_eq!(
        rendered.len(),
        1,
        "right_indicators_hook must only render right-section extensions"
    );
}

fn install_prioritized_widgets(tmp: &TempDir) {
    for (id, section, priority) in [
        ("test.alpha", "right", 20),
        ("test.beta", "right", 10),
        ("test.gamma", "left", 5),
    ] {
        let ext_dir = tmp.path().join(id);
        std::fs::create_dir_all(&ext_dir).expect("mkdir");
        std::fs::write(
            ext_dir.join("manifest.toml"),
            format!(
                r#"
id = "{id}"
name = "{id}"
version = "0.1.0"
kinds = ["bar"]
[defaults]
section = "{section}"
priority = {priority}
"#
            ),
        )
        .expect("write manifest");
        std::fs::write(
            ext_dir.join("init.luau"),
            r#"
local ext = {}
function ext.render_bar(_state, _ctx)
    return ui.text("ok")
end
return ext
"#,
        )
        .expect("write script");
    }
}

#[test]
fn bar_layout_config_orders_and_filters_zones_and_falls_back_to_manifest_defaults() {
    let tmp = TempDir::new().expect("tempdir");
    install_prioritized_widgets(&tmp);

    let mut mgr = ExtensionManager::with_dirs(
        Arc::new(NoopHostBridge),
        Some(tmp.path().to_path_buf()),
        None,
    );
    assert!(mgr.discover_and_load().is_empty());

    let mgr = Arc::new(Mutex::new(mgr));
    let anchors = Arc::new(BarAnchorRegistry::new());
    let composer = LuauBarExtensions::new(mgr, anchors, ShellDispatcher::noop());

    // When bar.layout is None, fallback uses manifest section + priority ordering.
    assert_eq!(
        composer.extension_ids_for_section_with_layout(BarSection::Right, None),
        vec!["test.beta".to_owned(), "test.alpha".to_owned()]
    );
    assert_eq!(
        composer.extension_ids_for_section_with_layout(BarSection::Left, None),
        vec!["test.gamma".to_owned()]
    );

    // When bar.layout is Some(...), exact configured zone membership and ordering wins,
    // unlisted widgets are omitted, and unknown widget IDs are safely ignored.
    let layout = BarLayoutConfig {
        left: vec!["test.alpha".to_owned(), "test.missing".to_owned()],
        center_begin: Vec::new(),
        center: vec!["test.gamma".to_owned()],
        center_end: Vec::new(),
        right: vec!["test.beta".to_owned()],
    };
    assert_eq!(
        composer.extension_ids_for_section_with_layout(BarSection::Left, Some(&layout)),
        vec!["test.alpha".to_owned()]
    );
    assert_eq!(
        composer.extension_ids_for_section_with_layout(BarSection::Center, Some(&layout)),
        vec!["test.gamma".to_owned()]
    );
    assert_eq!(
        composer.extension_ids_for_section_with_layout(BarSection::Right, Some(&layout)),
        vec!["test.beta".to_owned()]
    );
    assert!(
        composer
            .extension_ids_for_section_with_layout(BarSection::CenterEnd, Some(&layout))
            .is_empty()
    );
}

fn install_right_widget(tmp: &TempDir, id: &str, label: &str) {
    let ext_dir = tmp.path().join(id);
    std::fs::create_dir_all(&ext_dir).expect("mkdir");
    std::fs::write(
        ext_dir.join("manifest.toml"),
        format!(
            r#"
id = "{id}"
name = "{id}"
version = "0.1.0"
kinds = ["bar"]
[defaults]
section = "right"
"#
        ),
    )
    .expect("write manifest");
    std::fs::write(
        ext_dir.join("init.luau"),
        format!(
            r#"
local ext = {{}}
function ext.render_bar(_state, _ctx)
    return ui.text("{label}")
end
return ext
"#
        ),
    )
    .expect("write script");
}

mod cutouts;

#[test]
fn status_bar_renders_luau_widgets_across_all_five_zones_via_bar_layout() {
    use kylver_shell_core::OutputInfo;

    use crate::bar::status_bar::{StatusBar, bar_panel_id, embedded_shell_fonts};

    let tmp = TempDir::new().expect("tempdir");
    let widgets = [
        ("test.w_left", "L", BarSection::Left),
        ("test.w_cbegin", "CB", BarSection::CenterBegin),
        ("test.w_center", "C", BarSection::Center),
        ("test.w_cend", "CE", BarSection::CenterEnd),
        ("test.w_right", "R", BarSection::Right),
    ];

    // Deliberately declare manifest `section = "right"` for all 5 widgets so placing 4 of
    // them in non-right zones via `bar.layout` verifies they still render in live `StatusBar`.
    for (id, label, _) in widgets {
        install_right_widget(&tmp, id, label);
    }

    let mut mgr = ExtensionManager::with_dirs(
        Arc::new(NoopHostBridge),
        Some(tmp.path().to_path_buf()),
        None,
    );
    let errs = mgr.discover_and_load();
    assert!(errs.is_empty(), "unexpected load errors: {errs:?}");

    let mgr = Arc::new(Mutex::new(mgr));
    let anchors = Arc::new(BarAnchorRegistry::new());
    let composer = LuauBarExtensions::new(mgr, Arc::clone(&anchors), ShellDispatcher::noop());

    let hub = ServiceHub::offline();
    let mut snap = hub.snapshot();
    snap.config.bar.layout = Some(BarLayoutConfig {
        left: vec!["test.w_left".to_owned()],
        center_begin: vec!["test.w_cbegin".to_owned()],
        center: vec!["test.w_center".to_owned()],
        center_end: vec!["test.w_cend".to_owned()],
        right: vec!["test.w_right".to_owned()],
    });

    let output = OutputInfo::new(1, "DP-1", 1440.0, 900.0, 1.0, 60_000);
    let ctx = SurfaceContext::new(
        bar_panel_id(&output.connector_name),
        Arc::new(snap),
        Some(output.clone()),
        (1440.0, 30.0),
        1.0,
        true,
    );

    let mut driver = StatusBar::for_output(&output)
        .with_zone_indicators(composer.zone_indicators_hook())
        .with_shell_fonts(embedded_shell_fonts())
        .into_driver(ctx)
        .expect("create status bar driver with 5-zone indicators");

    let _ = driver
        .step_frame(0.0, &ShellDispatcher::noop())
        .expect("initial status bar frame");
    let _ = driver
        .step_frame(1.0 / 60.0, &ShellDispatcher::noop())
        .expect("second frame delivers on_layout");

    assert_widget_positions(&anchors, widgets);
}

fn assert_widget_positions(anchors: &BarAnchorRegistry, widgets: [(&str, &str, BarSection); 5]) {
    let mut xs = Vec::new();
    for (id, _, expected_section) in widgets {
        let anchor = anchors
            .any_for_owner(id)
            .unwrap_or_else(|| panic!("expected rendered anchor for widget `{id}`"));
        assert_eq!(
            anchor.section, expected_section,
            "widget `{id}` must record configured section"
        );
        assert!(
            anchor.rect.width > 0.0,
            "widget `{id}` must have non-zero rendered width"
        );
        xs.push(anchor.rect.x);
    }
    assert!(
        xs.windows(2).all(|w| w[0] < w[1]),
        "5-zone widgets must lay out left-to-right across zones: {xs:?}"
    );
}

fn assert_opt_in_widgets_excluded(all_ids: &[String]) {
    for opt_in in [
        "kylver.clipboard",
        "kylver.emojis",
        "kylver.theme-picker",
        "kylver.wallpaper-picker",
    ] {
        assert!(
            !all_ids.iter().any(|id| id == opt_in),
            "opt-in bundled extension `{opt_in}` must be excluded by default when bar.layout is None"
        );
    }
}

#[test]
fn default_bar_config_with_all_bundled_extensions_matches_default_bundled_layout() {
    let bundled_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("extensions");

    let mut mgr =
        ExtensionManager::with_dirs(Arc::new(NoopHostBridge), Some(bundled_dir.clone()), None);
    let errs = mgr.discover_and_load();
    assert!(
        errs.is_empty(),
        "all 23 bundled extensions must load: {errs:?}"
    );
    assert_eq!(
        mgr.list_extensions().len(),
        23,
        "expected all 23 bundled extensions to be loaded"
    );

    let default_cfg = kylver_services::BarConfig::default();
    assert!(default_cfg.layout.is_none());
    let expected = BarLayoutConfig::default_bundled();

    let mgr = Arc::new(Mutex::new(mgr));
    let anchors = Arc::new(BarAnchorRegistry::new());
    let composer = LuauBarExtensions::new(mgr, anchors, ShellDispatcher::noop());

    for zone in BarZone::ALL {
        let section = bar_zone_to_section(zone);
        assert_eq!(
            composer.extension_ids_for_section_with_layout(section, default_cfg.layout.as_ref()),
            expected.zone(zone),
            "zone {zone:?} mismatch with BarConfig::default() (layout = None)"
        );
    }

    let all_ids = composer.all_bar_extension_ids_with_layout(default_cfg.layout.as_ref());
    assert_eq!(all_ids.len(), 15);
    assert_eq!(
        composer
            .extension_ids_for_section_with_layout(BarSection::Right, None)
            .first()
            .map(String::as_str),
        Some("kylver.perf"),
        "kylver.perf must be first in Right zone by default"
    );
    assert_opt_in_widgets_excluded(&all_ids);

    // A user-installed custom bar extension is preserved cleanly alongside default_bundled().
    let user_tmp = TempDir::new().expect("user tempdir");
    install_weather_widget(&user_tmp);

    let mut mgr_with_user = ExtensionManager::with_dirs(
        Arc::new(NoopHostBridge),
        Some(bundled_dir),
        Some(user_tmp.path().to_path_buf()),
    );
    let user_errs = mgr_with_user.discover_and_load();
    assert!(
        user_errs.is_empty(),
        "load errors with user ext: {user_errs:?}"
    );
    let composer_with_user = LuauBarExtensions::new(
        Arc::new(Mutex::new(mgr_with_user)),
        Arc::new(BarAnchorRegistry::new()),
        ShellDispatcher::noop(),
    );
    assert_eq!(
        composer_with_user.extension_ids_for_section_with_layout(BarSection::CenterEnd, None),
        vec![
            "kylver.capture".to_owned(),
            "kylver.indicators".to_owned(),
            "kylver.stay-awake".to_owned(),
            "acme.weather".to_owned(),
        ],
        "user custom bar extensions must be preserved alongside default_bundled()"
    );
}

fn install_weather_widget(user_tmp: &TempDir) {
    let custom_dir = user_tmp.path().join("acme.weather");
    std::fs::create_dir_all(&custom_dir).expect("mkdir custom");
    std::fs::write(
        custom_dir.join("manifest.toml"),
        r#"
id = "acme.weather"
name = "Weather"
version = "0.1.0"
kinds = ["bar"]
[defaults]
section = "center-end"
priority = 10
"#,
    )
    .expect("write custom manifest");
    std::fs::write(
        custom_dir.join("init.luau"),
        r#"
local M = {}
function M.render_bar() return ui.text("22C") end
return M
"#,
    )
    .expect("write custom script");
}

#[test]
fn luau_status_bar_dynamically_inherits_bar_glass_spec_and_font_families() {
    let mgr = Arc::new(Mutex::new(ExtensionManager::with_dirs(
        Arc::new(NoopHostBridge),
        None,
        None,
    )));
    let composer = LuauBarExtensions::new(
        mgr,
        Arc::new(BarAnchorRegistry::new()),
        ShellDispatcher::noop(),
    );
    let bar = LuauStatusBar::new("bar:DP-1", composer);

    let hub = ServiceHub::offline();
    let mut trans_snap = hub.snapshot();
    trans_snap.config.bar.background = crate::BarBackgroundMode::Transparent;
    trans_snap.theme.tokens.typography.sans = "IBM Plex Sans".to_owned();
    trans_snap.theme.tokens.typography.mono = "Fira Code".to_owned();
    trans_snap.theme.revision = 1;
    let trans_ctx = SurfaceContext::new(
        "bar:DP-1",
        Arc::new(trans_snap.clone()),
        None,
        (1440.0, BAR_HEIGHT),
        1.0,
        true,
    );
    let mut driver = ComponentPanelDriver::new(Box::new(bar), trans_ctx, ShellDispatcher::noop())
        .expect("mount LuauStatusBar");
    assert_eq!(
        driver.glass_spec(),
        PanelGlassSpec {
            blur_px: 0,
            opacity_u8: u8::MAX,
        }
    );

    let mut glassy_snap = trans_snap;
    glassy_snap.config.bar.background = crate::BarBackgroundMode::Glassy;
    glassy_snap.theme.tokens.transparency.surface_opacity = 0.72;
    glassy_snap.theme.tokens.transparency.backdrop_blur = 14.0;
    glassy_snap.theme.tokens.typography.sans = "Ubuntu".to_owned();
    glassy_snap.theme.revision = 2;
    let glassy_ctx = SurfaceContext::new(
        "bar:DP-1",
        Arc::new(glassy_snap),
        None,
        (1440.0, BAR_HEIGHT),
        1.0,
        true,
    );
    driver.on_context(&glassy_ctx);
    let meta = driver
        .step_frame(0.0, &ShellDispatcher::noop())
        .expect("step LuauStatusBar glassy")
        .expect("commit LuauStatusBar glassy");
    assert_eq!(meta.glass.blur_px, 14);
    assert!(meta.glass.opacity_u8 > 0 && meta.glass.opacity_u8 < u8::MAX);
    let (sans, _) = driver
        .cpu_runtime()
        .runtime()
        .state
        .component
        .font_families(&glassy_ctx)
        .expect("LuauStatusBar font_families");
    assert!(sans.contains("Ubuntu"));
}

#[test]
fn stalled_bar_widget_falls_back_to_stale_without_blocking_sibling() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    struct GatedBridge {
        block: AtomicBool,
        entered: Mutex<Option<mpsc::Sender<()>>>,
        release: Mutex<Option<mpsc::Receiver<()>>>,
    }
    impl kylver_luau::HostBridge for GatedBridge {
        fn compositor_call(
            &self,
            ext_id: &str,
            _method: &str,
            _params: serde_json::Value,
        ) -> kylver_luau::HostResult<serde_json::Value> {
            if ext_id == "acme.slow" && self.block.load(Ordering::Acquire) {
                if let Some(tx) = self.entered.lock().expect("entered").take() {
                    let _ = tx.send(());
                }
                if let Some(rx) = self.release.lock().expect("release").take() {
                    let _ = rx.recv_timeout(Duration::from_secs(5));
                }
            }
            Ok(serde_json::json!(["ok"]))
        }
    }

    let tmp = TempDir::new().expect("tempdir");
    let slow_dir = tmp.path().join("slow");
    let fast_dir = tmp.path().join("fast");
    std::fs::create_dir_all(&slow_dir).expect("mkdir slow");
    std::fs::create_dir_all(&fast_dir).expect("mkdir fast");
    std::fs::write(
        slow_dir.join("manifest.toml"),
        r#"
id = "acme.slow"
name = "Slow"
version = "0.1.0"
kinds = ["bar"]
capabilities = ["compositor"]
"#,
    )
    .expect("slow manifest");
    std::fs::write(
        slow_dir.join("init.luau"),
        r#"
local M = {}
function M.render_bar()
    local res = shell.compositor.workspaces()
    return ui.text("slow-" .. tostring(res[1]))
end
return M
"#,
    )
    .expect("slow script");
    std::fs::write(
        fast_dir.join("manifest.toml"),
        r#"
id = "acme.fast"
name = "Fast"
version = "0.1.0"
kinds = ["bar"]
"#,
    )
    .expect("fast manifest");
    std::fs::write(
        fast_dir.join("init.luau"),
        r#"
local M = {}
function M.render_bar()
    return ui.text("fast-ok")
end
return M
"#,
    )
    .expect("fast script");

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let bridge = Arc::new(GatedBridge {
        block: AtomicBool::new(false),
        entered: Mutex::new(Some(entered_tx)),
        release: Mutex::new(Some(release_rx)),
    });
    let mut mgr = ExtensionManager::with_dirs(bridge.clone(), Some(tmp.path().to_path_buf()), None);
    assert!(mgr.discover_and_load().is_empty());
    let shared = Arc::new(Mutex::new(mgr));
    let (disp_tx, disp_rx) = mpsc::channel();
    let composer = LuauBarExtensions::new(
        Arc::clone(&shared),
        Arc::new(BarAnchorRegistry::new()),
        ShellDispatcher::from_mpsc(disp_tx),
    )
    .with_render_wait(Duration::from_millis(30));

    let ctx = kylver_luau::MonitorCtx::default();
    assert!(matches!(
        composer.render_node("acme.slow", &ctx),
        Some(kylver_luau::ViewNode::Text { text, .. }) if text == "slow-ok"
    ));
    assert!(matches!(
        composer.render_node("acme.fast", &ctx),
        Some(kylver_luau::ViewNode::Text { text, .. }) if text == "fast-ok"
    ));

    // Gate slow widget and invalidate only its cache.
    bridge.block.store(true, Ordering::Release);
    shared
        .lock()
        .expect("lock")
        .invalidate_bar_cache("acme.slow");

    let started = Instant::now();
    let slow_node = composer.render_node("acme.slow", &ctx);
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "stalled bar widget must not block render_node past render_wait"
    );
    match slow_node.expect("last-good node") {
        kylver_luau::ViewNode::Text { text, props, .. } => {
            assert_eq!(text, "slow-ok");
            assert!(props.style.opacity.unwrap_or(1.0) <= 0.65);
        }
        other => panic!("expected preserved Text node, got {other:?}"),
    }
    entered_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("slow render entered gate");

    // Sibling bar widget still renders fresh output immediately.
    assert!(matches!(
        composer.render_node("acme.fast", &ctx),
        Some(kylver_luau::ViewNode::Text { text, .. }) if text == "fast-ok"
    ));

    bridge.block.store(false, Ordering::Release);
    let _ = release_tx.send(());
    let _ = disp_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("RequestRedraw emitted when slow worker finishes");
}

#[test]
fn bar_metadata_queries_do_not_block_when_extensions_mutex_is_held() {
    let tmp = TempDir::new().expect("tempdir");
    install_prioritized_widgets(&tmp);

    let mut mgr = ExtensionManager::with_dirs(
        Arc::new(NoopHostBridge),
        Some(tmp.path().to_path_buf()),
        None,
    );
    assert!(mgr.discover_and_load().is_empty());

    let shared = Arc::new(Mutex::new(mgr));
    let composer = LuauBarExtensions::new(
        Arc::clone(&shared),
        Arc::new(BarAnchorRegistry::new()),
        ShellDispatcher::noop(),
    );

    // Hold the manager mutex on the same thread; non-blocking queries must return cached metadata
    // immediately without deadlocking.
    let _held = shared.lock().expect("hold manager mutex");
    assert!(composer.has_bar_extensions());
    assert_eq!(
        composer.extension_ids_for_section_with_layout(BarSection::Right, None),
        vec!["test.beta".to_owned(), "test.alpha".to_owned()]
    );
    assert_eq!(
        composer.extension_ids_for_section_with_layout(BarSection::Left, None),
        vec!["test.gamma".to_owned()]
    );
}
