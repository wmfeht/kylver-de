// SPDX-License-Identifier: MIT

use super::*;
use kylver_services::launcher::{LauncherActionKind, MenuItem, MenuKind};

fn footer_hint(menu: &MenuPanel) -> Option<String> {
    menu.panel
        .cpu_runtime()
        .runtime()
        .elements()
        .into_iter()
        .find(|el| !el.exiting && el.key.as_deref() == Some("startmenu-footer-hint"))
        .and_then(|el| el.text)
}

fn has_element(menu: &MenuPanel, key: &str) -> bool {
    menu.panel
        .cpu_runtime()
        .runtime()
        .elements()
        .into_iter()
        .any(|el| !el.exiting && el.key.as_deref() == Some(key))
}

fn element_help(menu: &MenuPanel, key: &str) -> Option<String> {
    menu.panel
        .cpu_runtime()
        .runtime()
        .elements()
        .into_iter()
        .find(|el| !el.exiting && el.key.as_deref() == Some(key))
        .and_then(|el| el.help)
}

fn settle_scroll(menu: &mut MenuPanel) {
    menu.panel.cpu_runtime_mut().runtime_mut().settle_all();
    menu.frame(FRAME);
}

fn scroll_viewport_to(menu: &mut MenuPanel, viewport_key: &'static str, y: f32) {
    menu.panel.cpu_runtime_mut().update_state(|_, tx| {
        tx.scroll_to_y(viewport_key, y);
        true
    });
    settle_scroll(menu);
}

fn select_tree_id(menu: &mut MenuPanel, item_id: &str) -> usize {
    let idx = menu
        .state()
        .tree_rows
        .iter()
        .position(|r| r.item_id == item_id)
        .unwrap_or_else(|| panic!("missing tree row {item_id}"));
    menu.update(|s| s.select_tree_row(idx));
    menu.frame(FRAME);
    idx
}

fn menu_item(id: &str, parent: &str, label: &str, kind: MenuKind) -> MenuItem {
    MenuItem {
        id: id.to_owned(),
        parent: parent.to_owned(),
        kind,
        badge: AppBadge::None,
        icon: String::new(),
        app_icon: String::new(),
        icon_path: None,
        app_id: String::new(),
        label: label.to_owned(),
        title: String::new(),
        target: String::new(),
        description: String::new(),
        action_kind: LauncherActionKind::None,
        aliases: Vec::new(),
        search_terms: Vec::new(),
        order: 0,
    }
}

fn overflow_launcher_with_nested_subfolder() -> LauncherSnapshot {
    let apps: Vec<DesktopApp> = (0..24)
        .map(|i| {
            sample_app(
                &format!("tool-{i:02}"),
                &format!("Tool {i:02}"),
                &format!("tool-{i:02}"),
                &["tool"],
            )
        })
        .collect();
    let mut menu_tree = build_kylver_menu_tree(&apps, kylver_services::bundled_preset_names());
    let mut pin_ids: Vec<String> = apps.iter().take(18).map(|a| a.id.clone()).collect();
    pin_ids.push("windows".to_owned());

    for i in 0..16 {
        let id = format!("root_extra_{i:02}");
        let mut item = menu_item(&id, "root", &format!("Extra {i:02}"), MenuKind::Action);
        item.aliases = vec!["extra".to_owned()];
        item.order = 100 + i;
        menu_tree.insert(item);
    }

    let mut nested = menu_item("apps.nested", "apps", "Nested Group", MenuKind::Menu);
    nested.action_kind = LauncherActionKind::Submenu {
        target: "apps.nested".to_owned(),
    };
    nested.aliases = vec!["nested".to_owned()];
    menu_tree.insert(nested);
    menu_tree.insert(menu_item(
        "apps.nested.leaf",
        "apps.nested",
        "Nested Leaf",
        MenuKind::Action,
    ));

    LauncherSnapshot {
        apps,
        open_windows: fixture_launcher().open_windows,
        recent_files: (0..8)
            .map(|i| RecentFile {
                path: PathBuf::from(format!("/home/tester/notes/note-{i}.md")),
                name: format!("note-{i}.md"),
                parent_display: "~/notes".to_owned(),
                is_dir: false,
                modified_unix: 1_700_000_000 + i64::from(i),
                relative_time: "now".to_owned(),
            })
            .collect(),
        pins: PinStore::from_ids(pin_ids),
        menu_tree,
        ..LauncherSnapshot::default()
    }
}

