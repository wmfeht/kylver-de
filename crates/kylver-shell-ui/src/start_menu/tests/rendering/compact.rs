// SPDX-License-Identifier: MIT

use super::*;
use kylver_protocol::automation::ControlState;

fn snapshot_with_font_scale(font_scale: f32) -> ShellSnapshot {
    let mut snap = ServiceHub::offline().snapshot();
    snap.launcher = Arc::new(fixture_launcher());
    Arc::make_mut(&mut snap.launcher).pins =
        PinStore::from_ids(snap.launcher.apps.iter().map(|app| app.id.clone()));
    snap.config.launcher = default_test_config();
    snap.config.launcher.top_inset_auto = true;
    snap.config.bar.position = kylver_services::BarPosition::Top;
    snap.config.bar.floating = false;
    snap.theme.tokens.typography.base_size = 12.0 * font_scale;
    snap
}

fn empty_pins_snapshot(font_scale: f32) -> ShellSnapshot {
    let mut snap = snapshot_with_font_scale(font_scale);
    Arc::make_mut(&mut snap.launcher).pins = PinStore::default();
    snap
}

fn interactive_panel(snap: &ShellSnapshot, size: (f32, f32)) -> MenuPanel {
    let state = StartMenuState::from_snapshot(snap);
    let panel = StartMenu::from_state(state)
        .with_shell_fonts(crate::bar::status_bar::embedded_shell_fonts())
        .into_rune_panel()
        .expect("interactive launcher");
    let (tx, rx) = mpsc::channel();
    let mut menu = MenuPanel {
        panel,
        dispatcher: ShellDispatcher::from_mpsc(tx),
        rx,
    };
    menu.panel.set_viewport(size, 1.0);
    menu.show();
    menu.panel.on_keyboard_enter();
    settle(&mut menu);
    menu
}

fn settle(menu: &mut MenuPanel) {
    menu.panel.cpu_runtime_mut().runtime_mut().settle_all();
    menu.frame(FRAME);
}

#[track_caller]
fn assert_inside(inner: [f32; 4], outer: [f32; 4], label: &str) {
    let tol = 1.0;
    assert!(
        inner[0] >= outer[0] - tol
            && inner[1] >= outer[1] - tol
            && inner[0] + inner[2] <= outer[0] + outer[2] + tol
            && inner[1] + inner[3] <= outer[1] + outer[3] + tol,
        "{label} {inner:?} exceeds container {outer:?}"
    );
}

#[track_caller]
fn assert_shell_bounds<S>(rt: &CpuPanelRuntime<S>, (vw, vh): (f32, f32), label: &str) {
    let panel = presented(rt, "startmenu-panel");
    assert!(panel[0] >= -0.5, "{label}: panel left {} < 0", panel[0]);
    assert!(
        panel[0] + panel[2] <= vw + 0.5,
        "{label}: panel right {} > {vw}",
        panel[0] + panel[2]
    );
    assert!(panel[1] >= 29.5, "{label}: panel top {} < 30", panel[1]);
    assert!(
        panel[1] + panel[3] <= vh + 0.5,
        "{label}: panel bottom {} > {vh}",
        panel[1] + panel[3]
    );
    let expected_w = effective_panel_width(vw);
    assert!(
        (panel[2] - expected_w).abs() <= 1.0,
        "{label}: panel width {} != {expected_w}",
        panel[2]
    );

    let header = presented(rt, "startmenu-header");
    assert_inside(header, panel, &format!("{label} header"));
    if let Some((hint, _)) = rt.runtime().presented("startmenu-shortcut-hint") {
        assert_inside(hint, header, &format!("{label} shortcut hint"));
    }

    let footer = presented(rt, "startmenu-footer");
    assert_inside(footer, panel, &format!("{label} footer"));
    let actions = presented(rt, "startmenu-footer-actions");
    assert_inside(actions, footer, &format!("{label} footer actions"));
    let hint = presented(rt, "startmenu-footer-hint");
    assert_inside(hint, footer, &format!("{label} footer hint"));
    assert!(
        hint[0] + hint[2] <= actions[0] + 1.0,
        "{label}: footer hint {hint:?} overlaps actions {actions:?}"
    );

    if let Some((desc, _)) = rt.runtime().presented("startmenu-footer-description") {
        assert_inside(desc, footer, &format!("{label} footer description"));
        assert!(
            desc[0] + desc[2] <= actions[0] + 1.0,
            "{label}: footer description {desc:?} overlaps actions {actions:?}"
        );
    }

    let lock_rect = presented(rt, LOCK_BUTTON_KEY);
    assert!(
        lock_rect[2] >= 28.0 && lock_rect[3] >= 28.0,
        "{label} {LOCK_BUTTON_KEY} size {lock_rect:?}"
    );
    assert_inside(
        lock_rect,
        [0.0, 30.0, vw, vh - 30.0],
        &format!("{label} {LOCK_BUTTON_KEY}"),
    );
    assert!(rt.runtime().presented("startmenu-all-apps-btn").is_none());
    assert!(rt.runtime().presented("startmenu-settings-btn").is_none());
    for idx in 0..5 {
        assert!(
            rt.runtime()
                .presented(&format!("startmenu-power-{idx}"))
                .is_none()
        );
    }
}

