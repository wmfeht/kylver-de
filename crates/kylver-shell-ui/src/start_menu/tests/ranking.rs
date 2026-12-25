// SPDX-License-Identifier: MIT

use std::collections::HashSet;

use super::*;

fn ranking_fixture_apps() -> Vec<DesktopApp> {
    vec![
        sample_app("foot", "Foot Terminal", "foot", &["foot", "foot terminal"]),
        sample_app("firefox", "Firefox", "firefox", &["firefox", "firefox"]),
        sample_app("nvim", "Neovim", "nvim", &["nvim", "neovim"]),
        sample_app("spotify", "Spotify", "spotify", &["spotify", "spotify"]),
        sample_app("files", "Files", "nautilus", &["files", "files"]),
        sample_app(
            "settings",
            "Kylver Settings",
            "kylverctl",
            &["settings", "kylver settings"],
        ),
        sample_app("forge", "Forge Utility", "forge", &["utility"]),
        sample_app("format", "Format Grid", "format", &["grid"]),
        sample_app("btop", "Btop Monitor", "btop", &["monitor"]),
        sample_app(
            "docs",
            "Kylver Docs",
            "xdg-open https://kylver.dev/docs",
            &["docs"],
        ),
        sample_app(
            "settings-helper",
            "Kylver Settings Helper",
            "settings-helper",
            &["helper"],
        ),
    ]
}

fn ranking_fixture_windows() -> Vec<OpenWindowEntry> {
    vec![
        OpenWindowEntry {
            window_id: 101,
            app_id: "foot".to_owned(),
            title: "crates/kylver-shell-ui — nvim".to_owned(),
            workspace_id: 1,
            focused: true,
            floating: false,
            fullscreen: false,
        },
        OpenWindowEntry {
            window_id: 102,
            app_id: "firefox".to_owned(),
            title: "Rune UI Framework — Docs".to_owned(),
            workspace_id: 1,
            focused: false,
            floating: false,
            fullscreen: false,
        },
        OpenWindowEntry {
            window_id: 103,
            app_id: "spotify".to_owned(),
            title: "Spotify".to_owned(),
            workspace_id: 1,
            focused: false,
            floating: false,
            fullscreen: false,
        },
        OpenWindowEntry {
            window_id: 104,
            app_id: "Alacritty".to_owned(),
            title: "htop".to_owned(),
            workspace_id: 2,
            focused: false,
            floating: false,
            fullscreen: false,
        },
        OpenWindowEntry {
            window_id: 105,
            app_id: "nvim".to_owned(),
            title: "Scratchpad".to_owned(),
            workspace_id: 3,
            focused: false,
            floating: false,
            fullscreen: false,
        },
        OpenWindowEntry {
            window_id: 106,
            app_id: "notes".to_owned(),
            title: "Notes on vim".to_owned(),
            workspace_id: 3,
            focused: false,
            floating: false,
            fullscreen: false,
        },
    ]
}

fn ranking_fixture_recent() -> Vec<RecentFile> {
    vec![
        RecentFile {
            path: PathBuf::from(
                "/home/kylver/dev/kylver-de/crates/kylver-shell-ui/src/bar/status_bar.rs",
            ),
            name: "status_bar.rs".to_owned(),
            parent_display: "~/dev/kylver-de/crates/kylver-shell-ui/src/bar".to_owned(),
            is_dir: false,
            modified_unix: 1_796_899_100,
            relative_time: "4 min ago".to_owned(),
        },
        RecentFile {
            path: PathBuf::from("/home/kylver/notes/architecture-plan.md"),
            name: "architecture-plan.md".to_owned(),
            parent_display: "~/notes".to_owned(),
            is_dir: false,
            modified_unix: 1_796_898_200,
            relative_time: "19 min ago".to_owned(),
        },
        RecentFile {
            path: PathBuf::from("/home/kylver/.config/kylver/config.toml"),
            name: "config.toml".to_owned(),
            parent_display: "~/.config/kylver".to_owned(),
            is_dir: false,
            modified_unix: 1_796_895_600,
            relative_time: "1 hr ago".to_owned(),
        },
    ]
}