fn overflow_menu() -> MenuPanel {
    let state = StartMenuState::new(
        KylverLook::default(),
        overflow_launcher_with_nested_subfolder(),
        default_test_config(),
    );
    let mut menu = MenuPanel::visible(state);
    menu.panel.on_keyboard_enter();
    menu
}

fn alt_mods() -> Mods {
    Mods {
        alt: true,
        ..Mods::default()
    }
}

fn assert_nested_chrome(menu: &MenuPanel) {
    assert!(has_element(menu, "startmenu-home-btn"));
    assert_eq!(
        element_help(menu, "startmenu-home-btn").as_deref(),
        Some("Back to Home (Alt+Home)")
    );
    let hint = footer_hint(menu).expect("nested footer hint");
    assert!(hint.contains("Bksp Back"), "expected Bksp Back in {hint}");
    assert!(
        hint.contains("Alt+Home Home"),
        "expected Alt+Home Home in {hint}"
    );
    assert!(hint.contains("Esc Close"), "expected Esc Close in {hint}");
}

#[test]
fn open_windows_clear_query_back_enter_reopens_and_escape_twice_dismisses() {
    let mut menu = MenuPanel::default_visible();
    menu.panel.on_keyboard_enter();

    let windows_idx = select_tree_id(&mut menu, "windows");
    assert_ne!(windows_idx, 0);
    assert!(!has_element(&menu, "startmenu-home-btn"));

    menu.press(Key::Enter);
    assert!(matches!(
        &menu.state().mode,
        ViewMode::Browse { route, .. } if route == "windows"
    ));
    assert_nested_chrome(&menu);

    menu.type_text("status");
    assert_eq!(
        footer_hint(&menu).as_deref(),
        Some("No matches in Open Windows · ↵ Search everywhere · Esc Clear")
    );
    menu.press(Key::Left);
    assert!(matches!(
        &menu.state().mode,
        ViewMode::Browse { route, .. } if route == "windows"
    ));
    assert_eq!(menu.state().query.focus, 5);

    menu.press(Key::Escape);
    assert!(menu.state().visible);
    assert!(menu.state().query.text.is_empty());
    assert!(menu.actions().is_empty());
    assert_nested_chrome(&menu);

    menu.press(Key::Backspace);
    assert_eq!(menu.state().mode, ViewMode::Home);
    assert_eq!(menu.state().home_focus, HomeFocus::Menu);
    assert_eq!(
        menu.state().tree_rows[menu.state().tree_selected].item_id,
        "windows"
    );

    menu.press(Key::Enter);
    assert!(matches!(
        &menu.state().mode,
        ViewMode::Browse { route, .. } if route == "windows"
    ));

    menu.type_text("status");
    menu.press(Key::Escape);
    assert!(menu.state().visible);
    assert!(menu.state().query.text.is_empty());
    assert!(menu.actions().is_empty());
    menu.press(Key::Escape);
    assert!(!menu.state().visible);
    assert_eq!(menu.actions(), vec![ShellAction::HideLauncher]);
}

