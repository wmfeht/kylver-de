// SPDX-License-Identifier: MIT

use std::sync::mpsc;

use kylver_luau::NoopHostBridge;
use kylver_services::ServiceHub;
use kylver_shell_core::{ComponentPanelDriver, PanelDriver};
use tempfile::TempDir;

use super::*;

fn panel_context(snap: &Arc<kylver_services::ShellSnapshot>, visible: bool) -> SurfaceContext {
    SurfaceContext::new(
        LUAU_PANEL_SURFACE_ID,
        Arc::clone(snap),
        None,
        (1440.0, 900.0),
        1.0,
        visible,
    )
}

pub(super) fn load_panels(tmp: &TempDir) -> ExtensionManager {
    let mut mgr = ExtensionManager::with_dirs(
        Arc::new(NoopHostBridge),
        Some(tmp.path().to_path_buf()),
        None,
    );
    assert!(mgr.discover_and_load().is_empty());
    mgr
}

fn audio_panel(tmp: &TempDir, body: &str) -> ExtensionManager {
    let ext_dir = tmp.path().join("quick-audio");
    std::fs::create_dir_all(&ext_dir).expect("mkdir");
    std::fs::write(
        ext_dir.join("manifest.toml"),
        r#"
id = "test.audio"
name = "Audio"
version = "0.1.0"
kinds = ["panel"]
"#,
    )
    .expect("manifest");
    std::fs::write(
        ext_dir.join("init.luau"),
        r#"
local ext = {}
function ext.render_panel(_state, _ctx)
    return ui.col({ ui.panel_hero({ title = "Audio Panel" }), ui.text("BODY") })
end
return ext
"#
        .replace("BODY", body),
    )
    .expect("script");
    load_panels(tmp)
}

#[test]
fn luau_panel_surface_renders_active_panel_and_dismisses_on_escape() {
    let tmp = TempDir::new().expect("tempdir");
    let mgr = audio_panel(&tmp, "Master 80%");

    let mgr = Arc::new(Mutex::new(mgr));
    let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
    let anchors = Arc::new(BarAnchorRegistry::new());
    let (tx, rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);

    {
        let mut p = popups.lock().expect("popups lock");
        let _ = p.request_anchored_card(
            "test.audio",
            LogicalRect::from_array([1000.0, 0.0, 40.0, 30.0]),
            (340.0, 320.0),
            (1440.0, 900.0),
            None,
            Instant::now(),
        );
    }

    let hub = ServiceHub::offline();
    let snap = Arc::new(hub.snapshot());
    let ctx = SurfaceContext::new(
        LUAU_PANEL_SURFACE_ID,
        snap,
        None,
        (1440.0, 900.0),
        1.0,
        true,
    );
    let surface = LuauPanelSurface::new(mgr, popups, anchors, dispatcher.clone());
    let mut driver = ComponentPanelDriver::new(Box::new(surface), ctx, dispatcher.clone())
        .expect("create panel driver");

    let meta = driver
        .step_frame(0.0, &dispatcher)
        .expect("step panel")
        .expect("commit");
    assert!(meta.instance_count > 0);

    driver.on_keyboard_enter();
    assert!(driver.on_key(KeyEvent::from(Key::Escape), true, false, &dispatcher));
    let _ = driver
        .step_frame(1.0 / 60.0, &dispatcher)
        .expect("step after escape");
    assert_eq!(
        rx.try_recv().expect("dismiss action"),
        ShellAction::DismissPopout
    );
}

