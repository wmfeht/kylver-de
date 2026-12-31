// SPDX-License-Identifier: MIT

use super::*;
use kylver_services::launcher::MenuKind;

fn paired_fixture_launcher() -> LauncherSnapshot {
    let mut launcher = fixture_launcher();
    launcher.open_windows.push(OpenWindowEntry {
        window_id: 105,
        app_id: "signal".to_owned(),
        title: "Signal".to_owned(),
        workspace_id: 3,
        focused: false,
        floating: false,
        fullscreen: false,
        icon_name: None,
        icon_path: None,
    });
    launcher.recent_files.push(RecentFile {
        path: PathBuf::from(
            "/home/kylver/dev/kylver-de/crates/kylver-shell-ui/src/bar/status_bar.rs",
        ),
        name: "status_bar.rs".to_owned(),
        parent_display: "~/dev/kylver-de/crates/kylver-shell-ui/src/bar".to_owned(),
        is_dir: false,
        modified_unix: 1_796_899_100,
        relative_time: "4 min ago".to_owned(),
    });
    launcher
}

fn paired_menu(config: LauncherConfig) -> MenuPanel {
    let state = StartMenuState::new(KylverLook::default(), paired_fixture_launcher(), config);
    let mut menu = MenuPanel::visible(state);
    menu.panel.on_keyboard_enter();
    menu
}

fn visible_elements(menu: &MenuPanel) -> Vec<rune::ElementInfo> {
    menu.panel
        .cpu_runtime()
        .runtime()
        .elements()
        .into_iter()
        .filter(|el| !el.exiting)
        .collect()
}

fn visible_texts(menu: &MenuPanel) -> Vec<String> {
    visible_elements(menu)
        .into_iter()
        .filter_map(|el| el.text)
        .collect()
}

#[derive(Clone, Copy)]
struct ScopedEmpty {
    scope: &'static str,
    detail: &'static str,
}

#[derive(Clone, Copy)]
enum PanelKey {
    ScopeChip,
    HomeBtn,
    ClearBtn,
    BrowseHeader,
    SearchEverywhereBtn,
    Query,
}

impl PanelKey {
    const fn as_str(self) -> &'static str {
        match self {
            Self::ScopeChip => "startmenu-scope-chip",
            Self::HomeBtn => "startmenu-home-btn",
            Self::ClearBtn => "startmenu-clear-btn",
            Self::BrowseHeader => "startmenu-browse-header",
            Self::SearchEverywhereBtn => "startmenu-search-everywhere-btn",
            Self::Query => QUERY_FIELD_KEY,
        }
    }
}

fn has_key(els: &[rune::ElementInfo], key: PanelKey) -> bool {
    els.iter().any(|el| el.key.as_deref() == Some(key.as_str()))
}

fn count_key(els: &[rune::ElementInfo], key: PanelKey) -> usize {
    els.iter()
        .filter(|el| el.key.as_deref() == Some(key.as_str()))
        .count()
}

fn assert_in_header(menu: &MenuPanel, key: PanelKey, label: &str) -> [f32; 4] {
    let rt = menu.panel.cpu_runtime();
    let header = rt
        .runtime()
        .presented("startmenu-header")
        .expect("header presented")
        .0;
    let name = key.as_str();
    let rect = rt
        .runtime()
        .presented(name)
        .unwrap_or_else(|| panic!("{label}: {name} must be presented"))
        .0;
    assert!(
        rect[0] >= header[0] - 1.0
            && rect[1] >= header[1] - 1.0
            && rect[0] + rect[2] <= header[0] + header[2] + 1.0
            && rect[1] + rect[3] <= header[1] + header[3] + 1.0,
        "{label}: {name} {rect:?} outside header {header:?}"
    );
    rect
}