#[track_caller]
fn assert_query_bounds(menu: &MenuPanel, label: &str) {
    let rt = menu.panel.cpu_runtime();
    let header = presented(rt, "startmenu-header");
    let query = presented(rt, QUERY_FIELD_KEY);
    assert_inside(query, header, &format!("{label} query"));
    assert!(
        query[2] >= 120.0,
        "{label}: query width {} too narrow",
        query[2]
    );
    if let Some((hint, _)) = rt.runtime().presented("startmenu-shortcut-hint") {
        assert!(
            query[0] + query[2] <= hint[0] + 1.0,
            "{label}: query {query:?} overlaps shortcut hint {hint:?}"
        );
    }
}

#[track_caller]
fn assert_selected_visible(menu: &mut MenuPanel, label: &str) {
    menu.panel.observe_next_frame(1);
    menu.frame(FRAME);
    let rt = menu.panel.cpu_runtime();
    let tree = menu
        .panel
        .panel_tree(1, rt.frame_seq())
        .expect("launcher observation");
    let selected = tree
        .nodes
        .iter()
        .find(|n| n.states.contains(&ControlState::Selected))
        .unwrap_or_else(|| panic!("{label}: expected selected row"));
    let panel = presented(rt, "startmenu-panel");
    assert_inside(
        selected.bounds_logical.map(|v| v as f32),
        panel,
        &format!("{label} selected row"),
    );
}

#[test]
fn compact_helpers_cap_width_and_validate_viewport() {
    assert_eq!(effective_panel_width(640.0), 640.0);
    assert_eq!(effective_panel_width(800.0), 800.0);
    assert_eq!(effective_panel_width(960.0), 960.0);
    assert_eq!(effective_panel_width(1280.0), 960.0);
    assert_eq!(effective_panel_width(0.0), OMACAST_WIDTH);
    assert_eq!(effective_panel_width(f32::NAN), OMACAST_WIDTH);

    assert!(is_compact_width(640.0));
    assert!(is_compact_width(800.0));
    assert!(!is_compact_width(960.0));
    assert!(!is_compact_width(1024.0));
    assert!(!is_compact_width(1280.0));

    let mut state = fixture_state();
    assert!(!state.set_viewport((0.0, 480.0)));
    assert!(!state.set_viewport((f32::INFINITY, 480.0)));
    assert!(state.set_viewport((640.0, 480.0)));
    assert!(state.is_compact());
    assert!(!state.set_viewport((640.0, 480.0)));
    assert!(state.set_viewport((1024.0, 768.0)));
    assert!(!state.is_compact());
}