#[test]
fn home_subfolder_clear_back_and_enter_restores_folder_and_home_action() {
    let mut menu = MenuPanel::default_visible();
    menu.panel.on_keyboard_enter();

    let appearance_idx = select_tree_id(&mut menu, "appearance");
    assert_ne!(appearance_idx, 0);
    menu.press(Key::Enter);
    assert!(menu.state().is_in_subfolder());
    assert_eq!(menu.state().menu_folder, "appearance");
    assert_nested_chrome(&menu);

    menu.type_text("tokyo");
    assert!(footer_hint(&menu).is_some_and(|h| h.contains("Esc Clear")));
    menu.press(Key::Left);
    assert_eq!(menu.state().menu_folder, "appearance");
    assert_eq!(menu.state().query.focus, 4);

    menu.press(Key::Escape);
    assert_eq!(menu.state().menu_folder, "appearance");
    assert!(menu.state().query.text.is_empty());

    menu.press(Key::Backspace);
    assert_eq!(menu.state().menu_folder, "root");
    assert_eq!(
        menu.state().tree_rows[menu.state().tree_selected].item_id,
        "appearance"
    );

    menu.press(Key::Enter);
    assert_eq!(menu.state().menu_folder, "appearance");

    menu.key(Key::Home, alt_mods());
    assert_eq!(menu.state().mode, ViewMode::Home);
    assert_eq!(menu.state().menu_folder, "root");
    assert_eq!(menu.state().tree_selected, 0);
}

#[test]
fn expanded_recent_clear_back_reexpands_and_home_collapses() {
    let mut menu = MenuPanel::default_visible();
    menu.panel.on_keyboard_enter();

    select_tree_id(&mut menu, RECENT_FOLDER_ID);
    menu.press(Key::Enter);
    assert!(menu.state().recent_expanded);
    assert_nested_chrome(&menu);

    menu.press(Key::Down);
    assert!(matches!(
        menu.state().tree_rows[menu.state().tree_selected].row_kind,
        TreeRowKind::RecentFile(_)
    ));

    menu.type_text("design");
    assert!(footer_hint(&menu).is_some_and(|h| h.contains("Esc Clear")));
    menu.press(Key::Escape);
    assert!(menu.state().recent_expanded);

    menu.press(Key::Backspace);
    assert!(!menu.state().recent_expanded);
    assert_eq!(
        menu.state().tree_rows[menu.state().tree_selected].item_id,
        RECENT_FOLDER_ID
    );

    menu.press(Key::Enter);
    assert!(menu.state().recent_expanded);

    menu.click("startmenu-home-btn", FRAME);
    assert!(!menu.state().recent_expanded);
    assert_eq!(menu.state().tree_selected, 0);
}

fn assert_home_restored(menu: &MenuPanel, focus: HomeFocus, item_id: &str, expected_scroll: f32) {
    assert_eq!(menu.state().mode, ViewMode::Home);
    assert_eq!(menu.state().home_focus, focus);
    let (actual_id, actual_scroll) = match focus {
        HomeFocus::Menu => (
            menu.state().tree_rows[menu.state().tree_selected]
                .item_id
                .as_str(),
            menu.state().menu_bar.pos().offset[1],
        ),
        HomeFocus::Pinned => (
            menu.state().pinned_tiles[menu.state().pinned_selected]
                .item_id
                .as_str(),
            menu.state().pinned_bar.pos().offset[1],
        ),
    };
    assert_eq!(actual_id, item_id);
    assert!((actual_scroll - expected_scroll).abs() <= 1.0);
}

fn assert_browse_restored(menu: &MenuPanel, route: &str, item_id: &str, expected_scroll: f32) {
    assert!(matches!(
        &menu.state().mode,
        ViewMode::Browse { route: r, .. } if r == route
    ));
    assert_eq!(
        menu.state().browse_rows[menu.state().browse_selected].item_id,
        item_id
    );
    assert!((menu.state().list_bar.pos().offset[1] - expected_scroll).abs() <= 1.0);
}

