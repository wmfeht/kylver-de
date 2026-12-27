// SPDX-License-Identifier: MIT

use kylver_services::launcher::{PinEntry, PinnedChild};
use rune::PhysicalKeyCode;

use super::*;

fn ctrl_mods() -> Mods {
    Mods {
        ctrl: true,
        cmd: true,
        ..Mods::default()
    }
}

fn alt_mods() -> Mods {
    Mods {
        alt: true,
        ..Mods::default()
    }
}

fn n_pins_launcher(pin_count: usize, total_apps: usize) -> LauncherSnapshot {
    let apps: Vec<DesktopApp> = (1..=total_apps)
        .map(|n| {
            sample_app(
                &format!("app-{n}"),
                &format!("App {n}"),
                &format!("app-{n}"),
                &["app", "tool"],
            )
        })
        .collect();
    let menu_tree = build_kylver_menu_tree(&apps, kylver_services::bundled_preset_names());
    let pins = PinStore::from_ids(apps.iter().take(pin_count).map(|app| app.id.clone()));
    LauncherSnapshot {
        apps,
        pins,
        menu_tree,
        ..LauncherSnapshot::default()
    }
}

fn visible_shelf(launcher: LauncherSnapshot, look: KylverLook) -> MenuPanel {
    let mut menu = MenuPanel::visible(StartMenuState::new(look, launcher, default_test_config()));
    menu.panel.on_keyboard_enter();
    menu.frame(FRAME);
    menu
}

fn element_rect(menu: &MenuPanel, key: &str) -> [f32; 4] {
    menu.panel
        .cpu_runtime()
        .runtime()
        .elements()
        .into_iter()
        .find(|el| !el.exiting && el.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("{key} must be laid out"))
        .rect
}

fn active_texts(menu: &MenuPanel) -> Vec<String> {
    menu.panel
        .cpu_runtime()
        .runtime()
        .elements()
        .into_iter()
        .filter(|el| !el.exiting)
        .filter_map(|el| el.text)
        .collect()
}

fn assert_shelf_height_for_count(
    menu: &mut MenuPanel,
    count: usize,
    expected_h: f32,
    anchor: (f32, f32),
) {
    menu.update(|s| {
        s.launcher.pins = PinStore::from_ids((1..=count).map(|n| format!("apps.app-{n}")));
        s.rebuild_all();
    });
    menu.frame(FRAME);
    let r = element_rect(menu, "startmenu-panel");
    let q = element_rect(menu, QUERY_FIELD_KEY);
    let top_ok = (r[1] - anchor.0).abs() < 0.5 && (q[1] - anchor.1).abs() < 0.5;
    assert!(
        top_ok,
        "count={count}: moved top {}->{}, query {}->{}",
        anchor.0, r[1], anchor.1, q[1]
    );
    let size_ok = (r[2] - SHELF_WIDTH).abs() < 0.5 && (r[3] - expected_h).abs() < 0.5;
    assert!(
        size_ok,
        "count={count}: size={}x{} expected={SHELF_WIDTH}x{expected_h}",
        r[2], r[3]
    );
}

#[test]
fn shelf_dimensions_and_fixed_top_edge_across_pin_counts_and_search() {
    let mut menu = visible_shelf(n_pins_launcher(0, 14), KylverLook::default());
    let r0 = element_rect(&menu, "startmenu-panel");
    let q0 = element_rect(&menu, QUERY_FIELD_KEY);
    assert!((r0[2] - SHELF_WIDTH).abs() < 0.5, "width={}", r0[2]);
    assert!((r0[3] - SHELF_ONE_ROW_HEIGHT).abs() < 0.5, "h={}", r0[3]);
    let texts = active_texts(&menu).join("\n");
    assert!(
        texts.contains("Pin apps from search or All apps"),
        "{texts}"
    );
    assert!(!texts.contains("Most used"), "{texts}");

    for (count, expected_h) in [
        (1, SHELF_ONE_ROW_HEIGHT),
        (4, SHELF_ONE_ROW_HEIGHT),
        (5, SHELF_ONE_ROW_HEIGHT),
        (6, SHELF_TWO_ROW_HEIGHT),
        (9, SHELF_TWO_ROW_HEIGHT),
        (10, SHELF_TWO_ROW_HEIGHT),
    ] {
        assert_shelf_height_for_count(&mut menu, count, expected_h, (r0[1], q0[1]));
    }

    menu.type_text("App");
    menu.frame(FRAME);
    let rs = element_rect(&menu, "startmenu-panel");
    let qs = element_rect(&menu, QUERY_FIELD_KEY);
    assert!((rs[1] - r0[1]).abs() < 0.5, "search top moved");
    assert!((qs[1] - q0[1]).abs() < 0.5, "search input moved");
    assert!(rs[3] > SHELF_TWO_ROW_HEIGHT, "search h={}", rs[3]);

    menu.press(Key::Escape);
    menu.frame(FRAME);
    let rc = element_rect(&menu, "startmenu-panel");
    assert!((rc[1] - r0[1]).abs() < 0.5);
    assert!((rc[3] - SHELF_TWO_ROW_HEIGHT).abs() < 0.5);
}

