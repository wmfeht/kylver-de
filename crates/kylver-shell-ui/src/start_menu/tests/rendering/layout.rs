// SPDX-License-Identifier: MIT

use super::*;

fn home_snapshot() -> ShellSnapshot {
    let mut snap = ServiceHub::offline().snapshot();
    snap.launcher = Arc::new(fixture_launcher());
    Arc::make_mut(&mut snap.launcher).pins =
        PinStore::from_ids(snap.launcher.apps.iter().map(|app| app.id.clone()));
    snap.config.launcher = default_test_config();
    snap.config.launcher.top_inset_auto = true;
    snap.config.bar.position = kylver_services::BarPosition::Top;
    snap.config.bar.floating = false;
    snap
}

fn check_frame<S>(rt: &CpuPanelRuntime<S>, height: f32, scale: f32, expected_h: f32) {
    let [_, top, _, h] = presented(rt, "startmenu-panel");
    assert!(
        top >= 30.0 && top + h <= height,
        "panel {top}..{} at {height}",
        top + h
    );
    let expected_top = PanelAnchor::new(height, 30.0).top_for_height(expected_h);
    assert!(
        (top - expected_top).abs() <= 1.0,
        "panel top {top} != anchored {expected_top}"
    );
    let top_gap = top - 30.0;
    let bottom_gap = (height - PANEL_BOTTOM_MARGIN) - (top + h);
    assert!(
        (top_gap - bottom_gap).abs() <= 2.0,
        "panel must open vertically centered in usable area: top_gap={top_gap}, bottom_gap={bottom_gap}"
    );
    assert!((h - expected_h).abs() <= 1.0, "panel h {h} != {expected_h}");
    let [_, header, _, header_h] = presented(rt, "startmenu-header");
    let [_, body, _, body_h] = presented(rt, "startmenu-home-body");
    let [_, footer, _, footer_h] = presented(rt, "startmenu-footer");
    assert!(header >= top && header_h >= 50.0 && header + header_h <= body + 1.0);
    assert!(body + body_h <= footer + 1.0 && footer + footer_h <= top + h + 1.0);
    check_footer(rt, footer, footer_h, scale);
}

fn check_footer<S>(rt: &CpuPanelRuntime<S>, footer: f32, footer_h: f32, scale: f32) {
    let [hint_x, hint, hint_w, hint_h] = presented(rt, "startmenu-footer-hint");
    assert!(hint >= footer && hint_h > 0.0 && hint + hint_h <= footer + footer_h);
    let footer_mid = footer + footer_h * 0.5;
    for key in [
        SETTINGS_BUTTON_KEY,
        LOCK_BUTTON_KEY,
        SUSPEND_BUTTON_KEY,
        LOGOUT_BUTTON_KEY,
        REBOOT_BUTTON_KEY,
        SHUTDOWN_BUTTON_KEY,
    ] {
        let [x, y, w, h] = presented(rt, key);
        assert!(w >= 28.0 && h >= 28.0, "{key} size [{w}, {h}]");
        assert!(y >= footer && y + h <= footer + footer_h, "{key}");
        let mid = y + h * 0.5;
        assert!(
            (mid - footer_mid).abs() <= 1.0,
            "{key} center {mid} not aligned with footer center {footer_mid}"
        );
        let scaled = [x * scale, y * scale, w * scale, h * scale];
        let icon = rt
            .instances()
            .iter()
            .rfind(|inst| is_icon_inside(inst, scaled))
            .unwrap_or_else(|| panic!("{key} renders an icon"));
        let icon_mid = (icon.rect[1] + icon.rect[3] * 0.5) / scale;
        assert!(
            (icon_mid - footer_mid).abs() <= 1.0,
            "{key} icon center {icon_mid} not aligned with footer center {footer_mid}"
        );
    }
    let actions = presented(rt, "startmenu-footer-actions");
    assert!(hint_x + hint_w <= actions[0] + 1.0);
}

fn check_shelf_grid<S>(rt: &CpuPanelRuntime<S>, state: &StartMenuState) {
    assert!(rt.runtime().presented("startmenu-pinned-heading").is_none());
    assert!(rt.runtime().presented("startmenu-pinned-meta").is_none());
    assert!(rt.runtime().presented("startmenu-edit-pins-btn").is_none());
    assert!(state.pinned_tiles.len() <= MAX_SHELF_SLOTS);
    let item = |i: usize| presented(rt, &pinned_tile_key(&state.pinned_tiles[i].item_id));
    if state.pinned_tiles.len() >= 2 {
        assert!((item(0)[1] - item(1)[1]).abs() <= 0.5);
        assert!(item(1)[0] > item(0)[0]);
    }
    if state.pinned_tiles.len() > SHELF_COLUMNS {
        assert!(item(SHELF_COLUMNS)[1] > item(0)[1]);
        assert!((item(SHELF_COLUMNS)[0] - item(0)[0]).abs() <= 0.5);
    }
    let [_, shelf_top, _, shelf_h] = presented(rt, SHELF_CONTAINER_KEY);
    let [_, footer, _, _] = presented(rt, "startmenu-footer");
    assert!(shelf_top <= item(0)[1] + 0.5 && shelf_top + shelf_h <= footer + 0.5);
}

