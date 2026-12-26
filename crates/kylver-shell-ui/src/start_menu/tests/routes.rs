// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn route_navigation_toggles_switches_closes_and_applies_themes_and_power() {
    let state = fixture_state();
    let mut menu = MenuPanel::new(state);
    menu.panel.set_viewport((1440.0, 900.0), 1.0);

    let opened = menu.command("toggle", "apps");
    assert_eq!(
        (
            opened["visible"].clone(),
            opened["action"].clone(),
            matches!(
                &menu.state().mode,
                ViewMode::Browse { route, breadcrumbs }
                    if route == "apps" && breadcrumbs == &["Apps".to_owned()]
            ),
            menu.actions(),
        ),
        (
            serde_json::json!(true),
            serde_json::json!("opened"),
            true,
            vec![ShellAction::ShowPanel(START_MENU_ID.to_owned())],
        )
    );

    let switched_themes = menu.command("toggle", "themes");
    assert_redirect(&switched_themes, "kylver.theme-picker");
    assert_eq!(
        menu.actions(),
        vec![
            ShellAction::HidePanel(START_MENU_ID.to_owned()),
            ShellAction::open_modal_with_args("kylver.theme-picker", serde_json::json!({})),
        ]
    );

    let switched_win = menu.command("toggle", "windows");
    assert_eq!(
        (
            switched_win["visible"].clone(),
            switched_win["action"].clone(),
            menu.state().browse_rows.len(),
            menu.actions(),
        ),
        (
            serde_json::json!(true),
            serde_json::json!("opened"),
            2,
            vec![ShellAction::ShowPanel(START_MENU_ID.to_owned())],
        )
    );

    let closed = menu.command("toggle", "windows");
    assert_eq!(
        (
            closed["visible"].clone(),
            closed["action"].clone(),
            menu.actions(),
        ),
        (
            serde_json::json!(false),
            serde_json::json!("closed"),
            vec![ShellAction::HidePanel(START_MENU_ID.to_owned())],
        )
    );

    assert_power_logout(&mut menu);
}

fn assert_power_logout(menu: &mut MenuPanel) {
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
        ("power", "session", "builtin:power"),
        ("session", "power", "builtin:power"),
    ] {
        let opened = menu.command("toggle", open_arg);
        assert_eq!(
            (
                opened["visible"].clone(),
                opened["action"].clone(),
                opened["route_key"].clone(),
                menu.actions(),
            ),
            (
                serde_json::json!(true),
                serde_json::json!("opened"),
                serde_json::json!(route_key),
                vec![ShellAction::ShowPanel(START_MENU_ID.to_owned())],
            )
        );

        let closed = menu.command("toggle", close_arg);
        assert_eq!(
            (
                closed["visible"].clone(),
                closed["action"].clone(),
                closed["route_key"].clone(),
                menu.actions(),
            ),
            (
                serde_json::json!(false),
                serde_json::json!("closed"),
                serde_json::json!(route_key),
                vec![ShellAction::HidePanel(START_MENU_ID.to_owned())],
            )
        );
    }
}

fn assert_redirect(reply: &serde_json::Value, modal_id: &str) {
    assert_eq!(
        (
            reply["visible"].clone(),
            reply["action"].clone(),
            reply["modal_id"].clone()
        ),
        (
            serde_json::json!(false),
            serde_json::json!("modal_redirect"),
            serde_json::json!(modal_id),
        )
    );
}

fn assert_redirect_state(
    menu: &MenuPanel,
    reply: &serde_json::Value,
    modal_id: &str,
    actions: Vec<ShellAction>,
) {
    assert_eq!(
        (
            reply["visible"].clone(),
            reply["action"].clone(),
            reply["modal_id"].clone(),
            menu.state().visible,
            menu.state().active_route_key.as_deref(),
            menu.actions(),
        ),
        (
            serde_json::json!(false),
            serde_json::json!("modal_redirect"),
            serde_json::json!(modal_id),
            false,
            Some("builtin:root"),
            actions,
        )
    );
}

