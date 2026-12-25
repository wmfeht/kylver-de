// SPDX-License-Identifier: MIT

use std::path::Path;

use super::*;

struct LaunchReply<'a> {
    kind: &'a str,
    target: &'a str,
    terminal: bool,
    outcome: Result<(), (&'a str, bool)>,
}

fn send_launch_result(menu: &mut MenuPanel, reply: LaunchReply<'_>) -> serde_json::Value {
    let (ok, error, missing_file) = match reply.outcome {
        Ok(()) => (true, None, false),
        Err((err, missing)) => (false, Some(err), missing),
    };
    menu.command(
        "launch-result",
        &serde_json::json!({
            "kind": reply.kind,
            "target": reply.target,
            "terminal": reply.terminal,
            "ok": ok,
            "error": error,
            "missing_file": missing_file,
        })
        .to_string(),
    )
}

fn send_remove_recent_result(
    menu: &mut MenuPanel,
    path: &str,
    removed: bool,
    outcome: Result<(), &str>,
) -> serde_json::Value {
    let (ok, error) = match outcome {
        Ok(()) => (true, None),
        Err(err) => (false, Some(err)),
    };
    menu.command(
        "remove-recent-result",
        &serde_json::json!({
            "path": path,
            "removed": removed,
            "ok": ok,
            "error": error,
        })
        .to_string(),
    )
}

#[track_caller]
fn assert_recovery_buttons(menu: &MenuPanel, expect_remove: bool) {
    let rt = menu.panel.cpu_runtime().runtime();
    assert!(rt.find(LAUNCH_EDIT_BUTTON_KEY).is_some());
    assert!(rt.find(LAUNCH_RETRY_BUTTON_KEY).is_some());
    assert_eq!(
        rt.find(LAUNCH_REMOVE_RECENT_BUTTON_KEY).is_some(),
        expect_remove
    );
}

#[track_caller]
fn assert_hint_contains(menu: &MenuPanel, needle: &str) {
    assert!(
        menu.state()
            .status_hint
            .as_deref()
            .is_some_and(|h| h.contains(needle)),
        "expected hint containing {needle:?}, got {:?}",
        menu.state().status_hint
    );
}

