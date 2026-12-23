// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn typing_filters_apps_and_windows_and_return_dispatches_launch_or_focus() {
    let mut menu = MenuPanel::with_layout(LauncherLayout::StartMenu);
    menu.panel.on_keyboard_enter();

    // Type "btop" -> filters to TUI app Btop Monitor.
    menu.type_text("btop");
    assert!(menu.state().is_searching());
    assert_eq!(menu.state().search_rows[0].row.item_id, "apps.btop");

    // Press Return -> dispatches LaunchApp (terminal = true) + HideLauncher.
    menu.press(Key::Enter);
    let actions = menu.actions();
    assert_eq!(
        actions,
        vec![
            ShellAction::LaunchApp {
                program: "btop".to_owned(),
                args: vec!["--utf-force".to_owned()],
                terminal: true,
            },
            ShellAction::HideLauncher,
        ]
    );

    // Re-show and search for open window "Rust Docs" -> Return focuses window 42.
    menu.show();
    menu.type_text("Rust Docs");
    assert_eq!(menu.state().search_rows[0].section, SearchSection::Windows);
    menu.press(Key::Enter);
    assert_eq!(
        menu.actions(),
        vec![ShellAction::FocusWindow(42), ShellAction::HideLauncher]
    );

    // Re-show and search for recent file "design-plan" -> Return dispatches OpenFile.
    menu.show();
    menu.type_text("design");
    assert_eq!(menu.state().search_rows[0].section, SearchSection::Recent);
    menu.press(Key::Enter);
    assert_eq!(
        menu.actions(),
        vec![
            ShellAction::OpenFile("/home/tester/notes/design-plan.md".to_owned()),
            ShellAction::HideLauncher,
        ]
    );
}

#[test]
fn ctrl_1_through_9_launches_pinned_slots_and_omacast_uses_4_columns() {
    let mut menu = MenuPanel::with_layout(LauncherLayout::Omacast);
    assert_eq!(menu.state().pinned_cols(), 4);
    assert_eq!(panel_size(LauncherLayout::Omacast), (960.0, 600.0));
    assert_eq!(panel_size(LauncherLayout::StartMenu), (780.0, 760.0));

    menu.panel.on_keyboard_enter();
    let alt = Mods {
        alt: true,
        ..Mods::default()
    };

    menu.shortcut("2", alt);
    assert!(menu.actions().is_empty());
    let ctrl = Mods {
        ctrl: true,
        cmd: true,
        ..Mods::default()
    };
    menu.key(Key::Command('2'), ctrl);
    assert_eq!(
        menu.actions(),
        vec![
            ShellAction::LaunchApp {
                program: "firefox".to_owned(),
                args: vec!["--new-window".to_owned()],
                terminal: false,
            },
            ShellAction::HideLauncher,
        ]
    );

    // Re-show and press Ctrl+1 -> launches first pinned slot (apps.foot).
    menu.show();
    menu.shortcut("1", ctrl);
    assert_eq!(
        menu.actions(),
        vec![
            ShellAction::LaunchApp {
                program: "foot".to_owned(),
                args: vec!["--title".to_owned(), "Shell".to_owned()],
                terminal: false,
            },
            ShellAction::HideLauncher,
        ]
    );
}

#[test]
fn escape_clears_query_first_then_dismisses_and_scrim_click_dismisses() {
    let mut menu = MenuPanel::with_layout(LauncherLayout::StartMenu);
    menu.panel.on_keyboard_enter();

    // Type query "fire".
    menu.type_text("fire");
    assert_eq!(menu.state().query.text, "fire");

    // First Escape clears query without dismissing.
    menu.press(Key::Escape);
    assert!(menu.state().query.text.is_empty());
    assert!(menu.actions().is_empty());
    assert!(menu.state().visible);

    // Second Escape dispatches HideLauncher.
    menu.press(Key::Escape);
    assert_eq!(menu.actions(), vec![ShellAction::HideLauncher]);
    assert!(!menu.state().visible);

    // Re-show and click on scrim outside the centered 780x760 panel at (10, 10).
    menu.show();
    menu.click_at((10.0, 10.0), 0.0);
    assert_eq!(menu.actions(), vec![ShellAction::HideLauncher]);
}