#[test]
fn luau_panel_interior_click_does_not_dismiss_while_backdrop_click_does() {
    let tmp = TempDir::new().expect("tempdir");
    let mgr = audio_panel(&tmp, "Static body");

    let mgr = Arc::new(Mutex::new(mgr));
    let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
    let anchors = Arc::new(BarAnchorRegistry::new());
    let (tx, rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);

    let card_rect = {
        let mut p = popups.lock().expect("popups lock");
        let _ = p.request_anchored_card(
            "test.audio",
            LogicalRect::from_array([1000.0, 0.0, 40.0, 30.0]),
            (340.0, 320.0),
            (1440.0, 900.0),
            None,
            Instant::now(),
        );
        p.active().expect("active popout").kind.card_rect()
    };

    let hub = ServiceHub::offline();
    let snap = Arc::new(hub.snapshot());
    let ctx = SurfaceContext::new(
        LUAU_PANEL_SURFACE_ID,
        snap,
        None,
        (1440.0, 900.0),
        1.0,
        true,
    );
    let surface = LuauPanelSurface::new(mgr, popups, anchors, dispatcher.clone());
    let mut driver = ComponentPanelDriver::new(Box::new(surface), ctx, dispatcher.clone())
        .expect("create panel driver");
    let _ = driver
        .step_frame(0.0, &dispatcher)
        .expect("initial panel frame");

    // Click inside the panel card on non-button text -> must be absorbed, no dismiss.
    let inside_x = card_rect.x + 24.0;
    let inside_y = card_rect.y + 24.0;
    driver.on_pointer_move(inside_x, inside_y);
    driver.on_pointer_button(inside_x, inside_y, rune::PointerButton::Primary, true);
    driver.on_pointer_button(inside_x, inside_y, rune::PointerButton::Primary, false);
    let _ = driver
        .step_frame(1.0 / 60.0, &dispatcher)
        .expect("step after interior click");
    assert!(
        rx.try_recv().is_err(),
        "clicking inside Luau panel card must not dismiss popout"
    );

    // Click outside on the backdrop -> must dismiss popout.
    driver.on_pointer_move(20.0, 20.0);
    driver.on_pointer_button(20.0, 20.0, rune::PointerButton::Primary, true);
    driver.on_pointer_button(20.0, 20.0, rune::PointerButton::Primary, false);
    let _ = driver
        .step_frame(2.0 / 60.0, &dispatcher)
        .expect("step after backdrop click");
    assert_eq!(
        rx.try_recv().expect("dismiss action from backdrop"),
        ShellAction::DismissPopout
    );
}

#[test]
fn luau_hud_surface_renders_active_hud_extension_in_cpu_runtime() {
    let tmp = TempDir::new().expect("tempdir");
    let ext_dir = tmp.path().join("volume-osd");
    std::fs::create_dir_all(&ext_dir).expect("mkdir");
    std::fs::write(
        ext_dir.join("manifest.toml"),
        r#"
id = "test.osd"
name = "OSD"
version = "0.1.0"
kinds = ["hud"]
"#,
    )
    .expect("manifest");
    std::fs::write(
        ext_dir.join("init.luau"),
        r#"
local ext = {}
function ext.render_hud(_state, _ctx)
    return ui.row({ ui.text("Volume 75%"), ui.progress(0.75) })
end
return ext
"#,
    )
    .expect("script");

    let mut mgr = ExtensionManager::with_dirs(
        Arc::new(NoopHostBridge),
        Some(tmp.path().to_path_buf()),
        None,
    );
    assert!(mgr.discover_and_load().is_empty());

    let surface = LuauHudSurface::new(Arc::new(Mutex::new(mgr)), ShellDispatcher::noop());
    assert_eq!(surface.spec().keyboard_mode, KeyboardMode::None);
    assert_eq!(surface.spec().role, PanelRole::Hud);

    let hub = ServiceHub::offline();
    let snap = Arc::new(hub.snapshot());
    let ctx = SurfaceContext::new(LUAU_HUD_SURFACE_ID, snap, None, (1440.0, 900.0), 1.0, true);
    let mut driver = ComponentPanelDriver::new(Box::new(surface), ctx, ShellDispatcher::noop())
        .expect("create hud driver");
    let meta = driver
        .step_frame(0.0, &ShellDispatcher::noop())
        .expect("step hud")
        .expect("commit");
    assert!(meta.instance_count > 0);
}