#[track_caller]
fn assert_scoped_empty_messages(menu: &MenuPanel, expect: ScopedEmpty) {
    let texts = visible_texts(menu);
    let expected = format!("No matches in {}", expect.scope);
    assert!(texts.iter().any(|t| t == &expected));
    assert!(texts.iter().any(|t| t == expect.detail));
    assert!(
        !texts
            .iter()
            .any(|t| t == "No matching apps, open windows, recent files, or actions")
    );
}

#[track_caller]
fn assert_scoped_empty_a11y(menu: &MenuPanel, expect: ScopedEmpty) {
    let a11y = menu.panel.cpu_runtime().runtime().a11y_json();
    let tree_dbg = format!(
        "{:?}",
        menu.panel.cpu_runtime().runtime().accessibility_tree()
    );
    assert!(
        a11y.contains(&format!("Search scope: {}", expect.scope)),
        "{a11y}"
    );
    assert!(
        tree_dbg.contains(&format!("Search {}", expect.scope)),
        "{tree_dbg}"
    );
    assert!(a11y.contains("Search everywhere"), "{a11y}");
}

#[track_caller]
fn assert_scoped_empty_chrome(menu: &MenuPanel, expect: ScopedEmpty) {
    let els = visible_elements(menu);
    for key in [
        PanelKey::ScopeChip,
        PanelKey::HomeBtn,
        PanelKey::ClearBtn,
        PanelKey::BrowseHeader,
    ] {
        assert!(has_key(&els, key), "missing {}", key.as_str());
    }
    assert_eq!(count_key(&els, PanelKey::SearchEverywhereBtn), 1);
    assert_scoped_empty_messages(menu, expect);
    assert_scoped_empty_a11y(menu, expect);
}

#[track_caller]
fn assert_global_status(state: &StartMenuState, expected_query: &str) {
    assert_eq!(state.mode, ViewMode::Home);
    assert_eq!(state.active_menu, "root");
    assert_eq!(state.query.text, expected_query);
    let status = state.status_json();
    assert_eq!(status["route"], "root");
    assert_eq!(status["route_key"], "builtin:root");
    assert!(status["match_count"].as_u64().unwrap_or(0) >= 1);
}

#[track_caller]
fn assert_global_chrome(menu: &MenuPanel) {
    let els = visible_elements(menu);
    let a11y = menu.panel.cpu_runtime().runtime().a11y_json();
    let tree_dbg = format!(
        "{:?}",
        menu.panel.cpu_runtime().runtime().accessibility_tree()
    );
    assert!(!has_key(&els, PanelKey::ScopeChip));
    assert!(!has_key(&els, PanelKey::HomeBtn));
    assert!(tree_dbg.contains("Search launcher"), "{tree_dbg}");
    assert!(a11y.contains("Search results"), "{a11y}");
    assert!(!a11y.contains("Search scope: Open Windows"), "{a11y}");
}

#[test]
fn paired_status_query_pointer_search_everywhere_retains_query_and_updates_scope() {
    let mut menu = paired_menu(default_test_config());
    let _ = menu.command("show", "windows");
    menu.frame(FRAME);
    menu.type_text("status");

    assert!(menu.state().search_rows.is_empty());
    assert_scoped_empty_chrome(
        &menu,
        ScopedEmpty {
            scope: "Open Windows",
            detail: "Only open windows were searched.",
        },
    );
    let scoped_status = menu.state().status_json();
    assert_eq!(
        (
            scoped_status["route"].as_str(),
            scoped_status["match_count"].as_u64()
        ),
        (Some("windows"), Some(0))
    );
    let texts = visible_texts(&menu);
    assert!(texts.iter().any(|t| t == "No matches in Open Windows"));
    assert!(
        menu.panel
            .cpu_runtime()
            .runtime()
            .elements()
            .iter()
            .any(|el| {
                !el.exiting
                    && el.key.as_deref() == Some("startmenu-footer-hint")
                    && el.label.as_deref() == Some("↵ Search all · Esc Clear")
            })
    );

    menu.click("startmenu-search-everywhere-btn", FRAME);

    let s = menu.state();
    assert_global_status(s, "status");
    assert!(s.search_rows.iter().any(|r| r.row.label == "status_bar.rs"));
    assert_global_chrome(&menu);
}

