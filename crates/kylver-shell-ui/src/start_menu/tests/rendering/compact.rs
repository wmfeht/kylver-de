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
    let footer = presented(rt, "startmenu-footer");
    assert_inside(footer, panel, &format!("{label} footer"));
    let actions = presented(rt, "startmenu-footer-actions");
    assert_inside(actions, footer, &format!("{label} footer actions"));
    if let Some((hint, _)) = rt.runtime().presented("startmenu-footer-hint") {
        assert_inside(hint, footer, &format!("{label} footer hint"));
        assert!(
            hint[0] + hint[2] <= actions[0] + 1.0,
            "{label}: footer hint {hint:?} overlaps actions {actions:?}"
        );
    }
    if let Some((title, _)) = rt.runtime().presented("startmenu-footer-title") {
        assert_inside(title, footer, &format!("{label} footer title"));
        assert!(
            title[0] + title[2] <= actions[0] + 1.0,
            "{label}: footer title {title:?} overlaps actions {actions:?}"
        );
    }

    let all_keys = [
        SETTINGS_BUTTON_KEY,
        LOCK_BUTTON_KEY,
        SUSPEND_BUTTON_KEY,
        LOGOUT_BUTTON_KEY,
        REBOOT_BUTTON_KEY,
        SHUTDOWN_BUTTON_KEY,
    ];
    let mut prev_right: Option<f32> = None;
    for key in all_keys {
        let rect = presented(rt, key);
        assert!(
            rect[2] >= 28.0 && rect[3] >= 28.0,
            "{label} {key} size {rect:?}"
        );
        assert_inside(rect, actions, &format!("{label} {key} in actions"));
        assert_inside(rect, [0.0, 30.0, vw, vh - 30.0], &format!("{label} {key}"));
        if let Some(pr) = prev_right {
            assert!(
                rect[0] >= pr - 0.5,
                "{label} {key} overlaps previous footer button"
            );
        }
        prev_right = Some(rect[0] + rect[2]);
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
    if let Some((btn, _)) = rt.runtime().presented(ALL_APPS_BUTTON_KEY) {
        assert!(
            query[0] + query[2] <= btn[0] + 1.0,
            "{label}: query {query:?} overlaps All apps button {btn:?}"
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
    assert_eq!(effective_panel_width(800.0), SHELF_WIDTH);
    assert_eq!(effective_panel_width(960.0), SHELF_WIDTH);
    assert_eq!(effective_panel_width(1280.0), SHELF_WIDTH);
    assert_eq!(effective_panel_width(0.0), SHELF_WIDTH);
    assert_eq!(effective_panel_width(f32::NAN), SHELF_WIDTH);

    assert!(is_compact_width(480.0));
    assert!(!is_compact_width(640.0));
    assert!(!is_compact_width(800.0));
    assert!(!is_compact_width(960.0));
    assert!(!is_compact_width(1280.0));

    let mut state = fixture_state();
    assert!(!state.set_viewport((0.0, 480.0)));
    assert!(!state.set_viewport((f32::INFINITY, 480.0)));
    assert!(state.set_viewport((480.0, 480.0)));
    assert!(state.is_compact());
    assert!(!state.set_viewport((480.0, 480.0)));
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
            let shelf = presented(rt, SHELF_CONTAINER_KEY);
            assert_inside(shelf, panel, &format!("{label} shelf"));
            let first_pin = presented(
                rt,
                &pinned_tile_key(&rt.runtime().state.pinned_tiles[0].item_id),
            );
            assert_inside(first_pin, shelf, &format!("{label} first pin tile"));
        }
    }
}

#[test]
fn component_view_caps_narrow_widths_and_centers_shelf() {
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
            assert!(rt.runtime().presented(SHELF_CONTAINER_KEY).is_some());
            assert!(rt.runtime().presented(ALL_APPS_BUTTON_KEY).is_some());
        }
    }
}

