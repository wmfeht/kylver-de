// SPDX-License-Identifier: MIT

use super::*;

struct ExpectedRow {
    item_id: &'static str,
    detail: &'static str,
    a11y: &'static str,
    footer: &'static str,
    action: Vec<ShellAction>,
}

fn spotify_app(description: &str) -> DesktopApp {
    DesktopApp {
        id: "apps.spotify".to_owned(),
        desktop_id: "spotify".to_owned(),
        name: "Spotify".to_owned(),
        generic_name: description.to_owned(),
        comment: String::new(),
        exec: "spotify".to_owned(),
        raw_exec: "spotify".to_owned(),
        icon_name: "spotify".to_owned(),
        icon_path: None,
        keywords: vec!["spotify".to_owned(), "music".to_owned()],
        categories: vec!["Audio".to_owned()],
        terminal: false,
        startup_wm_class: Some("Spotify".to_owned()),
        badge: AppBadge::None,
        desktop_file: PathBuf::from("/usr/share/applications/spotify.desktop"),
    }
}

fn spotify_window(
    window_id: u64,
    title: &str,
    workspace_id: u32,
    focused: bool,
) -> OpenWindowEntry {
    OpenWindowEntry {
        window_id,
        app_id: "spotify".to_owned(),
        title: title.to_owned(),
        workspace_id,
        focused,
        floating: false,
        fullscreen: false,
    }
}

fn spotify_launcher(
    description: &str,
    pinned: bool,
    windows: Vec<OpenWindowEntry>,
) -> LauncherSnapshot {
    let apps = vec![spotify_app(description)];
    let menu_tree = build_kylver_menu_tree(&apps, kylver_services::bundled_preset_names());
    let pins = if pinned {
        PinStore::from_ids(["apps.spotify".to_owned()])
    } else {
        PinStore::default()
    };
    LauncherSnapshot {
        apps,
        open_windows: windows,
        recent_files: Vec::new(),
        pins,
        menu_tree,
        ..LauncherSnapshot::default()
    }
}

fn spotify_menu(launcher: LauncherSnapshot, show_open_windows: bool) -> MenuPanel {
    let mut cfg = default_test_config();
    cfg.show_open_windows = show_open_windows;
    let state = StartMenuState::new(KylverLook::default(), launcher, cfg);
    let mut menu = MenuPanel::visible(state);
    menu.panel.on_keyboard_enter();
    menu
}

fn footer_hint(menu: &MenuPanel) -> Option<String> {
    menu.panel
        .cpu_runtime()
        .runtime()
        .elements()
        .into_iter()
        .find(|el| el.key.as_deref() == Some("startmenu-footer-hint"))
        .and_then(|el| el.text)
}

fn row_texts(menu: &MenuPanel, idx: usize) -> Vec<String> {
    let key = row_element_key(idx);
    let els = menu.panel.cpu_runtime().runtime().elements();
    let Some([x, y, w, h]) = els
        .iter()
        .find(|el| el.key.as_deref() == Some(key.as_str()))
        .map(|el| el.rect)
    else {
        return Vec::new();
    };
    els.into_iter()
        .filter(|el| {
            let [left, top, width, height] = el.rect;
            (x..=x + w).contains(&(left + width * 0.5))
                && (y..=y + h).contains(&(top + height * 0.5))
        })
        .filter_map(|el| el.text)
        .collect()
}

fn row_a11y_label(menu: &MenuPanel, idx: usize) -> Option<String> {
    let key = row_element_key(idx);
    menu.panel
        .cpu_runtime()
        .runtime()
        .elements()
        .into_iter()
        .find(|el| el.key.as_deref() == Some(key.as_str()))
        .and_then(|el| el.label)
}

fn assert_no_new_window_promise(menu: &MenuPanel) {
    let all_text: String = menu
        .panel
        .cpu_runtime()
        .runtime()
        .elements()
        .into_iter()
        .filter_map(|el| el.text)
        .collect::<Vec<_>>()
        .join("\n")
        .to_lowercase();
    assert!(
        !all_text.contains("new window"),
        "unexpected promise: {all_text}"
    );
}

fn launch_spotify() -> Vec<ShellAction> {
    vec![
        ShellAction::LaunchApp {
            program: "spotify".to_owned(),
            args: Vec::new(),
            terminal: false,
            desktop_id: Some("spotify".to_owned()),
        },
        ShellAction::HideLauncher,
    ]
}

fn focus_window(window_id: u64) -> Vec<ShellAction> {
    vec![
        ShellAction::FocusWindow(window_id),
        ShellAction::HideLauncher,
    ]
}

#[track_caller]
fn verify_search_rows(launcher: LauncherSnapshot, show_windows: bool, expected: Vec<ExpectedRow>) {
    let mut menu = spotify_menu(launcher.clone(), show_windows);
    menu.type_text("spotify");
    menu.frame(FRAME);

    assert_no_new_window_promise(&menu);
    assert_eq!(menu.state().search_rows.len(), expected.len());
    for (idx, exp) in expected.into_iter().enumerate() {
        let texts = row_texts(&menu, idx);
        assert_eq!(
            (
                menu.state().search_rows[idx].row.item_id.as_str(),
                texts.iter().any(|t| t == exp.detail),
                row_a11y_label(&menu, idx),
            ),
            (exp.item_id, true, Some(exp.a11y.to_owned())),
            "row {idx} texts: {texts:?}"
        );
        if idx > 0 {
            menu.press(Key::Down);
            menu.frame(FRAME);
        }
        assert_eq!(footer_hint(&menu).as_deref(), Some(exp.footer));
        let mut dispatch_menu = spotify_menu(launcher.clone(), show_windows);
        dispatch_menu.type_text("spotify");
        for _ in 0..idx {
            dispatch_menu.press(Key::Down);
        }
        dispatch_menu.press(Key::Enter);
        assert_eq!(dispatch_menu.actions(), exp.action);
    }
}