fn assert_full_shelf_rejects_eleventh(menu: &mut MenuPanel) {
    let before_ids: Vec<String> = menu
        .state()
        .pinned_tiles
        .iter()
        .map(|t| t.item_id.clone())
        .collect();
    menu.type_text("App 11");
    menu.frame(FRAME);
    menu.key(Key::Text("p".to_owned()), ctrl_mods());
    menu.frame(FRAME);
    let after_ids: Vec<String> = menu
        .state()
        .pinned_tiles
        .iter()
        .map(|t| t.item_id.clone())
        .collect();
    assert_eq!(after_ids, before_ids);
    assert!(
        menu.state()
            .status_hint
            .as_deref()
            .is_some_and(|h| h.contains("full")),
        "expected shelf-full rejection hint, got {:?}",
        menu.state().status_hint
    );
}

fn assert_ctrl_shifted_0_launches_tenth(menu: &mut MenuPanel) {
    menu.show();
    menu.frame(FRAME);
    menu.panel
        .cpu_runtime_mut()
        .runtime_mut()
        .physical_key_input(
            rune::PhysicalInput::Key {
                key: PhysicalKeyCode::Digit0,
                mods: ctrl_mods(),
                pressed: true,
                repeat: false,
                text: Some(")".to_owned()),
                consumed_mods: Mods {
                    shift: true,
                    ..Mods::default()
                },
            },
            KeyEvent {
                key: Key::Text(")".to_owned()),
                mods: ctrl_mods(),
            },
            Some('0'),
        );
    menu.frame(FRAME);
    assert_eq!(
        menu.actions(),
        vec![
            ShellAction::LaunchApp {
                program: "app-10".to_owned(),
                args: Vec::new(),
                terminal: false,
                desktop_id: Some("app-10".to_owned()),
            },
            ShellAction::HideLauncher,
        ]
    );
}

#[test]
fn shelf_ten_slots_ctrl_0_reorder_across_rows_and_full_rejection() {
    let mut menu = visible_shelf(n_pins_launcher(10, 12), KylverLook::default());
    assert_eq!(menu.state().pinned_tiles.len(), 10);
    assert_eq!(menu.state().pinned_tiles[9].shortcut, Some("0"));
    assert!(menu.state().is_pin_shelf_full());

    menu.key(Key::Text("0".to_owned()), ctrl_mods());
    assert_eq!(
        menu.actions(),
        vec![
            ShellAction::LaunchApp {
                program: "app-10".to_owned(),
                args: Vec::new(),
                terminal: false,
                desktop_id: Some("app-10".to_owned()),
            },
            ShellAction::HideLauncher,
        ]
    );

    assert_ctrl_shifted_0_launches_tenth(&mut menu);
    menu.show();
    menu.frame(FRAME);

    menu.update(|s| s.pinned_selected = 4);
    menu.frame(FRAME);
    menu.key(Key::Right, alt_mods());
    menu.frame(FRAME);
    assert_eq!(
        (
            menu.state().pinned_tiles[5].item_id.as_str(),
            menu.state().pinned_tiles[5].shortcut,
            menu.state().pinned_tiles[4].item_id.as_str(),
            menu.state().pinned_tiles[4].shortcut,
            menu.state().pinned_selected,
        ),
        ("apps.app-5", Some("6"), "apps.app-6", Some("5"), 5)
    );
    assert_eq!(
        menu.actions(),
        vec![ShellAction::ReorderPin {
            item_id: "apps.app-5".to_owned(),
            target_id: "apps.app-6".to_owned(),
            after: true,
        }]
    );

    menu.key(Key::Up, alt_mods());
    menu.frame(FRAME);
    assert_eq!(
        (
            menu.state().pinned_tiles[0].item_id.as_str(),
            menu.state().pinned_tiles[0].shortcut,
            menu.state().pinned_selected,
        ),
        ("apps.app-5", Some("1"), 0)
    );

    assert_full_shelf_rejects_eleventh(&mut menu);
}

