// SPDX-License-Identifier: MIT

use super::*;

use std::io::{BufRead, BufReader};

use kylver_core::Size;
use smithay::reexports::wayland_server::Display;

use crate::state::{
    SETTINGS_APP_ID, resolve_settings_binary_with, resolve_settings_binary_with_home,
    settings_socket_path_with,
};

#[test]
fn settings_ipc_spawns_when_closed_and_focuses_with_socket_ping_when_open() {
    // Pure path/binary resolver checks.
    let tmp = tempfile::tempdir().expect("tempdir");
    let fake_exe = tmp.path().join("kylver");
    let sibling_settings = tmp.path().join("kylver-settings");
    fs::write(&sibling_settings, b"").expect("create sibling marker");
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&sibling_settings, fs::Permissions::from_mode(0o755))
            .expect("chmod +x sibling marker");
    }
    assert_eq!(
        resolve_settings_binary_with(Some("/opt/custom/kylver-settings"), Some(&fake_exe)),
        "/opt/custom/kylver-settings"
    );
    assert_eq!(
        resolve_settings_binary_with(Some("   "), Some(&fake_exe)),
        sibling_settings.to_string_lossy()
    );
    assert_eq!(
        resolve_settings_binary_with(None, Some(Path::new("/nonexistent/bin/kylver"))),
        "kylver-settings"
    );
    let home = tmp.path().join("home");
    let local_settings = home.join(".local/bin/kylver-settings");
    fs::create_dir_all(local_settings.parent().expect("parent")).expect("mkdir");
    fs::write(&local_settings, "#!/bin/sh\n").expect("write stub");
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&local_settings, fs::Permissions::from_mode(0o644)).expect("chmod");
        assert_eq!(
            resolve_settings_binary_with_home(
                None,
                Some(Path::new("/nonexistent/bin/kylver")),
                Some(&home),
            ),
            "kylver-settings"
        );
        fs::set_permissions(&local_settings, fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    assert_eq!(
        resolve_settings_binary_with_home(None, Some(Path::new("/usr/bin/kylver")), Some(&home)),
        local_settings.to_string_lossy()
    );
    assert_eq!(
        resolve_settings_binary_with_home(
            None,
            Some(Path::new("/usr/local/bin/kylver")),
            Some(&home),
        ),
        local_settings.to_string_lossy()
    );
    assert_eq!(
        resolve_settings_binary_with_home(None, Some(&fake_exe), Some(&home)),
        sibling_settings.to_string_lossy()
    );
    assert_eq!(
        settings_socket_path_with(Some(tmp.path())),
        tmp.path().join("kylver-settings.sock")
    );
    assert_eq!(
        settings_socket_path_with(None),
        kylver_protocol::ipc::private_fallback_runtime_dir().join("kylver-settings.sock")
    );

    let display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-ipc-settings-test".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    spawn_settings(&mut state);
    focus_settings(&mut state, tmp.path());
}

fn spawn_settings(state: &mut KylverState) {
    // 1. When no settings window is open, ControlRequest::Settings spawns the resolved binary.
    state.settings_bin_override = Some("/bin/true".to_owned());
    let DispatchOutcome::Immediate(ControlResponse::Ok { message, data }) = handle_request(
        state,
        ControlRequest::Settings {
            page: Some("bar".to_owned()),
        },
    ) else {
        panic!("expected immediate Ok response for Settings spawn");
    };
    assert_eq!(message.as_deref(), Some("Launched Kylver Settings"));
    let spawn_data = data.expect("settings spawn payload");
    assert_eq!(spawn_data["focused"], json!(false));
    assert_eq!(spawn_data["program"], json!("/bin/true"));
    assert_eq!(spawn_data["args"], json!(["bar"]));
    assert_eq!(
        state.spawned_commands,
        vec![("/bin/true".to_owned(), vec!["bar".to_owned()])]
    );
}

