// SPDX-License-Identifier: MIT

use kylver_services::launcher::RecentFilesStatus;

use super::*;

fn all_texts(menu: &MenuPanel) -> Vec<String> {
    menu.panel
        .cpu_runtime()
        .runtime()
        .elements()
        .into_iter()
        .filter(|el| !el.exiting)
        .filter_map(|el| el.text)
        .collect()
}

fn footer_hint(menu: &MenuPanel) -> Option<String> {
    menu.panel
        .cpu_runtime()
        .runtime()
        .elements()
        .into_iter()
        .find(|el| !el.exiting && el.key.as_deref() == Some("startmenu-footer-hint"))
        .and_then(|el| el.text)
}

fn empty_launcher(status: RecentFilesStatus) -> LauncherSnapshot {
    let mut launcher = fixture_launcher();
    launcher.recent_files.clear();
    launcher.recent_files_status = status;
    launcher
}

fn menu_with(launcher: LauncherSnapshot, config: LauncherConfig) -> MenuPanel {
    let state = StartMenuState::new(KylverLook::default(), launcher, config);
    let mut menu = MenuPanel::visible(state);
    menu.panel.on_keyboard_enter();
    menu
}

#[test]
fn placeholder_and_no_match_reflect_every_source_toggle() {
    let base = default_test_config();
    let cases = [
        (
            base.clone(),
            "Search apps, windows, recent files, math, or > program...",
            "No matching apps, open windows, recent files, or actions",
        ),
        (
            LauncherConfig {
                show_open_windows: false,
                ..base.clone()
            },
            "Search apps, recent files, math, or > program...",
            "No matching apps, recent files, or actions",
        ),
        (
            LauncherConfig {
                max_recent: 0,
                ..base.clone()
            },
            "Search apps, windows, math, or > program...",
            "No matching apps, open windows, or actions",
        ),
        (
            LauncherConfig {
                enable_calculator: false,
                ..base.clone()
            },
            "Search apps, windows, recent files, or > program...",
            "No matching apps, open windows, recent files, or actions",
        ),
        (
            LauncherConfig {
                enable_command_runner: false,
                ..base.clone()
            },
            "Search apps, windows, recent files, or math...",
            "No matching apps, open windows, recent files, or actions",
        ),
        (
            LauncherConfig {
                show_open_windows: false,
                enable_calculator: false,
                enable_command_runner: false,
                ..base.clone()
            },
            "Search apps or recent files...",
            "No matching apps, recent files, or actions",
        ),
        (
            LauncherConfig {
                show_open_windows: false,
                max_recent: 0,
                enable_calculator: false,
                enable_command_runner: false,
                ..base
            },
            "Search apps or actions...",
            "No matching apps or actions",
        ),
    ];

    for (config, expected_placeholder, expected_no_match) in cases {
        let state = StartMenuState::new(KylverLook::default(), fixture_launcher(), config);
        assert_eq!(state.search_placeholder(), expected_placeholder);
        assert_eq!(state.no_match_message(), expected_no_match);
    }
}

#[test]
fn scoped_placeholder_reflects_scope_and_disabled_sources() {
    let mut state = StartMenuState::new(
        KylverLook::default(),
        fixture_launcher(),
        LauncherConfig {
            show_open_windows: false,
            max_recent: 0,
            ..default_test_config()
        },
    );
    state.open_route("recent", None);
    assert_eq!(state.search_placeholder(), "Recent Files indexing is off");
    state.open_route("windows", None);
    assert_eq!(state.search_placeholder(), "Open windows are disabled");
    state.open_route("apps", None);
    assert_eq!(state.search_placeholder(), "Search apps...");

    state.config.show_open_windows = true;
    state.config.max_recent = 8;
    state.open_route("recent", None);
    assert_eq!(state.search_placeholder(), "Search recent files...");
    state.launcher.recent_files.clear();
    state.launcher.recent_files_status = RecentFilesStatus::Unavailable;
    assert_eq!(
        state.search_placeholder(),
        "Recent Files history is unavailable"
    );
    state.open_route("windows", None);
    assert_eq!(state.search_placeholder(), "Search open windows...");
}