#[test]
fn edit_pins_mode_escape_returns_and_ctrl_p_toggles_pin_from_search() {
    let mut menu = visible_shelf(n_pins_launcher(3, 8), KylverLook::default());
    assert!(
        menu.panel
            .cpu_runtime()
            .runtime()
            .find("startmenu-edit-pins-btn")
            .is_none()
    );
    menu.update(|s| s.toggle_edit_pins(None));
    menu.frame(FRAME);
    assert!(menu.state().edit_pins);
    assert!(
        menu.panel
            .cpu_runtime()
            .runtime()
            .find(&pin_move_earlier_key("apps.app-2"))
            .is_some()
    );
    assert!(
        menu.panel
            .cpu_runtime()
            .runtime()
            .find(&pin_remove_key("apps.app-1"))
            .is_some()
    );

    // Escape exits Edit pins without dismissing launcher.
    menu.press(Key::Escape);
    menu.frame(FRAME);
    assert!(!menu.state().edit_pins);
    assert!(menu.state().visible);

    // Ctrl+P pins an unpinned app from search.
    menu.type_text("App 5");
    menu.frame(FRAME);
    menu.key(Key::Text("p".to_owned()), ctrl_mods());
    menu.frame(FRAME);
    assert!(menu.state().launcher.pins.is_pinned("apps.app-5"));
    assert_eq!(menu.state().pinned_tiles.len(), 4);
}

#[test]
fn all_apps_button_opens_nested_browser_and_escape_returns_to_shelf() {
    let mut menu = visible_shelf(n_pins_launcher(2, 6), KylverLook::default());
    menu.click(ALL_APPS_BUTTON_KEY, FRAME);
    assert!(matches!(
        &menu.state().mode,
        ViewMode::Browse { route, .. } if route == "root"
    ));
    let ids: Vec<&str> = menu
        .state()
        .browse_rows
        .iter()
        .map(|r| r.item_id.as_str())
        .collect();
    for required in [
        "apps",
        "windows",
        "recent",
        "appearance",
        "utilities",
        "settings",
        "session",
    ] {
        assert!(ids.contains(&required), "missing {required} in {ids:?}");
    }

    // Escape backs out to the Home pin shelf instead of dismissing.
    menu.press(Key::Escape);
    menu.frame(FRAME);
    assert!(matches!(menu.state().mode, ViewMode::Home));
    assert!(menu.state().visible);
}

#[test]
fn stale_provider_response_is_rejected_and_pin_save_failure_rolls_back() {
    let mut menu = visible_shelf(n_pins_launcher(4, 8), KylverLook::default());
    menu.type_text("App 1");
    let stale_gen = menu.state().query_generation;
    menu.type_text("2");
    assert_ne!(menu.state().query_generation, stale_gen);

    let mut rejected = false;
    menu.panel.cpu_runtime_mut().update_state(|s, _| {
        rejected = !s.apply_provider_results(stale_gen, "App 1", Vec::new());
        true
    });
    assert!(rejected);

    // Clear query and verify stale response cannot revive it.
    menu.press(Key::Escape);
    let mut revived = true;
    menu.panel.cpu_runtime_mut().update_state(|s, _| {
        revived = s.apply_provider_results(stale_gen + 1, "App 12", Vec::new());
        true
    });
    assert!(!revived);

    // Pin failure rolls back order and displays recoverable error.
    menu.update(|s| {
        s.reorder_shelf_pin(
            crate::start_menu::state::ReorderRequest {
                item_id: "apps.app-1",
                target_id: "apps.app-2",
                after: true,
            },
            None,
        );
    });
    assert_eq!(menu.state().pinned_tiles[0].item_id, "apps.app-2");
    let reply = menu.command(
        "pin-result",
        r#"{"ok":false,"op":"reorder","error":"disk full"}"#,
    );
    assert_eq!(reply["ok"], false);
    assert_eq!(menu.state().pinned_tiles[0].item_id, "apps.app-1");
    assert_eq!(
        menu.state().status_hint.as_deref(),
        Some("Could not save pins: disk full")
    );
}

#[test]
fn overflow_pins_file_keeps_all_entries_and_shows_only_ten_on_shelf() {
    let mut launcher = n_pins_launcher(12, 12);
    launcher.pins = PinStore::from_entries({
        let mut entries = vec![PinEntry::Item {
            id: "apps.missing".to_owned(),
            label: None,
        }];
        entries.push(PinEntry::Folder {
            id: "folder.work".to_owned(),
            name: "Work".to_owned(),
            expanded: true,
            items: vec![PinnedChild {
                id: "apps.app-1".to_owned(),
                label: Some("One".to_owned()),
            }],
        });
        entries.extend((2..=12).map(|n| PinEntry::Item {
            id: format!("apps.app-{n}"),
            label: None,
        }));
        entries
    });

    let menu = visible_shelf(launcher, KylverLook::default());
    // All 13 entries remain intact in PinStore; active shelf holds only first 10 available.
    assert_eq!(
        (
            menu.state().launcher.pins.ids().len(),
            menu.state().pinned_tiles.len(),
            menu.state().pinned_tiles[0].item_id.as_str(),
            menu.state().pinned_tiles[0].label.as_str(),
        ),
        (13, 10, "apps.app-1", "One")
    );
    assert_eq!(
        (
            menu.state().pinned_tiles[9].item_id.as_str(),
            menu.state().pinned_tiles[9].shortcut,
        ),
        ("apps.app-10", Some("0"))
    );
}

