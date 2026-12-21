// SPDX-License-Identifier: MIT

use super::*;

fn home_snapshot() -> ShellSnapshot {
    let mut snap = ServiceHub::offline().snapshot();
    snap.launcher = Arc::new(fixture_launcher());
    Arc::make_mut(&mut snap.launcher).pins =
        PinStore::from_ids(snap.launcher.apps.iter().map(|app| app.id.clone()));
    snap.config.launcher = layout_config(LauncherLayout::StartMenu);
    snap.config.launcher.top_inset_auto = true;
    snap.config.bar.position = kylver_services::BarPosition::Top;
    snap.config.bar.floating = false;
    snap
}

fn check_frame<S>(rt: &CpuPanelRuntime<S>, height: f32) {
    let [_, top, _, h] = presented(rt, "startmenu-panel");
    assert!(
        top >= 30.0 && top + h <= height,
        "panel {top}..{} at {height}",
        top + h
    );
    assert_eq!(h, START_MENU_HEIGHT.min(height - 30.0));
    let [_, header, _, header_h] = presented(rt, "startmenu-header");
    let [_, body, _, body_h] = presented(rt, "startmenu-home-body");
    let [_, footer, _, footer_h] = presented(rt, "startmenu-footer");
    assert!(header >= top && header_h >= 70.0 && header + header_h <= body);
    assert!(body + body_h <= footer && footer + footer_h <= top + h);
    check_footer(rt, footer, footer_h);
}

fn check_footer<S>(rt: &CpuPanelRuntime<S>, footer: f32, footer_h: f32) {
    let [_, hint, _, hint_h] = presented(rt, "startmenu-footer-hint");
    assert!(hint >= footer && hint_h > 0.0 && hint + hint_h <= footer + footer_h);
    let check_button = |key: &str| {
        let [_, y, w, h] = presented(rt, key);
        assert_eq!([w, h], [30.0, 30.0], "{key}");
        assert!(y >= footer && y + h <= footer + footer_h, "{key}");
    };
    check_button(SETTINGS_BUTTON_KEY);
    for i in 0..FOOTER_POWER_ACTIONS.len() {
        check_button(&format!("startmenu-power-{i}"));
    }
}

fn check_columns<S>(rt: &CpuPanelRuntime<S>, state: &StartMenuState) {
    let [_, menu_y, _, menu_h] = presented(rt, "startmenu-menu-heading");
    let [_, pin_y, _, pin_h] = presented(rt, "startmenu-pinned-heading");
    assert_eq!([menu_y, menu_h], [pin_y, pin_h]);
    let first_row = presented(rt, &tree_row_key(&state.tree_rows[0].item_id));
    let tile = |i: usize| presented(rt, &pinned_tile_key(&state.pinned_tiles[i].item_id));
    assert_eq!(first_row[1], tile(0)[1]);

    let [x, _, width, _] = presented(rt, "startmenu-pinned-col");
    for (first, last) in [(0, 2), (3, 3)] {
        let left = tile(first)[0] - x;
        let right = x + width - tile(last)[0] - tile(last)[2];
        assert!(
            left > 0.0 && (left - right).abs() <= 1.0,
            "gutters {left}, {right}"
        );
    }
    assert!(tile(3)[1] > tile(2)[1]);
    let [_, preview, _, preview_h] = presented(rt, "startmenu-pinned-preview");
    let [_, grid, _, grid_h] = presented(rt, PINNED_VIEWPORT_KEY);
    assert!(grid <= tile(0)[1] && grid + grid_h <= preview);
    assert!(preview_h >= 32.0 && preview + preview_h <= presented(rt, "startmenu-footer")[1]);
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
        check_frame(rt, size.1);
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
        check_frame(&rt, size.1);
        check_columns(&rt, &state);
    }
}

fn viewports() -> impl Iterator<Item = ((f32, f32), f32)> {
    [(1280.0, 720.0), (1366.0, 768.0), VIEWPORT]
        .into_iter()
        .flat_map(|size| [1.0, 2.0].map(|scale| (size, scale)))
}

#[test]
fn vertical_navigation_follows_the_centered_fourth_pin_in_both_directions() {
    let mut menu = MenuPanel::visible(StartMenuState::from_snapshot(&home_snapshot()));
    menu.panel.on_keyboard_enter();
    menu.press(Key::Tab);
    menu.press(Key::Right);
    assert_eq!(menu.state().pinned_selected, 1);
    let pins = &menu.state().pinned_tiles;
    let second = menu.center(&pinned_tile_key(&pins[1].item_id));
    let fourth = menu.center(&pinned_tile_key(&pins[3].item_id));
    assert_eq!(second.0, fourth.0);
    assert!(second.1 < fourth.1);

    for (key, expected) in [(Key::Down, 3), (Key::Down, 1), (Key::Up, 3), (Key::Up, 1)] {
        menu.press(key);
        assert_eq!(menu.state().pinned_selected, expected);
    }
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
    assert!(top + height <= presented(rt, "startmenu-pinned-preview")[1]);
    check_frame(rt, 720.0);
}

#[test]
fn component_wheel_scroll_reveals_last_pin_above_the_preview() {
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
fn overflowing_pins_scroll_above_the_preview_and_footer() {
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
    let mut snap = home_snapshot();
    snap.config.launcher.pinned_layout = PinnedLayout::List;
    let state = StartMenuState::from_snapshot(&snap);
    let rt = render_component(
        StartMenu::from_state(state),
        context(snap, true),
        ShellDispatcher::noop(),
    );
    assert!(rt.runtime().find("startmenu-pinned-list").is_some());
    assert!(rt.runtime().find("startmenu-pinned-rows").is_none());
}