#[test]
fn compact_session_menu_stays_reachable_via_all_apps_and_route() {
    for font_scale in [1.0_f32, 1.5_f32] {
        let snap = snapshot_with_font_scale(font_scale);
        let size = (640.0, 480.0);
        let label = format!("session 640x480@{font_scale}x");
        let mut menu = interactive_panel(&snap, size);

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
fn empty_pins_prompt_and_resize_keep_query_and_shelf_stable() {
    let empty_snap = empty_pins_snapshot(1.0);
    let empty_menu = interactive_panel(&empty_snap, (640.0, 480.0));
    assert!(
        empty_menu
            .panel
            .cpu_runtime()
            .runtime()
            .presented("startmenu-pinned-empty")
            .is_some()
    );
    assert_shell_bounds(empty_menu.panel.cpu_runtime(), (640.0, 480.0), "empty 640");

    let snap = snapshot_with_font_scale(1.0);
    let mut menu = interactive_panel(&snap, (1280.0, 720.0));
    menu.type_text("foot");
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
            .presented(SHELF_CONTAINER_KEY)
            .is_some()
    );
    menu.panel.set_viewport((960.0, 600.0), 1.0);
    settle(&mut menu);
    assert_shell_bounds(menu.panel.cpu_runtime(), (960.0, 600.0), "resized 960");
}

#[test]
fn narrow_640_footer_with_long_app_name_keeps_keycaps_and_six_actions_clear() {
    for (roundness, mono) in [(1.0_f32, "Inter"), (0.0_f32, "FiraCode Nerd Font")] {
        let mut snap = snapshot_with_font_scale(1.0);
        snap.theme.tokens.roundness = roundness;
        snap.theme.tokens.typography.sans = mono.to_owned();
        snap.theme.tokens.typography.mono = mono.to_owned();
        if let Some(first) = Arc::make_mut(&mut snap.launcher).apps.first_mut() {
            first.name = "Visual Studio Code - Insiders Edition (Wayland Nightly)".to_owned();
        }
        Arc::make_mut(&mut snap.launcher).menu_tree =
            build_kylver_menu_tree(&snap.launcher.apps, kylver_services::bundled_preset_names());
        let label = format!("narrow-640 roundness={roundness} font={mono}");
        let menu = interactive_panel(&snap, (640.0, 480.0));
        let rt = menu.panel.cpu_runtime();
        assert_shell_bounds(rt, (640.0, 480.0), &label);

        let title = presented(rt, "startmenu-footer-title");
        let hint = presented(rt, "startmenu-footer-hint");
        let actions = presented(rt, "startmenu-footer-actions");
        assert!(
            title[0] + title[2] <= hint[0] + 0.5,
            "{label}: truncated title {title:?} overlaps keycaps {hint:?}"
        );
        assert!(
            hint[0] + hint[2] <= actions[0] - 4.0,
            "{label}: keycaps {hint:?} collide with system actions {actions:?}"
        );

        let els = rt.runtime().elements();
        let hint_el = els
            .iter()
            .find(|el| !el.exiting && el.key.as_deref() == Some("startmenu-footer-hint"))
            .expect("footer hint cluster");
        assert_eq!(hint_el.label.as_deref(), Some("↵ Open · Alt+←→ Move"));

        let panel_el = els
            .iter()
            .find(|el| !el.exiting && el.key.as_deref() == Some("startmenu-panel"))
            .expect("panel");
        let tile_el = els
            .iter()
            .find(|el| {
                !el.exiting
                    && el.key.as_deref()
                        == Some(
                            pinned_tile_key(&rt.runtime().state.pinned_tiles[0].item_id).as_str(),
                        )
            })
            .expect("first tile");
        if roundness == 0.0 {
            assert_eq!((panel_el.radius, tile_el.radius), (0.0, 0.0));
        } else {
            assert!(panel_el.radius > 0.0 && tile_el.radius > 0.0);
        }
    }
}

#[test]
fn narrow_640_command_mode_scaled_monospace_drops_secondary_hints_without_collision() {
    for (font_scale, roundness, font) in [
        (1.0_f32, 1.0_f32, "Inter"),
        (1.25_f32, 1.0_f32, "FiraCode Nerd Font"),
        (1.5_f32, 0.0_f32, "FiraCode Nerd Font"),
        (1.5_f32, 1.0_f32, "FiraCode Nerd Font"),
    ] {
        let mut snap = snapshot_with_font_scale(font_scale);
        snap.theme.tokens.roundness = roundness;
        snap.theme.tokens.typography.sans = font.to_owned();
        snap.theme.tokens.typography.mono = font.to_owned();
        let launcher = (*snap.launcher).clone().with_command_runner_data(
            kylver_services::launcher::CommandHistoryStore::default(),
            vec!["edit".to_owned(), "editor".to_owned()],
        );
        snap.launcher = Arc::new(launcher);

        let label = format!("cmd-640 scale={font_scale} roundness={roundness} font={font}");
        let mut menu = interactive_panel(&snap, (640.0, 480.0));
        menu.type_text("> ed");
        settle(&mut menu);

        let rt = menu.panel.cpu_runtime();
        assert_shell_bounds(rt, (640.0, 480.0), &label);

        let actions = presented(rt, "startmenu-footer-actions");
        if let Some((hint, _)) = rt.runtime().presented("startmenu-footer-hint") {
            assert!(
                hint[0] + hint[2] <= actions[0] - 4.0,
                "{label}: hint cluster {hint:?} crowds actions {actions:?}"
            );
            if let Some((title, _)) = rt.runtime().presented("startmenu-footer-title") {
                assert!(
                    title[0] + title[2] <= hint[0] + 0.5,
                    "{label}: title {title:?} overlaps hint cluster {hint:?}"
                );
            }
        }

        let els = rt.runtime().elements();
        let hint_label = els
            .iter()
            .find(|el| !el.exiting && el.key.as_deref() == Some("startmenu-footer-hint"))
            .and_then(|el| el.label.as_deref());
        assert!(
            hint_label != Some("↵ Run · Shift+↵ Terminal · Tab Complete · Esc Clear"),
            "{label}: expected narrow command mode to drop secondary hints, got {hint_label:?}"
        );
    }
}