#[test]
fn square_theme_and_reduced_motion_are_respected() {
    let mut tokens = kylver_tokens::SemanticTokens::dark_default();
    tokens.motion.animations_enabled = false;
    let mut look = KylverLook::from_tokens(&tokens);
    look.base_radius = 0.0;
    let menu = visible_shelf(n_pins_launcher(5, 5), look.clone());
    let rt = menu.panel.cpu_runtime().runtime();
    let panel_el = rt
        .elements()
        .into_iter()
        .find(|el| el.key.as_deref() == Some("startmenu-panel"))
        .expect("panel");
    let tile_el = rt
        .elements()
        .into_iter()
        .find(|el| el.key.as_deref() == Some(pinned_tile_key("apps.app-1").as_str()))
        .expect("tile");
    assert!(
        (panel_el.rect[2] - SHELF_WIDTH).abs() < 0.5
            && (panel_el.rect[3] - SHELF_ONE_ROW_HEIGHT).abs() < 0.5
    );
    assert_eq!((panel_el.radius, tile_el.radius), (0.0, 0.0));
    assert!(!menu.state().look.animations);
    assert_eq!(
        crate::start_menu::view::view_motion(&look),
        rune::Spring::NONE
    );
}

fn drag_grip_to_tile(menu: &mut MenuPanel, src_item: &str, dst_item: &str, expected_target: usize) {
    let grip = element_rect(menu, &pin_grip_key(src_item));
    let start = (grip[0] + grip[2] * 0.5, grip[1] + grip[3] * 0.5);
    let tile = element_rect(menu, &pinned_tile_key(dst_item));
    let drop = (tile[0] + tile[2] * 0.75, tile[1] + tile[3] * 0.5);

    menu.panel.on_pointer_move(start.0, start.1);
    menu.frame(FRAME);
    menu.panel
        .on_pointer_button(start.0, start.1, PointerButton::Primary, true);
    menu.frame(FRAME);
    for iter in 0..3 {
        menu.panel.on_pointer_move(drop.0, drop.1);
        menu.frame(FRAME);
        assert_eq!(
            menu.state()
                .shelf_drag
                .active
                .as_ref()
                .and_then(|d| d.target_index),
            Some(expected_target),
            "iter={iter} active={:?}",
            menu.state().shelf_drag.active
        );
        assert!(
            menu.panel
                .cpu_runtime()
                .runtime()
                .elements()
                .iter()
                .any(|el| !el.exiting && el.key.as_deref() == Some("startmenu-shelf-drop-marker")),
            "expected visible drop destination marker during active drag"
        );
    }
    menu.panel
        .on_pointer_button(drop.0, drop.1, PointerButton::Primary, false);
    menu.frame(FRAME);
}

#[test]
fn interactive_mouse_drag_shows_drop_marker_and_reorders_across_rows() {
    let mut menu = visible_shelf(n_pins_launcher(10, 10), KylverLook::default());

    drag_grip_to_tile(&mut menu, "apps.app-5", "apps.app-6", 5);
    assert_eq!(
        (
            menu.state().pinned_tiles[5].item_id.as_str(),
            menu.state().pinned_tiles[5].shortcut,
            menu.state().pinned_selected,
        ),
        ("apps.app-5", Some("6"), 5)
    );
    assert_eq!(
        menu.actions(),
        vec![ShellAction::ReorderPin {
            item_id: "apps.app-5".to_owned(),
            target_id: "apps.app-6".to_owned(),
            after: true,
        }]
    );

    drag_grip_to_tile(&mut menu, "apps.app-9", "apps.app-10", 9);
    assert_eq!(
        (
            menu.state().pinned_tiles[9].item_id.as_str(),
            menu.state().pinned_tiles[9].shortcut,
            menu.state().pinned_selected,
        ),
        ("apps.app-9", Some("0"), 9)
    );
    assert_eq!(
        menu.actions(),
        vec![ShellAction::ReorderPin {
            item_id: "apps.app-9".to_owned(),
            target_id: "apps.app-10".to_owned(),
            after: true,
        }]
    );
}