fn enter_apps_nested(menu: &mut MenuPanel) -> f32 {
    let nested_idx = menu
        .state()
        .browse_rows
        .iter()
        .position(|r| r.item_id == "apps.nested")
        .expect("nested subfolder in apps");
    menu.update(|s| s.select_browse_row(nested_idx));
    scroll_viewport_to(menu, LIST_VIEWPORT_KEY, 200.0);
    let list_scroll = menu.state().list_bar.pos().offset[1];
    assert!(list_scroll > 50.0);
    menu.press(Key::Enter);
    assert!(matches!(
        &menu.state().mode,
        ViewMode::Browse { route, .. } if route == "apps.nested"
    ));
    list_scroll
}

#[test]
fn scrolled_menu_pinned_browse_and_recent_restore_pane_item_and_scroll_offset() {
    let mut menu = overflow_menu();

    scroll_viewport_to(&mut menu, MENU_VIEWPORT_KEY, 160.0);
    let menu_scroll = menu.state().menu_bar.pos().offset[1];
    assert!(menu_scroll > 50.0);
    select_tree_id(&mut menu, "root_extra_10");
    menu.update(|s| s.open_all_apps(None));
    menu.frame(FRAME);
    menu.press(Key::Backspace);
    settle_scroll(&mut menu);
    assert_home_restored(&menu, HomeFocus::Menu, "root_extra_10", menu_scroll);

    menu.press(Key::Tab);
    let win_pin_idx = menu
        .state()
        .pinned_tiles
        .iter()
        .position(|t| t.item_id == "windows")
        .expect("pinned Open Windows tile");
    menu.update(|s| s.select_pinned_tile(win_pin_idx));
    scroll_viewport_to(&mut menu, PINNED_VIEWPORT_KEY, 180.0);
    let pin_scroll = menu.state().pinned_bar.pos().offset[1];
    assert!(pin_scroll > 50.0);
    menu.press(Key::Enter);
    assert!(matches!(
        &menu.state().mode,
        ViewMode::Browse { route, .. } if route == "windows"
    ));
    menu.type_text("status");
    menu.press(Key::Escape);
    menu.press(Key::Backspace);
    settle_scroll(&mut menu);
    assert_home_restored(&menu, HomeFocus::Pinned, "windows", pin_scroll);
    menu.press(Key::Enter);
    assert!(matches!(
        &menu.state().mode,
        ViewMode::Browse { route, .. } if route == "windows"
    ));
    menu.press(Key::Backspace);
    settle_scroll(&mut menu);

    assert_browse_subfolder_and_recent_scroll(&mut menu);
}

fn assert_browse_subfolder_and_recent_scroll(menu: &mut MenuPanel) {
    menu.update(|s| s.open_all_apps(None));
    menu.frame(FRAME);
    let nested_idx = menu
        .state()
        .browse_rows
        .iter()
        .position(|r| r.item_id == "apps.nested")
        .expect("nested subfolder in apps");
    menu.update(|s| s.select_browse_row(nested_idx));
    scroll_viewport_to(menu, LIST_VIEWPORT_KEY, 200.0);
    let list_scroll = menu.state().list_bar.pos().offset[1];
    assert!(list_scroll > 50.0);
    menu.press(Key::Enter);
    assert!(matches!(
        &menu.state().mode,
        ViewMode::Browse { route, .. } if route == "apps.nested"
    ));
    menu.type_text("leaf");
    menu.press(Key::Escape);
    menu.press(Key::Backspace);
    settle_scroll(menu);
    assert!(matches!(
        &menu.state().mode,
        ViewMode::Browse { route, .. } if route == "apps"
    ));
    assert_eq!(
        menu.state().browse_rows[menu.state().browse_selected].item_id,
        "apps.nested"
    );
    assert!((menu.state().list_bar.pos().offset[1] - list_scroll).abs() <= 1.0);
    menu.press(Key::Enter);
    assert!(matches!(
        &menu.state().mode,
        ViewMode::Browse { route, .. } if route == "apps.nested"
    ));
    menu.key(Key::Home, alt_mods());
    settle_scroll(menu);

    scroll_viewport_to(menu, MENU_VIEWPORT_KEY, 120.0);
    let pre_expand_scroll = menu.state().menu_bar.pos().offset[1];
    assert!(pre_expand_scroll > 50.0);
    select_tree_id(menu, RECENT_FOLDER_ID);
    menu.press(Key::Enter);
    assert!(menu.state().recent_expanded);
    scroll_viewport_to(menu, MENU_VIEWPORT_KEY, 280.0);
    menu.press(Key::Backspace);
    settle_scroll(menu);
    assert!(!menu.state().recent_expanded);
    assert_eq!(
        menu.state().tree_rows[menu.state().tree_selected].item_id,
        RECENT_FOLDER_ID
    );
    assert!((menu.state().menu_bar.pos().offset[1] - pre_expand_scroll).abs() <= 1.0);
}