fn expected_launch_row() -> ExpectedRow {
    ExpectedRow {
        item_id: "apps.spotify",
        detail: "Launch Spotify",
        a11y: "Launch Spotify",
        footer: "↵ Launch Spotify · Esc Clear",
        action: launch_spotify(),
    }
}

fn expected_switch_ws1_row() -> ExpectedRow {
    ExpectedRow {
        item_id: "window.103",
        detail: "Switch to Spotify · Workspace 1",
        a11y: "Switch to Spotify · Workspace 1",
        footer: "↵ Switch to Spotify · Workspace 1 · Esc Clear",
        action: focus_window(103),
    }
}

#[test]
fn zero_windows_shows_launch_verb_and_launches_app() {
    verify_search_rows(
        spotify_launcher("", true, Vec::new()),
        true,
        vec![expected_launch_row()],
    );
}

#[test]
fn one_window_distinguishes_launch_from_switch_for_pinned_and_unpinned_apps() {
    verify_search_rows(
        spotify_launcher("", true, vec![spotify_window(103, "Spotify", 1, false)]),
        true,
        vec![expected_launch_row(), expected_switch_ws1_row()],
    );
    verify_search_rows(
        spotify_launcher("", false, vec![spotify_window(103, "Spotify", 1, false)]),
        true,
        vec![expected_launch_row(), expected_switch_ws1_row()],
    );
}

#[test]
fn three_windows_with_duplicate_titles_and_focus_show_distinct_matching_choices() {
    let windows = vec![
        spotify_window(103, "Spotify", 1, true),
        spotify_window(104, "Spotify", 1, false),
        spotify_window(105, "Liked Songs", 2, false),
    ];
    verify_search_rows(
        spotify_launcher("Music player", true, windows),
        true,
        vec![
            ExpectedRow {
                item_id: "apps.spotify",
                detail: "Launch · Music player",
                a11y: "Launch Spotify",
                footer: "↵ Launch Spotify · Esc Clear",
                action: launch_spotify(),
            },
            ExpectedRow {
                item_id: "window.103",
                detail: "Switch to Spotify · Workspace 1 · Focused · Window #103",
                a11y: "Switch to Spotify · Workspace 1 · Focused · Window #103",
                footer: "↵ Switch to Spotify · Workspace 1 · Focused · Window #103 · Esc Clear",
                action: focus_window(103),
            },
            ExpectedRow {
                item_id: "window.104",
                detail: "Switch to Spotify · Workspace 1 · Window #104",
                a11y: "Switch to Spotify · Workspace 1 · Window #104",
                footer: "↵ Switch to Spotify · Workspace 1 · Window #104 · Esc Clear",
                action: focus_window(104),
            },
            ExpectedRow {
                item_id: "window.105",
                detail: "Switch to Spotify · Workspace 2",
                a11y: "Switch to Liked Songs · Spotify · Workspace 2",
                footer: "↵ Switch to Liked Songs · Spotify · Workspace 2 · Esc Clear",
                action: focus_window(105),
            },
        ],
    );
}

#[test]
fn detail_match_ranges_map_onto_row_detail_without_dropping_verbs() {
    use crate::start_menu::view::map_detail_match_ranges;

    let app_row_detail = "Launch · Music player";
    let app_item_detail = "Music player";
    let app_mapped = map_detail_match_ranges(app_row_detail, app_item_detail, &[(0, 5)]);
    assert_eq!(app_mapped, vec![(10, 15)]);
    assert_eq!(&app_row_detail[10..15], "Music");

    let win_row_detail = "Switch to Spotify · Workspace 2";
    let win_item_detail = "Workspace 2 · spotify";
    let sp_start = win_item_detail.find("spotify").expect("spotify offset");
    let win_mapped =
        map_detail_match_ranges(win_row_detail, win_item_detail, &[(sp_start, sp_start + 7)]);
    assert_eq!(win_mapped, vec![(10, 17)]);
    assert_eq!(&win_row_detail[10..17], "Spotify");

    let discont = map_detail_match_ranges(
        win_row_detail,
        win_item_detail,
        &[(sp_start, sp_start + 2), (sp_start + 5, sp_start + 7)],
    );
    assert_eq!(discont, vec![(10, 12), (15, 17)]);
    assert_eq!(&win_row_detail[10..12], "Sp");
    assert_eq!(&win_row_detail[15..17], "fy");

    assert!(map_detail_match_ranges("Launch Spotify", "Apps", &[(0, 2)]).is_empty());
    assert_eq!(
        map_detail_match_ranges("Same detail", "Same detail", &[(0, 4)]),
        vec![(0, 4)]
    );
}

#[test]
fn hidden_open_windows_only_offers_launch_verb_and_action() {
    verify_search_rows(
        spotify_launcher("", true, vec![spotify_window(103, "Spotify", 1, false)]),
        false,
        vec![expected_launch_row()],
    );
}

#[test]
fn scoped_windows_search_footer_shows_switch_verb() {
    let launcher = spotify_launcher("", true, vec![spotify_window(103, "Spotify", 1, false)]);
    let mut menu = spotify_menu(launcher, true);
    let _ = menu.command("show", "windows");
    menu.frame(FRAME);
    menu.type_text("spotify");
    menu.frame(FRAME);

    assert_eq!(
        footer_hint(&menu).as_deref(),
        Some("↵ Switch to Spotify · Workspace 1 · Ctrl+↵ Search everywhere · Esc Clear")
    );
    menu.press(Key::Enter);
    assert_eq!(menu.actions(), focus_window(103));
}
