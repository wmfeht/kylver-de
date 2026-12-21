// SPDX-License-Identifier: MIT

use super::*;
use kylver_services::launcher::{CommandHistoryStore, MenuKind};

fn assert_calculator_result(first: &SearchRow) {
    assert_eq!(first.section, SearchSection::Calculator);
    assert_eq!(first.section.title(), "CALCULATOR");
    assert_eq!(first.row.kind, MenuKind::Calculator);
    let result = &first.row;
    assert_eq!(result.label, "1048");
    assert!(!result.detail.is_empty());
    assert!(
        result.path.contains("0x418"),
        "expected hex alternate base: {}",
        result.path
    );
}

#[test]
fn calculator_provider_ranks_top_copies_on_ctrl_c_keeping_open_and_enter_dismisses() {
    let mut menu = MenuPanel::with_layout(LauncherLayout::StartMenu);
    menu.panel.on_keyboard_enter();

    menu.type_text("2^10 + 24");

    assert!(!menu.state().search_rows.is_empty());
    assert_calculator_result(&menu.state().search_rows[0]);

    // Ctrl+C initiates clipboard copy without prematurely confirming "Copied", keeping Start Menu open.
    let ctrl = Mods {
        ctrl: true,
        ..Mods::default()
    };
    menu.shortcut("c", ctrl);
    assert_eq!(
        menu.actions(),
        vec![ShellAction::CopyToClipboard {
            text: "1048".to_owned(),
            feedback: "Copied 1048".to_owned(),
        }]
    );
    assert!(
        menu.state().visible,
        "Ctrl+C must keep Start Menu open so user can chain calculations"
    );
    assert_eq!(menu.state().status_hint.as_deref(), Some("Copying 1048…"));
    assert_eq!(
        menu.state().copy_state,
        ClipboardCopyState::Pending {
            text: "1048".to_owned(),
            feedback: "Copied 1048".to_owned(),
        }
    );

    // Only after clipboard completion does the footer confirm "Copied 1048".
    let reply = menu.command(
        "clipboard-result",
        r#"{"text":"1048","feedback":"Copied 1048","ok":true,"error":null}"#,
    );
    assert_eq!(reply["applied"], true);
    assert_eq!(menu.state().status_hint.as_deref(), Some("Copied 1048"));

    // Enter copies calculator result and dismisses cleanly.
    menu.press(Key::Enter);
    assert_eq!(
        menu.actions(),
        vec![
            ShellAction::CopyToClipboard {
                text: "1048".to_owned(),
                feedback: "Copied 1048".to_owned(),
            },
            ShellAction::HideLauncher,
        ]
    );
    assert!(!menu.state().visible);
    assert_eq!(menu.state().status_hint.as_deref(), Some("Copied 1048"));
}

#[test]
fn calculator_disabled_in_config_produces_zero_calculator_rows() {
    let mut state = StartMenuState::new(
        KylverLook::default(),
        fixture_launcher(),
        LauncherConfig {
            enable_calculator: false,
            ..LauncherConfig::default()
        },
    );
    state.set_query("2^10 + 24");
    assert!(
        !state
            .search_rows
            .iter()
            .any(|entry| entry.section == SearchSection::Calculator
                || entry.row.kind == MenuKind::Calculator),
        "enable_calculator = false must produce zero calculator rows"
    );
}

fn assert_command_suggestions(s: &StartMenuState) {
    assert!(s.is_command_mode());
    assert!(!s.search_rows.is_empty());
    assert!(
        s.search_rows
            .iter()
            .all(|entry| entry.section == SearchSection::Command
                && entry.row.kind == MenuKind::Command),
        "command mode must exclusively emit SearchSection::Command rows"
    );
    let suggestions = &s.search_rows;
    assert_eq!(SearchSection::Command.title(), "RUN COMMAND");
    assert_eq!(suggestions[0].row.item_id, "cmd.run");
    assert!(
        suggestions
            .iter()
            .any(|entry| entry.row.item_id == "cmd.path.firefox")
    );
}

