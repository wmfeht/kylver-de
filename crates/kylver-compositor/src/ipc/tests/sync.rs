// SPDX-License-Identifier: MIT

use super::*;

use std::io::{BufRead, BufReader};
use std::sync::Arc;

use kylver_protocol::ipc::{
    SyncStatusSnapshot, SyncTargetRunOutcome, SyncTargetState, SyncToneOverride,
};
use kylver_tokens::ThemeTone;

use crate::shell_protocol::test_client::{HandleEvent, TestDispatch};
use kylver_protocol::wayland::client::kylver_shell_manager_v1::{self, KylverShellManagerV1};
use wayland_client::{Connection, QueueHandle, delegate_dispatch, protocol::wl_registry};

#[derive(Default)]
struct MockSyncShell {
    version: Option<u32>,
    fd_sequences: Vec<u32>,
    manager: Option<KylverShellManagerV1>,
    received: Vec<(u32, String, String, String)>,
}

delegate_dispatch!(MockSyncShell: [wl_registry::WlRegistry: ()] => TestDispatch);

impl HandleEvent<wl_registry::WlRegistry> for MockSyncShell {
    fn handle(
        &mut self,
        event: wl_registry::Event,
        (): &(),
        (registry, qh): (&wl_registry::WlRegistry, &QueueHandle<Self>),
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "kylver_shell_manager_v1"
        {
            self.manager = Some(registry.bind::<KylverShellManagerV1, _, _>(
                name,
                version.min(self.version.unwrap_or(4)),
                qh,
                (),
            ));
        }
    }
}

delegate_dispatch!(MockSyncShell: [KylverShellManagerV1: ()] => TestDispatch);

impl HandleEvent<KylverShellManagerV1> for MockSyncShell {
    fn handle(
        &mut self,
        event: kylver_shell_manager_v1::Event,
        (): &(),
        _: (&KylverShellManagerV1, &QueueHandle<Self>),
    ) {
        match event {
            kylver_shell_manager_v1::Event::ShellCommand {
                seq,
                target,
                action,
                args_json,
            } => {
                self.received.push((seq, target, action, args_json));
            }
            kylver_shell_manager_v1::Event::ShellCommandFd {
                seq,
                target,
                action,
                memfd,
                byte_size,
            } => {
                let args = kylver_protocol::wayland::command::read_args(memfd, byte_size)
                    .expect("sealed command payload");
                self.fd_sequences.push(seq);
                self.received.push((seq, target, action, args));
            }
            _ => {}
        }
    }
}