#[test]
fn paired_signal_query_enter_searches_everywhere_and_finds_open_window() {
    let mut menu = paired_menu(default_test_config());
    let _ = menu.command("show", "apps");
    menu.frame(FRAME);
    menu.type_text("signal");

    assert!(menu.state().search_rows.is_empty());
    assert_scoped_empty_chrome(
        &menu,
        ScopedEmpty {
            scope: "Apps",
            detail: "Only installed apps were searched.",
        },
    );

    menu.press(Key::Enter);

    let s = menu.state();
    assert_global_status(s, "signal");
    assert!(
        s.search_rows
            .iter()
            .any(|r| r.row.label == "Signal" && r.section == SearchSection::Windows)
    );
    assert!(menu.actions().is_empty());
}

#[test]
fn ctrl_enter_searches_everywhere_from_partial_matches_and_ignores_command_mode() {
    let mut menu = paired_menu(default_test_config());
    let _ = menu.command("show", "apps");
    menu.frame(FRAME);
    menu.type_text("firefox");

    assert!(!menu.state().search_rows.is_empty());
    assert!(
        menu.state()
            .search_rows
            .iter()
            .all(|r| r.row.kind == MenuKind::App)
    );
    let els = visible_elements(&menu);
    assert!(has_key(&els, PanelKey::BrowseHeader));
    assert_eq!(count_key(&els, PanelKey::SearchEverywhereBtn), 1);
    let a11y = menu.panel.cpu_runtime().runtime().a11y_json();
    assert!(a11y.contains("Search results in Apps"), "{a11y}");

    let ctrl = Mods {
        ctrl: true,
        ..Mods::default()
    };
    menu.key(Key::Enter, ctrl);

    assert_global_status(menu.state(), "firefox");
    assert!(
        menu.state()
            .search_rows
            .iter()
            .any(|r| r.section == SearchSection::Windows)
    );

    assert_command_mode_ignores_scope(&mut menu, ctrl);
}

#[track_caller]
fn assert_command_mode_ignores_scope(menu: &mut MenuPanel, ctrl: Mods) {
    let _ = menu.command("show", "apps");
    menu.frame(FRAME);
    menu.type_text("> foot");
    assert!(menu.state().is_command_mode());
    assert_eq!(menu.state().search_scope_route(), None);
    let els = visible_elements(menu);
    assert!(!has_key(&els, PanelKey::ScopeChip));
    assert!(!has_key(&els, PanelKey::SearchEverywhereBtn));
    menu.key(Key::Enter, ctrl);
    assert!(matches!(
        &menu.state().mode,
        ViewMode::Browse { route, .. } if route == "apps"
    ));
}

#[track_caller]
fn assert_stays_in_windows_after_clear(menu: &MenuPanel) {
    assert!(menu.state().query.text.is_empty());
    assert!(matches!(
        &menu.state().mode,
        ViewMode::Browse { route, .. } if route == "windows"
    ));
}

#[test]
fn clearing_text_stays_in_scope_and_home_restores_global_search() {
    let mut menu = paired_menu(default_test_config());
    let _ = menu.command("show", "windows");
    menu.frame(FRAME);

    menu.type_text("status");
    menu.click("startmenu-clear-btn", FRAME);
    assert_stays_in_windows_after_clear(&menu);

    menu.type_text("status");
    menu.press(Key::Escape);
    assert_stays_in_windows_after_clear(&menu);

    let ctrl = Mods {
        ctrl: true,
        ..Mods::default()
    };
    menu.type_text("status");
    menu.shortcut("u", ctrl);
    assert_stays_in_windows_after_clear(&menu);

    menu.type_text("status");
    menu.click("startmenu-home-btn", FRAME);
    assert_eq!(menu.state().mode, ViewMode::Home);
    assert!(menu.state().query.text.is_empty());
    menu.type_text("status");
    assert!(
        menu.state()
            .search_rows
            .iter()
            .any(|r| r.row.label == "status_bar.rs")
    );
}