#[track_caller]
fn assert_run_command(menu: &MenuPanel, command: &str, terminal: bool) {
    assert_eq!(
        menu.actions(),
        vec![
            ShellAction::RunCommand {
                command: command.to_owned(),
                terminal
            },
            ShellAction::HideLauncher,
        ]
    );
}

#[test]
fn command_runner_mode_tab_completes_and_enter_vs_shift_enter_dispatch_terminal_flag() {
    let mut history = CommandHistoryStore::default();
    history.record("htop", true, 1_700_000_000);
    let launcher = fixture_launcher()
        .with_command_runner_data(history, vec!["firefox".to_owned(), "fish".to_owned()]);
    let state = StartMenuState::new(KylverLook::default(), launcher, LauncherConfig::default());
    let mut menu = MenuPanel::visible(state);
    menu.panel.on_keyboard_enter();

    // Type "> fir" -> exclusive command mode with cmd.run + cmd.path.firefox.
    menu.type_text("> fir");
    assert_command_suggestions(menu.state());

    // Tab on primary cmd.run row smartly completes `> firefox ` with caret at end.
    menu.press(Key::Tab);
    {
        let s = menu.state();
        assert_eq!(s.query.text, "> firefox ");
        assert_eq!(s.query.focus, s.query.text.len());
        assert_eq!(s.query.anchor, s.query.text.len());
    }

    // Plain Enter dispatches RunCommand { command: "firefox", terminal: false } + HideLauncher.
    menu.press(Key::Enter);
    assert_run_command(&menu, "firefox", false);
    assert!(!menu.state().visible);

    // Re-show, type "> fir", Tab-complete, and press Shift+Enter -> terminal: true.
    menu.show();
    menu.type_text("> fir");
    menu.press(Key::Tab);
    assert_eq!(menu.state().query.text, "> firefox ");

    let shift = Mods {
        shift: true,
        ..Mods::default()
    };
    menu.key(Key::Enter, shift);
    assert_run_command(&menu, "firefox", true);

    // Re-show, type ">" to inspect MRU history (`htop`, recorded with terminal: true), and
    // press plain Enter -> preserves row's terminal: true.
    menu.show();
    menu.type_text(">");
    assert_eq!(menu.state().search_rows[0].row.item_id, "cmd.history.0");
    menu.press(Key::Enter);
    assert_run_command(&menu, "htop", true);

    // Re-show, type "> fi" (matching both `fish` and `firefox`), Down twice to highlight
    // `cmd.path.firefox`, and press Tab -> completes `> firefox `.
    menu.show();
    menu.type_text("> fi");
    let firefox_idx = menu
        .state()
        .search_rows
        .iter()
        .position(|entry| entry.row.item_id == "cmd.path.firefox")
        .expect("firefox path completion present");
    for _ in 0..firefox_idx {
        menu.press(Key::Down);
    }
    menu.press(Key::Tab);
    assert_eq!(menu.state().query.text, "> firefox ");
}

#[test]
fn disabled_command_runner_ignores_the_command_prefix() {
    let mut disabled = StartMenuState::new(
        KylverLook::default(),
        fixture_launcher()
            .with_command_runner_data(CommandHistoryStore::default(), vec!["firefox".to_owned()]),
        LauncherConfig {
            enable_command_runner: false,
            ..LauncherConfig::default()
        },
    );
    disabled.set_query("> fir");
    assert!(!disabled.is_command_mode());
    assert!(
        !disabled
            .search_rows
            .iter()
            .any(|entry| entry.section == SearchSection::Command)
    );
}

fn assert_search_frame(state: StartMenuState, spec: &SurfaceSpec, pill: &str, provider: &str) {
    let mut rt = CpuPanelRuntime::new(START_MENU_ID, state, view::view, VIEWPORT, 1.0)
        .expect("create search cpu runtime");
    assert_eq!(rt.font_smoothing(), FontSmoothing::Off);
    let glass = rt.runtime().state.glass_spec(spec);
    let meta = rt
        .step_frame(0.0, glass)
        .expect("step search frame")
        .expect("search frame commit");
    assert!(meta.instance_count > 10);
    assert!(
        rt.max_seen_atlas_row() > 0,
        "{provider} must populate R8 CPU glyph atlas rows"
    );
    assert!(
        meta.atlas_dirty_y_end > meta.atlas_dirty_y_start,
        "{provider} must emit dirty R8 glyph atlas rows"
    );
    let layout = rt.runtime();
    assert!(
        layout.find(pill).is_some(),
        "{provider} pill {pill} must be laid out"
    );
    assert!(
        layout.find(&row_element_key(0)).is_some(),
        "{provider} row must be laid out"
    );
    rt.on_frame_done(meta.slot_idx, meta.frame_seq);
}

