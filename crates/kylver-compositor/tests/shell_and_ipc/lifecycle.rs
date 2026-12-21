// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn kylver_shell_v1_security_lifecycle_input_relay_and_disconnect_cleanup() {
    let harness = Harness::start(Size::new(1280, 720));
    let sock = harness.control_socket().to_path_buf();

    // 1. Only the trusted shell may see the shell manager.
    let mut app = App::untrusted(&harness, "untrusted registry roundtrip");
    assert!(
        !app.state.bindings.names.contains("kylver_shell_manager_v1"),
        "untrusted Wayland client must never see kylver_shell_manager_v1; got {:?}",
        app.state.bindings.names
    );

    // Bind keyboard + open a managed xdg_toplevel window on the untrusted client so we can test
    // exclusive zone resizing and exclusive keyboard focus handoff/restoration!
    app.bind_keyboard();
    let window = app.open_window();
    app.wait(|u| u.last_configure_size == Some((1256, 696)) && u.keyboard_focused);

    // 2. Trusted shell connects via pre-authenticated UnixStream pair.
    let mut shell = Shell::trusted(&harness, "trusted registry roundtrip");
    let manager = bind_shell(&mut shell);
    let Bar {
        bar_panel,
        bar_surface,
        _ring,
    } = mount_bar(&mut shell, &manager);
    // Managed window height must shrink by 32px top inset (696 -> 664).
    app.wait(|u| u.last_configure_size == Some((1256, 664)));

    click_bar(&harness, &mut shell, &bar_surface);
    switch_workspace(&sock, &mut shell, &manager);
    relay_commands(&harness, &sock, &mut shell, &manager);
    let (launcher_panel, launcher_surface) = focus_launcher(&mut shell, &manager);
    // 8. Disconnect trusted shell -> compositor prunes all panels, resets top inset to 0, and
    //    restores keyboard focus to the managed window!
    drop(launcher_panel);
    drop(launcher_surface);
    drop(bar_panel);
    drop(bar_surface);
    drop(manager);
    drop(shell.queue);
    drop(shell.conn);

    app.wait(|u| u.last_configure_size == Some((1256, 696)) && u.keyboard_focused);

    let after_disconnect = send_request(&sock, &ControlRequest::Status).expect("status after drop");
    let ControlResponse::Ok {
        data: Some(after_val),
        ..
    } = after_disconnect
    else {
        panic!("expected status Ok");
    };
    let after_snap: CompositorSnapshot = serde_json::from_value(after_val).expect("parse snap");
    assert!(!after_snap.shell_connected);
    assert!(after_snap.panels.is_empty());

    window.destroy();
    harness.handle.stop().expect("clean shutdown");
}

fn bind_shell(shell: &mut Shell) -> KylverShellManagerV1 {
    // Second roundtrip flushes initial bind events (`state_snapshot` & `theme_changed`).
    shell.roundtrip().expect("trusted initial events roundtrip");

    assert!(
        shell
            .state
            .bindings
            .names
            .contains("kylver_shell_manager_v1"),
        "trusted shell must see kylver_shell_manager_v1"
    );
    let manager = shell
        .state
        .manager
        .as_ref()
        .expect("kylver_shell_manager_v1 bound")
        .clone();
    assert!(
        !shell.state.snapshots.is_empty(),
        "trusted shell must receive initial state_snapshot on bind"
    );
    assert!(shell.state.snapshots[0].shell_connected);
    assert_eq!(shell.state.snapshots[0].outputs[0].active_workspace, 1);
    check_initial_theme(&shell.state);
    shell.bind_pointer();
    shell.bind_keyboard();
    manager
}

fn check_initial_theme(shell: &TrustedShellClient) {
    assert!(
        !shell.theme_payloads.is_empty(),
        "trusted shell must receive initial theme_changed TOML on bind"
    );
    let _: SemanticTokens =
        toml::from_str(&shell.theme_payloads[0]).expect("valid initial theme TOML");
}

struct Bar {
    bar_panel: KylverShellPanelV1,
    bar_surface: wl_surface::WlSurface,
    _ring: ShmRingWriter,
}