#[track_caller]
fn assert_selected(menu: &mut MenuPanel, key: &str, role: &str) {
    use kylver_protocol::automation::ControlState;
    menu.panel.observe_next_frame(1);
    menu.frame(FRAME);
    let runtime = menu.panel.cpu_runtime();
    let tree = menu
        .panel
        .panel_tree(1, runtime.frame_seq())
        .expect("launcher observation");
    let mut selected = tree
        .nodes
        .iter()
        .filter(|node| node.states.contains(&ControlState::Selected));
    let row = selected.next().expect("selected launcher item");
    assert!(selected.next().is_none(), "ambiguous selection");
    assert_eq!(row.role, role);
    let (bounds, _) = runtime.runtime().presented(key).expect("visible item");
    assert_eq!(row.bounds_logical, bounds.map(f64::from));
}

#[test]
fn launcher_selection_tracks_the_active_pane_and_calculator() {
    for (layout, role) in [
        (PinnedLayout::List, "option"),
        (PinnedLayout::Tiles, "gridcell"),
    ] {
        let mut state = fixture_state();
        state.config.pinned_layout = layout;
        let mut menu = MenuPanel::visible(state);
        menu.panel.on_keyboard_enter();
        let first = tree_row_key(&menu.state().tree_rows[0].item_id);
        assert_selected(&mut menu, &first, "option");
        menu.press(Key::Tab);
        let pin = pinned_tile_key(&menu.state().pinned_tiles[0].item_id);
        assert_selected(&mut menu, &pin, role);
        menu.type_text("6 * 7");
        assert_eq!(
            menu.state().search_rows[0].section,
            SearchSection::Calculator
        );
        assert_selected(&mut menu, &row_element_key(0), "option");
    }
}

#[test]
fn keyboard_navigation_ctrl_shortcuts_and_collapsible_recent_folder() {
    let mut menu = MenuPanel::with_layout(LauncherLayout::StartMenu);
    menu.panel.on_keyboard_enter();

    // Tab switches Home focus from Menu to Pinned and back.
    assert_eq!(menu.state().home_focus, HomeFocus::Menu);
    menu.press(Key::Tab);
    assert_eq!(menu.state().home_focus, HomeFocus::Pinned);
    menu.press(Key::Tab);
    assert_eq!(menu.state().home_focus, HomeFocus::Menu);

    // Ctrl+N moves down, Ctrl+P moves back up.
    let ctrl = Mods {
        ctrl: true,
        ..Mods::default()
    };
    let initial = menu.state().tree_selected;
    menu.shortcut("n", ctrl);
    assert_eq!(menu.state().tree_selected, initial + 1);
    menu.shortcut("p", ctrl);
    assert_eq!(menu.state().tree_selected, initial);

    // Expand and collapse the inline Recent folder with Right / Left.
    let recent_idx = menu
        .state()
        .tree_rows
        .iter()
        .position(|r| matches!(r.row_kind, TreeRowKind::RecentFolder))
        .expect("recent folder row");
    menu.update(|s| {
        s.tree_selected = recent_idx;
    });
    menu.press(Key::Right);
    assert!(menu.state().recent_expanded);
    assert!(
        menu.state()
            .tree_rows
            .iter()
            .any(|r| matches!(r.row_kind, TreeRowKind::RecentFile(_)))
    );
    menu.press(Key::Left);
    assert!(!menu.state().recent_expanded);

    // Ctrl+W deletes last word, Ctrl+U clears query, Ctrl+R reloads theme.
    menu.type_text("foo bar");
    menu.shortcut("w", ctrl);
    assert_eq!(menu.state().query.text, "foo ");
    menu.shortcut("u", ctrl);
    assert!(menu.state().query.text.is_empty());

    menu.shortcut("r", ctrl);
    assert_eq!(menu.actions(), vec![ShellAction::ReloadTheme]);
}