#[test]
fn modal_redirect_commands_open_modal_without_flashing_start_menu() {
    let mut menu = MenuPanel::default_visible();
    menu.panel.set_visible(false);
    let _ = menu.actions();

    for _ in 0..2 {
        let reply = menu.command("toggle", "clipboard");
        assert_eq!(reply["route_key"], "modal:kylver.clipboard");
        assert_redirect_state(
            &menu,
            &reply,
            "kylver.clipboard",
            vec![ShellAction::open_modal_with_args(
                "kylver.clipboard",
                serde_json::json!({}),
            )],
        );
    }

    let show_reply = menu.command("show", "theme-picker");
    assert_redirect_state(
        &menu,
        &show_reply,
        "kylver.theme-picker",
        vec![ShellAction::open_modal_with_args(
            "kylver.theme-picker",
            serde_json::json!({}),
        )],
    );

    let opened = menu.command("show", "apps");
    assert_eq!(
        (opened["visible"].clone(), menu.actions()),
        (
            serde_json::json!(true),
            vec![ShellAction::ShowPanel(START_MENU_ID.to_owned())],
        )
    );

    let emoji_reply = menu.command("toggle", "emojis");
    assert_redirect_state(
        &menu,
        &emoji_reply,
        "kylver.emojis",
        vec![
            ShellAction::HidePanel(START_MENU_ID.to_owned()),
            ShellAction::open_modal_with_args("kylver.emojis", serde_json::json!({})),
        ],
    );

    let _ = menu.command("show", "root");
    let _ = menu.actions();
    let clip_args = r#"{"route":"clipboard","args":{"filter":"pinned"}}"#.to_owned();
    let clip_reply = menu.command("show", &clip_args);
    assert_redirect_state(
        &menu,
        &clip_reply,
        "kylver.clipboard",
        vec![
            ShellAction::HidePanel(START_MENU_ID.to_owned()),
            ShellAction::open_modal_with_args(
                "kylver.clipboard",
                serde_json::json!({"filter": "pinned"}),
            ),
        ],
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

fn assert_route_aliases(cases: &[(&str, &str)]) {
    for &(alias, expected_key) in cases {
        let mut state = fixture_state();
        state.open_route(alias, None);
        assert_eq!(
            state.active_route_key.as_deref(),
            Some(expected_key),
            "alias `{alias}` must preserve route key"
        );
    }
}

fn collect_browse_ids(menu: &mut MenuPanel) -> Vec<String> {
    let count = menu.state().browse_rows.len();
    let mut visited = Vec::with_capacity(count);
    for idx in 0..count {
        visited.push(
            menu.state().browse_rows[menu.state().browse_selected]
                .item_id
                .clone(),
        );
        if idx + 1 < count {
            menu.press(Key::Down);
        }
    }
    visited
}

#[test]
fn keyboard_reaches_every_retained_home_and_session_action_and_aliases_resolve() {
    let mut menu = MenuPanel::default_visible();
    menu.panel.on_keyboard_enter();
    menu.click(ALL_APPS_BUTTON_KEY, FRAME);
    assert_eq!(
        collect_browse_ids(&mut menu),
        vec![
            "apps",
            "windows",
            "recent",
            "appearance",
            "utilities",
            "settings",
            "session",
        ]
    );

    menu.press(Key::Enter);
    assert_eq!(
        collect_browse_ids(&mut menu),
        vec![
            "session.lock",
            "session.suspend",
            "session.logout",
            "session.reboot",
            "session.shutdown",
        ]
    );

    menu.press(Key::Backspace);
    assert!(matches!(
        &menu.state().mode,
        ViewMode::Browse { route, .. } if route == "root"
    ));
    assert_eq!(
        menu.state().browse_rows[menu.state().browse_selected].item_id,
        "session"
    );

    assert_route_aliases(&[
        ("apps", "builtin:apps"),
        ("applications", "builtin:apps"),
        ("windows", "builtin:windows"),
        ("open-windows", "builtin:windows"),
        ("recent", "builtin:recent"),
        ("recent-files", "builtin:recent"),
        ("appearance", "submenu:appearance"),
        ("utilities", "submenu:utilities"),
        ("utils", "submenu:utilities"),
        ("settings", "action:settings"),
        ("preferences", "action:settings"),
        ("session", "builtin:power"),
        ("power", "builtin:power"),
        ("power.reboot", "action:session.reboot"),
    ]);
}