#[test]
fn context_menu_escape_hint_and_closing_restores_menu_item_and_scroll() {
    let mut menu = overflow_menu();

    select_tree_id(&mut menu, "windows");
    scroll_viewport_to(&mut menu, MENU_VIEWPORT_KEY, 90.0);
    let menu_scroll = menu.state().menu_bar.pos().offset[1];
    assert!(menu_scroll > 30.0);
    menu.update(|s| {
        s.open_context_menu(
            "windows".to_owned(),
            "Open Windows".to_owned(),
            true,
            ContextMenuOrigin::MenuItem,
            PointerPress { x: 160.0, y: 200.0 },
        );
        s.tree_selected = 0;
    });
    menu.frame(FRAME);
    assert_eq!(
        footer_hint(&menu).as_deref(),
        Some("↑↓ Navigate · ↵ Select · Esc Close menu")
    );
    menu.press(Key::Escape);
    settle_scroll(&mut menu);
    assert!(menu.state().context_menu.is_none());
    assert_home_restored(&menu, HomeFocus::Menu, "windows", menu_scroll);
    menu.press(Key::Enter);
    assert!(matches!(
        &menu.state().mode,
        ViewMode::Browse { route, .. } if route == "windows"
    ));
}

#[test]
fn context_menu_closing_restores_pinned_tile_and_browse_row() {
    let mut menu = overflow_menu();
    let pin_idx = menu
        .state()
        .pinned_tiles
        .iter()
        .position(|t| t.item_id == "apps.tool-12")
        .expect("pinned tool-12");
    menu.update(|s| s.select_pinned_tile(pin_idx));
    scroll_viewport_to(&mut menu, PINNED_VIEWPORT_KEY, 160.0);
    assert!(menu.state().pinned_bar.pos().offset[1] > 40.0);
    menu.update(|s| {
        s.open_context_menu(
            "apps.tool-12".to_owned(),
            "Tool 12".to_owned(),
            false,
            ContextMenuOrigin::PinnedTile { index: pin_idx },
            PointerPress { x: 640.0, y: 260.0 },
        );
        s.home_focus = HomeFocus::Menu;
        s.pinned_selected = 0;
    });
    menu.frame(FRAME);
    assert_eq!(
        footer_hint(&menu).as_deref(),
        Some("↑↓ Navigate · ↵ Select · Esc Close menu")
    );
    menu.update(|s| s.close_context_menu());
    menu.frame(FRAME);
    assert_eq!(menu.state().home_focus, HomeFocus::Pinned);
    assert_eq!(
        menu.state().pinned_tiles[menu.state().pinned_selected].item_id,
        "apps.tool-12"
    );

    menu.update(|s| s.open_all_apps(None));
    menu.frame(FRAME);
    let nested_idx = menu
        .state()
        .browse_rows
        .iter()
        .position(|r| r.item_id == "apps.nested")
        .expect("nested row");
    menu.update(|s| s.select_browse_row(nested_idx));
    scroll_viewport_to(&mut menu, LIST_VIEWPORT_KEY, 180.0);
    let list_scroll = menu.state().list_bar.pos().offset[1];
    menu.update(|s| {
        s.open_context_menu(
            "apps.nested".to_owned(),
            "Nested Group".to_owned(),
            true,
            ContextMenuOrigin::MenuItem,
            PointerPress { x: 240.0, y: 240.0 },
        );
        s.browse_selected = 0;
    });
    menu.frame(FRAME);
    menu.press(Key::Escape);
    settle_scroll(&mut menu);
    assert_eq!(
        menu.state().browse_rows[menu.state().browse_selected].item_id,
        "apps.nested"
    );
    assert!((menu.state().list_bar.pos().offset[1] - list_scroll).abs() <= 1.0);
}