#[test]
fn cpu_panel_runtime_renders_calculator_card_and_command_mode_cleanly() {
    // 1. Calculator result card active (including alternate HEX/BIN strip).
    let mut calc_state = fixture_state();
    calc_state.on_show();
    calc_state.set_query("6 * 7");
    assert_eq!(calc_state.search_rows[0].section, SearchSection::Calculator);
    assert_eq!(calc_state.search_rows[0].row.label, "42");
    assert!(calc_state.search_rows[0].row.path.contains("0x2A"));
    let spec = StartMenu::surface_spec();
    assert_search_frame(
        calc_state,
        &spec,
        "startmenu-calc-copy-pill-0",
        "calculator hero card",
    );

    // 2. Command runner mode active (`> fir`) with header Run Command pill + completions.
    let mut cmd_state = StartMenuState::new(
        KylverLook::default(),
        fixture_launcher().with_command_runner_data(
            CommandHistoryStore::default(),
            vec!["firefox".to_owned(), "fish".to_owned()],
        ),
        LauncherConfig::default(),
    );
    cmd_state.on_show();
    cmd_state.set_query("> fir");
    assert!(cmd_state.is_command_mode());
    assert_eq!(cmd_state.search_rows[0].section, SearchSection::Command);
    assert_search_frame(
        cmd_state,
        &spec,
        "startmenu-command-mode-pill",
        "command runner",
    );
}

fn assert_calculator_then_app(rows: &[SearchRow]) {
    assert!(
        rows.len() >= 2,
        "expected calculator row plus matching app row; got {rows:?}"
    );
    assert_eq!(rows[0].row.kind, MenuKind::Calculator);
    assert_ne!(rows[1].row.kind, MenuKind::Calculator);
}

#[test]
fn calculator_ctrl_c_ignores_non_calculator_selection_and_respects_query_text_selection() {
    // Include an app matching "2+2" so both a Calculator row (index 0) and a non-calculator
    // row (index 1) appear simultaneously for the same query.
    let mut launcher = fixture_launcher();
    launcher.apps.push(sample_app(
        "math-notes",
        "2+2 Scratchpad",
        "math-notes",
        &["2+2", "math"],
    ));
    launcher.menu_tree =
        build_kylver_menu_tree(&launcher.apps, kylver_services::bundled_preset_names());

    let state = StartMenuState::new(KylverLook::default(), launcher, LauncherConfig::default());
    let mut menu = MenuPanel::visible(state);
    menu.panel.on_keyboard_enter();

    menu.type_text("2+2");
    assert_calculator_then_app(&menu.state().search_rows);
    assert_eq!(menu.state().search_selected, 0);

    let ctrl = Mods {
        ctrl: true,
        ..Mods::default()
    };

    // 1. Move selection down onto the non-calculator row -> Ctrl+C must be a no-op (must NOT
    //    silently copy search_rows[0]).
    menu.press(Key::Down);
    assert_eq!(menu.state().search_selected, 1);
    menu.shortcut("c", ctrl);
    assert!(
        menu.actions().is_empty(),
        "Ctrl+C must not copy calculator result when a non-calculator row is selected"
    );
    assert!(menu.state().status_hint.is_none());
    assert!(menu.state().visible);

    // 2. Move back to the calculator row (index 0) and select text inside `query`
    //    (`anchor != focus`) -> Ctrl+C must fall through to `text_input` rather than emitting
    //    `ShellAction::CopyToClipboard` for the calculator answer.
    menu.press(Key::Up);
    assert_eq!(menu.state().search_selected, 0);
    menu.update(|s| {
        s.query.anchor = 0;
        s.query.focus = s.query.text.len();
    });
    menu.shortcut("c", ctrl);
    assert!(
        menu.actions().is_empty(),
        "Ctrl+C with active query selection must fall through to text_input"
    );
    assert!(menu.state().status_hint.is_none());

    // 3. Collapse the query selection -> Ctrl+C queues copy and shows pending hint until confirmed.
    menu.update(|s| {
        let end = s.query.text.len();
        s.query.anchor = end;
        s.query.focus = end;
    });
    menu.shortcut("c", ctrl);
    assert_eq!(
        menu.actions(),
        vec![ShellAction::CopyToClipboard {
            text: "4".to_owned(),
            feedback: "Copied 4".to_owned(),
        }]
    );
    assert!(menu.state().visible);
    assert_eq!(menu.state().status_hint.as_deref(), Some("Copying 4…"));
    let reply = menu.command(
        "clipboard-result",
        r#"{"text":"4","feedback":"Copied 4","ok":true,"error":null}"#,
    );
    assert_eq!(reply["applied"], true);
    assert_eq!(menu.state().status_hint.as_deref(), Some("Copied 4"));
}