fn assert_expanded_recent_notice(
    status: RecentFilesStatus,
    max_recent: usize,
    expected_heading: &str,
    opens_settings: bool,
) {
    let config = LauncherConfig {
        max_recent,
        ..default_test_config()
    };
    let launcher = if max_recent == 0 {
        fixture_launcher()
    } else {
        empty_launcher(status)
    };
    let mut menu = menu_with(launcher, config);
    let recent_idx = menu
        .state()
        .tree_rows
        .iter()
        .position(|row| row.item_id == RECENT_FOLDER_ID)
        .expect("Recent Files row");
    menu.update(|s| s.select_tree_row(recent_idx));
    menu.press(Key::Enter);

    let notice_idx = menu
        .state()
        .tree_rows
        .iter()
        .position(|row| matches!(row.row_kind, TreeRowKind::RecentNotice(_)))
        .expect("notice row when expanded recent is empty");
    assert_eq!(menu.state().tree_rows[notice_idx].label, expected_heading);
    assert!(all_texts(&menu).iter().any(|t| t == expected_heading));

    menu.update(|s| s.select_tree_row(notice_idx));
    menu.frame(FRAME);
    let hint = footer_hint(&menu).expect("footer hint on notice row");
    if opens_settings {
        assert!(
            hint.contains("↵ Open Launcher Settings"),
            "expected launcher settings hint for {expected_heading}, got: {hint}"
        );
    } else {
        assert!(
            !hint.contains("↵ Open"),
            "expected no Enter Open hint for {expected_heading}, got: {hint}"
        );
    }

    menu.press(Key::Enter);
    if opens_settings {
        assert_eq!(
            menu.actions(),
            vec![
                ShellAction::OpenSettings(Some("launcher".to_owned())),
                ShellAction::HideLauncher,
            ]
        );
    } else {
        assert!(menu.actions().is_empty());
    }
}

#[test]
fn expanded_recent_explains_empty_disabled_and_unavailable_states() {
    for (status, max_recent, expected_heading, opens_settings) in [
        (RecentFilesStatus::Empty, 8, "No recent files yet", false),
        (
            RecentFilesStatus::Empty,
            0,
            "Recent Files indexing is off",
            true,
        ),
        (
            RecentFilesStatus::Unavailable,
            8,
            "Recent Files history is unavailable",
            true,
        ),
    ] {
        assert_expanded_recent_notice(status, max_recent, expected_heading, opens_settings);
    }
}

#[test]
fn zero_max_recent_hides_stale_recent_files_in_home_browse_and_search() {
    let config = LauncherConfig {
        max_recent: 0,
        ..default_test_config()
    };
    let mut menu = menu_with(fixture_launcher(), config);

    let recent_folder = menu
        .state()
        .tree_rows
        .iter()
        .find(|row| row.item_id == RECENT_FOLDER_ID)
        .expect("Recent Files folder row");
    assert_eq!(recent_folder.child_count, 0);
    assert!(recent_folder.description.contains("indexing is off"));

    menu.type_text("design-plan");
    assert!(
        menu.state()
            .search_rows
            .iter()
            .all(|entry| entry.section != SearchSection::Recent)
    );
    assert!(
        all_texts(&menu)
            .iter()
            .any(|t| t == "No matching apps, open windows, or actions")
    );

    menu.press(Key::Escape);
    let _ = menu.command("show", "recent");
    menu.frame(FRAME);
    assert!(menu.state().browse_rows.is_empty());
    assert!(
        all_texts(&menu)
            .iter()
            .any(|t| t == "Recent Files indexing is off")
    );
    menu.click("startmenu-open-settings-btn", FRAME);
    assert_eq!(
        menu.actions(),
        vec![
            ShellAction::OpenSettings(Some("launcher".to_owned())),
            ShellAction::HideLauncher,
        ]
    );
}

#[test]
fn scoped_recent_distinguishes_empty_and_unavailable_history() {
    let mut empty = menu_with(
        empty_launcher(RecentFilesStatus::Empty),
        default_test_config(),
    );
    let _ = empty.command("show", "recent");
    empty.frame(FRAME);
    assert!(all_texts(&empty).iter().any(|t| t == "No recent files yet"));
    assert!(all_texts(&empty).iter().any(|t| t.contains("Files app")));
    empty.type_text("report");
    assert!(
        all_texts(&empty)
            .iter()
            .any(|t| t == "No matches in Recent Files")
    );
    assert!(
        all_texts(&empty)
            .iter()
            .any(|t| t.contains("not all files on disk"))
    );
    assert_eq!(
        footer_hint(&empty).as_deref(),
        Some("No matches in Recent Files · ↵ Search everywhere · Esc Clear")
    );

    let mut unavailable = menu_with(
        empty_launcher(RecentFilesStatus::Unavailable),
        default_test_config(),
    );
    let _ = unavailable.command("show", "recent");
    unavailable.frame(FRAME);
    unavailable.type_text("report");
    assert!(
        all_texts(&unavailable)
            .iter()
            .any(|t| t == "Recent Files history is unavailable")
    );
    assert_eq!(
        footer_hint(&unavailable).as_deref(),
        Some("Recent Files history is unavailable · ↵ Search everywhere · Esc Clear")
    );
    assert!(
        unavailable
            .panel
            .cpu_runtime()
            .runtime()
            .find("startmenu-open-settings-btn")
            .is_some()
    );
}