#[test]
fn whitespace_query_and_no_verb_search_row_show_esc_clear_and_keep_caret_keys() {
    let mut menu = overflow_menu();

    menu.type_text("   ");
    assert!(!menu.state().is_searching());
    assert_eq!(footer_hint(&menu).as_deref(), Some("Esc Clear"));
    menu.press(Key::Left);
    assert_eq!(menu.state().query.focus, 2);
    menu.press(Key::Escape);
    assert!(menu.state().query.text.is_empty());
    assert!(menu.state().visible);

    menu.type_text("Extra 00");
    assert!(menu.state().is_searching());
    assert_eq!(menu.state().selected_footer_verb(), None);
    assert_eq!(
        footer_hint(&menu).as_deref(),
        Some("↑↓ Navigate · Esc Clear")
    );
    menu.press(Key::Home);
    assert_eq!(menu.state().query.focus, 0);
    assert_eq!(menu.state().query.text, "Extra 00");
    menu.key(Key::Home, alt_mods());
    assert_eq!(menu.state().query.text, "Extra 00");

    menu.press(Key::Escape);
    assert!(menu.state().query.text.is_empty());
    assert!(
        footer_hint(&menu).is_some_and(|h| h.contains("Esc Close") && !h.contains("Bksp Back"))
    );
}

#[test]
fn activation_clears_context_menu_origin_so_later_close_does_not_restore() {
    let mut menu = overflow_menu();

    select_tree_id(&mut menu, "windows");
    let action_idx = menu
        .state()
        .tree_rows
        .iter()
        .position(|r| r.item_id == "root_extra_02")
        .expect("root_extra_02 row");
    menu.update(|s| {
        s.open_context_menu(
            "windows".to_owned(),
            "Open Windows".to_owned(),
            true,
            ContextMenuOrigin::MenuItem,
            PointerPress { x: 160.0, y: 200.0 },
        );
        s.tree_selected = action_idx;
        s.activate_tree_row_with_shift(action_idx, false, None);
        s.tree_selected = 0;
        s.close_context_menu();
    });
    assert_eq!(menu.state().tree_selected, 0);

    menu.update(|s| {
        s.visible = true;
        s.open_context_menu(
            "windows".to_owned(),
            "Open Windows".to_owned(),
            true,
            ContextMenuOrigin::MenuItem,
            PointerPress { x: 160.0, y: 200.0 },
        );
        s.activate_item_by_id_with_shift("root_extra_02", false, None);
        s.tree_selected = 0;
        s.close_context_menu();
    });
    assert_eq!(menu.state().tree_selected, 0);

    menu.update(|s| {
        s.visible = true;
        s.open_all_apps(None);
    });
    menu.frame(FRAME);
    let app_idx = menu
        .state()
        .browse_rows
        .iter()
        .position(|r| r.item_id == "apps.tool-05")
        .expect("apps.tool-05 row");
    menu.update(|s| {
        s.open_context_menu(
            "apps.nested".to_owned(),
            "Nested Group".to_owned(),
            true,
            ContextMenuOrigin::MenuItem,
            PointerPress { x: 240.0, y: 240.0 },
        );
        s.activate_browse_index_with_shift(app_idx, false, None);
        s.browse_selected = 0;
        s.close_context_menu();
    });
    assert_eq!(menu.state().browse_selected, 0);
}