fn ranking_fixture_launcher() -> LauncherSnapshot {
    let apps = ranking_fixture_apps();
    let menu_tree = build_kylver_menu_tree(&apps, kylver_services::bundled_preset_names());
    let pins = PinStore::from_ids(
        [
            "apps.foot",
            "apps.firefox",
            "apps.nvim",
            "apps.spotify",
            "apps.files",
            "apps.settings",
            "apps.forge",
            "apps.format",
        ]
        .into_iter()
        .map(str::to_owned),
    );
    LauncherSnapshot {
        apps,
        open_windows: ranking_fixture_windows(),
        recent_files: ranking_fixture_recent(),
        pins,
        menu_tree,
        ..LauncherSnapshot::default()
    }
}

fn ranking_menu() -> MenuPanel {
    let state = StartMenuState::new(
        KylverLook::default(),
        ranking_fixture_launcher(),
        default_test_config(),
    );
    let mut menu = MenuPanel::visible(state);
    menu.panel.on_keyboard_enter();
    menu
}

fn assert_no_duplicate_ids(rows: &[SearchRow]) {
    let mut seen = HashSet::new();
    for entry in rows {
        assert!(
            seen.insert(entry.row.item_id.as_str()),
            "duplicate search item {}",
            entry.row.item_id
        );
    }
}

#[track_caller]
fn top_three_ids(rows: &[SearchRow]) -> Vec<&str> {
    rows[..3].iter().map(|r| r.row.item_id.as_str()).collect()
}

#[track_caller]
fn top_three_sections(rows: &[SearchRow]) -> Vec<SearchSection> {
    rows[..3].iter().map(|r| r.section).collect()
}

#[track_caller]
fn enter_actions_for_row(query: &str, idx: usize) -> Vec<ShellAction> {
    let mut menu = ranking_menu();
    menu.type_text(query);
    for _ in 0..idx {
        menu.press(Key::Down);
    }
    menu.press(Key::Enter);
    menu.actions()
}

fn launch_action(program: &str) -> Vec<ShellAction> {
    vec![
        ShellAction::LaunchApp {
            program: program.to_owned(),
            args: Vec::new(),
            terminal: false,
        },
        ShellAction::HideLauncher,
    ]
}

fn best_three() -> Vec<SearchSection> {
    vec![
        SearchSection::BestMatches,
        SearchSection::BestMatches,
        SearchSection::BestMatches,
    ]
}

#[test]
fn settings_ranks_exact_action_above_pinned_partial_app_without_merging() {
    let mut menu = ranking_menu();
    menu.type_text("settings");
    let rows = &menu.state().search_rows;
    assert_no_duplicate_ids(rows);
    assert_eq!(
        (
            top_three_ids(rows),
            enter_actions_for_row("settings", 0),
            enter_actions_for_row("settings", 1),
            enter_actions_for_row("settings", 2),
        ),
        (
            vec!["settings", "apps.settings", "apps.settings-helper"],
            vec![ShellAction::OpenSettings(None), ShellAction::HideLauncher],
            launch_action("kylverctl"),
            launch_action("settings-helper"),
        )
    );
}

#[test]
fn fi_promotes_best_matches_above_weak_pinned_results() {
    let mut menu = ranking_menu();
    menu.type_text("fi");
    let rows = &menu.state().search_rows;
    assert_no_duplicate_ids(rows);
    let win_idx = rows
        .iter()
        .position(|r| r.row.item_id == "window.102")
        .expect("window.102 present");
    let foot_idx = rows
        .iter()
        .position(|r| r.row.item_id == "apps.foot")
        .expect("apps.foot present");
    let weak_pinned_count = rows
        .iter()
        .skip(3)
        .filter(|r| r.section == SearchSection::Pinned)
        .count();
    assert_eq!(
        (
            top_three_sections(rows),
            top_three_ids(rows),
            win_idx < foot_idx,
            rows[foot_idx].section,
            weak_pinned_count >= 3,
        ),
        (
            best_three(),
            vec![
                "apps.firefox",
                "apps.files",
                "recent./home/kylver/.config/kylver/config.toml"
            ],
            true,
            SearchSection::Pinned,
            true,
        )
    );
    assert_eq!(
        (
            enter_actions_for_row("fi", 0),
            enter_actions_for_row("fi", 1),
            enter_actions_for_row("fi", 2),
        ),
        (
            launch_action("firefox"),
            launch_action("nautilus"),
            vec![
                ShellAction::OpenFile("/home/kylver/.config/kylver/config.toml".to_owned()),
                ShellAction::HideLauncher,
            ],
        )
    );
}

