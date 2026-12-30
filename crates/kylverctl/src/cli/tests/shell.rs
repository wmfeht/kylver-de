// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn launcher_actions_without_route() {
    for (verb, action) in [
        ("toggle", LauncherAction::Toggle),
        ("show", LauncherAction::Show),
        ("close", LauncherAction::Close),
        ("refresh", LauncherAction::Refresh),
    ] {
        assert_request(
            &["launcher", verb],
            ControlRequest::Launcher {
                action,
                route: None,
                item_id: None,
            },
        );
    }
}

#[test]
fn launcher_actions_with_route() {
    for (verb, route, action) in [
        ("toggle", "apps", LauncherAction::Toggle),
        ("show", "windows", LauncherAction::Show),
    ] {
        assert_request(
            &["launcher", verb, route],
            ControlRequest::Launcher {
                action,
                route: Some(route.to_owned()),
                item_id: None,
            },
        );
    }
}

#[test]
fn launcher_pin_and_unpin() {
    for (verb, action) in [
        ("pin", LauncherAction::Pin),
        ("unpin", LauncherAction::Unpin),
    ] {
        assert_request(
            &["launcher", verb, "org.mozilla.firefox"],
            ControlRequest::Launcher {
                action,
                route: None,
                item_id: Some("org.mozilla.firefox".to_owned()),
            },
        );
    }
}

#[test]
fn bar_visibility() {
    for (verb, action) in [
        ("show", BarAction::Show),
        ("hide", BarAction::Hide),
        ("toggle", BarAction::Toggle),
    ] {
        assert_request(&["bar", verb], ControlRequest::Bar { action });
    }
}

#[test]
fn shell_list_show_and_hide() {
    assert_request(&["shell", "list"], ControlRequest::ShellList);
    assert_request(
        &["shell", "show", "bar:DP-1"],
        ControlRequest::ShellShow {
            id: "bar:DP-1".to_owned(),
        },
    );
    assert_request(
        &["shell", "hide", "bar:DP-1"],
        ControlRequest::ShellHide {
            id: "bar:DP-1".to_owned(),
        },
    );
}

#[test]
fn shell_toggle() {
    assert_request(
        &["shell", "toggle", "launcher"],
        ControlRequest::ShellToggle {
            id: "launcher".to_owned(),
        },
    );
}

#[test]
fn shell_dispatch_without_arguments() {
    assert_request(
        &["shell", "dispatch", "launcher", "toggle"],
        ControlRequest::ShellDispatch {
            target: "launcher".to_owned(),
            action: "toggle".to_owned(),
            args: Vec::new(),
        },
    );
}

#[test]
fn shell_dispatch_with_arguments_and_trailing_json() {
    let dispatch_with_args = parse(&[
        "shell", "dispatch", "launcher", "open", "apps", "recent", "--json",
    ])
    .expect("shell dispatch with args and trailing --json");
    assert!(dispatch_with_args.json);
    assert_eq!(
        dispatch_with_args.to_request().expect("ipc request"),
        ControlRequest::ShellDispatch {
            target: "launcher".to_owned(),
            action: "open".to_owned(),
            args: vec!["apps".to_owned(), "recent".to_owned()],
        }
    );
}

#[test]
fn shell_reload_and_restart() {
    assert_request(&["shell", "reload"], ControlRequest::ShellReload);
    assert_request(
        &["shell", "restart"],
        ControlRequest::ShellRestart { wait: true },
    );
    assert_request(
        &["shell", "restart", "--no-wait"],
        ControlRequest::ShellRestart { wait: false },
    );
}

#[test]
fn layers_and_local_shell_commands() {
    assert_request(&["layers"], ControlRequest::Layers);
    let layers_json = parse(&["layers", "--json"]).expect("layers --json");
    assert!(layers_json.json);
    assert_eq!(layers_json.to_request(), Some(ControlRequest::Layers));

    for (verb, expected) in [
        ("status", ShellSubcommand::Status),
        ("enable", ShellSubcommand::Enable),
        ("disable", ShellSubcommand::Disable),
    ] {
        let cli = parse(&["shell", verb, "--json"]).expect("parse local shell subcommand");
        assert!(cli.json);
        assert_eq!(cli.command, Command::Shell { command: expected });
        assert_eq!(cli.to_request(), None);
    }
}

#[test]
fn settings_with_optional_page() {
    assert_request(&["settings"], ControlRequest::Settings { page: None });
    assert_request(
        &["settings", "notifications"],
        ControlRequest::Settings {
            page: Some("notifications".to_owned()),
        },
    );
}

#[test]
fn workflow_reload() {
    assert_request(&["workflow", "reload"], ControlRequest::WorkflowReload);
}

#[test]
fn rejects_invalid_launcher_and_bar_commands() {
    assert_rejected(&[
        &["launcher"],
        &["launcher", "pin"],
        &["launcher", "pin", ""],
        &["launcher", "unpin"],
        &["launcher", "show", "   "],
        &["bar"],
        &["bar", "bogus"],
    ]);
}

#[test]
fn rejects_missing_shell_arguments() {
    assert_rejected(&[
        &["shell"],
        &["shell", "show"],
        &["shell", "show", ""],
        &["shell", "hide"],
        &["shell", "toggle"],
        &["shell", "dispatch"],
        &["shell", "dispatch", "launcher"],
        &["shell", "dispatch", "", "toggle"],
        &["shell", "dispatch", "launcher", "  "],
    ]);
}

#[test]
fn rejects_invalid_settings_and_workflow_commands() {
    assert_rejected(&[&["settings", "   "], &["workflow"], &["workflow", "bogus"]]);
}