#[test]
fn interactive_drag_cancel_by_escape_or_outside_drop_never_reorders_or_launches() {
    let mut menu = visible_shelf(n_pins_launcher(6, 6), KylverLook::default());
    let before: Vec<String> = menu
        .state()
        .pinned_tiles
        .iter()
        .map(|t| t.item_id.clone())
        .collect();

    let grip = element_rect(&menu, &pin_grip_key("apps.app-1"));
    let start = (grip[0] + grip[2] * 0.5, grip[1] + grip[3] * 0.5);
    let tile = element_rect(&menu, &pinned_tile_key("apps.app-3"));
    let over = (tile[0] + tile[2] * 0.75, tile[1] + tile[3] * 0.5);

    menu.panel.on_pointer_move(start.0, start.1);
    menu.frame(FRAME);
    menu.panel
        .on_pointer_button(start.0, start.1, PointerButton::Primary, true);
    menu.frame(FRAME);
    menu.panel.on_pointer_move(over.0, over.1);
    menu.frame(FRAME);
    assert!(menu.state().shelf_drag.is_dragging());

    menu.press(Key::Escape);
    menu.frame(FRAME);
    menu.panel
        .on_pointer_button(over.0, over.1, PointerButton::Primary, false);
    menu.frame(FRAME);
    assert!(!menu.state().shelf_drag.is_active());
    assert!(menu.state().visible);
    assert_eq!(
        menu.state()
            .pinned_tiles
            .iter()
            .map(|t| t.item_id.clone())
            .collect::<Vec<_>>(),
        before
    );
    assert_eq!(menu.actions(), Vec::<ShellAction>::new());

    menu.panel.on_pointer_move(start.0, start.1);
    menu.frame(FRAME);
    menu.panel
        .on_pointer_button(start.0, start.1, PointerButton::Primary, true);
    menu.frame(FRAME);
    menu.panel.on_pointer_move(start.0, start.1 + 400.0);
    menu.frame(FRAME);
    assert!(menu.state().shelf_drag.is_dragging());
    menu.panel
        .on_pointer_button(start.0, start.1 + 400.0, PointerButton::Primary, false);
    menu.frame(FRAME);
    assert!(!menu.state().shelf_drag.is_active());
    assert_eq!(
        menu.state()
            .pinned_tiles
            .iter()
            .map(|t| t.item_id.clone())
            .collect::<Vec<_>>(),
        before
    );
    assert_eq!(menu.actions(), Vec::<ShellAction>::new());
}

fn tab_until_focused(menu: &mut MenuPanel, target_key: &str) {
    for _ in 0..24 {
        if menu.panel.cpu_runtime().runtime().presented_focus_key() == Some(target_key) {
            return;
        }
        menu.press(Key::Tab);
        menu.frame(FRAME);
    }
    let focused = menu
        .panel
        .cpu_runtime()
        .runtime()
        .presented_focus_key()
        .map(str::to_owned);
    panic!("Tab did not reach {target_key}; focused={focused:?}");
}

#[test]
fn keyboard_tab_reaches_all_apps_on_empty_shelf_and_edit_pins_controls() {
    let mut empty = visible_shelf(n_pins_launcher(0, 6), KylverLook::default());
    tab_until_focused(&mut empty, ALL_APPS_BUTTON_KEY);
    empty.press(Key::Enter);
    empty.frame(FRAME);
    assert!(matches!(
        &empty.state().mode,
        ViewMode::Browse { route, .. } if route == "root"
    ));

    let mut empty_prompt = visible_shelf(n_pins_launcher(0, 6), KylverLook::default());
    tab_until_focused(&mut empty_prompt, "startmenu-empty-all-apps-btn");
    empty_prompt.press(Key::Enter);
    empty_prompt.frame(FRAME);
    assert!(matches!(
        &empty_prompt.state().mode,
        ViewMode::Browse { route, .. } if route == "root"
    ));

    let mut menu = visible_shelf(n_pins_launcher(3, 6), KylverLook::default());
    menu.update(|s| s.toggle_edit_pins(None));
    menu.frame(FRAME);
    assert!(menu.state().edit_pins);

    tab_until_focused(&mut menu, &pin_move_later_key("apps.app-1"));
    menu.press(Key::Enter);
    menu.frame(FRAME);
    assert_eq!(menu.state().pinned_tiles[1].item_id, "apps.app-1");

    tab_until_focused(&mut menu, &pin_remove_key("apps.app-1"));
    menu.press(Key::Enter);
    menu.frame(FRAME);
    assert_eq!(menu.state().pinned_tiles.len(), 2);
}