#[track_caller]
fn assert_dispatched_command(menu: &MenuPanel, command: &str, terminal: bool) {
    assert!(!menu.state().visible);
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

fn open_and_activate_recent(menu: &mut MenuPanel, path: &str) {
    menu.panel.on_keyboard_enter();
    menu.update(|s| {
        let folder_idx = s
            .tree_rows
            .iter()
            .position(|row| matches!(row.row_kind, TreeRowKind::RecentFolder))
            .expect("recent folder row");
        s.activate_tree_row(folder_idx, None);
        let idx = s
            .tree_rows
            .iter()
            .position(|row| matches!(&row.row_kind, TreeRowKind::RecentFile(f) if f.path == Path::new(path)))
            .expect("recent file row");
        s.select_tree_row(idx);
    });
    menu.frame(FRAME);
    menu.press(Key::Enter);
}

#[test]
fn failed_command_launch_restores_query_selection_and_supports_retry() {
    let mut menu = MenuPanel::default_visible();
    menu.panel.on_keyboard_enter();
    menu.type_text("> missing-tool --flag");
    menu.key(
        Key::Enter,
        Mods {
            shift: true,
            ..Mods::default()
        },
    );
    assert_dispatched_command(&menu, "missing-tool --flag", true);
    assert!(matches!(
        menu.state().launch_state,
        LaunchRecoveryState::Pending(_)
    ));

    let reply = send_launch_result(
        &mut menu,
        LaunchReply {
            kind: "command",
            target: "missing-tool --flag",
            terminal: true,
            outcome: Err(("No such file or directory", false)),
        },
    );
    menu.frame(0.0);
    assert_eq!(reply["applied"], true);
    assert!(menu.state().visible);
    assert_eq!(
        menu.actions(),
        vec![ShellAction::ShowPanel(START_MENU_ID.to_owned())]
    );
    assert_eq!(menu.state().query.text, "> missing-tool --flag");
    assert_eq!(menu.state().search_selected, 0);
    assert_hint_contains(&menu, "No such file or directory");
    assert_recovery_buttons(&menu, false);

    menu.click(LAUNCH_RETRY_BUTTON_KEY, FRAME);
    assert_dispatched_command(&menu, "missing-tool --flag", true);
}

#[test]
fn failed_command_edit_keeps_query_and_clears_error_without_retrying() {
    let mut menu = MenuPanel::default_visible();
    menu.panel.on_keyboard_enter();
    menu.type_text("> missing-tool --flag");
    menu.press(Key::Enter);
    let _ = menu.actions();

    let reply = send_launch_result(
        &mut menu,
        LaunchReply {
            kind: "command",
            target: "missing-tool --flag",
            terminal: false,
            outcome: Err(("still missing", false)),
        },
    );
    menu.frame(0.0);
    assert_eq!(reply["applied"], true);
    let _ = menu.actions();

    menu.click(LAUNCH_EDIT_BUTTON_KEY, FRAME);
    assert!(menu.state().visible);
    assert!(menu.state().status_hint.is_none());
    assert_eq!(menu.state().query.text, "> missing-tool --flag");
    assert!(menu.actions().is_empty());
}

#[test]
fn successful_app_launch_stays_hidden_and_clears_pending_state() {
    let mut menu = MenuPanel::default_visible();
    menu.panel.on_keyboard_enter();
    menu.type_text("btop");
    menu.press(Key::Enter);
    let _ = menu.actions();

    let stale = send_launch_result(
        &mut menu,
        LaunchReply {
            kind: "app",
            target: "btop",
            terminal: false,
            outcome: Err(("wrong terminal flag", false)),
        },
    );
    assert_eq!(stale["applied"], false);
    assert!(!menu.state().visible);

    let ok = send_launch_result(
        &mut menu,
        LaunchReply {
            kind: "app",
            target: "btop",
            terminal: true,
            outcome: Ok(()),
        },
    );
    assert_eq!(ok["applied"], true);
    assert!(!menu.state().visible);
    assert!(matches!(
        menu.state().launch_state,
        LaunchRecoveryState::Idle
    ));
}

#[test]
fn failed_app_launch_restores_query_and_selection() {
    let mut menu = MenuPanel::default_visible();
    menu.panel.on_keyboard_enter();
    menu.type_text("firefox");
    menu.press(Key::Enter);
    let _ = menu.actions();

    let reply = send_launch_result(
        &mut menu,
        LaunchReply {
            kind: "app",
            target: "firefox",
            terminal: false,
            outcome: Err(("failed to spawn `firefox`: not found", false)),
        },
    );
    menu.frame(0.0);
    assert_eq!(reply["applied"], true);
    assert_eq!(menu.state().query.text, "firefox");
    assert_hint_contains(&menu, "Failed to launch");
    assert_recovery_buttons(&menu, false);
}

#[test]
fn missing_recent_file_offers_removal_and_handles_remove_failure() {
    let path = "/home/tester/notes/design-plan.md";
    let mut menu = MenuPanel::default_visible();
    open_and_activate_recent(&mut menu, path);
    assert!(!menu.state().visible);
    let _ = menu.actions();

    let fail_reply = send_launch_result(
        &mut menu,
        LaunchReply {
            kind: "file",
            target: path,
            terminal: false,
            outcome: Err(("recent file does not exist", true)),
        },
    );
    menu.frame(0.0);
    assert_eq!(fail_reply["applied"], true);
    assert!(menu.state().recent_expanded);
    assert_recovery_buttons(&menu, true);
    let _ = menu.actions();

    menu.click(LAUNCH_REMOVE_RECENT_BUTTON_KEY, FRAME);
    assert_eq!(
        menu.actions(),
        vec![ShellAction::RemoveRecentFile(path.to_owned())]
    );

    let rm_fail = send_remove_recent_result(&mut menu, path, false, Err("read-only filesystem"));
    menu.frame(0.0);
    assert_eq!(rm_fail["applied"], true);
    assert_eq!(menu.state().launcher.recent_files.len(), 1);
    assert_hint_contains(&menu, "Failed to remove recent entry");
}

#[test]
fn missing_recent_file_removal_succeeds_after_confirmation() {
    let path = "/home/tester/notes/design-plan.md";
    let mut menu = MenuPanel::default_visible();
    open_and_activate_recent(&mut menu, path);
    let _ = menu.actions();

    let _ = send_launch_result(
        &mut menu,
        LaunchReply {
            kind: "file",
            target: path,
            terminal: false,
            outcome: Err(("recent file does not exist", true)),
        },
    );
    menu.frame(0.0);
    let _ = menu.actions();

    menu.click(LAUNCH_REMOVE_RECENT_BUTTON_KEY, FRAME);
    let _ = menu.actions();

    let rm_ok = send_remove_recent_result(&mut menu, path, true, Ok(()));
    menu.frame(0.0);
    assert_eq!(rm_ok["applied"], true);
    assert!(menu.state().launcher.recent_files.is_empty());
    assert_eq!(
        menu.state().status_hint.as_deref(),
        Some("Removed missing recent entry")
    );
}

#[test]
fn successful_recent_file_open_stays_hidden_and_clears_pending_state() {
    let path = "/home/tester/notes/design-plan.md";
    let mut menu = MenuPanel::default_visible();
    open_and_activate_recent(&mut menu, path);
    assert!(!menu.state().visible);
    assert_eq!(
        menu.actions(),
        vec![
            ShellAction::OpenFile(path.to_owned()),
            ShellAction::HideLauncher,
        ]
    );

    let ok = send_launch_result(
        &mut menu,
        LaunchReply {
            kind: "file",
            target: path,
            terminal: false,
            outcome: Ok(()),
        },
    );
    assert_eq!(ok["applied"], true);
    assert!(!menu.state().visible);
    assert!(matches!(
        menu.state().launch_state,
        LaunchRecoveryState::Idle
    ));
}

#[test]
fn existing_recent_file_open_failure_hides_remove_button() {
    let path = "/home/tester/notes/design-plan.md";
    let mut menu = MenuPanel::default_visible();
    open_and_activate_recent(&mut menu, path);
    let _ = menu.actions();

    let fail_reply = send_launch_result(
        &mut menu,
        LaunchReply {
            kind: "file",
            target: path,
            terminal: false,
            outcome: Err(("permission denied", false)),
        },
    );
    menu.frame(0.0);
    assert_eq!(fail_reply["applied"], true);
    assert_eq!(
        (
            menu.state().visible,
            menu.state().recent_expanded,
            menu.state().can_remove_missing_recent(),
        ),
        (true, true, false)
    );
    assert_hint_contains(&menu, "permission denied");
    assert_recovery_buttons(&menu, false);
}

#[test]
fn typing_new_query_while_launch_pending_discards_delayed_failure() {
    let mut menu = MenuPanel::default_visible();
    menu.panel.on_keyboard_enter();
    menu.type_text("> missing-tool");
    menu.press(Key::Enter);
    let _ = menu.actions();
    assert!(matches!(
        menu.state().launch_state,
        LaunchRecoveryState::Pending(_)
    ));

    menu.update(StartMenuState::on_show);
    assert!(matches!(
        menu.state().launch_state,
        LaunchRecoveryState::Pending(_)
    ));
    menu.type_text("fire");
    menu.update(|s| s.search_selected = 1);
    assert!(matches!(
        menu.state().launch_state,
        LaunchRecoveryState::Idle
    ));

    let stale = send_launch_result(
        &mut menu,
        LaunchReply {
            kind: "command",
            target: "missing-tool",
            terminal: false,
            outcome: Err(("delayed failure", false)),
        },
    );
    menu.frame(0.0);
    assert_eq!(stale["applied"], false);
    assert_eq!(
        (
            menu.state().query.text.as_str(),
            menu.state().search_selected,
            menu.state().status_hint.is_none(),
        ),
        ("fire", 1, true)
    );
}

#[test]
fn refresh_command_preserves_active_launch_recovery_state() {
    let mut menu = MenuPanel::default_visible();
    menu.panel.on_keyboard_enter();
    menu.type_text("> missing-tool");
    menu.press(Key::Enter);
    let _ = menu.actions();

    let fail_reply = send_launch_result(
        &mut menu,
        LaunchReply {
            kind: "command",
            target: "missing-tool",
            terminal: false,
            outcome: Err(("spawn failed", false)),
        },
    );
    menu.frame(0.0);
    assert_eq!(fail_reply["applied"], true);
    let expected_hint = menu.state().status_hint.clone().expect("failure hint");

    menu.panel
        .on_command("refresh", &[], &menu.dispatcher)
        .expect("refresh ok");
    menu.frame(0.0);
    assert!(matches!(
        menu.state().launch_state,
        LaunchRecoveryState::Failed { .. }
    ));
    assert_eq!(
        menu.state().status_hint.as_deref(),
        Some(expected_hint.as_str())
    );
}