fn mount_bar(shell: &mut Shell, manager: &KylverShellManagerV1) -> Bar {
    // 3. Create a Bar panel, attach memfd ring, commit frame, verify configure + frame_done +
    //    exclusive zone top inset + native pointer input!
    let bar_surface = shell
        .state
        .bindings
        .compositor
        .as_ref()
        .expect("compositor")
        .create_surface(&shell.qh, ());
    let bar_panel = manager.create_panel(
        &bar_surface,
        None,
        PanelRole::Bar,
        PanelLayer::Bar,
        "bar:kylver-0".to_owned(),
        &shell.qh,
        1,
    );
    let ring = ShmRingWriter::create(
        "test-bar-ring",
        RingLayout::new(64, 256, 256).expect("layout"),
    )
    .expect("create shm ring");
    bar_panel.attach_ring(ring.as_fd(), ring.byte_size_u32());
    bar_panel.set_geometry(0, 0, 1280, 32);
    bar_panel.set_exclusive_zone(Edge::Top, 32);
    bar_panel.set_visible(1);
    bar_panel.commit_frame(0, 1, 0, 0, 0, 256, 64, 0, 255, 0);

    shell.wait(|s| !s.panel_configures.is_empty() && s.frame_dones.contains(&(1, 0, 1)));
    assert_eq!(
        shell.state.panel_configures[0],
        (1, 1280, 720, 120, "kylver-0".to_owned())
    );
    Bar {
        bar_panel,
        bar_surface,
        _ring: ring,
    }
}

fn click_bar(harness: &Harness, shell: &mut Shell, bar_surface: &wl_surface::WlSurface) {
    // Pointer inside bar rect delivers native wl_pointer enter + button to bar_surface.
    harness
        .handle
        .send_pointer_motion(100.0, 16.0)
        .expect("pointer motion onto bar");
    harness
        .handle
        .send_pointer_button(0x110, true)
        .expect("pointer press on bar");
    harness
        .handle
        .send_pointer_button(0x110, false)
        .expect("pointer release on bar");
    shell.wait(|s| {
        s.pointer_entered_surface_ids.contains(&bar_surface.id()) && s.pointer_button_count >= 1
    });
}

fn switch_workspace(sock: &Path, shell: &mut Shell, manager: &KylverShellManagerV1) {
    // 4. Shell calls switch_workspace(3) -> updates compositor state & pushes updated snapshot.
    manager.switch_workspace(3);
    shell.wait(|s| {
        s.snapshots
            .last()
            .is_some_and(|snap| snap.outputs[0].active_workspace == 3)
    });
    let status = send_request(sock, &ControlRequest::Status).expect("status ws 3");
    let ControlResponse::Ok {
        data: Some(val), ..
    } = status
    else {
        panic!("expected status Ok");
    };
    let parsed_snap: CompositorSnapshot = serde_json::from_value(val).expect("parse snapshot");
    assert_eq!(parsed_snap.outputs[0].active_workspace, 3);
    assert!(parsed_snap.shell_connected);
    assert_eq!(parsed_snap.panels.len(), 1);
    assert_eq!(parsed_snap.panels[0].panel_id, "bar:kylver-0");
}