#[test]
fn typing_from_edit_pins_clears_query_on_first_escape() {
    let mut menu = visible_shelf(n_pins_launcher(3, 6), KylverLook::default());
    menu.update(|s| s.toggle_edit_pins(None));
    menu.frame(FRAME);
    assert!(menu.state().edit_pins);

    menu.type_text("App 2");
    menu.frame(FRAME);
    assert!(!menu.state().edit_pins);
    assert_eq!(menu.state().query.text, "App 2");

    menu.press(Key::Escape);
    menu.frame(FRAME);
    assert_eq!(menu.state().query.text, "");
    assert!(!menu.state().edit_pins);
    assert!(menu.state().visible);
    assert!(matches!(menu.state().mode, ViewMode::Home));
}

#[test]
fn fractional_scale_keeps_top_edge_and_query_fixed_on_late_results_and_error() {
    for scale in [1.25_f32, 1.5_f32] {
        let mut menu = visible_shelf(n_pins_launcher(5, 10), KylverLook::default());
        menu.panel.set_viewport((1280.0, 720.0), scale);
        menu.frame(FRAME);
        let r0 = element_rect(&menu, "startmenu-panel");
        let q0 = element_rect(&menu, QUERY_FIELD_KEY);

        menu.type_text("App");
        let generation = menu.state().query_generation;
        menu.frame(FRAME);
        let rs = element_rect(&menu, "startmenu-panel");
        let qs = element_rect(&menu, QUERY_FIELD_KEY);
        assert!(
            (rs[1] - r0[1]).abs() < 0.5 && (qs[1] - q0[1]).abs() < 0.5,
            "scale={scale}: search moved top {}->{} query {}->{}",
            r0[1],
            rs[1],
            q0[1],
            qs[1]
        );

        let template = menu.state().search_rows[0].row.clone();
        let late_rows = (1..=8)
            .map(|n| {
                let mut row = template.clone();
                row.item_id = format!("apps.late-{n}");
                row.label = format!("Late App {n}");
                row
            })
            .collect();
        menu.panel.cpu_runtime_mut().update_state(|s, _| {
            assert!(s.apply_provider_results(generation, "App", late_rows));
            true
        });
        menu.frame(FRAME);
        let rl = element_rect(&menu, "startmenu-panel");
        let ql = element_rect(&menu, QUERY_FIELD_KEY);
        assert!(
            (rl[1] - r0[1]).abs() < 0.5 && (ql[1] - q0[1]).abs() < 0.5,
            "scale={scale}: late results moved top {}->{} query {}->{}",
            r0[1],
            rl[1],
            q0[1],
            ql[1]
        );

        menu.update(|s| s.set_status_hint("Provider unavailable"));
        menu.frame(FRAME);
        let re = element_rect(&menu, "startmenu-panel");
        let qe = element_rect(&menu, QUERY_FIELD_KEY);
        assert!(
            (re[1] - r0[1]).abs() < 0.5 && (qe[1] - q0[1]).abs() < 0.5,
            "scale={scale}: provider error moved top {}->{} query {}->{}",
            r0[1],
            re[1],
            q0[1],
            qe[1]
        );
    }
}

#[test]
fn shelf_tiles_fit_unclipped_at_font_scale_1_5() {
    let look = KylverLook {
        base_font_size: 18.0,
        ..KylverLook::default()
    };
    assert!((look.font_scale() - 1.5).abs() < 0.01);

    for count in [5, 10] {
        let menu = visible_shelf(n_pins_launcher(count, count), look.clone());
        let panel = element_rect(&menu, "startmenu-panel");
        let footer = element_rect(&menu, "startmenu-footer");
        let panel_bottom = panel[1] + panel[3];
        assert!(
            footer[1] + footer[3] <= panel_bottom + 0.5,
            "count={count}: footer clipped outside panel"
        );
        for n in 1..=count {
            let tile = element_rect(&menu, &pinned_tile_key(&format!("apps.app-{n}")));
            assert!(
                tile[1] + tile[3] <= footer[1] + 0.5,
                "count={count}: tile {n} bottom {} overlaps footer top {}",
                tile[1] + tile[3],
                footer[1]
            );
            assert!(
                tile[0] >= panel[0] - 0.5 && tile[0] + tile[2] <= panel[0] + panel[2] + 0.5,
                "count={count}: tile {n} exceeds panel width"
            );
        }
    }
}