#[test]
fn page_navigation_shift_tab_breadcrumb_back_and_context_sync() {
    let mut menu = MenuPanel::with_layout(LauncherLayout::StartMenu);
    menu.panel.on_keyboard_enter();

    // Navigate via dotted path `appearance.themes`, verify breadcrumbs, then Backspace back.
    let _ = menu.command("show", "appearance.themes");
    menu.frame(0.0);
    assert!(matches!(
        &menu.state().mode,
        ViewMode::Browse { route, breadcrumbs }
            if route == "appearance.themes"
                && breadcrumbs == &["Appearance".to_owned(), "Themes".to_owned()]
    ));

    // PageDown / PageUp and Tab / Shift+Tab navigate the theme list.
    let count = menu.state().browse_rows.len();
    assert!(count >= 4);
    menu.press(Key::PageDown);
    assert_eq!(menu.state().browse_selected, count - 1);
    menu.press(Key::PageUp);
    assert_eq!(menu.state().browse_selected, 0);

    menu.press(Key::Tab);
    assert_eq!(menu.state().browse_selected, 1);
    let shift = Mods {
        shift: true,
        ..Mods::default()
    };
    menu.key(Key::Tab, shift);
    assert_eq!(menu.state().browse_selected, 0);

    // Backspace steps back from `appearance.themes` -> `appearance` -> `Home`.
    menu.press(Key::Backspace);
    assert!(matches!(
        &menu.state().mode,
        ViewMode::Browse { route, .. } if route == "appearance"
    ));
    menu.press(Key::Left);
    assert_eq!(menu.state().mode, ViewMode::Home);

    // Context sync applies live theme preset from ServiceHub without touching disk.
    let hub = ServiceHub::offline();
    let _ = hub.apply_theme_preset("nord").expect("apply nord preset");
    let snap = Arc::new(hub.snapshot());
    let ctx = SurfaceContext::new(START_MENU_ID, snap, None, (1440.0, 900.0), 1.0, true);
    menu.panel.on_context(&ctx);
    assert_eq!(menu.state().look.name, "nord");
}

#[test]
fn ctrl_comma_and_settings_menu_item_emit_open_settings_and_hide_launcher() {
    let mut menu = MenuPanel::with_layout(LauncherLayout::StartMenu);
    menu.panel.on_keyboard_enter();

    // 1. Ctrl+, emits OpenSettings(None) followed by HideLauncher.
    let ctrl = Mods {
        ctrl: true,
        ..Mods::default()
    };
    menu.shortcut(",", ctrl);
    assert_eq!(
        menu.actions(),
        vec![ShellAction::OpenSettings(None), ShellAction::HideLauncher]
    );

    // 2. Top-level "Settings" entry exists in the built-in menu tree and activating it emits
    //    OpenSettings(None) + HideLauncher.
    let mut state = fixture_state();
    let settings_idx = state
        .tree_rows
        .iter()
        .position(|row| row.item_id == "settings")
        .expect("top-level settings entry present");
    assert_eq!(state.tree_rows[settings_idx].label, "Settings");
    state.activate_tree_row(settings_idx, None);
    assert_eq!(
        state.take_actions(),
        vec![ShellAction::OpenSettings(None), ShellAction::HideLauncher]
    );
}

#[test]
fn keyboard_search_ignores_jitter_until_pointer_motion_accumulates() {
    let mut state = fixture_state();
    state.set_query("r");
    assert!(state.search_rows.len() > 1);
    let origin = PointerPress { x: 40.0, y: 60.0 };
    state.hover_search_row(0, origin);
    state.step_selection(1, None);
    assert!(!state.hover_search_row(0, PointerPress { x: 41., ..origin }));
    assert_eq!(state.search_selected, 1);
    assert!(state.hover_search_row(0, PointerPress { x: 42., ..origin }));
    assert_eq!(state.search_selected, 0);
}
