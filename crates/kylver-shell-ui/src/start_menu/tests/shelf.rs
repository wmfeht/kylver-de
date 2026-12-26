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

#[test]
fn shelf_dimensions_and_fixed_top_edge_across_pin_counts_and_search() {
    let mut menu = visible_shelf(n_pins_launcher(0, 14), KylverLook::default());
    let r0 = element_rect(&menu, "startmenu-panel");
    let q0 = element_rect(&menu, QUERY_FIELD_KEY);
    assert!((r0[2] - SHELF_WIDTH).abs() < 0.5, "width={}", r0[2]);
    assert!(
        (r0[3] - SHELF_ONE_ROW_HEIGHT).abs() < 0.5,
        "0-pin height={}",
        r0[3]
    );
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
        menu.update(|s| {
            s.launcher.pins = PinStore::from_ids((1..=count).map(|n| format!("apps.app-{n}")));
            s.rebuild_all();
        });
        menu.frame(FRAME);
        let r = element_rect(&menu, "startmenu-panel");
        let q = element_rect(&menu, QUERY_FIELD_KEY);
        assert!(
            (r[1] - r0[1]).abs() < 0.5,
            "count={count}: top edge moved {} -> {}",
            r0[1],
            r[1]
        );
        assert!(
            (q[1] - q0[1]).abs() < 0.5,
            "count={count}: search input moved {} -> {}",
            q0[1],
            q[1]
        );
        assert!(
            (r[2] - SHELF_WIDTH).abs() < 0.5,
            "count={count}: w={}",
            r[2]
        );
        assert!(
            (r[3] - expected_h).abs() < 0.5,
            "count={count}: h={} expected={expected_h}",
            r[3]
        );
    }

    // Typing swaps to search and expands downward only while keeping top edge & input fixed.
    menu.type_text("App");
    menu.frame(FRAME);
    let rs = element_rect(&menu, "startmenu-panel");
    let qs = element_rect(&menu, QUERY_FIELD_KEY);
    assert!((rs[1] - r0[1]).abs() < 0.5, "search top moved");
    assert!((qs[1] - q0[1]).abs() < 0.5, "search input moved");
    assert!(
        rs[3] > SHELF_TWO_ROW_HEIGHT,
        "expected downward expansion for 14 matches: {}",
        rs[3]
    );

    // Clearing query collapses back to shelf without moving top edge.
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

    menu.show();
    menu.panel.on_key(
        KeyEvent {
            key: Key::Text(")".to_owned()),
            mods: ctrl_mods(),
        },
        true,
        false,
        &menu.dispatcher,
    );
    assert_eq!(
        physical_digit_to_pin_index(PhysicalKeyCode::Digit0),
        Some(9)
    );
    assert_eq!(digit_to_pin_index('0'), Some(9));

    menu.update(|s| s.pinned_selected = 4);
    menu.frame(FRAME);
    menu.key(Key::Right, alt_mods());
    menu.frame(FRAME);
    assert_eq!(menu.state().pinned_tiles[5].item_id, "apps.app-5");
    assert_eq!(menu.state().pinned_tiles[5].shortcut, Some("6"));
    assert_eq!(menu.state().pinned_tiles[4].item_id, "apps.app-6");
    assert_eq!(menu.state().pinned_tiles[4].shortcut, Some("5"));
    assert_eq!(menu.state().pinned_selected, 5);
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
    assert_eq!(menu.state().pinned_tiles[0].item_id, "apps.app-5");
    assert_eq!(menu.state().pinned_tiles[0].shortcut, Some("1"));
    assert_eq!(menu.state().pinned_selected, 0);

    assert_full_shelf_rejects_eleventh(&mut menu);
}

#[test]
fn edit_pins_mode_escape_returns_and_ctrl_p_toggles_pin_from_search() {
    let mut menu = visible_shelf(n_pins_launcher(3, 8), KylverLook::default());
    menu.click(EDIT_PINS_BUTTON_KEY, FRAME);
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
    // All 13 entries remain intact in PinStore.
    assert_eq!(menu.state().launcher.pins.ids().len(), 13);
    // Active shelf holds only the first 10 available targets (unavailable skipped).
    assert_eq!(menu.state().pinned_tiles.len(), 10);
    assert_eq!(menu.state().pinned_tiles[0].item_id, "apps.app-1");
    assert_eq!(menu.state().pinned_tiles[0].label, "One");
    assert_eq!(menu.state().pinned_tiles[9].item_id, "apps.app-10");
    assert_eq!(menu.state().pinned_tiles[9].shortcut, Some("0"));
}

#[test]
fn square_theme_and_reduced_motion_are_respected() {
    let mut tokens = kylver_tokens::SemanticTokens::dark_default();
    tokens.motion.animations_enabled = false;
    let mut look = KylverLook::from_tokens(&tokens);
    look.base_radius = 0.0;
    let menu = visible_shelf(n_pins_launcher(5, 5), look);
    let rt = menu.panel.cpu_runtime().runtime();
    let panel_el = rt
        .elements()
        .into_iter()
        .find(|el| el.key.as_deref() == Some("startmenu-panel"))
        .expect("panel");
    assert!((panel_el.rect[2] - SHELF_WIDTH).abs() < 0.5);
    assert!((panel_el.rect[3] - SHELF_ONE_ROW_HEIGHT).abs() < 0.5);
    assert!(!menu.state().look.animations);
}