fn focus_settings(state: &mut KylverState, tmp: &Path) {
    // 2. When org.kylver.Settings is open on workspace 2, ControlRequest::Settings switches
    //    workspace, focuses it, and sends `{"op":"focus","page":"notifications"}\n` over the
    //    single-instance Unix socket without blocking.
    state.dispatch(Action::SwitchWorkspace(2));
    let settings_win = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: settings_win });
    state.dispatch(Action::WindowMetadataChanged {
        id: settings_win,
        app_id: SETTINGS_APP_ID.to_owned(),
        title: "Kylver Settings".to_owned(),
    });
    state.dispatch(Action::SwitchWorkspace(1));
    assert_eq!(state.core.active_workspace(), 1);

    let sock_path = tmp.join("kylver-settings.sock");
    let listener = UnixListener::bind(&sock_path).expect("bind mock settings socket");
    let receiver = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept focus ping");
        let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
        let mut line = String::new();
        reader.read_line(&mut line).expect("read focus line");
        let _ = stream.write_all(b"{\"ok\":true}\n");
        line
    });

    state.settings_socket_override = Some(sock_path);
    let DispatchOutcome::Immediate(ControlResponse::Ok { message, data }) = handle_request(
        state,
        ControlRequest::Settings {
            page: Some("notifications".to_owned()),
        },
    ) else {
        panic!("expected immediate Ok response for Settings focus");
    };
    assert_eq!(message.as_deref(), Some("Focused Kylver Settings"));
    let focus_data = data.expect("settings focus payload");
    assert_eq!(focus_data["focused"], json!(true));
    assert_eq!(focus_data["window_id"], json!(settings_win.0));
    assert_eq!(focus_data["page"], json!("notifications"));
    assert_eq!(state.core.active_workspace(), 2);
    assert_eq!(state.core.focused_window(), Some(settings_win));

    let received = receiver.join().expect("receiver thread");
    let decoded: serde_json::Value =
        serde_json::from_str(received.trim()).expect("valid focus JSON");
    assert_eq!(decoded, json!({ "op": "focus", "page": "notifications" }));
}

fn assert_restart_rejected(
    state: &mut KylverState,
    mode: ShellOwnershipMode,
    status: crate::shell_supervisor::SupervisorStatus,
    expected: &str,
) {
    state.sync_shell_supervisor_telemetry(mode, status, 0);
    let DispatchOutcome::Immediate(ControlResponse::Err { message }) =
        handle_request(state, ControlRequest::ShellRestart { wait: true })
    else {
        panic!("expected Err response for ShellRestart in {mode:?}");
    };
    assert_eq!(message, expected);
    assert!(!state.pending_shell_restart);
}

#[test]
fn shell_restart_request_dispatches_across_all_ownership_modes() {
    use kylver_core::Size;
    use smithay::reexports::wayland_server::Display;

    use crate::shell_supervisor::SupervisorStatus;

    let display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-ipc-shell-restart-test".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    assert_restart_rejected(
        &mut state,
        ShellOwnershipMode::Disabled,
        SupervisorStatus::Disabled,
        "kylver-shell is disabled (--no-shell)",
    );
    assert_restart_rejected(
        &mut state,
        ShellOwnershipMode::ExternalSystemd,
        SupervisorStatus::External,
        "shell is managed externally by systemd; run `systemctl --user restart kylver-shell.service`",
    );

    state.sync_shell_supervisor_telemetry(
        ShellOwnershipMode::CompositorOwned,
        SupervisorStatus::Idle,
        0,
    );
    let DispatchOutcome::Immediate(ControlResponse::Ok { message, data }) =
        handle_request(&mut state, ControlRequest::ShellRestart { wait: false })
    else {
        panic!("expected Ok response for ShellRestart no-wait in CompositorOwned mode");
    };
    assert_eq!(message.as_deref(), Some("kylver-shell restart requested"));
    assert_eq!(data, Some(json!({ "status": "queued" })));
    assert!(state.take_pending_shell_restart());

    let DispatchOutcome::ShellRestart { timeout } =
        handle_request(&mut state, ControlRequest::ShellRestart { wait: true })
    else {
        panic!("expected deferred ShellRestart outcome in CompositorOwned mode");
    };
    assert_eq!(timeout, SHELL_RESTART_TIMEOUT);
    assert!(state.take_pending_shell_restart());
}

