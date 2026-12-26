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

fn check_frame<S>(rt: &CpuPanelRuntime<S>, height: f32, scale: f32) {
    let [_, top, _, h] = presented(rt, "startmenu-panel");
    assert!(
        top >= 30.0 && top + h <= height,
        "panel {top}..{} at {height}",
        top + h
    );
    assert_eq!(h, OMACAST_HEIGHT.min(height - 30.0));
    let [_, header, _, header_h] = presented(rt, "startmenu-header");
    let [_, body, _, body_h] = presented(rt, "startmenu-home-body");
    let [_, footer, _, footer_h] = presented(rt, "startmenu-footer");
    assert!(header >= top && header_h >= 50.0 && header + header_h <= body);
    assert!(body + body_h <= footer && footer + footer_h <= top + h);
    check_footer(rt, footer, footer_h, scale);
}

fn check_footer<S>(rt: &CpuPanelRuntime<S>, footer: f32, footer_h: f32, scale: f32) {
    let [hint_x, hint, hint_w, hint_h] = presented(rt, "startmenu-footer-hint");
    assert!(hint >= footer && hint_h > 0.0 && hint + hint_h <= footer + footer_h);
    let footer_mid = footer + footer_h * 0.5;
    let check_button = |key: &str| {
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
    };
    check_button(LOCK_BUTTON_KEY);
    let actions = presented(rt, "startmenu-footer-actions");
    assert!(hint_x + hint_w <= actions[0] + 1.0);
    if let Some((desc, _)) = rt.runtime().presented("startmenu-footer-description") {
        assert!(desc[0] + desc[2] <= actions[0] + 1.0);
    }
}

fn check_columns<S>(rt: &CpuPanelRuntime<S>, state: &StartMenuState) {
    let [_, menu_y, _, menu_h] = presented(rt, "startmenu-menu-heading");
    let [_, pin_y, _, pin_h] = presented(rt, "startmenu-pinned-heading");
    assert_eq!([menu_y, menu_h], [pin_y, pin_h]);
    let first_row = presented(rt, &tree_row_key(&state.tree_rows[0].item_id));
    let item = |i: usize| presented(rt, &pinned_tile_key(&state.pinned_tiles[i].item_id));
    assert_eq!(first_row[1], item(0)[1]);
    assert!(item(1)[1] > item(0)[1]);
    assert_eq!(item(0)[0], item(1)[0]);

    assert!(
        rt.runtime().presented("startmenu-pinned-preview").is_none(),
        "duplicate pinned preview strip must be reclaimed"
    );
    let [_, list, _, list_h] = presented(rt, PINNED_VIEWPORT_KEY);
    let [_, footer, _, _] = presented(rt, "startmenu-footer");
    assert!(list <= item(0)[1] && list + list_h <= footer);
}

#[test]
fn interactive_home_fits_below_bar_and_centers_full_and_partial_rows() {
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
        check_frame(rt, size.1, scale);
        check_columns(rt, &rt.runtime().state);
    }
}

#[test]
fn component_home_fits_below_bar_and_centers_full_and_partial_rows() {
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
        check_frame(&rt, size.1, scale);
        check_columns(&rt, &state);
    }
}

fn viewports() -> impl Iterator<Item = ((f32, f32), f32)> {
    [(1280.0, 720.0), (1366.0, 768.0), VIEWPORT]
        .into_iter()
        .flat_map(|size| [1.0, 2.0].map(|scale| (size, scale)))
}

#[test]
fn vertical_navigation_steps_through_pinned_list_rows() {
    let mut menu = MenuPanel::visible(StartMenuState::from_snapshot(&home_snapshot()));
    menu.panel.on_keyboard_enter();
    menu.press(Key::Tab);
    assert_eq!(menu.state().pinned_selected, 0);
    menu.press(Key::Down);
    assert_eq!(menu.state().pinned_selected, 1);
    menu.press(Key::Down);
    assert_eq!(menu.state().pinned_selected, 2);
    menu.press(Key::Up);
    assert_eq!(menu.state().pinned_selected, 1);
}

