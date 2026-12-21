// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn control_ipc_drives_status_workspaces_layouts_windows_and_theme() {
    let harness = Harness::start(Size::new(1280, 720));
    let sock = harness.control_socket();

    check_initial_status(sock);
    switch_workspace(sock);
    exercise_layouts(sock);
    // Open a real Wayland client window and verify WindowList & WindowToggleFloat
    let stream = UnixStream::connect(harness.handle.socket_path()).expect("connect client");
    let conn = Connection::from_socket(stream).expect("conn");
    let mut queue = conn.new_event_queue::<UntrustedClient>();
    let qh = queue.handle();
    let _registry = conn.display().get_registry(&qh, ());
    let mut client = UntrustedClient::default();
    queue.roundtrip(&mut client).expect("registry roundtrip");

    let wl_surf = client
        .bindings
        .compositor
        .as_ref()
        .expect("wl_compositor")
        .create_surface(&qh, ());
    let xdg_surf = client
        .wm_base
        .as_ref()
        .expect("xdg_wm_base")
        .get_xdg_surface(&wl_surf, &qh, ());
    let toplevel = xdg_surf.get_toplevel(&qh, ());
    toplevel.set_app_id("org.kylver.test".to_owned());
    toplevel.set_title("Hello Kylver".to_owned());
    wl_surf.commit();
    pump_until(&mut queue, &mut client, Duration::from_secs(2), |c| {
        c.last_configure_size.is_some()
    });

    toggle_window_float(sock);
    exercise_theme(sock);
    check_missing_shell(sock);
    toplevel.destroy();
    xdg_surf.destroy();
    wl_surf.destroy();
    harness.handle.stop().expect("clean shutdown");
}

fn check_initial_status(sock: &Path) {
    // Ping
    let pong = send_request(sock, &ControlRequest::Ping).expect("ping");
    assert_eq!(pong, ControlResponse::ok("pong"));

    // Status
    let status_resp = send_request(sock, &ControlRequest::Status).expect("status");
    let ControlResponse::Ok {
        data: Some(status_val),
        ..
    } = status_resp
    else {
        panic!("expected Ok status payload, got {status_resp:?}");
    };
    let snap: CompositorSnapshot =
        serde_json::from_value(status_val).expect("parse CompositorSnapshot");
    assert_eq!(snap.outputs[0].active_workspace, 1);
    assert_eq!(snap.outputs[0].active_layout, "kylver.master");
    assert!(!snap.shell_connected);
    assert!(snap.windows.is_empty());
    check_output(&snap);
}

fn check_output(snap: &CompositorSnapshot) {
    assert_eq!(snap.outputs.len(), 1);
    assert_eq!((snap.outputs[0].width, snap.outputs[0].height), (1280, 720));
}

fn switch_workspace(sock: &Path) {
    // SwitchWorkspace
    let sw = send_request(
        sock,
        &ControlRequest::SwitchWorkspace {
            id: 3,
            output: None,
        },
    )
    .expect("switch ws");
    assert!(sw.is_ok());
    let status_after_ws = send_request(sock, &ControlRequest::Status).expect("status after ws");
    let ControlResponse::Ok {
        data: Some(val), ..
    } = status_after_ws
    else {
        panic!("expected status Ok");
    };
    let snap: CompositorSnapshot = serde_json::from_value(val).expect("snapshot");
    assert_eq!(snap.outputs[0].active_workspace, 3);
}

fn assert_layout(sock: &Path, label: &str, expected: &str) {
    let get_resp = send_request(sock, &ControlRequest::LayoutGet { output: None }).expect(label);
    let ControlResponse::Ok {
        data: Some(get_val),
        ..
    } = get_resp
    else {
        panic!("expected {label}");
    };
    assert_eq!(get_val["active_layout"], expected);
}

fn exercise_layouts(sock: &Path) {
    // LayoutList, LayoutGet, LayoutCycle, LayoutSet
    let list_resp = send_request(sock, &ControlRequest::LayoutList).expect("layout list");
    let ControlResponse::Ok {
        data: Some(list_val),
        ..
    } = list_resp
    else {
        panic!("expected layout list");
    };
    let layouts: Vec<String> =
        serde_json::from_value(list_val["layouts"].clone()).expect("layouts array");
    assert!(layouts.contains(&"kylver.master".to_owned()));
    assert!(layouts.contains(&"kylver.dwindle".to_owned()));

    let cycle_resp =
        send_request(sock, &ControlRequest::LayoutCycle { output: None }).expect("layout cycle");
    assert!(cycle_resp.is_ok());
    assert_layout(sock, "layout get", "kylver.dwindle");
    for (id, label, get_label, expected) in [
        ("scroll", "layout set", "layout get 2", "kylver.scroll"),
        (
            "kylver.dwindle",
            "layout set full id",
            "layout get 3",
            "kylver.dwindle",
        ),
        (
            "master",
            "layout set short master",
            "layout get 4",
            "kylver.master",
        ),
    ] {
        let response = send_request(
            sock,
            &ControlRequest::LayoutSet {
                id: id.to_owned(),
                output: None,
            },
        )
        .expect(label);
        assert!(response.is_ok());
        assert_layout(sock, get_label, expected);
    }
    let bogus_layout = send_request(
        sock,
        &ControlRequest::LayoutSet {
            id: "bogus".to_owned(),
            output: None,
        },
    )
    .expect("bogus layout response");
    assert!(!bogus_layout.is_ok());
    assert_layout(sock, "layout get 5", "kylver.master");
}