#[test]
fn disabled_scoped_search_footer_matches_notice_and_enter_searches_everywhere() {
    let cases = [
        (
            "recent",
            fixture_launcher(),
            LauncherConfig {
                max_recent: 0,
                ..default_test_config()
            },
            "Recent Files indexing is off",
        ),
        (
            "recent",
            empty_launcher(RecentFilesStatus::Unavailable),
            default_test_config(),
            "Recent Files history is unavailable",
        ),
        (
            "windows",
            fixture_launcher(),
            LauncherConfig {
                show_open_windows: false,
                ..default_test_config()
            },
            "Open windows are disabled",
        ),
    ];

    for (route, launcher, config, heading) in cases {
        let mut menu = menu_with(launcher, config);
        let _ = menu.command("show", route);
        menu.frame(FRAME);
        menu.type_text("report");

        let expected = format!("{heading} · ↵ Search everywhere · Esc Clear");
        assert_eq!(footer_hint(&menu).as_deref(), Some(expected.as_str()));

        let rt = menu.panel.cpu_runtime().runtime();
        let search_btn = rt
            .presented("startmenu-search-everywhere-btn")
            .expect("search everywhere button")
            .0;
        let settings_btn = rt
            .presented("startmenu-open-settings-btn")
            .expect("open settings button")
            .0;
        assert!(
            search_btn[3] > settings_btn[3],
            "primary Search everywhere button should be emphasized over secondary settings button in {route}"
        );

        menu.press(Key::Enter);
        assert!(menu.state().search_scope_route().is_none());
        assert!(menu.actions().is_empty());
    }
}

fn disabled_providers_config() -> LauncherConfig {
    LauncherConfig {
        enable_calculator: false,
        enable_command_runner: false,
        ..default_test_config()
    }
}

#[test]
fn disabled_command_runner_offers_settings_route() {
    let config = disabled_providers_config();
    let mut cmd = menu_with(fixture_launcher(), config.clone());
    cmd.type_text("> foot");
    assert!(
        cmd.panel
            .cpu_runtime()
            .runtime()
            .find("startmenu-disabled-provider-banner")
            .is_some()
    );
    assert!(
        all_texts(&cmd)
            .iter()
            .any(|t| t == "Run a program is disabled")
    );
    assert!(
        all_texts(&cmd)
            .iter()
            .any(|t| t.contains("directly launch a program with arguments"))
    );
    assert_eq!(
        footer_hint(&cmd).as_deref(),
        Some("Run a program is disabled · ↵ Launch Foot Terminal · Esc Clear")
    );
    cmd.click("startmenu-open-settings-btn", FRAME);
    assert_eq!(
        cmd.actions(),
        vec![
            ShellAction::OpenSettings(Some("launcher".to_owned())),
            ShellAction::HideLauncher,
        ]
    );

    let mut bare_cmd = menu_with(fixture_launcher(), config);
    bare_cmd.type_text(">");
    assert!(
        all_texts(&bare_cmd)
            .iter()
            .any(|t| t == "Run a program is disabled")
    );
    bare_cmd.press(Key::Enter);
    assert_eq!(
        bare_cmd.actions(),
        vec![
            ShellAction::OpenSettings(Some("launcher".to_owned())),
            ShellAction::HideLauncher,
        ]
    );
}

#[test]
fn disabled_calculator_offers_settings_route_and_normal_query_stays_distinct() {
    let config = disabled_providers_config();
    let mut calc = menu_with(fixture_launcher(), config.clone());
    calc.type_text("=2+2");
    assert!(
        all_texts(&calc)
            .iter()
            .any(|t| t == "Inline Calculator is disabled")
    );
    calc.click("startmenu-open-settings-btn", FRAME);
    assert_eq!(
        calc.actions(),
        vec![
            ShellAction::OpenSettings(Some("launcher".to_owned())),
            ShellAction::HideLauncher,
        ]
    );

    let mut expr = menu_with(fixture_launcher(), config.clone());
    expr.type_text("2^10 + 24");
    assert!(
        all_texts(&expr)
            .iter()
            .any(|t| t == "Inline Calculator is disabled")
    );

    let mut normal = menu_with(fixture_launcher(), config);
    normal.type_text("zzznomatch");
    let texts = all_texts(&normal);
    assert!(
        texts
            .iter()
            .any(|t| t == "No matching apps, open windows, recent files, or actions")
    );
    assert!(
        normal
            .panel
            .cpu_runtime()
            .runtime()
            .find("startmenu-open-settings-btn")
            .is_none()
    );
}

#[test]
fn disabled_open_windows_browse_shows_notice_and_settings_route() {
    let config = LauncherConfig {
        show_open_windows: false,
        ..default_test_config()
    };
    let launcher = fixture_launcher();
    assert!(!launcher.open_windows.is_empty());
    let mut menu = menu_with(launcher, config);
    let _ = menu.command("show", "windows");
    menu.frame(FRAME);

    assert!(menu.state().browse_rows.is_empty());
    assert!(
        all_texts(&menu)
            .iter()
            .any(|t| t == "Open windows are disabled")
    );
    menu.click("startmenu-open-settings-btn", FRAME);
    assert_eq!(
        menu.actions(),
        vec![
            ShellAction::OpenSettings(Some("launcher".to_owned())),
            ShellAction::HideLauncher,
        ]
    );
}