#[test]
fn re_promotes_top_three_and_groups_remainder_without_repeats() {
    let mut menu = ranking_menu();
    menu.type_text("re");
    let rows = &menu.state().search_rows;
    assert_no_duplicate_ids(rows);
    assert_eq!(
        (top_three_sections(rows), top_three_ids(rows)),
        (
            best_three(),
            vec!["recent", "session.reboot", "appearance.reload-theme"]
        )
    );

    menu.press(Key::Enter);
    assert!(matches!(
        &menu.state().mode,
        ViewMode::Browse { route, .. } if route == "recent"
    ));
    assert_eq!(
        (
            menu.actions(),
            enter_actions_for_row("re", 1),
            enter_actions_for_row("re", 2),
        ),
        (
            Vec::new(),
            vec![
                ShellAction::HideLauncher,
                ShellAction::RequestSessionAction {
                    action: SessionPowerAction::Reboot,
                    skip_confirm: false,
                },
            ],
            vec![ShellAction::ReloadTheme],
        )
    );
}

#[test]
fn window_title_query_ranks_window_above_weaker_matches() {
    let mut menu = ranking_menu();
    menu.type_text("nvim");
    let rows = &menu.state().search_rows;
    assert_no_duplicate_ids(rows);
    let weak_win_idx = rows
        .iter()
        .position(|r| r.row.item_id == "window.106")
        .expect("window.106 present");
    assert_eq!(
        (
            top_three_sections(rows),
            top_three_ids(rows),
            weak_win_idx >= 3,
            rows[weak_win_idx].section,
        ),
        (
            best_three(),
            vec!["window.101", "apps.nvim", "window.105"],
            true,
            SearchSection::Windows,
        )
    );
    assert_eq!(
        (
            enter_actions_for_row("nvim", 0),
            enter_actions_for_row("nvim", 1),
            enter_actions_for_row("nvim", 2),
        ),
        (
            vec![ShellAction::FocusWindow(101), ShellAction::HideLauncher],
            launch_action("nvim"),
            vec![ShellAction::FocusWindow(105), ShellAction::HideLauncher],
        )
    );
}

#[test]
fn everyday_settings_queries_route_directly_and_explain_alias_hits() {
    let cases = [
        (
            "notification",
            "settings.notifications",
            Some("notifications"),
            "Settings · Anchor, decks, timeouts, rules",
        ),
        (
            "notifications",
            "settings.notifications",
            Some("notifications"),
            "Settings · Anchor, decks, timeouts, rules",
        ),
        (
            "keybinds",
            "settings.keybinds",
            Some("keybinds"),
            "Settings · Keyboard shortcuts, chords & keybinds.luau",
        ),
        (
            "keyboard shortcuts",
            "settings.keybinds",
            Some("keybinds"),
            "Settings · Matches \"keyboard shortcuts\"",
        ),
        (
            "preferences",
            "settings",
            None,
            "Matches \"preferences\" · Configure appearance, bar, launcher, notifications, keybinds, and extensions",
        ),
    ];

    for (query, expected_id, expected_page, expected_detail) in cases {
        let mut menu = ranking_menu();
        menu.type_text(query);
        let rows = &menu.state().search_rows;
        assert_no_duplicate_ids(rows);
        assert_eq!(rows.len(), 1, "unexpected rows for `{query}`: {rows:?}");
        assert_eq!(rows[0].row.item_id, expected_id);
        assert_eq!(rows[0].row.detail, expected_detail);
        menu.press(Key::Enter);
        assert_eq!(
            menu.actions(),
            vec![
                ShellAction::OpenSettings(expected_page.map(str::to_owned)),
                ShellAction::HideLauncher,
            ]
        );
    }
}