fn send_ipc_line(sock_path: &Path, request: &ControlRequest) -> UnixStream {
    let mut stream = UnixStream::connect(sock_path).expect("connect control socket");
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("set read timeout");
    let mut line = serde_json::to_string(request).expect("serialize request");
    line.push('\n');
    stream.write_all(line.as_bytes()).expect("write request");
    stream.flush().expect("flush request");
    stream
}

fn read_ipc_response(stream: UnixStream) -> ControlResponse {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).expect("read response line");
    serde_json::from_str(line.trim()).expect("decode ControlResponse")
}

#[test]
fn shell_restart_deferred_ipc_reports_failure_and_timeout() {
    let dir = tempfile::TempDir::new().expect("create tempdir");
    let sock_path = dir.path().join("kylver-restart-ipc.sock");
    let mut server = IpcServer::bind(sock_path.clone()).expect("bind IpcServer");
    let display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-ipc-shell-restart-deferred".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");
    state.sync_shell_supervisor_telemetry(
        ShellOwnershipMode::CompositorOwned,
        crate::shell_supervisor::SupervisorStatus::Idle,
        0,
    );

    let client = send_ipc_line(&sock_path, &ControlRequest::ShellRestart { wait: true });
    let _ = server.poll(&mut state);
    assert!(server.has_pending_restarts());
    assert!(state.take_pending_shell_restart());

    state.record_shell_restart_failed("failed to restart kylver-shell: missing binary".to_owned());
    let _ = server.poll(&mut state);
    assert!(!server.has_pending_restarts());
    assert_eq!(
        read_ipc_response(client),
        ControlResponse::err("failed to restart kylver-shell: missing binary")
    );
    assert_eq!(
        state.shell_restart_phase,
        crate::state::ShellRestartPhase::Idle
    );

    let client_wait = send_ipc_line(&sock_path, &ControlRequest::ShellRestart { wait: true });
    let _ = server.poll(&mut state);
    assert!(server.has_pending_restarts());
    assert!(state.take_pending_shell_restart());
    let seq_before = state.shell.manager_connect_seq();
    state.record_shell_restart_spawned(seq_before);
    let _ = server.poll(&mut state);
    assert!(server.has_pending_restarts());

    state.record_shell_restart_failed(
        "replacement kylver-shell exited before connecting".to_owned(),
    );
    let _ = server.poll(&mut state);
    assert!(!server.has_pending_restarts());
    assert_eq!(
        read_ipc_response(client_wait),
        ControlResponse::err("replacement kylver-shell exited before connecting")
    );

    let client_timeout = send_ipc_line(&sock_path, &ControlRequest::ShellRestart { wait: true });
    let _ = server.poll(&mut state);
    assert!(state.take_pending_shell_restart());
    state.record_shell_restart_spawned(state.shell.manager_connect_seq());
    let expired = server.complete_restarts_at(
        &mut state,
        std::time::Instant::now() + SHELL_RESTART_TIMEOUT,
    );
    assert!(expired);
    assert!(!server.has_pending_restarts());
    assert_eq!(
        read_ipc_response(client_timeout),
        ControlResponse::err(
            "kylver-shell restart requested, but timed out waiting for replacement to connect"
        )
    );
}