#[test]
fn breadcrumb_jump_restores_menu_origin_and_scroll() {
    let mut menu = overflow_menu();

    scroll_viewport_to(&mut menu, MENU_VIEWPORT_KEY, 160.0);
    let menu_scroll = menu.state().menu_bar.pos().offset[1];
    assert!(menu_scroll > 50.0);
    select_tree_id(&mut menu, "root_extra_10");
    menu.update(|s| s.open_all_apps(None));
    menu.frame(FRAME);

    let list_scroll = enter_apps_nested(&mut menu);
    menu.click("startmenu-crumb-0", FRAME);
    settle_scroll(&mut menu);
    assert_browse_restored(&menu, "apps", "apps.nested", list_scroll);

    menu.press(Key::Backspace);
    settle_scroll(&mut menu);
    assert_home_restored(&menu, HomeFocus::Menu, "root_extra_10", menu_scroll);
}

#[test]
fn breadcrumb_jump_restores_pinned_origin_and_scroll() {
    let mut menu = overflow_menu();
    menu.update(|s| {
        s.pin_item("apps");
    });
    menu.frame(FRAME);
    menu.press(Key::Tab);
    let apps_pin_idx = menu
        .state()
        .pinned_tiles
        .iter()
        .position(|t| t.item_id == "apps")
        .expect("pinned apps tile");
    menu.update(|s| s.select_pinned_tile(apps_pin_idx));
    scroll_viewport_to(&mut menu, PINNED_VIEWPORT_KEY, 180.0);
    let pin_scroll = menu.state().pinned_bar.pos().offset[1];
    assert!(pin_scroll > 50.0);

    menu.press(Key::Enter);
    let list_scroll = enter_apps_nested(&mut menu);
    menu.click("startmenu-crumb-0", FRAME);
    settle_scroll(&mut menu);
    assert_browse_restored(&menu, "apps", "apps.nested", list_scroll);

    menu.press(Key::Backspace);
    settle_scroll(&mut menu);
    assert_home_restored(&menu, HomeFocus::Pinned, "apps", pin_scroll);
}

#[test]
fn breadcrumb_jump_rewinds_direct_open_route_and_nested_drilldown() {
    let mut launcher = overflow_launcher_with_nested_subfolder();
    let mut sub = menu_item(
        "apps.nested.sub",
        "apps.nested",
        "Deep Group",
        MenuKind::Menu,
    );
    sub.action_kind = LauncherActionKind::Submenu {
        target: "apps.nested.sub".to_owned(),
    };
    launcher.menu_tree.insert(sub);
    let state = StartMenuState::new(KylverLook::default(), launcher, default_test_config());
    let mut menu = MenuPanel::visible(state);
    menu.panel.on_keyboard_enter();

    menu.update(|s| s.open_route("apps.nested", None));
    menu.frame(FRAME);
    assert_eq!(menu.state().nav_stack, vec!["root", "apps"]);
    menu.click("startmenu-crumb-0", FRAME);
    assert!(matches!(
        &menu.state().mode,
        ViewMode::Browse { route, .. } if route == "apps"
    ));
    assert_eq!(menu.state().nav_stack, vec!["root"]);
    assert_eq!(
        menu.state().browse_rows[menu.state().browse_selected].item_id,
        "apps.nested"
    );

    menu.update(|s| s.open_route("apps.nested", None));
    menu.frame(FRAME);
    let sub_idx = menu
        .state()
        .browse_rows
        .iter()
        .position(|r| r.item_id == "apps.nested.sub")
        .expect("apps.nested.sub row");
    menu.update(|s| s.activate_browse_index(sub_idx, None));
    menu.frame(FRAME);
    assert_eq!(menu.state().nav_stack, vec!["root", "apps", "apps.nested"]);
    menu.click("startmenu-crumb-0", FRAME);
    assert!(matches!(
        &menu.state().mode,
        ViewMode::Browse { route, .. } if route == "apps"
    ));
    assert_eq!(menu.state().nav_stack, vec!["root"]);
    assert_eq!(
        menu.state().browse_rows[menu.state().browse_selected].item_id,
        "apps.nested"
    );
    menu.press(Key::Backspace);
    assert_eq!(menu.state().mode, ViewMode::Home);
    assert!(menu.state().nav_stack.is_empty());
}