fn overflow_snapshot() -> ShellSnapshot {
    let mut snap = home_snapshot();
    let pins = PinStore::from_ids(snap.launcher.menu_tree.order.iter().take(13).cloned());
    Arc::make_mut(&mut snap.launcher).pins = pins;
    snap
}

fn check_visible_pin<S>(rt: &CpuPanelRuntime<S>, key: &str) {
    let [_, top, _, height] = presented(rt, PINNED_VIEWPORT_KEY);
    let [_, y, _, h] = presented(rt, key);
    assert!(
        y >= top && y + h <= top + height,
        "{key} {y}..{} outside viewport {top}..{}",
        y + h,
        top + height
    );
    assert!(top + height <= presented(rt, "startmenu-footer")[1]);
    check_frame(rt, 720.0, 1.0);
}

#[test]
fn component_wheel_scroll_reveals_last_pin_above_the_footer() {
    let snap = overflow_snapshot();
    let component = StartMenu::from_snapshot(&snap);
    let pin = component
        .state()
        .pinned_tiles
        .last()
        .expect("overflowing pins");
    let key = pinned_tile_key(&pin.item_id);
    let mut ctx = context(snap, true);
    ctx.logical_size = (1280.0, 720.0);
    let (tx, _rx) = mpsc::channel();
    let mut preview = render_component(component, ctx, ShellDispatcher::from_mpsc(tx));
    let [x, top, w, h] = presented(&preview, PINNED_VIEWPORT_KEY);
    let [_, y, _, tile_h] = presented(&preview, &key);
    assert!(y + tile_h > top + h);
    preview.pointer_scroll(x + w / 2.0, top + h / 2.0, 0.0, -120.0);
    preview
        .step_frame(FRAME, PanelGlassSpec::default())
        .expect("wheel frame");
    preview.runtime_mut().settle_all();
    preview
        .step_frame(FRAME, PanelGlassSpec::default())
        .expect("settled wheel");
    check_visible_pin(&preview, &key);
}

#[test]
fn overflowing_pins_scroll_above_the_footer() {
    let mut menu = MenuPanel::new(StartMenuState::from_snapshot(&overflow_snapshot()));
    menu.panel.set_viewport((1280.0, 720.0), 1.0);
    menu.show();
    menu.panel.on_keyboard_enter();
    assert!(menu.state().pinned_bar.overflows());
    menu.press(Key::Tab);
    menu.press(Key::PageDown);
    menu.press(Key::PageDown);
    menu.panel.cpu_runtime_mut().runtime_mut().settle_all();
    menu.frame(FRAME);

    let rt = menu.panel.cpu_runtime();
    let pins = &menu.state().pinned_tiles;
    let pin = pins.last().expect("overflowing pins");
    assert_eq!(menu.state().pinned_selected, pins.len() - 1);
    check_visible_pin(rt, &pinned_tile_key(&pin.item_id));
}

#[test]
fn component_home_honors_list_pins() {
    let snap = home_snapshot();
    let state = StartMenuState::from_snapshot(&snap);
    let rt = render_component(
        StartMenu::from_state(state),
        context(snap, true),
        ShellDispatcher::noop(),
    );
    assert!(rt.runtime().find("startmenu-pinned-list").is_some());
    assert!(rt.runtime().find("startmenu-pinned-rows").is_none());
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
        "viewport {size:?}@{scale}: panel {panel_rect:?} must open centered at {expected:?} on frame 0"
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
fn reopening_launcher_on_another_monitor_snaps_centered_on_first_frame() {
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
        let expected_h = OMACAST_HEIGHT.min(size.1 - top_inset);
        let expected_x = (size.0 - expected_w) * 0.5;
        let expected_y = top_inset + (size.1 - top_inset - expected_h) * 0.5;
        assert_snapped_launcher_frame(
            rt,
            size,
            scale,
            [expected_x, expected_y, expected_w, expected_h],
        );

        panel.set_visible(false);
    }
}