fn install_render_cases(tmp: &TempDir) {
    let ext_dir = tmp.path().join("nil-panel");
    std::fs::create_dir_all(&ext_dir).expect("mkdir");
    std::fs::write(
        ext_dir.join("manifest.toml"),
        r#"
id = "test.nil"
name = "Nil"
version = "0.1.0"
kinds = ["panel"]
"#,
    )
    .expect("manifest");
    std::fs::write(
        ext_dir.join("init.luau"),
        r#"
local ext = {}
function ext.render_panel(_state, _ctx)
    return nil
end
return ext
"#,
    )
    .expect("script");

    let ok_dir = tmp.path().join("ok-panel");
    std::fs::create_dir_all(&ok_dir).expect("mkdir");
    std::fs::write(
        ok_dir.join("manifest.toml"),
        r#"
id = "test.ok"
name = "OK"
version = "0.1.0"
kinds = ["panel"]
"#,
    )
    .expect("manifest");
    std::fs::write(
        ok_dir.join("init.luau"),
        r#"
local ext = {}
function ext.render_panel(_state, _ctx)
    return ui.col({ ui.text("Visible card") })
end
return ext
"#,
    )
    .expect("script");
}

fn request_panel(popups: &Mutex<PopupCoordinator>, owner: &str) {
    let mut p = popups.lock().expect("popups");
    let _ = p.request_anchored_card(
        owner,
        LogicalRect::from_array([1200.0, 0.0, 48.0, 30.0]),
        (340.0, 320.0),
        (1440.0, 900.0),
        None,
        Instant::now(),
    );
}

fn show_empty_panel(
    driver: &mut ComponentPanelDriver,
    visible_ctx: &SurfaceContext,
    dispatcher: &ShellDispatcher,
    rx: &mpsc::Receiver<ShellAction>,
) {
    driver.set_visible(true);
    driver.on_context(visible_ctx);
    assert_eq!(driver.input_region(), Some(Vec::new()));
    let _ = driver.step_frame(0.0, dispatcher).expect("step empty");
    assert_eq!(
        driver.input_region(),
        Some(Vec::new()),
        "empty luau-panel must remain click-through"
    );
    assert_eq!(
        rx.try_recv().expect("self-dismiss action"),
        ShellAction::DismissPopout
    );
}

#[test]
fn luau_panel_empty_or_unrenderable_popup_is_click_through_and_self_dismisses() {
    let tmp = TempDir::new().expect("tempdir");
    install_render_cases(&tmp);
    let mgr = load_panels(&tmp);

    let mgr = Arc::new(Mutex::new(mgr));
    let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
    let anchors = Arc::new(BarAnchorRegistry::new());
    let (tx, rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);

    let hub = ServiceHub::offline();
    let snap = Arc::new(hub.snapshot());
    let hidden_ctx = panel_context(&snap, false);
    let surface = LuauPanelSurface::new(
        Arc::clone(&mgr),
        Arc::clone(&popups),
        Arc::clone(&anchors),
        dispatcher.clone(),
    );
    let mut driver =
        ComponentPanelDriver::new(Box::new(surface), hidden_ctx.clone(), dispatcher.clone())
            .expect("create panel driver");

    // 1. Initially hidden -> empty click-through input region.
    assert_eq!(driver.input_region(), Some(Vec::new()));

    // 2. Visible with NO active popout in PopupCoordinator -> empty click-through + self-dismiss.
    let visible_ctx = panel_context(&snap, true);
    show_empty_panel(&mut driver, &visible_ctx, &dispatcher, &rx);
    // 3. Valid popup -> full-surface input region (`None`) after frame commit so backdrop clicks work.
    request_panel(&popups, "test.ok");
    driver.on_context(&visible_ctx);
    let _ = driver.step_frame(1.0 / 60.0, &dispatcher).expect("step ok");
    assert_eq!(
        driver.input_region(),
        None,
        "active rendered popup with backdrop must use full-surface input region"
    );

    // 4. Hide and re-show with an extension whose render_panel returns `nil`:
    //    stale elements from `test.ok` must NOT leak a blocking input region even BEFORE step_frame!
    driver.set_visible(false);
    driver.on_context(&hidden_ctx);
    assert_eq!(driver.input_region(), Some(Vec::new()));

    request_panel(&popups, "test.nil");
    driver.set_visible(true);
    driver.on_context(&visible_ctx);
    assert_eq!(
        driver.input_region(),
        Some(Vec::new()),
        "re-showing must stay click-through until the new popup actually renders"
    );
    let _ = driver
        .step_frame(2.0 / 60.0, &dispatcher)
        .expect("step nil panel");
    assert_eq!(
        driver.input_region(),
        Some(Vec::new()),
        "popup whose render_panel returns nil must stay click-through"
    );
    assert_eq!(
        rx.try_recv().expect("self-dismiss nil panel"),
        ShellAction::DismissPopout
    );

    // 5. Unknown owner_id (reproducing the pre-fix tray `manage` / `dbusmenu` bug) also
    //    stays click-through and self-dismisses instead of trapping clicks forever.
    request_panel(&popups, "nonexistent.owner");
    driver.on_context(&visible_ctx);
    let _ = driver
        .step_frame(3.0 / 60.0, &dispatcher)
        .expect("step unknown owner");
    assert_eq!(driver.input_region(), Some(Vec::new()));
    assert_eq!(
        rx.try_recv().expect("self-dismiss unknown owner"),
        ShellAction::DismissPopout
    );
}

