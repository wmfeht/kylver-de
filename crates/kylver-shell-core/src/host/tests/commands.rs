// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn detached_app_command_strips_private_wayland_socket_and_exports_xwayland_display() {
    let cmd = build_detached_app_command(
        AppCommand {
            program: "steam",
            args: &[],
            terminal: false,
            configured_terminal: None,
        },
        &Displays {
            wayland_display: Some("wayland-1".into()),
            xwayland_display: Some(":0".into()),
        },
    )
    .expect("build detached command with xwayland");
    let envs: Vec<_> = cmd.get_envs().collect();
    assert!(
        envs.iter()
            .any(|(k, v)| *k == std::ffi::OsStr::new("WAYLAND_SOCKET") && v.is_none()),
        "spawned apps from kylver-shell must strip WAYLAND_SOCKET"
    );
    assert!(
        envs.iter()
            .any(|(k, v)| *k == std::ffi::OsStr::new("MALLOC_ARENA_MAX") && v.is_none()),
        "spawned apps from kylver-shell must strip MALLOC_ARENA_MAX"
    );
    assert!(
        envs.iter()
            .any(|(k, v)| *k == std::ffi::OsStr::new("MALLOC_MMAP_THRESHOLD_") && v.is_none()),
        "spawned apps from kylver-shell must strip MALLOC_MMAP_THRESHOLD_"
    );
    assert!(
        envs.iter()
            .any(|(k, v)| *k == std::ffi::OsStr::new("__GL_4718a5") && v.is_none()),
        "spawned apps from kylver-shell must strip __GL_4718a5"
    );
    assert!(
        envs.iter()
            .any(|(k, v)| *k == std::ffi::OsStr::new("DISPLAY")
                && *v == Some(std::ffi::OsStr::new(":0"))),
        "spawned apps must receive Kylver's XWayland DISPLAY"
    );
    assert!(
        envs.iter()
            .any(|(k, v)| *k == std::ffi::OsStr::new("WAYLAND_DISPLAY")
                && *v == Some(std::ffi::OsStr::new("wayland-1"))),
        "spawned apps must receive Kylver's WAYLAND_DISPLAY"
    );

    let cmd_no_x = build_detached_app_command(
        AppCommand {
            program: "kylver-settings",
            args: &["appearance".to_owned()],
            terminal: false,
            configured_terminal: None,
        },
        &Displays {
            wayland_display: Some("wayland-1".into()),
            xwayland_display: None,
        },
    )
    .expect("build detached command without xwayland");
    assert!(
        cmd_no_x
            .get_envs()
            .any(|(k, v)| k == std::ffi::OsStr::new("DISPLAY") && v.is_none()),
        "when XWayland is unavailable, DISPLAY must be cleared instead of leaking a host DISPLAY"
    );
}

#[test]
fn terminal_app_commands_honor_configured_terminal() {
    let displays = Displays {
        wayland_display: Some("wayland-1".into()),
        xwayland_display: None,
    };
    let direct = build_detached_app_command(
        AppCommand {
            program: "btop",
            args: &["--utf-force".to_owned()],
            terminal: true,
            configured_terminal: Some("ghostty --gtk-single-instance=false"),
        },
        &displays,
    )
    .expect("build direct terminal command");
    assert_eq!(direct.get_program(), "ghostty");
    let direct_args: Vec<_> = direct.get_args().collect();
    assert_eq!(
        direct_args,
        vec!["--gtk-single-instance=false", "-e", "btop", "--utf-force"]
    );

    let scoped = build_scoped_desktop_app_command(
        "btop",
        AppCommand {
            program: "btop",
            args: &[],
            terminal: true,
            configured_terminal: Some("kitty"),
        },
        &displays,
        true,
    )
    .expect("build scoped terminal command");
    assert_eq!(scoped.get_program(), "systemd-run");
    let scoped_args: Vec<String> = scoped
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert!(scoped_args.ends_with(&[
        "--".to_owned(),
        "kitty".to_owned(),
        "--".to_owned(),
        "btop".to_owned(),
    ]));
}

#[test]
fn host_runtime_quit_session_forwards_to_transport_without_premature_exit_and_falls_back_on_v1() {
    // 1. Compositor supports v2 `quit_session`: must forward request without prematurely
    // setting `should_quit`, preventing supervisor respawn races before compositor shutdown.
    let (mut host_v2, records_v2) = new_test_host(DisplayCutouts::empty());
    host_v2.wayland.quit_session_supported = true;
    host_v2.handle_action(ShellAction::QuitSession);

    assert_eq!(
        records_v2.lock().expect("records lock").quit_session_calls,
        1
    );
    assert!(host_v2.session_quit_requested);
    assert!(
        !host_v2.should_quit,
        "v2 quit_session must wait for compositor disconnect instead of exiting prematurely"
    );

    // 2. Older v1 / unbound compositor: `quit_session()` returns false -> fall back to local exit.
    let (mut host_v1, records_v1) = new_test_host(DisplayCutouts::empty());
    host_v1.wayland.quit_session_supported = false;
    host_v1.handle_action(ShellAction::QuitSession);

    assert_eq!(
        records_v1.lock().expect("records lock").quit_session_calls,
        1
    );
    assert!(!host_v1.session_quit_requested);
    assert!(
        host_v1.should_quit,
        "v1 fallback must set should_quit when quit_session cannot be sent"
    );

    // 3. `ShellAction::Quit` retains local shell exit behavior without invoking `quit_session`.
    let (mut host_local, records_local) = new_test_host(DisplayCutouts::empty());
    host_local.handle_action(ShellAction::Quit);
    assert_eq!(
        records_local
            .lock()
            .expect("records lock")
            .quit_session_calls,
        0
    );
    assert!(!host_local.session_quit_requested);
    assert!(host_local.should_quit);
}

#[test]
fn host_runtime_set_night_light_forwards_to_transport() {
    let (mut host, records) = new_test_host(DisplayCutouts::empty());
    host.handle_action(ShellAction::SetNightLight {
        enabled: true,
        temperature_k: 3400,
        mode: "manual".to_owned(),
    });
    assert_eq!(
        records.lock().expect("records lock").night_light_calls,
        vec![(true, 3400, "manual".to_owned())]
    );
}