#[test]
fn empty_history_and_missing_completions_leave_command_input_intact() {
    let mut menu = MenuPanel::with_layout(LauncherLayout::StartMenu);
    menu.panel.on_keyboard_enter();

    menu.type_text("> ");
    assert!(menu.state().is_command_mode());
    assert!(menu.state().search_rows.is_empty());
    menu.press(Key::Enter);
    assert!(
        menu.actions().is_empty(),
        "`> ` + Enter with empty history must not emit an empty RunCommand"
    );
    assert!(menu.state().visible);

    menu.type_text("zzznonexistent");
    assert_eq!(menu.state().query.text, "> zzznonexistent");
    menu.press(Key::Tab);
    assert_eq!(
        menu.state().query.text,
        "> zzznonexistent",
        "`> zzznonexistent` + Tab must leave query.text untouched when no completions exist"
    );
}

#[test]
fn tab_completes_the_latest_history_entry() {
    let mut history = CommandHistoryStore::default();
    history.record("btop --utf-force", true, 1_700_000_000);
    history.record("htop", true, 1_700_000_001);
    let hist_launcher = fixture_launcher().with_command_runner_data(history, Vec::new());
    let hist_state = StartMenuState::new(
        KylverLook::default(),
        hist_launcher,
        LauncherConfig::default(),
    );
    let mut history_menu = MenuPanel::visible(hist_state);
    history_menu.panel.on_keyboard_enter();
    history_menu.type_text("> ");
    assert_eq!(history_menu.state().search_rows[0].row.label, "htop");
    history_menu.press(Key::Tab);
    assert_eq!(history_menu.state().query.text, "> htop ");
}

#[test]
fn command_runner_and_calculator_edge_cases_and_browse_submenu_preservation() {
    let mut browse_menu = MenuPanel::with_layout(LauncherLayout::StartMenu);
    browse_menu.command("show", "appearance.themes");
    let _ = browse_menu.actions();
    browse_menu.frame(0.0);
    browse_menu.panel.on_keyboard_enter();
    let expected_mode = browse_menu.state().mode.clone();
    let expected_nav = browse_menu.state().nav_stack.clone();
    assert_eq!(
        expected_nav,
        vec!["root".to_owned(), "appearance".to_owned()]
    );
    for query in ["2+2", "> foot"] {
        browse_menu.type_text(query);
        assert!(browse_menu.state().is_searching());
        browse_menu.press(Key::Escape);
        let s = browse_menu.state();
        assert!(s.visible);
        assert!(s.query.text.is_empty());
        assert_browse_location(s, &expected_mode, &expected_nav);
        assert!(browse_menu.actions().is_empty());
    }
}

fn assert_browse_location(state: &StartMenuState, mode: &ViewMode, nav: &[String]) {
    assert_eq!(&state.mode, mode);
    assert_eq!(state.nav_stack, nav);
}