fn relay_commands(
    harness: &Harness,
    sock: &Path,
    shell: &mut Shell,
    manager: &KylverShellManagerV1,
) {
    // 5. Mod+Space routes launcher_command("toggle", "") to trusted shell; IPC launcher & bar
    //    commands forward cleanly too.
    harness
        .handle
        .send_key_chord(KeyChord::parse("Mod+Space").expect("Mod+Space"))
        .expect("send Mod+Space");
    let ipc_bar = send_request(
        sock,
        &ControlRequest::Bar {
            action: BarAction::Toggle,
        },
    )
    .expect("ipc bar toggle");
    assert!(ipc_bar.is_ok());
    shell.wait(|s| {
        s.launcher_commands
            .contains(&("toggle".to_owned(), String::new()))
            && s.bar_commands.contains(&"toggle".to_owned())
    });

    // 6. Relayed ShellToggle waits for `manager.shell_reply(seq, 1, ...)`.
    let sock_clone = sock.to_path_buf();
    let ipc_thread = thread::spawn(move || {
        send_request(
            &sock_clone,
            &ControlRequest::ShellToggle {
                id: "bar:kylver-0".to_owned(),
            },
        )
    });
    shell.wait(|s| !s.shell_commands.is_empty());
    let (seq, target, action, _args) = shell.state.shell_commands[0].clone();
    assert_eq!(target, "bar:kylver-0");
    assert_eq!(action, "toggle");
    manager.shell_reply(seq, 1, r#"{"toggled":true}"#.to_owned());
    shell.roundtrip().expect("flush reply");

    let relayed_resp = ipc_thread
        .join()
        .expect("ipc thread")
        .expect("relayed shell toggle response");
    assert_eq!(
        relayed_resp,
        ControlResponse::ok_data("ok", serde_json::json!({ "toggled": true }))
    );
}

fn focus_launcher(
    shell: &mut Shell,
    manager: &KylverShellManagerV1,
) -> (KylverShellPanelV1, wl_surface::WlSurface) {
    // 7. Exclusive keyboard interactivity focuses the launcher surface on wl_keyboard.
    manager.switch_workspace(1);
    let launcher_surface = shell
        .state
        .bindings
        .compositor
        .as_ref()
        .expect("compositor")
        .create_surface(&shell.qh, ());
    let launcher_panel = manager.create_panel(
        &launcher_surface,
        None,
        PanelRole::Launcher,
        PanelLayer::Overlay,
        "launcher".to_owned(),
        &shell.qh,
        2,
    );
    launcher_panel.set_geometry(320, 100, 640, 520);
    launcher_panel.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
    launcher_panel.set_visible(1);
    shell.wait(|s| {
        s.keyboard_entered_surface_ids
            .contains(&launcher_surface.id())
    });
    (launcher_panel, launcher_surface)
}

#[test]
fn disconnecting_shell_fails_inflight_relayed_ipc_immediately() {
    let harness = Harness::start(Size::new(1280, 720));
    let sock = harness.control_socket().to_path_buf();

    let trusted_stream = harness
        .handle
        .connect_trusted_shell()
        .expect("connect trusted shell");
    let trusted_conn = Connection::from_socket(trusted_stream).expect("trusted conn");
    let mut trusted_queue = trusted_conn.new_event_queue::<TrustedShellClient>();
    let t_qh = trusted_queue.handle();
    let _t_reg = trusted_conn.display().get_registry(&t_qh, ());
    let mut shell = TrustedShellClient::default();
    trusted_queue
        .roundtrip(&mut shell)
        .expect("trusted registry roundtrip");
    // Second roundtrip flushes `registry.bind(kylver_shell_manager_v1)` to the compositor.
    trusted_queue
        .roundtrip(&mut shell)
        .expect("trusted bind roundtrip");
    assert!(shell.manager.is_some());
    assert!(!shell.snapshots.is_empty());

    // Start an in-flight relayed ShellToggle IPC request on a background thread.
    let sock_clone = sock.clone();
    let ipc_thread = thread::spawn(move || {
        send_request(
            &sock_clone,
            &ControlRequest::ShellToggle {
                id: "bar:kylver-0".to_owned(),
            },
        )
    });

    // Wait until the trusted shell receives the relayed shell_command.
    pump_until(
        &mut trusted_queue,
        &mut shell,
        Duration::from_secs(2),
        |s| !s.shell_commands.is_empty(),
    );

    // Drop the trusted shell connection abruptly without replying.
    let dropped_at = Instant::now();
    drop(shell);
    drop(trusted_queue);
    drop(trusted_conn);

    // Waiting IPC client must receive a clean disconnect error promptly (well under the 1.5s timeout).
    let resp = ipc_thread
        .join()
        .expect("ipc thread finished")
        .expect("IPC client receives JSON error response");
    assert!(
        matches!(resp, ControlResponse::Err { ref message } if message.contains("disconnected")),
        "expected disconnect error response, got {resp:?}"
    );
    assert!(
        dropped_at.elapsed() < Duration::from_millis(800),
        "disconnect error took too long ({:?}); expected immediate failure rather than timeout",
        dropped_at.elapsed()
    );

    harness.handle.stop().expect("clean shutdown");
}