#[test]
fn interactive_home_fits_below_bar_and_renders_five_column_shelf() {
    let snap = home_snapshot();
    let mut panel = StartMenu::from_snapshot(&snap)
        .with_shell_fonts(crate::bar::status_bar::embedded_shell_fonts())
        .into_rune_panel()
        .expect("interactive launcher");
    let (tx, _rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    panel.set_visible(true);
    for (size, scale) in viewports() {
        panel.set_viewport(size, scale);
        panel.step_frame(FRAME, &dispatcher).expect("layout");
        panel.cpu_runtime_mut().runtime_mut().settle_all();
        panel
            .step_frame(FRAME, &dispatcher)
            .expect("settled layout");
        let rt = panel.cpu_runtime();
        let expected_h = rt.runtime().state.desired_panel_height(size.1);
        check_frame(rt, size.1, scale, expected_h);
        check_shelf_grid(rt, &rt.runtime().state);
    }
}

#[test]
fn component_home_fits_below_bar_and_renders_five_column_shelf() {
    let snap = Arc::new(home_snapshot());
    let state = StartMenuState::from_snapshot(&snap);
    for (size, scale) in viewports() {
        let ctx = SurfaceContext::new(START_MENU_ID, snap.clone(), None, size, scale, true);
        let (tx, _rx) = mpsc::channel();
        let rt = render_component(
            StartMenu::from_snapshot(&snap),
            ctx,
            ShellDispatcher::from_mpsc(tx),
        );
        check_frame(&rt, size.1, scale, state.desired_panel_height(size.1));
        check_shelf_grid(&rt, &state);
    }
}

fn viewports() -> impl Iterator<Item = ((f32, f32), f32)> {
    [(1280.0, 720.0), (1366.0, 768.0), VIEWPORT]
        .into_iter()
        .flat_map(|size| [1.0, 2.0].map(|scale| (size, scale)))
}

#[test]
fn horizontal_and_vertical_navigation_step_across_shelf_slots() {
    let mut snap = home_snapshot();
    let apps: Vec<DesktopApp> = (1..=10)
        .map(|n| {
            sample_app(
                &format!("slot-{n}"),
                &format!("Slot {n}"),
                &format!("slot-{n}"),
                &[],
            )
        })
        .collect();
    let menu_tree = build_kylver_menu_tree(&apps, kylver_services::bundled_preset_names());
    Arc::make_mut(&mut snap.launcher).apps = apps;
    Arc::make_mut(&mut snap.launcher).menu_tree = menu_tree;
    Arc::make_mut(&mut snap.launcher).pins =
        PinStore::from_ids((1..=10).map(|n| format!("apps.slot-{n}")));

    let mut menu = MenuPanel::visible(StartMenuState::from_snapshot(&snap));
    menu.panel.on_keyboard_enter();
    assert_eq!(menu.state().pinned_selected, 0);
    menu.press(Key::Right);
    assert_eq!(menu.state().pinned_selected, 1);
    menu.press(Key::Down);
    assert_eq!(menu.state().pinned_selected, 6);
    menu.press(Key::Up);
    assert_eq!(menu.state().pinned_selected, 1);
    menu.press(Key::Left);
    assert_eq!(menu.state().pinned_selected, 0);
}

fn assert_snapped_launcher_frame<S>(
    rt: &CpuPanelRuntime<S>,
    size: (f32, f32),
    scale: f32,
    expected: [f32; 4],
) {
    let [expected_x, expected_y, _, expected_h] = expected;
    let panel_rect = presented(rt, "startmenu-panel");
    assert!(
        same_rect(panel_rect, expected),
        "viewport {size:?}@{scale}: panel {panel_rect:?} must open anchored at {expected:?} on frame 0"
    );
    let scrim_rect = presented(rt, "startmenu-scrim");
    assert!(
        same_rect(scrim_rect, [0.0, 0.0, size.0, size.1]),
        "viewport {size:?}@{scale}: scrim {scrim_rect:?} must cover full output on frame 0"
    );
    let header_rect = presented(rt, "startmenu-header");
    assert!(
        (header_rect[0] - expected_x).abs() <= 1.0 && (header_rect[1] - expected_y).abs() <= 1.0,
        "viewport {size:?}@{scale}: header {header_rect:?} must align with panel origin ({expected_x}, {expected_y}) on frame 0"
    );
    let footer_rect = presented(rt, "startmenu-footer");
    assert!(
        (footer_rect[0] - expected_x).abs() <= 1.0
            && (footer_rect[1] + footer_rect[3] - (expected_y + expected_h)).abs() <= 1.0,
        "viewport {size:?}@{scale}: footer {footer_rect:?} must align with panel bottom on frame 0"
    );
}

#[test]
fn reopening_launcher_on_another_monitor_snaps_top_anchored_on_first_frame() {
    let snap = home_snapshot();
    let mut panel = StartMenu::from_snapshot(&snap)
        .with_shell_fonts(crate::bar::status_bar::embedded_shell_fonts())
        .into_rune_panel()
        .expect("interactive launcher");
    let (tx, _rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);

    let cases = [
        ((1920.0, 1080.0), 1.0),
        ((2560.0, 1440.0), 1.0),
        ((1280.0, 720.0), 1.5),
        ((800.0, 600.0), 1.0),
        ((2560.0, 1440.0), 1.0),
    ];

    for (size, scale) in cases {
        panel.set_viewport(size, scale);
        let _ = panel
            .on_command("show", &[], &dispatcher)
            .expect("show launcher");
        panel.set_visible(true);
        let _ = panel
            .step_frame(FRAME, &dispatcher)
            .expect("first frame after reopen");

        let rt = panel.cpu_runtime();
        let top_inset = rt.runtime().state.effective_top_inset().max(0.0);
        let expected_w = effective_panel_width(size.0);
        let expected_h = rt.runtime().state.desired_panel_height(size.1);
        let expected_x = (size.0 - expected_w) * 0.5;
        let expected_y = PanelAnchor::new(size.1, top_inset).top_for_height(expected_h);
        assert_snapped_launcher_frame(
            rt,
            size,
            scale,
            [expected_x, expected_y, expected_w, expected_h],
        );

        panel.set_visible(false);
    }
}