#[test]
fn dpms_ipc_updates_core_power_state_for_target_output() {
    use kylver_core::{DesiredOutputPower, OutputCoreState, OutputId, Rect, Size};
    use smithay::reexports::wayland_server::Display;

    let display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-ipc-dpms-output-test".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");
    let dp1 = OutputId(2);
    state.dispatch(kylver_core::Action::OutputAdded(OutputCoreState {
        id: dp1,
        name: "DP-1".to_owned(),
        logical_rect: Rect::new(1280.0, 0.0, 1280.0, 720.0),
        scale_120: 120,
        transform: 0,
        insets: kylver_core::OutputInsets::default(),
        active_workspace: 1,
        prev_workspace: 1,
        mirror_of: None,
        enabled: true,
    }));

    let DispatchOutcome::Immediate(ControlResponse::Ok { .. }) = handle_request(
        &mut state,
        ControlRequest::Dpms {
            action: DpmsAction::Off,
            output: Some("DP-1".to_owned()),
        },
    ) else {
        panic!("expected Ok response for DpmsAction::Off");
    };
    assert_eq!(
        state.core.desired_output_power(dp1),
        Some(DesiredOutputPower::DpmsOff)
    );
    assert!(state.core.is_dpms_on());

    let DispatchOutcome::Immediate(ControlResponse::Ok { .. }) = handle_request(
        &mut state,
        ControlRequest::Dpms {
            action: DpmsAction::On,
            output: Some("DP-1".to_owned()),
        },
    ) else {
        panic!("expected Ok response for DpmsAction::On");
    };
    assert_eq!(
        state.core.desired_output_power(dp1),
        Some(DesiredOutputPower::On)
    );

    let DispatchOutcome::Immediate(ControlResponse::Ok { .. }) = handle_request(
        &mut state,
        ControlRequest::Dpms {
            action: DpmsAction::Toggle,
            output: Some("DP-1".to_owned()),
        },
    ) else {
        panic!("expected Ok response for DpmsAction::Toggle");
    };
    assert_eq!(
        state.core.desired_output_power(dp1),
        Some(DesiredOutputPower::DpmsOff)
    );
}

#[test]
fn peer_uid_enforcement_accepts_same_uid_and_drops_unauthorized_peer() {
    use std::io::{BufRead, BufReader};

    use kylver_core::Size;
    use kylver_protocol::ipc::IpcError;
    use smithay::reexports::wayland_server::Display;

    // 1. Rejection helper drops unauthorized stream immediately so the peer observes EOF.
    let (server_sock, mut client_sock) = UnixStream::pair().expect("socket pair");
    let rejected =
        accept_peer_if_authorized(Path::new("/run/user/1000/kylver.sock"), server_sock, |_| {
            Err(IpcError::UnauthorizedPeer {
                peer_uid: 65_534,
                expected_uid: 1000,
            })
        });
    assert!(rejected.is_none());
    client_sock
        .set_read_timeout(Some(Duration::from_secs(1)))
        .expect("set read timeout");
    let mut probe = [0_u8; 8];
    let n = client_sock.read(&mut probe).expect("peer sees clean EOF");
    assert_eq!(n, 0, "rejected peer socket must be closed immediately");

    // 2. Real `verify_peer_uid` accepts same-UID socket pair.
    let (srv_ok, _cli_ok) = UnixStream::pair().expect("socket pair");
    let accepted = accept_peer_if_authorized(
        Path::new("/run/user/1000/kylver.sock"),
        srv_ok,
        kylver_protocol::ipc::verify_peer_uid,
    );
    assert!(accepted.is_some());

    // 3. Live `IpcServer::poll` verifies `SO_PEERCRED` and serves a same-UID Status request.
    let tmp = tempfile::tempdir().expect("tempdir");
    let sock_path = tmp.path().join("kylver-peercred.sock");
    let mut server = IpcServer::bind(sock_path.clone()).expect("bind IpcServer");
    let display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-peercred-test".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    let mut peer = UnixStream::connect(&sock_path).expect("connect to IpcServer");
    peer.set_read_timeout(Some(Duration::from_secs(2)))
        .expect("read timeout");
    let mut req_line = serde_json::to_string(&ControlRequest::Status).expect("encode");
    req_line.push('\n');
    peer.write_all(req_line.as_bytes()).expect("write request");
    peer.flush().expect("flush request");

    for _ in 0..10 {
        let _ = server.poll(&mut state);
        if !server.has_active_io() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }

    let mut reader = BufReader::new(peer);
    let mut reply_line = String::new();
    reader.read_line(&mut reply_line).expect("read reply");
    let resp: ControlResponse =
        serde_json::from_str(reply_line.trim()).expect("decode ControlResponse");
    assert!(matches!(resp, ControlResponse::Ok { .. }));
}
