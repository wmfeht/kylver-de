// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn typing_filters_apps_and_windows_and_return_dispatches_launch_or_focus() {
    let mut menu = MenuPanel::default_visible();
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
                desktop_id: Some("btop".to_owned()),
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
fn ctrl_1_through_9_launches_pinned_slots_in_list_layout() {
    let mut menu = MenuPanel::default_visible();
    assert_eq!(menu.state().pinned_cols(), SHELF_COLUMNS);
    assert_eq!(panel_size(), (SHELF_WIDTH, SHELF_ONE_ROW_HEIGHT));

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
                desktop_id: Some("firefox".to_owned()),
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
                desktop_id: Some("foot".to_owned()),
            },
            ShellAction::HideLauncher,
        ]
    );
}

#[test]
fn escape_clears_query_first_then_dismisses_and_scrim_click_dismisses() {
    let mut menu = MenuPanel::default_visible();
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
    // Re-show and search -> verify selection tracking.
    let state = fixture_state();
    let mut menu = MenuPanel::visible(state);
    menu.panel.on_keyboard_enter();
    let pin = pinned_tile_key(&menu.state().pinned_tiles[0].item_id);
    assert_selected(&mut menu, &pin, "option");
    menu.type_text("6 * 7");
    assert_eq!(
        menu.state().search_rows[0].section,
        SearchSection::Calculator
    );
    assert_selected(&mut menu, &row_element_key(0), "option");
}

#[test]
fn keyboard_navigation_ctrl_shortcuts_and_collapsible_recent_folder() {
    let mut menu = MenuPanel::default_visible();
    menu.panel.on_keyboard_enter();

    // Shelf keyboard navigation moves across occupied tiles only.
    assert_eq!(menu.state().home_focus, HomeFocus::Pinned);
    assert_eq!(menu.state().pinned_selected, 0);
    menu.press(Key::Right);
    assert_eq!(menu.state().pinned_selected, 1);
    menu.press(Key::Right);
    assert_eq!(menu.state().pinned_selected, 1); // stays on last occupied
    menu.press(Key::Left);
    assert_eq!(menu.state().pinned_selected, 0);

    // Ctrl+N / Ctrl+K navigate inside All apps browser, Ctrl+W/U edit query, Ctrl+R reloads theme.
    let ctrl = Mods {
        ctrl: true,
        ..Mods::default()
    };
    menu.update(|s| s.open_browse_root(None));
    menu.frame(FRAME);
    let initial = menu.state().browse_selected;
    menu.shortcut("n", ctrl);
    assert_eq!(menu.state().browse_selected, initial + 1);
    menu.shortcut("k", ctrl);
    assert_eq!(menu.state().browse_selected, initial);
    menu.press(Key::Escape);
    assert_eq!(menu.state().mode, ViewMode::Home);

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
    let mut menu = MenuPanel::default_visible();
    menu.panel.on_keyboard_enter();

    // Navigate via dotted path `appearance`, verify breadcrumbs, then Backspace back.
    let _ = menu.command("show", "appearance");
    menu.frame(0.0);
    assert!(matches!(
        &menu.state().mode,
        ViewMode::Browse { route, breadcrumbs }
            if route == "appearance"
                && breadcrumbs == &["Appearance".to_owned()]
    ));

    // PageDown / PageUp and Tab / Shift+Tab navigate the submenu list.
    let count = menu.state().browse_rows.len();
    assert!(count >= 2);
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

    // Backspace steps back from `appearance` -> `Home`.
    menu.press(Key::Backspace);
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
    let mut menu = MenuPanel::default_visible();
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

fn footer_text(menu: &MenuPanel, key: &str) -> Option<String> {
    menu.panel
        .cpu_runtime()
        .runtime()
        .elements()
        .into_iter()
        .find(|el| !el.exiting && el.key.as_deref() == Some(key))
        .and_then(|el| el.text.or(el.label))
}

fn apps_overflow_launcher() -> LauncherSnapshot {
    let apps = [
        (
            "btop",
            "Btop Monitor",
            "Interactive system resource monitor",
        ),
        ("files", "Files", "Browse local files"),
        ("firefox", "Firefox", "Web browser"),
        ("foot", "Foot Terminal", "Terminal emulator"),
        (
            "docs",
            "Kylver Docs",
            "Desktop architecture and Lua extension guide",
        ),
        (
            "settings",
            "Kylver Settings",
            "Desktop appearance and inputs",
        ),
        ("nvim", "Neovim", "Hyperextensible Vim-based text editor"),
        ("spotify", "Spotify", "Music streaming"),
    ]
    .into_iter()
    .map(|(id, name, desc)| {
        let mut app = sample_app(id, name, id, &[id]);
        app.comment = desc.to_owned();
        app.generic_name = desc.to_owned();
        app
    })
    .collect::<Vec<_>>();
    let menu_tree = build_kylver_menu_tree(&apps, kylver_services::bundled_preset_names());
    let pins = PinStore::from_ids(
        ["foot", "firefox", "nvim", "spotify", "files", "settings"]
            .into_iter()
            .map(|id| format!("apps.{id}")),
    );
    LauncherSnapshot {
        apps,
        pins,
        menu_tree,
        ..LauncherSnapshot::default()
    }
}

fn assert_row_fully_visible(menu: &MenuPanel, row_idx: usize, context: &str) {
    let rt = menu.panel.cpu_runtime().runtime();
    let viewport = rt
        .presented(LIST_VIEWPORT_KEY)
        .expect("list viewport presented")
        .0;
    let footer = rt
        .presented("startmenu-footer")
        .expect("footer presented")
        .0;
    let row = rt
        .presented(&row_element_key(row_idx))
        .unwrap_or_else(|| panic!("{context}: row {row_idx} must be presented"))
        .0;
    let visible_bottom = (viewport[1] + viewport[3]).min(footer[1]);
    assert!(
        row[1] >= viewport[1] - 0.5 && row[1] + row[3] <= visible_bottom + 0.5,
        "{context}: row {row_idx} {row:?} clipped outside viewport {viewport:?} / footer {footer:?}"
    );
}

fn open_all_apps_menu(roundness: f32, mono_sans: bool) -> MenuPanel {
    let mut tokens = kylver_tokens::SemanticTokens::dark_default();
    tokens.roundness = roundness;
    if mono_sans {
        tokens.typography.sans = "FiraCode Nerd Font Propo".to_owned();
        tokens.typography.mono = "FiraCode Nerd Font Propo".to_owned();
    }
    let mut state = StartMenuState::new(
        KylverLook::from_tokens(&tokens),
        apps_overflow_launcher(),
        default_test_config(),
    );
    state.set_viewport((640.0, 900.0));
    let mut menu = MenuPanel::visible(state);
    if mono_sans {
        menu.panel
            .cpu_runtime_mut()
            .runtime_mut()
            .set_font_families("FiraCode Nerd Font Propo", "FiraCode Nerd Font Propo");
    }
    menu.panel.set_viewport((640.0, 900.0), 1.0);
    menu.panel.on_keyboard_enter();
    menu.type_text("apps");
    menu.press(Key::Enter);
    menu.panel.cpu_runtime_mut().runtime_mut().settle_all();
    menu.frame(FRAME);
    menu
}

#[derive(Clone, Copy)]
struct FooterExpect<'a> {
    title: &'a str,
    hint: &'a str,
}

