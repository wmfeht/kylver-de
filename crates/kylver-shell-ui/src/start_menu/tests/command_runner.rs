// SPDX-License-Identifier: MIT

use super::*;
use kylver_services::launcher::CommandHistoryStore;

fn rendered_texts(menu: &MenuPanel) -> Vec<String> {
    menu.panel
        .cpu_runtime()
        .runtime()
        .elements()
        .into_iter()
        .filter(|el| !el.exiting)
        .filter_map(|el| el.text)
        .collect()
}

fn element_field(
    menu: &MenuPanel,
    key: &str,
    pick: impl FnOnce(rune::ElementInfo) -> Option<String>,
) -> Option<String> {
    menu.panel
        .cpu_runtime()
        .runtime()
        .elements()
        .into_iter()
        .find(|el| !el.exiting && el.key.as_deref() == Some(key))
        .and_then(pick)
}

fn footer_text(menu: &MenuPanel, key: &str) -> Option<String> {
    element_field(menu, key, |el| el.text)
}

fn row_a11y_label_at(menu: &MenuPanel, idx: usize) -> Option<String> {
    element_field(menu, &row_element_key(idx), |el| el.label)
}

fn menu_with_completions(history: CommandHistoryStore, bins: &[&str]) -> MenuPanel {
    let launcher = fixture_launcher()
        .with_command_runner_data(history, bins.iter().map(|s| (*s).to_owned()).collect());
    let state = StartMenuState::new(KylverLook::default(), launcher, LauncherConfig::default());
    let mut menu = MenuPanel::visible(state);
    menu.panel.on_keyboard_enter();
    menu
}

#[track_caller]
fn assert_run_action(menu: &MenuPanel, command: &str, terminal: bool) {
    assert_eq!(
        menu.actions(),
        vec![
            ShellAction::RunCommand {
                command: command.to_owned(),
                terminal,
            },
            ShellAction::HideLauncher,
        ]
    );
}

#[test]
fn run_versus_complete_with_edit_and_editor_matches_preview_and_actions() {
    let mut menu = menu_with_completions(CommandHistoryStore::default(), &["edit", "editor"]);
    let shift = Mods {
        shift: true,
        ..Mods::default()
    };

    menu.type_text("> ed");
    menu.frame(0.0);
    let texts = rendered_texts(&menu);
    assert!(texts.iter().any(|t| t == "Run a program"));
    assert!(texts.iter().any(|t| t == "RUN A PROGRAM"));
    assert!(texts.iter().any(|t| t == "COMPLETIONS"));
    assert!(texts.iter().any(|t| t == "Run `ed`"));
    assert!(texts.iter().any(|t| t == "Direct launch: ed · No shell"));
    assert!(
        texts
            .iter()
            .any(|t| t == "$PATH completion · Tab inserts · Enter runs")
    );
    assert_eq!(row_a11y_label_at(&menu, 0).as_deref(), Some("Run `ed`"));
    assert_eq!(
        footer_text(&menu, "startmenu-footer-description").as_deref(),
        Some("Direct launch: ed · No shell")
    );
    assert_eq!(
        footer_text(&menu, "startmenu-footer-hint").as_deref(),
        Some("↵ Run `ed` · Shift+↵ Terminal · Tab Complete `edit` · Esc Clear")
    );

    menu.press(Key::Tab);
    menu.frame(0.0);
    assert!(menu.actions().is_empty(), "Tab must not dispatch a program");
    assert_eq!(menu.state().query.text, "> edit ");
    assert_eq!(
        footer_text(&menu, "startmenu-footer-hint").as_deref(),
        Some("↵ Run `edit` · Shift+↵ Terminal · Tab Complete `editor` · Esc Clear")
    );

    menu.press(Key::Down);
    menu.frame(0.0);
    assert_eq!(menu.state().search_rows[1].row.item_id, "cmd.path.edit");
    assert_eq!(
        footer_text(&menu, "startmenu-footer-hint").as_deref(),
        Some("↵ Run `edit` · Shift+↵ Terminal · Esc Clear")
    );

    menu.press(Key::Escape);
    menu.type_text("> ed");
    menu.press(Key::Enter);
    assert_run_action(&menu, "ed", false);

    menu.show();
    menu.type_text("> ed");
    menu.key(Key::Enter, shift);
    assert_run_action(&menu, "ed", true);
}

#[test]
fn quoted_arguments_no_completions_and_history_preview_match_dispatched_actions() {
    let mut history = CommandHistoryStore::default();
    history.record("ls -la", false, 1_700_000_000);
    history.record("htop", true, 1_700_000_001);
    let mut menu = menu_with_completions(history, &["edit"]);
    let shift = Mods {
        shift: true,
        ..Mods::default()
    };

    menu.type_text("> notify-send 'hi world' --urgency=low");
    menu.frame(0.0);
    assert_eq!(
        footer_text(&menu, "startmenu-footer-description").as_deref(),
        Some(r#"Direct launch: notify-send · args: ["hi world", "--urgency=low"] · No shell"#)
    );
    assert_eq!(
        footer_text(&menu, "startmenu-footer-hint").as_deref(),
        Some("↵ Run `notify-send 'hi world' --urgency=low` · Shift+↵ Terminal · Esc Clear")
    );
    menu.press(Key::Tab);
    assert_eq!(
        menu.state().query.text,
        "> notify-send 'hi world' --urgency=low"
    );
    assert!(menu.actions().is_empty());
    menu.press(Key::Enter);
    assert_run_action(&menu, "notify-send 'hi world' --urgency=low", false);

    menu.show();
    menu.type_text("> notify-send 'hi world' --urgency=low");
    menu.key(Key::Enter, shift);
    assert_run_action(&menu, "notify-send 'hi world' --urgency=low", true);

    menu.show();
    menu.type_text("> zzznonexistent");
    menu.frame(0.0);
    assert_eq!(
        footer_text(&menu, "startmenu-footer-hint").as_deref(),
        Some("↵ Run `zzznonexistent` · Shift+↵ Terminal · Esc Clear")
    );
    menu.press(Key::Tab);
    assert_eq!(menu.state().query.text, "> zzznonexistent");
    assert!(menu.actions().is_empty());

    menu.press(Key::Escape);
    menu.type_text(">");
    menu.frame(0.0);
    let texts = rendered_texts(&menu);
    assert_eq!(
        texts
            .iter()
            .filter(|t| t.as_str() == "HISTORY COMPLETIONS")
            .count(),
        1
    );
    assert!(!texts.iter().any(|t| t == "COMPLETIONS"));
    assert_eq!(
        footer_text(&menu, "startmenu-footer-hint").as_deref(),
        Some("↵ Run `htop` in terminal · Tab Complete `htop` · Esc Clear")
    );
    menu.press(Key::Tab);
    assert!(menu.actions().is_empty());
    assert_eq!(menu.state().query.text, "> htop ");
}