#[test]
fn search_everywhere_respects_disabled_open_windows() {
    let cfg = LauncherConfig {
        show_open_windows: false,
        ..default_test_config()
    };
    let mut menu = paired_menu(cfg);
    let _ = menu.command("show", "apps");
    menu.frame(FRAME);
    menu.type_text("signal");
    assert!(menu.state().search_rows.is_empty());

    menu.press(Key::Enter);
    assert_eq!(menu.state().mode, ViewMode::Home);
    assert_eq!(menu.state().query.text, "signal");
    assert!(
        menu.state()
            .search_rows
            .iter()
            .all(|r| r.section != SearchSection::Windows)
    );
}

#[track_caller]
fn assert_scoped_header_geometry(menu: &MenuPanel, label: &str) {
    let chip = assert_in_header(menu, PanelKey::ScopeChip, label);
    let query = assert_in_header(menu, PanelKey::Query, label);
    let clear = assert_in_header(menu, PanelKey::ClearBtn, label);
    let home = assert_in_header(menu, PanelKey::HomeBtn, label);
    assert!(query[2] >= 120.0, "{label}: query too narrow: {query:?}");
    assert!(
        chip[0] + chip[2] <= query[0] + 1.0,
        "{label}: chip overlaps query"
    );
    assert!(
        query[0] + query[2] <= clear[0] + 1.0,
        "{label}: query overlaps clear"
    );
    assert!(
        clear[0] + clear[2] <= home[0] + 1.0,
        "{label}: clear overlaps home"
    );
}

#[test]
fn scoped_search_controls_fit_narrow_widths_and_scaled_fonts() {
    let mut snap = ServiceHub::offline().snapshot();
    snap.launcher = Arc::new(paired_fixture_launcher());
    snap.config.launcher = default_test_config();
    for font_scale in [1.0_f32, 1.5_f32] {
        snap.theme.tokens.typography.base_size = 12.0 * font_scale;
        for size in [(640.0, 480.0), (960.0, 600.0)] {
            let label = format!("scoped {}x{}@{font_scale}x", size.0, size.1);
            let mut state = StartMenuState::from_snapshot(&snap);
            state.set_viewport(size);
            let mut menu = MenuPanel::new(state);
            menu.panel.set_viewport(size, 1.0);
            menu.show();
            menu.panel.on_keyboard_enter();
            let _ = menu.command("show", "windows");
            menu.frame(FRAME);
            menu.type_text("status");

            assert_scoped_header_geometry(&menu, &label);
            let rt = menu.panel.cpu_runtime();
            let panel = rt.runtime().presented("startmenu-panel").expect("panel").0;
            let btn = rt
                .runtime()
                .presented("startmenu-search-everywhere-btn")
                .expect("search everywhere button")
                .0;
            assert!(
                btn[0] >= panel[0] - 1.0 && btn[0] + btn[2] <= panel[0] + panel[2] + 1.0,
                "{label}: button {btn:?} outside panel {panel:?}"
            );
        }
    }
}

fn footer_attr(menu: &MenuPanel, key: &str) -> Option<String> {
    menu.panel
        .cpu_runtime()
        .runtime()
        .elements()
        .into_iter()
        .find(|el| !el.exiting && el.key.as_deref() == Some(key))
        .and_then(|el| el.text.or(el.label))
}

struct PrefixEmptyExpect<'a> {
    heading: &'a str,
    footer: &'a str,
    detail: &'a str,
    hint: &'a str,
}