fn assert_footer_matches(menu: &MenuPanel, expected: FooterExpect<'_>) {
    assert_eq!(
        footer_text(menu, "startmenu-footer-title").as_deref(),
        Some(expected.title)
    );
    assert_eq!(
        footer_text(menu, "startmenu-footer-hint").as_deref(),
        Some(expected.hint)
    );
}

fn assert_apps_end_home_and_activation(roundness: f32, mono_sans: bool) {
    let mut menu = open_all_apps_menu(roundness, mono_sans);
    assert_eq!(menu.state().browse_selected, 0);
    assert_footer_matches(
        &menu,
        FooterExpect {
            title: "Btop Monitor",
            hint: "↵ Open · Backspace Back",
        },
    );

    menu.press(Key::End);
    menu.panel.cpu_runtime_mut().runtime_mut().settle_all();
    menu.frame(FRAME);
    let last = menu.state().browse_rows.len() - 1;
    assert_eq!(menu.state().browse_selected, last);
    assert_footer_matches(
        &menu,
        FooterExpect {
            title: "Spotify",
            hint: "↵ Open · Backspace Back",
        },
    );
    assert_row_fully_visible(&menu, last, "All apps after End");

    menu.press(Key::Home);
    menu.panel.cpu_runtime_mut().runtime_mut().settle_all();
    menu.frame(FRAME);
    assert_eq!(menu.state().browse_selected, 0);
    assert_footer_matches(
        &menu,
        FooterExpect {
            title: "Btop Monitor",
            hint: "↵ Open · Backspace Back",
        },
    );
    assert_row_fully_visible(&menu, 0, "All apps after Home");

    for _ in 0..last {
        menu.press(Key::Down);
    }
    menu.panel.cpu_runtime_mut().runtime_mut().settle_all();
    menu.frame(FRAME);
    assert_eq!(menu.state().browse_selected, last);
    assert_footer_matches(
        &menu,
        FooterExpect {
            title: "Spotify",
            hint: "↵ Open · Backspace Back",
        },
    );
    assert_row_fully_visible(&menu, last, "All apps after repeated Down");

    menu.press(Key::Enter);
    assert!(matches!(
        menu.actions().first(),
        Some(ShellAction::LaunchApp { program, .. }) if program == "spotify"
    ));
}

#[test]
fn all_apps_end_home_down_footer_scroll_and_activation_stay_synchronized() {
    for (roundness, mono_sans) in [(1.0, false), (0.0, true)] {
        assert_apps_end_home_and_activation(roundness, mono_sans);
    }
}

#[test]
fn pinned_shelf_end_home_footer_and_activation_stay_synchronized() {
    let mut state = StartMenuState::new(
        KylverLook::default(),
        apps_overflow_launcher(),
        default_test_config(),
    );
    state.set_viewport((744.0, 900.0));
    let mut menu = MenuPanel::visible(state);
    menu.panel.set_viewport((744.0, 900.0), 1.0);
    menu.panel.on_keyboard_enter();

    assert_eq!(menu.state().pinned_selected, 0);
    assert_eq!(
        footer_text(&menu, "startmenu-footer-title").as_deref(),
        Some("Foot Terminal")
    );
    assert_eq!(
        footer_text(&menu, "startmenu-footer-hint").as_deref(),
        Some("↵ Open · Alt+←→ Move")
    );

    menu.press(Key::End);
    menu.frame(FRAME);
    let last = menu.state().pinned_tiles.len() - 1;
    assert_eq!(menu.state().pinned_selected, last);
    assert_eq!(
        footer_text(&menu, "startmenu-footer-title").as_deref(),
        Some("Kylver Settings")
    );

    menu.press(Key::Home);
    menu.frame(FRAME);
    assert_eq!(menu.state().pinned_selected, 0);
    assert_eq!(
        footer_text(&menu, "startmenu-footer-title").as_deref(),
        Some("Foot Terminal")
    );

    menu.press(Key::Enter);
    assert!(matches!(
        menu.actions().first(),
        Some(ShellAction::LaunchApp { program, .. }) if program == "foot"
    ));
}