#[test]
fn search_panel_height_scales_row_height_with_font_scale() {
    let look = KylverLook {
        base_font_size: 18.0,
        ..KylverLook::default()
    };
    let scale = look.font_scale();
    assert!((scale - 1.5).abs() < 0.01);

    let mut menu = visible_shelf(n_pins_launcher(0, 12), look);
    menu.type_text("App");
    menu.frame(FRAME);
    assert!(menu.state().search_rows.len() >= SEARCH_MAX_VISIBLE_ROWS);

    let row_h = (SEARCH_ROW_HEIGHT * scale).round();
    let expected_rows_h = SEARCH_MAX_VISIBLE_ROWS as f32 * row_h
        + (SEARCH_MAX_VISIBLE_ROWS - 1) as f32 * SEARCH_ROW_GAP
        + 16.0;
    let expected_h = 4.0
        + (SHELF_HEADER_HEIGHT * scale).round()
        + expected_rows_h
        + (SHELF_FOOTER_HEIGHT * scale).round();
    assert!(
        (menu.state().desired_panel_height(1080.0) - expected_h).abs() < 0.5,
        "expected scaled search height {expected_h}, got {}",
        menu.state().desired_panel_height(1080.0)
    );
}

#[test]
fn rapid_pin_edits_rollback_in_order_and_ignore_stale_host_results() {
    let mut menu = visible_shelf(n_pins_launcher(4, 8), KylverLook::default());
    // Two consecutive edits: pin app-5, then reorder app-1 after app-2.
    menu.update(|s| {
        assert!(s.pin_item("apps.app-5"));
        assert!(s.reorder_shelf_pin(
            crate::start_menu::state::ReorderRequest {
                item_id: "apps.app-1",
                target_id: "apps.app-2",
                after: true,
            },
            None,
        ));
    });
    assert_eq!(menu.state().pinned_tiles.len(), 5);
    assert_eq!(menu.state().pinned_tiles[0].item_id, "apps.app-2");

    // Edit 1 succeeds (host_seq = 1), Edit 2 fails without `pins` -> rolls back to post-Edit-1 state.
    let ok1 = menu.command("pin-result", r#"{"ok":true,"op":"pin","host_seq":1}"#);
    assert_eq!(ok1["ok"], true);
    let err2 = menu.command(
        "pin-result",
        r#"{"ok":false,"op":"reorder","error":"io error","host_seq":2}"#,
    );
    assert_eq!(err2["ok"], false);
    assert_eq!(menu.state().pinned_tiles.len(), 5);
    assert_eq!(menu.state().pinned_tiles[0].item_id, "apps.app-1");

    // Stale host_seq must be ignored completely.
    let stale = menu.command(
        "pin-result",
        r#"{"ok":false,"op":"pin","error":"stale","host_seq":1}"#,
    );
    assert_eq!(stale["stale"], true);
    assert_eq!(
        menu.state().status_hint.as_deref(),
        Some("Could not save pins: io error")
    );
}

#[test]
fn unpinning_last_pin_keeps_empty_shelf_a11y_description() {
    let mut menu = visible_shelf(n_pins_launcher(1, 4), KylverLook::default());
    menu.update(|s| {
        assert!(s.unpin_item("apps.app-1"));
    });
    assert_eq!(menu.state().home_focus, HomeFocus::Pinned);
    assert_eq!(
        menu.state().query_a11y_description(),
        "Pinned shelf empty. Type to search or use All apps to browse"
    );

    menu.update(|s| {
        s.open_browse_root(None);
        s.return_home(None);
    });
    assert_eq!(menu.state().home_focus, HomeFocus::Pinned);
    assert_eq!(
        menu.state().query_a11y_description(),
        "Pinned shelf empty. Type to search or use All apps to browse"
    );

    menu.update(|s| {
        s.open_browse_root(None);
        s.set_query("App");
        assert!(s.search_everywhere(None));
    });
    assert_eq!(menu.state().home_focus, HomeFocus::Pinned);
}

#[test]
fn adding_sixth_pin_grows_downward_without_shifting_first_row() {
    let mut menu = visible_shelf(n_pins_launcher(5, 6), KylverLook::default());
    let panel_before = element_rect(&menu, "startmenu-panel");
    assert!((panel_before[2] - SHELF_WIDTH).abs() < 0.5);
    assert!((panel_before[3] - SHELF_ONE_ROW_HEIGHT).abs() < 0.5);
    let first_row_before: Vec<[f32; 4]> = (1..=5)
        .map(|n| element_rect(&menu, &pinned_tile_key(&format!("apps.app-{n}"))))
        .collect();

    menu.update(|s| assert!(s.pin_item("apps.app-6")));
    menu.panel.cpu_runtime_mut().runtime_mut().settle_all();
    menu.frame(FRAME);

    let panel_after = element_rect(&menu, "startmenu-panel");
    assert!((panel_after[1] - panel_before[1]).abs() < 0.5);
    assert!((panel_after[3] - SHELF_TWO_ROW_HEIGHT).abs() < 0.5);
    for n in 1..=5 {
        let after = element_rect(&menu, &pinned_tile_key(&format!("apps.app-{n}")));
        let before = first_row_before[n - 1];
        assert!(
            (after[0] - before[0]).abs() < 0.5 && (after[1] - before[1]).abs() < 0.5,
            "tile {n} shifted from {before:?} to {after:?}"
        );
    }
    let sixth = element_rect(&menu, &pinned_tile_key("apps.app-6"));
    assert!(sixth[1] > first_row_before[0][1] + first_row_before[0][3]);
    assert!((sixth[0] - first_row_before[0][0]).abs() < 0.5);
}

#[test]
fn active_drag_lifts_tile_opens_dashed_gap_slides_rows_and_updates_footer() {
    let mut tokens = kylver_tokens::SemanticTokens::dark_default();
    tokens.motion.animations_enabled = false;
    let look = KylverLook::from_tokens(&tokens);
    let mut menu = visible_shelf(n_pins_launcher(6, 6), look);
    let orig_slot_rects: Vec<[f32; 4]> = (1..=6)
        .map(|n| element_rect(&menu, &pinned_tile_key(&format!("apps.app-{n}"))))
        .collect();

    let grip = element_rect(&menu, &pin_grip_key("apps.app-6"));
    let start = (grip[0] + grip[2] * 0.5, grip[1] + grip[3] * 0.5);
    let target_tile = orig_slot_rects[2];
    let over = (
        target_tile[0] + target_tile[2] * 0.25,
        target_tile[1] + target_tile[3] * 0.5,
    );

    menu.panel.on_pointer_move(start.0, start.1);
    menu.frame(FRAME);
    menu.panel
        .on_pointer_button(start.0, start.1, PointerButton::Primary, true);
    menu.frame(FRAME);
    menu.panel.on_pointer_move(over.0, over.1);
    menu.frame(FRAME);

    let els = menu.panel.cpu_runtime().runtime().elements();
    assert_drag_visuals(
        &els,
        &orig_slot_rects,
        over,
        (
            start.0 - orig_slot_rects[5][0],
            start.1 - orig_slot_rects[5][1],
        ),
    );
    assert_drag_footer(
        &els,
        "App 6",
        "Position 3 of 6",
        "Position 3 of 6 · Esc Cancel",
    );

    menu.panel
        .on_pointer_button(over.0, over.1, PointerButton::Primary, false);
    menu.frame(FRAME);
    assert_eq!(menu.state().pinned_tiles[2].item_id, "apps.app-6");
    assert_eq!(menu.state().pinned_selected, 2);
}

fn assert_drag_visuals(
    els: &[rune::ElementInfo],
    orig_slot_rects: &[[f32; 4]],
    over: (f32, f32),
    grab: (f32, f32),
) {
    let find_el = |key: &str| {
        els.iter()
            .find(|el| !el.exiting && el.key.as_deref() == Some(key))
    };
    let ghost = find_el("startmenu-shelf-drag-ghost").expect("floating drag ghost");
    assert_eq!(
        (
            (ghost.rect[0] - (over.0 - grab.0)).abs() <= 1.0,
            (ghost.rect[1] - (over.1 - grab.1)).abs() <= 1.0,
        ),
        (true, true)
    );
    let gap = find_el("startmenu-shelf-drop-gap").expect("dashed drop gap");
    let app3 = find_el(&pinned_tile_key("apps.app-3")).expect("app-3");
    let app5 = find_el(&pinned_tile_key("apps.app-5")).expect("app-5");
    assert_eq!(
        (
            (gap.rect[0] - orig_slot_rects[2][0]).abs() <= 1.0,
            (gap.rect[1] - orig_slot_rects[2][1]).abs() <= 1.0,
            find_el("startmenu-shelf-drop-marker").is_some(),
            (app3.rect[0] - orig_slot_rects[3][0]).abs() <= 1.0,
            (app5.rect[0] - orig_slot_rects[5][0]).abs() <= 1.0,
            (app5.rect[1] - orig_slot_rects[5][1]).abs() <= 1.0,
        ),
        (true, true, true, true, true, true)
    );
}

fn assert_drag_footer(els: &[rune::ElementInfo], title: &str, status: &str, hint: &str) {
    let find_el = |key: &str| {
        els.iter()
            .find(|el| !el.exiting && el.key.as_deref() == Some(key))
    };
    assert_eq!(
        (
            find_el("startmenu-footer-title").and_then(|e| e.text.as_deref()),
            find_el("startmenu-footer-status").and_then(|e| e.text.as_deref()),
            find_el("startmenu-footer-hint").and_then(|e| e.label.as_deref()),
        ),
        (Some(title), Some(status), Some(hint))
    );
}