fn toggle_window_float(sock: &Path) {
    let win_list_resp = send_request(sock, &ControlRequest::WindowList).expect("window list");
    let ControlResponse::Ok {
        data: Some(win_val),
        ..
    } = win_list_resp
    else {
        panic!("expected window list");
    };
    let windows: Vec<WindowSummary> = serde_json::from_value(win_val).expect("parse windows");
    assert_eq!(windows.len(), 1);
    assert_eq!(windows[0].app_id, "org.kylver.test");
    assert_eq!(windows[0].title, "Hello Kylver");
    assert_focused_tiled(&windows[0]);
    let toggle_float =
        send_request(sock, &ControlRequest::WindowToggleFloat { id: None }).expect("toggle float");
    assert!(toggle_float.is_ok());
    let win_list_resp2 = send_request(sock, &ControlRequest::WindowList).expect("window list 2");
    let ControlResponse::Ok {
        data: Some(win_val2),
        ..
    } = win_list_resp2
    else {
        panic!("expected window list 2");
    };
    let windows2: Vec<WindowSummary> = serde_json::from_value(win_val2).expect("parse windows 2");
    assert!(windows2[0].floating);
}

fn assert_focused_tiled(window: &WindowSummary) {
    assert!(window.focused);
    assert!(!window.floating);
}

fn exercise_theme(sock: &Path) {
    // Theme Get / Set / Roundness
    let theme_get = send_request(
        sock,
        &ControlRequest::Theme {
            command: ThemeCommand::Get,
        },
    )
    .expect("theme get");
    let ControlResponse::Ok {
        data: Some(theme_val),
        ..
    } = theme_get
    else {
        panic!("expected theme get");
    };
    let _: SemanticTokens =
        serde_json::from_value(theme_val["tokens"].clone()).expect("valid SemanticTokens");

    let theme_set = send_request(
        sock,
        &ControlRequest::Theme {
            command: ThemeCommand::Set {
                name: "nord".to_owned(),
            },
        },
    )
    .expect("theme set nord");
    assert!(theme_set.is_ok());

    let theme_roundness = send_request(
        sock,
        &ControlRequest::Theme {
            command: ThemeCommand::Roundness { percent: 150 },
        },
    )
    .expect("theme roundness");
    assert!(theme_roundness.is_ok());

    let theme_get2 = send_request(
        sock,
        &ControlRequest::Theme {
            command: ThemeCommand::Get,
        },
    )
    .expect("theme get 2");
    let ControlResponse::Ok {
        data: Some(theme_val2),
        ..
    } = theme_get2
    else {
        panic!("expected theme get 2");
    };
    let tokens2: SemanticTokens =
        serde_json::from_value(theme_val2["tokens"].clone()).expect("parse updated tokens");
    assert_eq!(tokens2.name, "nord");
    assert!((tokens2.roundness - 1.5).abs() < 1e-4);
}

fn check_missing_shell(sock: &Path) {
    // Shell-relayed commands fail cleanly when kylver-shell is not connected; ShellList returns []
    let launcher_err = send_request(
        sock,
        &ControlRequest::Launcher {
            action: LauncherAction::Toggle,
            route: None,
            item_id: None,
        },
    )
    .expect("launcher disconnected");
    assert!(!launcher_err.is_ok());

    let shell_list = send_request(sock, &ControlRequest::ShellList).expect("shell list");
    let ControlResponse::Ok {
        data: Some(panels_val),
        ..
    } = shell_list
    else {
        panic!("expected empty shell list");
    };
    let panels: Vec<PanelSummary> = serde_json::from_value(panels_val).expect("parse panels");
    assert!(panels.is_empty());
}

#[test]
fn stalled_ipc_client_does_not_block_concurrent_ping() {
    let harness = Harness::start(Size::new(1280, 720));
    let sock = harness.control_socket();

    // Open a raw IPC socket, write a partial frame without '\n', and hold it open.
    let mut stalled = UnixStream::connect(sock).expect("connect stalled IPC client");
    stalled
        .write_all(br#"{"cmd":"#)
        .expect("write partial JSON line");
    stalled.flush().expect("flush partial JSON line");

    // A concurrent Ping must complete promptly without waiting on the stalled client's deadline.
    let started = Instant::now();
    let pong = send_request(sock, &ControlRequest::Ping).expect("concurrent ping must succeed");
    assert_eq!(pong, ControlResponse::ok("pong"));
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "stalled IPC client blocked concurrent Ping for {:?}",
        started.elapsed()
    );

    drop(stalled);
    harness.handle.stop().expect("clean shutdown");
}