#[test]
fn interactive_launcher_fits_across_widths_and_text_scales() {
    let viewports = [
        (640.0, 480.0),
        (800.0, 600.0),
        (960.0, 600.0),
        (1024.0, 600.0),
        (1280.0, 720.0),
    ];
    for font_scale in [1.0_f32, 1.5_f32] {
        let snap = snapshot_with_font_scale(font_scale);
        for size in viewports {
            let label = format!("{}x{}@{font_scale}x", size.0, size.1);
            let mut menu = interactive_panel(&snap, size);
            assert_shell_bounds(menu.panel.cpu_runtime(), size, &label);
            assert_query_bounds(&menu, &label);
            assert_selected_visible(&mut menu, &label);

            let rt = menu.panel.cpu_runtime();
            let panel = presented(rt, "startmenu-panel");
            if is_compact_width(size.0) {
                assert_compact_panes(&mut menu, panel, &label);
            } else {
                assert!(
                    rt.runtime().presented("startmenu-pane-switch").is_none(),
                    "{label}: wide layout must not show compact pane switch"
                );
                let menu_col = presented(rt, "startmenu-menu-col");
                let pin_col = presented(rt, "startmenu-pinned-col");
                assert_inside(menu_col, panel, &format!("{label} menu col"));
                assert_inside(pin_col, panel, &format!("{label} pinned col"));
                assert!(
                    menu_col[0] + menu_col[2] <= pin_col[0] + 1.0,
                    "{label}: columns overlap"
                );
                let first_menu =
                    presented(rt, &tree_row_key(&rt.runtime().state.tree_rows[0].item_id));
                let first_pin = presented(
                    rt,
                    &pinned_tile_key(&rt.runtime().state.pinned_tiles[0].item_id),
                );
                assert_inside(first_menu, menu_col, &format!("{label} first menu row"));
                assert_inside(first_pin, pin_col, &format!("{label} first pin row"));
            }
        }
    }
}

#[track_caller]
fn assert_compact_panes(menu: &mut MenuPanel, panel: [f32; 4], label: &str) {
    let rt = menu.panel.cpu_runtime();
    let switch = presented(rt, "startmenu-pane-switch");
    assert_inside(switch, panel, &format!("{label} pane switch"));
    assert_inside(
        presented(rt, "startmenu-pane-browse"),
        switch,
        &format!("{label} browse tab"),
    );
    assert_inside(
        presented(rt, "startmenu-pane-pinned"),
        switch,
        &format!("{label} pinned tab"),
    );
    assert!(rt.runtime().presented("startmenu-menu-col").is_some());
    assert!(rt.runtime().presented("startmenu-pinned-col").is_none());
    let menu_col = presented(rt, "startmenu-menu-col");
    let first_menu = presented(rt, &tree_row_key(&rt.runtime().state.tree_rows[0].item_id));
    assert_inside(first_menu, menu_col, &format!("{label} first menu row"));

    // Pointer switch to Pinned.
    menu.click("startmenu-pane-pinned", FRAME);
    settle(menu);
    assert_eq!(menu.state().home_focus, HomeFocus::Pinned);
    assert!(
        menu.panel
            .cpu_runtime()
            .runtime()
            .presented("startmenu-menu-col")
            .is_none()
    );
    let pin_col = presented(menu.panel.cpu_runtime(), "startmenu-pinned-col");
    assert_inside(pin_col, panel, &format!("{label} pinned col"));
    let first_pin = presented(
        menu.panel.cpu_runtime(),
        &pinned_tile_key(&menu.state().pinned_tiles[0].item_id),
    );
    assert_inside(first_pin, pin_col, &format!("{label} first pin row"));
    let texts: Vec<String> = menu
        .panel
        .cpu_runtime()
        .runtime()
        .elements()
        .into_iter()
        .filter_map(|el| el.text)
        .collect();
    assert!(
        texts.iter().any(|t| t == "Ctrl+1"),
        "{label}: expected Ctrl+1 shortcut badge in Pinned tab"
    );
    assert_selected_visible(menu, &format!("{label} pinned"));

    // Keyboard Tab switches back to Browse.
    menu.press(Key::Tab);
    settle(menu);
    assert_eq!(menu.state().home_focus, HomeFocus::Menu);
    assert!(
        menu.panel
            .cpu_runtime()
            .runtime()
            .presented("startmenu-menu-col")
            .is_some()
    );
    assert_selected_visible(menu, &format!("{label} browse after tab"));
}

#[test]
fn component_view_caps_narrow_widths_and_shows_pane_switch() {
    for font_scale in [1.0_f32, 1.5_f32] {
        let snap = Arc::new(snapshot_with_font_scale(font_scale));
        for size in [(640.0, 480.0), (800.0, 600.0)] {
            let label = format!("component {}x{}@{font_scale}x", size.0, size.1);
            let ctx = SurfaceContext::new(START_MENU_ID, snap.clone(), None, size, 1.0, true);
            let rt = render_component(
                StartMenu::from_snapshot(&snap),
                ctx,
                ShellDispatcher::noop(),
            );
            assert_shell_bounds(&rt, size, &label);
            assert!(rt.runtime().presented("startmenu-pane-switch").is_some());
            assert!(rt.runtime().presented("startmenu-menu-col").is_some());
            assert!(rt.runtime().presented("startmenu-pinned-col").is_none());
        }
    }
}