fn open_tray_manage(
    mgr: &Mutex<ExtensionManager>,
    popups: &Mutex<PopupCoordinator>,
    rx: &mpsc::Receiver<ShellAction>,
    driver: &ComponentPanelDriver,
) {
    // 1. Hovering the tray drawer must NOT open luau-panel or block clicks.
    {
        let mut m = mgr.lock().expect("mgr lock");
        m.dispatch_action(
            "kylver.tray",
            "hover_change",
            serde_json::json!({ "hovered": true }),
        )
        .expect("hover enter");
        m.dispatch_action(
            "kylver.tray",
            "hover_change",
            serde_json::json!({ "hovered": false }),
        )
        .expect("hover leave");
    }
    assert!(popups.lock().expect("popups").active().is_none());
    assert!(rx.try_recv().is_err());
    assert_eq!(driver.input_region(), Some(Vec::new()));

    // 2. Clicking the tray chevron (`toggle_manage`) opens `kylver.tray` with sub-panel `manage`.
    {
        let mut m = mgr.lock().expect("mgr lock");
        m.dispatch_action(
            "kylver.tray",
            "toggle_manage",
            serde_json::json!({ "monitor": "DP-1" }),
        )
        .expect("toggle_manage open");
    }
    assert_eq!(
        popups.lock().expect("popups").active_popout_owner(),
        Some("kylver.tray")
    );
    assert_eq!(
        popups.lock().expect("popups").active_content_panel_id(),
        Some("manage")
    );
    assert_eq!(
        rx.try_recv().expect("ShowPanel"),
        ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned())
    );
    assert_eq!(
        rx.try_recv().expect("RequestRedraw"),
        ShellAction::RequestRedraw
    );
}

fn check_tray_backdrop(
    driver: &mut ComponentPanelDriver,
    visible_ctx: &SurfaceContext,
    dispatcher: &ShellDispatcher,
    rx: &mpsc::Receiver<ShellAction>,
) {
    driver.set_visible(true);
    driver.on_context(visible_ctx);
    let meta = driver
        .step_frame(0.0, dispatcher)
        .expect("render tray manage panel")
        .expect("commit frame");
    assert!(meta.instance_count > 0);
    assert_eq!(
        driver.input_region(),
        None,
        "rendered tray manage popup must accept backdrop + card input"
    );
    assert!(
        rx.try_recv().is_err(),
        "valid tray manage render must not self-dismiss"
    );

    // 4. Clicking outside the tray card hits `luau-panel-backdrop` and emits DismissPopout!
    driver.on_pointer_move(20.0, 20.0);
    driver.on_pointer_button(20.0, 20.0, rune::PointerButton::Primary, true);
    driver.on_pointer_button(20.0, 20.0, rune::PointerButton::Primary, false);
    let _ = driver
        .step_frame(1.0 / 60.0, dispatcher)
        .expect("step after backdrop click");
    assert_eq!(
        rx.try_recv().expect("backdrop DismissPopout"),
        ShellAction::DismissPopout
    );
}

