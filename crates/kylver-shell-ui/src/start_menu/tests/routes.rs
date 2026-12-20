// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn route_navigation_toggles_switches_closes_and_applies_themes_and_power() {
    let state = fixture_state();
    let mut menu = MenuPanel::new(state);
    menu.panel.set_viewport((1440.0, 900.0), 1.0);

    // Initially hidden -> toggle("apps") opens Apps browse mode.
    let opened = menu.command("toggle", "apps");
    assert_eq!(opened["visible"], true);
    assert_eq!(opened["action"], "opened");
    assert!(matches!(
        &menu.state().mode,
        ViewMode::Browse { route, breadcrumbs }
            if route == "apps" && breadcrumbs == &["Apps".to_owned()]
    ));
    assert_eq!(
        menu.actions(),
        vec![ShellAction::ShowPanel(START_MENU_ID.to_owned())]
    );

    // Different route while visible -> toggle("themes") switches without closing.
    let switched_themes = menu.command("toggle", "themes");
    assert_eq!(switched_themes["visible"], true);
    assert_eq!(switched_themes["action"], "switched");
    assert!(matches!(
        &menu.state().mode,
        ViewMode::Browse { route, breadcrumbs }
            if route == "appearance.themes"
                && breadcrumbs == &["Appearance".to_owned(), "Themes".to_owned()]
    ));

    // Selecting a theme preset dispatches ApplyThemePreset cleanly (stays open for preview).
    menu.panel.on_keyboard_enter();
    menu.press(Key::Enter);
    let theme_actions = menu.actions();
    assert_eq!(theme_actions.len(), 1);
    assert!(matches!(theme_actions[0], ShellAction::ApplyThemePreset(_)));
    assert!(menu.state().visible);

    // Different route -> toggle("windows") switches to Open Windows.
    let switched_win = menu.command("toggle", "windows");
    assert_eq!(switched_win["visible"], true);
    assert_eq!(switched_win["action"], "switched");
    assert_eq!(menu.state().browse_rows.len(), 2);

    // Same route -> toggle("windows") closes cleanly.
    let closed = menu.command("toggle", "windows");
    assert_eq!(closed["visible"], false);
    assert_eq!(closed["action"], "closed");
    assert_eq!(
        menu.actions(),
        vec![ShellAction::HidePanel(START_MENU_ID.to_owned())]
    );

    // Power route & Logout action dispatches RequestSessionAction (confirm required).
    let _ = menu.command("show", "power");
    let _ = menu.actions();
    let logout_idx = menu
        .state()
        .browse_rows
        .iter()
        .position(|r| r.item_id == "session.logout")
        .expect("logout item");
    menu.update(|s| {
        s.browse_selected = logout_idx;
        s.activate_browse_index(logout_idx, None);
    });
    menu.panel
        .cpu_runtime_mut()
        .inspect_state(|s| s.drain_actions(&menu.dispatcher));
    assert_eq!(
        menu.actions(),
        vec![
            ShellAction::HideLauncher,
            ShellAction::RequestSessionAction {
                action: SessionPowerAction::Logout,
                skip_confirm: false,
            },
        ]
    );
}

#[test]
fn toggle_route_identity_is_symmetric_across_builtin_aliases_and_submenu_ids() {
    let state = fixture_state();
    let mut menu = MenuPanel::new(state);

    for (open_arg, close_arg, route_key) in [
        ("themes", "appearance.themes", "builtin:themes"),
        ("appearance.themes", "themes", "builtin:themes"),
        ("power", "session", "builtin:power"),
        ("session", "power", "builtin:power"),
    ] {
        let opened = menu.command("toggle", open_arg);
        assert_eq!(opened["visible"], true);
        assert_eq!(opened["action"], "opened");
        assert_eq!(opened["route_key"], route_key);
        assert_eq!(
            menu.actions(),
            vec![ShellAction::ShowPanel(START_MENU_ID.to_owned())]
        );

        let closed = menu.command("toggle", close_arg);
        assert_eq!(closed["visible"], false);
        assert_eq!(closed["action"], "closed");
        assert_eq!(closed["route_key"], route_key);
        assert_eq!(
            menu.actions(),
            vec![ShellAction::HidePanel(START_MENU_ID.to_owned())]
        );
    }
}

fn assert_redirect(reply: &serde_json::Value, modal_id: &str) {
    assert_eq!(reply["visible"], false);
    assert_eq!(reply["action"], "modal_redirect");
    assert_eq!(reply["modal_id"], modal_id);
}

