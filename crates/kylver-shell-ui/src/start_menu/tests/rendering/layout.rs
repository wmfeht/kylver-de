use super::*;

fn home_snapshot() -> ShellSnapshot {
    let mut snap = ServiceHub::offline().snapshot();
    snap.launcher = fixture_launcher();
    snap.launcher.pins = PinStore::from_ids(snap.launcher.apps.iter().map(|app| app.id.clone()));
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
fn overflowing_pins_scroll_above_the_preview_and_footer() {
    let mut snap = home_snapshot();
    snap.launcher.pins = PinStore::from_ids(snap.launcher.menu_tree.order.iter().take(13).cloned());
    let mut ctx = context(snap.clone(), true);
    ctx.logical_size = (1280.0, 720.0);
    let (tx, _rx) = mpsc::channel();
    let preview = render_component(
        StartMenu::from_snapshot(&snap),
        ctx,
        ShellDispatcher::from_mpsc(tx),
    );
    let [_, top, _, h] = presented(&preview, PINNED_VIEWPORT_KEY);
    assert!(h < presented(&preview, "startmenu-pinned-rows")[3]);
    assert!(top + h <= presented(&preview, "startmenu-pinned-preview")[1]);
    check_frame(&preview, 720.0);

    let mut menu = MenuPanel::new(StartMenuState::from_snapshot(&snap));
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
    let [_, y, _, h] = presented(rt, &pinned_tile_key(&pin.item_id));
    assert!(y >= presented(rt, PINNED_VIEWPORT_KEY)[1]);
    assert!(y + h <= presented(rt, "startmenu-pinned-preview")[1]);
    check_frame(rt, 720.0);
}