#[test]
fn bundled_kylver_tray_manage_and_backdrop_dismiss_restore_click_through() {
    let bundled_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions");
    let hub = ServiceHub::offline();
    let (tx, rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
    let anchors = Arc::new(BarAnchorRegistry::new());
    let bridge = Arc::new(
        kylver_shell_core::RealHostBridge::new(
            hub.clone(),
            dispatcher.clone(),
            Arc::clone(&popups),
        )
        .with_bar_anchors(Arc::clone(&anchors)),
    );

    let mut mgr = ExtensionManager::with_dirs(bridge.clone(), Some(bundled_dir), None);
    let _ = mgr.discover_and_load();
    assert!(
        mgr.extension_manifest("kylver.tray").is_some(),
        "bundled kylver.tray extension must load"
    );
    bridge.refresh_modal_cache_from(&mgr);
    let mgr = Arc::new(Mutex::new(mgr));
    bridge.attach_extensions(&mgr);
    // Drain any startup actions emitted by unrelated bundled extensions during init.
    while rx.try_recv().is_ok() {}

    anchors.record(kylver_shell_core::BarWidgetAnchor {
        owner_id: "kylver.tray".to_owned(),
        monitor_name: "DP-1".to_owned(),
        monitor_global_id: Some(1),
        section: kylver_shell_core::BarSection::Right,
        order: 0,
        rect: LogicalRect::from_array([1280.0, 0.0, 48.0, 30.0]),
        has_panel: true,
    });

    let snap = Arc::new(hub.snapshot());
    let hidden_ctx = panel_context(&snap, false);
    let surface = LuauPanelSurface::new(
        Arc::clone(&mgr),
        Arc::clone(&popups),
        Arc::clone(&anchors),
        dispatcher.clone(),
    );
    let mut driver =
        ComponentPanelDriver::new(Box::new(surface), hidden_ctx.clone(), dispatcher.clone())
            .expect("create panel driver");
    assert_eq!(driver.input_region(), Some(Vec::new()));

    open_tray_manage(&mgr, &popups, &rx, &driver);
    // 3. LuauPanelSurface renders the real `kylver.tray` Manage Tray card (NOT an empty trap!)
    //    and activates full-surface input region so outside clicks hit `luau-panel-backdrop`.
    let visible_ctx = panel_context(&snap, true);
    check_tray_backdrop(&mut driver, &visible_ctx, &dispatcher, &rx);
    // 5. Hiding after DismissPopout restores empty click-through input region.
    let _ = popups.lock().expect("popups").dismiss();
    driver.set_visible(false);
    driver.on_context(&hidden_ctx);
    assert_eq!(
        driver.input_region(),
        Some(Vec::new()),
        "dismissed tray popup must restore empty click-through input region"
    );

    hub.stop();
}

#[test]
fn luau_panel_blur_rect_tracks_active_card_and_clears_when_empty() {
    let tmp = TempDir::new().expect("tempdir");
    let mgr = Arc::new(Mutex::new(audio_panel(&tmp, "Master 80%")));
    let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
    let anchors = Arc::new(BarAnchorRegistry::new());
    let dispatcher = ShellDispatcher::noop();
    let hub = ServiceHub::offline();
    hub.apply_theme_toml("roundness = 1.0\n")
        .expect("rounded theme");
    let snap = Arc::new(hub.snapshot());

    let surface = LuauPanelSurface::new(mgr, Arc::clone(&popups), anchors, dispatcher.clone());
    let mut driver = ComponentPanelDriver::new(
        Box::new(surface),
        panel_context(&snap, false),
        dispatcher.clone(),
    )
    .expect("panel driver");
    assert_eq!(driver.blur_rect(), None);

    {
        let mut p = popups.lock().expect("popups");
        let _ = p.request_anchored_card(
            "test.audio",
            LogicalRect::from_array([1000.0, 0.0, 40.0, 30.0]),
            (340.0, 320.0),
            (1440.0, 900.0),
            None,
            Instant::now(),
        );
    }
    driver.set_visible(true);
    driver.on_context(&panel_context(&snap, true));
    let _ = driver.step_frame(0.0, &dispatcher).expect("step popup");

    let blur = driver
        .blur_rect()
        .expect("visible luau-panel must report card blur_rect");
    assert!(blur.width > 0 && blur.width < 1440);
    assert!(blur.height > 0 && blur.height < 900);
    assert!(blur.corner_radius_px > 0);

    let _ = popups.lock().expect("popups").dismiss();
    driver.set_visible(false);
    driver.on_context(&panel_context(&snap, false));
    assert_eq!(driver.blur_rect(), None);
}

fn open_test_subpanel(popups: &Mutex<PopupCoordinator>, content: Option<&str>, anchor_x: f32) {
    let mut p = popups.lock().expect("popups");
    let _ = p.request_popout_with_content_id(
        PopoutKind::Card(PopupCardSpec {
            owner_id: "test.audio".to_owned(),
            panel_id: LUAU_PANEL_SURFACE_ID.to_owned(),
            section: kylver_shell_core::BarSection::Right,
            anchor_rect: LogicalRect::from_array([anchor_x, 0.0, 40.0, 30.0]),
            size: (320.0, 280.0),
            max_height: None,
            bar_edge: kylver_shell_core::BarEdge::Top,
            bar_thickness: 30.0,
            gaps_out: 8.0,
            monitor_size: (1440.0, 900.0),
            monitor_global_id: None,
            outside_click_dismiss: true,
        }),
        content.map(str::to_owned),
        false,
        Instant::now(),
    );
}

fn has_card_key(driver: &ComponentPanelDriver, key: &str) -> bool {
    driver
        .cpu_runtime()
        .runtime()
        .elements()
        .iter()
        .any(|el| el.key.as_deref() == Some(key))
}

#[test]
fn luau_panel_switch_invalidates_input_region_blur_and_isolates_subpanel_keys() {
    let tmp = TempDir::new().expect("tempdir");
    let mgr = Arc::new(Mutex::new(audio_panel(&tmp, "Widget Content")));
    let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
    let anchors = Arc::new(BarAnchorRegistry::new());
    let dispatcher = ShellDispatcher::noop();
    let hub = ServiceHub::offline();
    hub.apply_theme_toml("roundness = 1.0\n")
        .expect("rounded theme");
    let snap = Arc::new(hub.snapshot());

    let surface = LuauPanelSurface::new(mgr, Arc::clone(&popups), anchors, dispatcher.clone());
    let mut driver = ComponentPanelDriver::new(
        Box::new(surface),
        panel_context(&snap, false),
        dispatcher.clone(),
    )
    .expect("panel driver");

    open_test_subpanel(&popups, Some("first"), 200.0);
    driver.set_visible(true);
    driver.on_context(&panel_context(&snap, true));
    let _ = driver.step_frame(0.0, &dispatcher).expect("first frame");
    let first_blur = driver.blur_rect().expect("first blur rect");
    assert_eq!(driver.input_region(), None);
    assert!(has_card_key(&driver, "luau-panel-card:test.audio:first"));

    open_test_subpanel(&popups, Some("second"), 1000.0);
    assert_eq!(driver.input_region(), Some(Vec::new()));
    assert_eq!(driver.blur_rect(), None);

    driver.on_context(&panel_context(&snap, true));
    let _ = driver.step_frame(0.0, &dispatcher).expect("second frame");
    let second_blur = driver.blur_rect().expect("second blur rect");
    assert_eq!(driver.input_region(), None);
    assert!(second_blur.x > first_blur.x);
    assert!(has_card_key(&driver, "luau-panel-card:test.audio:second"));
}