#[test]
fn sync_ipc_validates_rejects_disconnected_shell_and_formats_replies() {
    let display =
        smithay::reexports::wayland_server::Display::<KylverState>::new().expect("create display");
    let mut state = KylverState::new(
        display.handle(),
        "wayland-ipc-sync-test".to_owned(),
        kylver_core::Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init state");
    state.headless_mode = true;

    // 1. Invalid global `inherit` tone is rejected immediately before checking shell connection.
    let DispatchOutcome::Immediate(ControlResponse::Err { message }) = handle_request(
        &mut state,
        ControlRequest::Sync {
            command: SyncCommand::SetTone {
                target: None,
                tone: SyncToneOverride::Inherit,
            },
        },
    ) else {
        panic!("global SetTone(Inherit) must be rejected immediately");
    };
    assert!(
        message.contains("inherit"),
        "expected inherit validation diagnostic, got: {message}"
    );

    // 2. Valid sync command without a connected kylver-shell returns a clear diagnostic.
    let DispatchOutcome::Immediate(ControlResponse::Err { message }) = handle_request(
        &mut state,
        ControlRequest::Sync {
            command: SyncCommand::List,
        },
    ) else {
        panic!("sync command without shell must return immediate error");
    };
    assert_eq!(
        message,
        "kylver-shell is not connected; start kylver-shell to run external app sync"
    );

    // 3. Sync commands are rejected while the session is locked.
    state.dispatch(Action::LockSession);
    let DispatchOutcome::Immediate(ControlResponse::Err { message }) = handle_request(
        &mut state,
        ControlRequest::Sync {
            command: SyncCommand::Status,
        },
    ) else {
        panic!("sync command while locked must be denied");
    };
    assert_eq!(message, "session is locked");

    check_status_reply();
    check_revert_reply();
    check_error_and_envelope();
}

fn check_status_reply() {
    // 4. format_shell_reply preserves structured sync DTOs (including SyncTargetRunOutcome
    //    which carries `"status": "ok"`) and unwraps `{"error": ...}` failure payloads.
    let status_payload = serde_json::to_string(&SyncStatusSnapshot {
        enabled: true,
        auto_sync_on_change: true,
        global_tone: ThemeTone::Darker,
        last_context_hash: Some("sha256:abc".to_owned()),
        targets: Vec::new(),
    })
    .expect("encode SyncStatusSnapshot");
    let status_resp = format_shell_reply(&ShellCommandReply {
        seq: 1,
        ok: true,
        json_payload: status_payload,
    });
    let ControlResponse::Ok {
        data: Some(status_data),
        ..
    } = status_resp
    else {
        panic!("expected ControlResponse::Ok with SyncStatusSnapshot data");
    };
    let decoded_status: SyncStatusSnapshot =
        serde_json::from_value(status_data).expect("decode SyncStatusSnapshot");
    assert_eq!(decoded_status.global_tone, ThemeTone::Darker);
}

fn check_revert_reply() {
    let revert_payload = serde_json::to_string(&SyncTargetRunOutcome {
        target_id: "kylver.kitty".to_owned(),
        status: SyncTargetState::Ok,
        files_written: 2,
        files_unchanged: 1,
        ..SyncTargetRunOutcome::default()
    })
    .expect("encode SyncTargetRunOutcome");
    let revert_resp = format_shell_reply(&ShellCommandReply {
        seq: 2,
        ok: true,
        json_payload: revert_payload,
    });
    let ControlResponse::Ok {
        data: Some(revert_data),
        ..
    } = revert_resp
    else {
        panic!("SyncTargetRunOutcome with status=ok must preserve payload data");
    };
    let decoded_revert: SyncTargetRunOutcome =
        serde_json::from_value(revert_data).expect("decode SyncTargetRunOutcome");
    assert_eq!(decoded_revert.target_id, "kylver.kitty");
    assert_eq!(decoded_revert.status, SyncTargetState::Ok);
    assert_eq!(decoded_revert.files_written, 2);
}

fn check_error_and_envelope() {
    let err_resp = format_shell_reply(&ShellCommandReply {
        seq: 3,
        ok: false,
        json_payload: r#"{"error":"unknown sync target `nope`"}"#.to_owned(),
    });
    assert_eq!(err_resp, ControlResponse::err("unknown sync target `nope`"));

    let envelope_resp = format_shell_reply(&ShellCommandReply {
        seq: 4,
        ok: true,
        json_payload: serde_json::to_string(&ControlResponse::ok("already wrapped"))
            .expect("encode envelope"),
    });
    assert_eq!(envelope_resp, ControlResponse::ok("already wrapped"));
}

#[test]
fn sync_ipc_relays_command_to_connected_shell_and_returns_deferred_reply() {
    let dir = tempfile::TempDir::new().expect("create tempdir");
    let sock_path = dir.path().join("kylver-sync-relay.sock");
    let mut server = IpcServer::bind(sock_path.clone()).expect("bind IpcServer");

    let mut display =
        smithay::reexports::wayland_server::Display::<KylverState>::new().expect("create display");
    let mut dh = display.handle();
    let mut state = KylverState::new(
        dh.clone(),
        "wayland-ipc-sync-relay-test".to_owned(),
        kylver_core::Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init state");
    state.headless_mode = true;

    // Connect a trusted shell client over an in-memory socket pair.
    let (srv_sock, cli_sock) = UnixStream::pair().expect("unix socket pair");
    dh.insert_client(
        srv_sock,
        Arc::new(crate::state::ClientState::trusted_shell()),
    )
    .expect("insert trusted shell client");

    let conn = Connection::from_socket(cli_sock).expect("wayland client connection");
    let mut queue = conn.new_event_queue::<MockSyncShell>();
    let qh = queue.handle();
    let _registry = conn.display().get_registry(&qh, ());
    let mut shell = MockSyncShell::default();

    shell.bind((&mut display, &mut state), &conn, &mut queue);
    assert!(state.shell.is_connected(), "shell manager must be bound");

    let peer = send_sync(&sock_path);
    // Poll IPC server -> flushes shell_command to Wayland shell client.
    for _ in 0..10 {
        let _ = server.poll(&mut state);
        let _ = display.flush_clients();
        dispatch_events(&conn, &mut queue, &mut shell);
        if !shell.received.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }

    assert!(server.has_pending_replies());

    let expected_snap = reply_to_sync(&shell);
    flush_reply(&conn, &mut display, &mut state, &mut server);
    check_sync_reply(peer, expected_snap);
    check_relay_timeouts(&mut state);
}

fn connect_mock_shell(
    version: u32,
    display: &mut smithay::reexports::wayland_server::Display<KylverState>,
    state: &mut KylverState,
) -> (
    Connection,
    wayland_client::EventQueue<MockSyncShell>,
    MockSyncShell,
) {
    let prev_seq = state.shell.manager_connect_seq();
    let (srv_sock, cli_sock) = UnixStream::pair().expect("unix socket pair");
    display
        .handle()
        .insert_client(
            srv_sock,
            Arc::new(crate::state::ClientState::trusted_shell()),
        )
        .expect("insert trusted shell client");
    let conn = Connection::from_socket(cli_sock).expect("wayland connection");
    let mut queue = conn.new_event_queue::<MockSyncShell>();
    let _reg = conn.display().get_registry(&queue.handle(), ());
    let mut shell = MockSyncShell {
        version: Some(version),
        ..Default::default()
    };
    for _ in 0..10 {
        let _ = conn.flush();
        let _ = display.dispatch_clients(state);
        let _ = display.flush_clients();
        let _ = queue.dispatch_pending(&mut shell);
        dispatch_events(&conn, &mut queue, &mut shell);
        if state.shell.manager_connect_seq() > prev_seq && shell.manager.is_some() {
            break;
        }
    }
    (conn, queue, shell)
}

fn send_restart_wait_request(sock_path: &Path) -> UnixStream {
    let mut client = UnixStream::connect(sock_path).expect("connect control socket");
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("set read timeout");
    let mut req =
        serde_json::to_string(&ControlRequest::ShellRestart { wait: true }).expect("serialize");
    req.push('\n');
    client.write_all(req.as_bytes()).expect("write request");
    client.flush().expect("flush request");
    client
}

#[test]
fn shell_restart_deferred_ipc_waits_for_replacement_manager_bind() {
    let dir = tempfile::TempDir::new().expect("create tempdir");
    let sock_path = dir.path().join("kylver-restart-connect.sock");
    let mut server = IpcServer::bind(sock_path.clone()).expect("bind IpcServer");

    let mut display =
        smithay::reexports::wayland_server::Display::<KylverState>::new().expect("create display");
    let mut state = KylverState::new(
        display.handle(),
        "wayland-ipc-restart-connect-test".to_owned(),
        kylver_core::Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init state");
    state.headless_mode = true;
    state.sync_shell_supervisor_telemetry(
        ShellOwnershipMode::CompositorOwned,
        crate::shell_supervisor::SupervisorStatus::Running { pid: 1 },
        0,
    );

    let _old_shell = connect_mock_shell(4, &mut display, &mut state);
    assert!(state.shell.is_connected());
    let seq_before = state.shell.manager_connect_seq();
    assert_eq!(seq_before, 1);

    let client = send_restart_wait_request(&sock_path);
    let _ = server.poll(&mut state);
    assert!(server.has_pending_restarts());
    assert!(state.take_pending_shell_restart());

    state.record_shell_restart_spawned(seq_before);
    let _ = server.poll(&mut state);
    assert!(server.has_pending_restarts());

    let _new_shell = connect_mock_shell(4, &mut display, &mut state);
    assert_eq!(state.shell.manager_connect_seq(), 2);

    let _ = server.poll(&mut state);
    assert!(!server.has_pending_restarts());
    let mut line = String::new();
    BufReader::new(client)
        .read_line(&mut line)
        .expect("read restart reply");
    let resp: ControlResponse = serde_json::from_str(line.trim()).expect("decode reply");
    assert_eq!(
        resp,
        ControlResponse::ok_data("kylver-shell restarted", json!({ "status": "ready" }))
    );
}

impl MockSyncShell {
    fn bind(
        &mut self,
        (display, state): (
            &mut smithay::reexports::wayland_server::Display<KylverState>,
            &mut KylverState,
        ),
        conn: &Connection,
        queue: &mut wayland_client::EventQueue<Self>,
    ) {
        for _ in 0..10 {
            let _ = conn.flush();
            let _ = display.dispatch_clients(state);
            let _ = display.flush_clients();
            let _ = queue.dispatch_pending(self);
            dispatch_events(conn, queue, self);
            if state.shell.is_connected() && self.manager.is_some() {
                break;
            }
        }
    }
}

fn dispatch_events(
    conn: &Connection,
    queue: &mut wayland_client::EventQueue<MockSyncShell>,
    shell: &mut MockSyncShell,
) {
    if let Some(guard) = conn.prepare_read() {
        let _ = guard.read();
    }
    let _ = queue.dispatch_pending(shell);
}

fn flush_reply(
    conn: &Connection,
    display: &mut smithay::reexports::wayland_server::Display<KylverState>,
    state: &mut KylverState,
    server: &mut IpcServer,
) {
    for _ in 0..10 {
        let _ = conn.flush();
        let _ = display.dispatch_clients(state);
        let _ = server.poll(state);
        if !server.has_active_io() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn send_sync(sock_path: &Path) -> UnixStream {
    // Send a ControlRequest::Sync over the control socket.
    let mut peer = UnixStream::connect(sock_path).expect("connect to IpcServer");
    peer.set_read_timeout(Some(Duration::from_secs(2)))
        .expect("read timeout");
    let req = ControlRequest::Sync {
        command: SyncCommand::SetTone {
            target: Some("kylver.kitty".to_owned()),
            tone: SyncToneOverride::Darker,
        },
    };
    let mut line = serde_json::to_string(&req).expect("serialize request");
    line.push('\n');
    peer.write_all(line.as_bytes()).expect("write request");
    peer.flush().expect("flush request");

    peer
}

fn reply_to_sync(shell: &MockSyncShell) -> SyncStatusSnapshot {
    assert_eq!(shell.received.len(), 1);
    let (seq, target, action, args_json) = &shell.received[0];
    assert_eq!(target, SYNC_SHELL_COMMAND_TARGET);
    assert_eq!(action, SYNC_SHELL_COMMAND_ACTION);
    let decoded_cmd: SyncCommand =
        serde_json::from_str(args_json).expect("decode relayed SyncCommand");
    assert_eq!(
        decoded_cmd,
        SyncCommand::SetTone {
            target: Some("kylver.kitty".to_owned()),
            tone: SyncToneOverride::Darker,
        }
    );

    // Shell sends deferred shell_reply back -> compositor resolves and writes ControlResponse.
    let expected_snap = SyncStatusSnapshot {
        enabled: true,
        auto_sync_on_change: true,
        global_tone: ThemeTone::Contrast,
        last_context_hash: Some("sha256:relay".to_owned()),
        targets: Vec::new(),
    };
    let reply_json = serde_json::to_string(&expected_snap).expect("encode reply");
    shell
        .manager
        .as_ref()
        .expect("bound shell manager")
        .shell_reply(*seq, 1, reply_json);

    expected_snap
}

fn check_sync_reply(peer: UnixStream, expected_snap: SyncStatusSnapshot) {
    let mut reader = BufReader::new(peer);
    let mut reply_line = String::new();
    reader.read_line(&mut reply_line).expect("read IPC reply");
    let resp: ControlResponse =
        serde_json::from_str(reply_line.trim()).expect("decode ControlResponse");
    let ControlResponse::Ok {
        data: Some(data), ..
    } = resp
    else {
        panic!("expected Ok response with SyncStatusSnapshot data, got {resp:?}");
    };
    let actual_snap: SyncStatusSnapshot =
        serde_json::from_value(data).expect("decode SyncStatusSnapshot");
    assert_eq!(actual_snap, expected_snap);
}

fn check_relay_timeouts(state: &mut KylverState) {
    // Verify direct relay timeout distinction: Sync commands get 12s while generic shell
    // commands keep 1500ms, and generic shell commands cannot target `__kylver_sync__`.
    assert!(matches!(
        handle_request(
            state,
            ControlRequest::Sync {
                command: SyncCommand::List,
            },
        ),
        DispatchOutcome::Relayed { timeout, .. } if timeout == SYNC_SHELL_REPLY_TIMEOUT
    ));
    assert!(matches!(
        handle_request(
            state,
            ControlRequest::ShellToggle {
                id: "launcher".to_owned(),
            },
        ),
        DispatchOutcome::Relayed { timeout, .. } if timeout == SHELL_REPLY_TIMEOUT
    ));
    check_bluetooth_relay_timeouts(state);
    for forbidden in [
        ControlRequest::ShellShow {
            id: SYNC_SHELL_COMMAND_TARGET.to_owned(),
        },
        ControlRequest::ShellHide {
            id: SYNC_SHELL_COMMAND_TARGET.to_owned(),
        },
        ControlRequest::ShellToggle {
            id: format!("  {SYNC_SHELL_COMMAND_TARGET}  "),
        },
        ControlRequest::ShellDispatch {
            target: SYNC_SHELL_COMMAND_TARGET.to_owned(),
            action: "sync".to_owned(),
            args: vec![r#"{"op":"list"}"#.to_owned()],
        },
    ] {
        let DispatchOutcome::Immediate(ControlResponse::Err { message }) =
            handle_request(state, forbidden)
        else {
            panic!("reserved __kylver_sync__ target must be rejected via generic shell IPC");
        };
        assert_eq!(message, "reserved internal shell target");
    }
}

fn check_bluetooth_relay_timeouts(state: &mut KylverState) {
    for action in [
        "bluetooth-pair",
        "bluetooth-connect",
        "bluetooth-remove",
        "bluetooth-cancel-pairing",
    ] {
        assert!(matches!(
            handle_request(
                state,
                ControlRequest::ShellDispatch {
                    target: "settings".to_owned(),
                    action: action.to_owned(),
                    args: vec!["AA:BB:CC:DD:EE:FF".to_owned()],
                },
            ),
            DispatchOutcome::Relayed { timeout, .. } if timeout == BLUETOOTH_SHELL_REPLY_TIMEOUT
        ));
    }
    assert!(matches!(
        handle_request(
            state,
            ControlRequest::ShellDispatch {
                target: "settings".to_owned(),
                action: "bluetooth-status".to_owned(),
                args: Vec::new(),
            },
        ),
        DispatchOutcome::Relayed { timeout, .. } if timeout == SHELL_REPLY_TIMEOUT
    ));
    assert_eq!(BLUETOOTH_SHELL_REPLY_TIMEOUT, Duration::from_secs(12));
    assert_eq!(BLUETOOTH_SHELL_REPLY_TIMEOUT, SYNC_SHELL_REPLY_TIMEOUT);
}

#[test]
fn shell_command_fd_negotiates_before_relay_and_preserves_inline_commands() {
    for version in [10, 11] {
        let mut display = smithay::reexports::wayland_server::Display::<KylverState>::new()
            .expect("create display");
        let mut state = KylverState::new(
            display.handle(),
            "shell-command-fd".to_owned(),
            kylver_core::Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init state");
        state.headless_mode = true;
        let (conn, mut queue, mut shell) = connect_mock_shell(version, &mut display, &mut state);
        let mut expected = Vec::new();
        let mut fd_sequences = Vec::new();
        for size in [3072, 3073, 8192, 5] {
            let arg = "x".repeat(size - 4);
            let args_json = format!(r#"["{arg}"]"#);
            let result = handle_request(
                &mut state,
                ControlRequest::ShellDispatch {
                    target: "test".into(),
                    action: "send".into(),
                    args: vec![arg],
                },
            );
            if size > 3072 && version == 10 {
                assert!(
                    matches!(result, DispatchOutcome::Immediate(ControlResponse::Err { message }) if message.contains("v11"))
                );
                continue;
            }
            let DispatchOutcome::Relayed { seq, .. } = result else {
                panic!("expected an accepted command");
            };
            if size > 3072 {
                fd_sequences.push(seq);
            }
            expected.push((seq, "test".to_owned(), "send".to_owned(), args_json));
            display.flush_clients().expect("flush command");
            dispatch_events(&conn, &mut queue, &mut shell);
        }
        assert_eq!(shell.received, expected);
        assert_eq!(shell.fd_sequences, fd_sequences);
        assert!(
            state
                .shell
                .send_shell_command(100, &"x".repeat(4096), "act", "[]")
                .is_err()
        );
        assert!(
            state
                .shell
                .send_shell_command(101, "test", "bad\0action", "[]")
                .is_err()
        );
    }
}