#[test]
fn compact_session_menu_and_subfolder_back_stay_reachable() {
    for font_scale in [1.0_f32, 1.5_f32] {
        let snap = snapshot_with_font_scale(font_scale);
        let size = (640.0, 480.0);
        let label = format!("session 640x480@{font_scale}x");
        let mut menu = interactive_panel(&snap, size);

        // Enter Session subfolder in the compact menu column and back out via pointer.
        let session_idx = menu
            .state()
            .tree_rows
            .iter()
            .position(|row| row.item_id == "session")
            .expect("session row");
        menu.update(|s| {
            s.tree_selected = session_idx;
        });
        menu.press(Key::Enter);
        settle(&mut menu);
        assert!(menu.state().is_in_subfolder());
        let header_switch = presented(menu.panel.cpu_runtime(), "startmenu-pane-switch");
        let back_btn = presented(menu.panel.cpu_runtime(), "startmenu-menu-back");
        let panel = presented(menu.panel.cpu_runtime(), "startmenu-panel");
        assert_inside(back_btn, panel, &format!("{label} back button"));
        assert!(
            header_switch[0] + header_switch[2] <= back_btn[0] + 1.0,
            "{label}: pane switch overlaps subfolder back button"
        );
        menu.click("startmenu-menu-back", FRAME);
        settle(&mut menu);
        assert!(!menu.state().is_in_subfolder());

        // Browse route "session" exposes all 5 session actions cleanly.
        let _ = menu.command("show", "session");
        settle(&mut menu);
        assert_shell_bounds(menu.panel.cpu_runtime(), size, &label);
        let labels: Vec<&str> = menu
            .state()
            .browse_rows
            .iter()
            .map(|r| r.label.as_str())
            .collect();
        for expected in ["Lock", "Suspend", "Log Out", "Reboot", "Shut Down"] {
            assert!(
                labels.contains(&expected),
                "{label}: missing session action {expected} in {labels:?}"
            );
        }
        for step in 0..labels.len() {
            assert_selected_visible(&mut menu, &format!("{label} row {step}"));
            menu.press(Key::Down);
            settle(&mut menu);
        }
    }
}

#[test]
fn compact_empty_pins_disables_pinned_tab_and_resize_switches_modes() {
    let empty_snap = empty_pins_snapshot(1.0);
    let mut empty_menu = interactive_panel(&empty_snap, (640.0, 480.0));
    empty_menu.click("startmenu-pane-pinned", FRAME);
    settle(&mut empty_menu);
    assert_eq!(empty_menu.state().home_focus, HomeFocus::Menu);
    assert!(
        empty_menu
            .panel
            .cpu_runtime()
            .runtime()
            .presented("startmenu-menu-col")
            .is_some()
    );

    let snap = snapshot_with_font_scale(1.0);
    let mut menu = interactive_panel(&snap, (1280.0, 720.0));
    menu.type_text("foot");
    assert!(
        menu.panel
            .cpu_runtime()
            .runtime()
            .presented("startmenu-pane-switch")
            .is_none()
    );
    menu.panel.set_viewport((640.0, 480.0), 1.0);
    settle(&mut menu);
    assert_eq!(menu.state().query.text, "foot");
    assert_shell_bounds(menu.panel.cpu_runtime(), (640.0, 480.0), "resized search");
    menu.press(Key::Escape);
    settle(&mut menu);
    assert!(
        menu.panel
            .cpu_runtime()
            .runtime()
            .presented("startmenu-pane-switch")
            .is_some()
    );
    menu.panel.set_viewport((960.0, 600.0), 1.0);
    settle(&mut menu);
    assert!(
        menu.panel
            .cpu_runtime()
            .runtime()
            .presented("startmenu-pane-switch")
            .is_none()
    );
    assert!(
        menu.panel
            .cpu_runtime()
            .runtime()
            .presented("startmenu-pinned-col")
            .is_some()
    );
}