#[track_caller]
fn assert_prefix_empty(menu: &MenuPanel, expect: PrefixEmptyExpect<'_>) {
    let texts = visible_texts(menu);
    assert!(texts.iter().any(|t| t == expect.heading), "{texts:?}");
    assert!(texts.iter().any(|t| t == expect.detail), "{texts:?}");
    assert_eq!(
        footer_attr(menu, "startmenu-footer-title").as_deref(),
        Some(expect.footer)
    );
    assert_eq!(
        footer_attr(menu, "startmenu-footer-hint").as_deref(),
        Some(expect.hint)
    );
    assert!(footer_attr(menu, "startmenu-result-count").is_none());
}

#[test]
fn at_prefix_miss_explains_windows_scope_and_enter_searches_everywhere() {
    let mut menu = paired_menu(default_test_config());
    menu.type_text("@status");
    assert!(menu.state().search_rows.is_empty());
    assert_prefix_empty(
        &menu,
        PrefixEmptyExpect {
            heading: "No matches in Open Windows",
            footer: "Open Windows · 0",
            detail: "Only open windows were searched for @ queries.",
            hint: "↵ Search all · Esc Clear",
        },
    );
    assert!(has_key(
        &visible_elements(&menu),
        PanelKey::SearchEverywhereBtn
    ));
    menu.press(Key::Enter);
    assert_eq!(menu.state().query.text, "status");
    assert!(
        menu.state()
            .search_rows
            .iter()
            .any(|r| r.row.label == "status_bar.rs")
    );
}

#[test]
fn at_prefix_with_windows_disabled_keeps_generic_no_match() {
    let cfg = LauncherConfig {
        show_open_windows: false,
        ..default_test_config()
    };
    let mut menu = paired_menu(cfg);
    menu.type_text("@zzzz");
    assert!(
        visible_texts(&menu)
            .iter()
            .any(|t| t == "No matching apps, recent files, or actions")
    );
}

#[test]
fn slash_prefix_miss_explains_recent_scope_and_broadens_on_enter() {
    let mut recent_only = paired_menu(default_test_config());
    recent_only.type_text("/firefox");
    assert!(recent_only.state().search_rows.is_empty());
    assert_prefix_empty(
        &recent_only,
        PrefixEmptyExpect {
            heading: "No matches in Recent Files",
            footer: "Recent Files · 0",
            detail: "Only recently used local files were searched for / queries.",
            hint: "↵ Search all · Esc Clear",
        },
    );
    recent_only.press(Key::Enter);
    assert_eq!(recent_only.state().query.text, "firefox");
    assert!(
        recent_only
            .state()
            .search_rows
            .iter()
            .any(|r| r.row.label == "Firefox")
    );
}

#[test]
fn slash_prefix_disabled_recent_and_bare_at_prefix_handle_empty_scope() {
    let mut disabled = paired_menu(LauncherConfig {
        max_recent: 0,
        ..default_test_config()
    });
    disabled.type_text("/zzzz");
    assert!(
        visible_texts(&disabled)
            .iter()
            .any(|t| t == "Recent Files indexing is off")
    );
    assert!(
        disabled
            .panel
            .cpu_runtime()
            .runtime()
            .find("startmenu-open-settings-btn")
            .is_some()
    );

    let mut bare_launcher = paired_fixture_launcher();
    bare_launcher.open_windows.clear();
    let mut bare = MenuPanel::visible(StartMenuState::new(
        KylverLook::default(),
        bare_launcher,
        default_test_config(),
    ));
    bare.panel.on_keyboard_enter();
    bare.type_text("@");
    assert_prefix_empty(
        &bare,
        PrefixEmptyExpect {
            heading: "No matches in Open Windows",
            footer: "Open Windows · 0",
            detail: "Only open windows were searched for @ queries.",
            hint: "Esc Clear",
        },
    );
    assert!(!has_key(
        &visible_elements(&bare),
        PanelKey::SearchEverywhereBtn
    ));
}