#[test]
fn modal_redirect_commands_open_modal_without_flashing_start_menu() {
    let mut menu = MenuPanel::with_layout(LauncherLayout::StartMenu);
    menu.panel.set_visible(false);
    let _ = menu.actions();

    // 1. From hidden state: `toggle clipboard` opens the modal without showing StartMenu,
    //    and repeated `toggle clipboard` behaves identically without stale route_key state.
    for _ in 0..2 {
        let reply = menu.command("toggle", "clipboard");
        assert_redirect(&reply, "kylver.clipboard");
        assert_eq!(reply["route_key"], "modal:kylver.clipboard");
        assert!(!menu.state().visible);
        assert_eq!(
            menu.state().active_route_key.as_deref(),
            Some("builtin:root")
        );
        assert_eq!(
            menu.actions(),
            vec![ShellAction::open_modal_with_args(
                "kylver.clipboard",
                serde_json::json!({})
            )]
        );
    }

    // 2. From hidden state: `show theme-picker` redirects directly with visible=false.
    let show_reply = menu.command("show", "theme-picker");
    assert_redirect(&show_reply, "kylver.theme-picker");
    assert!(!menu.state().visible);
    assert_eq!(
        menu.actions(),
        vec![ShellAction::open_modal_with_args(
            "kylver.theme-picker",
            serde_json::json!({})
        )]
    );

    // 3. From visible state: open StartMenu first, then `toggle emojis` hides StartMenu
    //    cleanly and opens `kylver.emojis` without emitting ShowPanel.
    let opened = menu.command("show", "apps");
    assert_eq!(opened["visible"], true);
    assert_eq!(
        menu.actions(),
        vec![ShellAction::ShowPanel(START_MENU_ID.to_owned())]
    );

    let emoji_reply = menu.command("toggle", "emojis");
    assert_redirect(&emoji_reply, "kylver.emojis");
    assert!(!menu.state().visible);
    assert_eq!(
        menu.state().active_route_key.as_deref(),
        Some("builtin:root")
    );
    assert_eq!(
        menu.actions(),
        vec![
            ShellAction::HidePanel(START_MENU_ID.to_owned()),
            ShellAction::open_modal_with_args("kylver.emojis", serde_json::json!({})),
        ]
    );

    // 4. From visible state: `show clipboard` with JSON args forwards args and hides StartMenu.
    let _ = menu.command("show", "root");
    let _ = menu.actions();
    let clip_args = r#"{"route":"clipboard","args":{"filter":"pinned"}}"#.to_owned();
    let clip_reply = menu.command("show", &clip_args);
    assert_eq!(clip_reply["visible"], false);
    assert_eq!(clip_reply["modal_id"], "kylver.clipboard");
    assert!(!menu.state().visible);
    assert_eq!(
        menu.actions(),
        vec![
            ShellAction::HidePanel(START_MENU_ID.to_owned()),
            ShellAction::open_modal_with_args(
                "kylver.clipboard",
                serde_json::json!({"filter": "pinned"})
            ),
        ]
    );
}

#[test]
fn direct_modal_routes_only_dismiss_a_visible_menu() {
    let mut state = fixture_state();
    state.open_route("clipboard", None);
    assert!(!state.visible);
    assert_eq!(
        state.take_actions(),
        vec![ShellAction::open_modal_with_args(
            "kylver.clipboard",
            serde_json::json!({})
        )]
    );

    state.visible = true;
    state.open_route("emojis", None);
    assert!(!state.visible);
    assert_eq!(
        state.take_actions(),
        vec![
            ShellAction::open_modal_with_args("kylver.emojis", serde_json::json!({})),
            ShellAction::HideLauncher,
        ]
    );
}

#[test]
fn modal_routes_and_menu_tree_modal_items_emit_open_modal_cleanly() {
    // Direct open_route redirects for clipboard / emojis / theme-picker without showing the panel.
    for (route, expected_modal) in [
        ("clipboard", "kylver.clipboard"),
        ("emojis", "kylver.emojis"),
        ("theme-picker", "kylver.theme-picker"),
    ] {
        let mut state = fixture_state();
        state.open_route(route, None);
        assert!(
            !state.visible,
            "open_route({route}) must not flash Start Menu"
        );
        assert_eq!(
            state.take_actions(),
            vec![ShellAction::open_modal(expected_modal)]
        );
    }

    // Activating menu-tree modal items emits ShellAction::open_modal + HideLauncher.
    for (item_id, expected_modal) in [
        ("appearance.theme-picker", "kylver.theme-picker"),
        ("appearance.wallpapers", "kylver.wallpaper-picker"),
        ("utilities.clipboard", "kylver.clipboard"),
        ("utilities.emojis", "kylver.emojis"),
    ] {
        let mut state = fixture_state();
        state.on_show();
        state.activate_item_by_id(item_id, None);
        assert!(!state.visible);
        assert_eq!(
            state.take_actions(),
            vec![
                ShellAction::open_modal(expected_modal),
                ShellAction::HideLauncher,
            ],
            "unexpected actions for menu-tree modal item {item_id}"
        );
    }
}