#[test]
fn duplicate_route_push_keeps_nav_and_return_stacks_in_lockstep() {
    let mut launcher = overflow_launcher_with_nested_subfolder();
    let mut self_link = menu_item("apps.self_link", "apps", "Apps Link", MenuKind::Link);
    self_link.target = "apps".to_owned();
    self_link.action_kind = LauncherActionKind::Submenu {
        target: "apps".to_owned(),
    };
    launcher.menu_tree.insert(self_link);
    let state = StartMenuState::new(KylverLook::default(), launcher, default_test_config());
    let mut menu = MenuPanel::visible(state);
    menu.panel.on_keyboard_enter();

    select_tree_id(&mut menu, "root_extra_10");
    menu.update(|s| s.open_all_apps(None));
    menu.frame(FRAME);
    assert_eq!(menu.state().nav_stack, vec!["root"]);

    let link_idx = menu
        .state()
        .browse_rows
        .iter()
        .position(|r| r.item_id == "apps.self_link")
        .expect("apps.self_link row");
    menu.update(|s| s.activate_browse_index(link_idx, None));
    menu.frame(FRAME);
    assert_eq!(menu.state().nav_stack, vec!["root", "apps"]);

    let nested_idx = menu
        .state()
        .browse_rows
        .iter()
        .position(|r| r.item_id == "apps.nested")
        .expect("apps.nested row");
    menu.update(|s| s.activate_browse_index(nested_idx, None));
    menu.frame(FRAME);
    assert_eq!(menu.state().nav_stack, vec!["root", "apps"]);

    menu.press(Key::Backspace);
    assert!(matches!(
        &menu.state().mode,
        ViewMode::Browse { route, .. } if route == "apps"
    ));
    assert_eq!(
        menu.state().browse_rows[menu.state().browse_selected].item_id,
        "apps.nested"
    );
    assert_eq!(menu.state().nav_stack, vec!["root", "apps"]);

    menu.press(Key::Backspace);
    assert!(matches!(
        &menu.state().mode,
        ViewMode::Browse { route, .. } if route == "apps"
    ));
    assert_eq!(
        menu.state().browse_rows[menu.state().browse_selected].item_id,
        "apps.self_link"
    );
    assert_eq!(menu.state().nav_stack, vec!["root"]);

    menu.press(Key::Backspace);
    assert_eq!(menu.state().mode, ViewMode::Home);
    assert_eq!(
        menu.state().tree_rows[menu.state().tree_selected].item_id,
        "root_extra_10"
    );
    assert!(menu.state().nav_stack.is_empty());
}

#[test]
fn context_menu_footer_takes_precedence_over_status_hint() {
    let mut menu = overflow_menu();
    select_tree_id(&mut menu, "windows");
    menu.update(|s| s.set_status_hint("Pinned Open Windows"));
    menu.frame(FRAME);
    assert_eq!(footer_hint(&menu).as_deref(), Some("Pinned Open Windows"));

    menu.update(|s| {
        s.open_context_menu(
            "windows".to_owned(),
            "Open Windows".to_owned(),
            true,
            ContextMenuOrigin::MenuItem,
            PointerPress { x: 160.0, y: 200.0 },
        );
    });
    menu.frame(FRAME);
    assert_eq!(
        footer_hint(&menu).as_deref(),
        Some("↑↓ Navigate · ↵ Select · Esc Close menu")
    );

    menu.press(Key::Escape);
    assert!(menu.state().context_menu.is_none());
    assert_eq!(footer_hint(&menu).as_deref(), Some("Pinned Open Windows"));
}
