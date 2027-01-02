// SPDX-License-Identifier: MIT

use std::io::{BufRead, BufReader};

use kylver_core::Size;
use smithay::reexports::wayland_server::Display;

use super::*;
use crate::ipc::window_commands;
use crate::state::{SETTINGS_APP_ID, SettingsLaunchOutcome};

fn spawn_mock_settings_ack_server(
    sock_path: &Path,
    expected_requests: usize,
) -> std::thread::JoinHandle<Vec<serde_json::Value>> {
    let listener = UnixListener::bind(sock_path).expect("bind mock settings socket");
    std::thread::spawn(move || {
        let mut pages = Vec::new();
        for _ in 0..expected_requests {
            let (mut stream, _) = listener.accept().expect("accept focus ping");
            let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
            let mut line = String::new();
            reader.read_line(&mut line).expect("read focus line");
            let _ = stream.write_all(b"{\"ok\":true}\n");
            let decoded: serde_json::Value =
                serde_json::from_str(line.trim()).expect("valid focus JSON");
            pages.push(decoded);
        }
        pages
    })
}

fn add_settings_window(state: &mut KylverState, title: &str) -> kylver_core::WindowId {
    let win = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: win });
    state.dispatch(Action::WindowMetadataChanged {
        id: win,
        app_id: SETTINGS_APP_ID.to_owned(),
        title: title.to_owned(),
    });
    win
}

fn send_settings_ipc(state: &mut KylverState, page: &str) -> serde_json::Value {
    let DispatchOutcome::Immediate(ControlResponse::Ok { data, .. }) = handle_request(
        state,
        ControlRequest::Settings {
            page: Some(page.to_owned()),
        },
    ) else {
        panic!("expected Ok for Settings page `{page}`");
    };
    data.expect("settings payload")
}

#[test]
fn settings_ipc_restores_stashed_to_invoking_workspace_and_prefers_visible() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-ipc-settings-stash-test".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");
    state.settings_bin_override = Some("/bin/true".to_owned());

    state.dispatch(Action::SwitchWorkspace(2));
    let stashed_win = add_settings_window(&mut state, "Kylver Settings");
    state.dispatch(Action::StashWindow(stashed_win));
    state.dispatch(Action::SwitchWorkspace(3));

    let sock_path = tmp.path().join("kylver-settings.sock");
    let receiver = spawn_mock_settings_ack_server(&sock_path, 2);
    state.settings_socket_override = Some(sock_path);

    let payload = send_settings_ipc(&mut state, "displays#hdr:DP-1");
    assert_eq!(
        (
            payload["focused"].as_bool(),
            payload["window_id"].as_u64(),
            payload["page"].as_str(),
            state.core.is_window_stashed(stashed_win),
            state
                .core
                .window(stashed_win)
                .expect("restored window")
                .workspace,
            state.core.focused_window(),
            state.spawned_commands.len(),
        ),
        (
            Some(true),
            Some(stashed_win.0),
            Some("displays#hdr:DP-1"),
            false,
            3,
            Some(stashed_win),
            0,
        )
    );

    state.dispatch(Action::StashWindow(stashed_win));
    let visible_win = add_settings_window(&mut state, "Kylver Settings Visible");
    let payload = send_settings_ipc(&mut state, "audio");
    assert_eq!(
        (
            payload["window_id"].as_u64(),
            state.core.is_window_stashed(stashed_win),
            state.core.is_window_stashed(visible_win),
        ),
        (Some(visible_win.0), true, false)
    );

    assert_eq!(
        receiver.join().expect("receiver thread"),
        vec![
            json!({ "op": "focus", "page": "displays#hdr:DP-1" }),
            json!({ "op": "focus", "page": "audio" }),
        ]
    );
}

#[test]
fn open_settings_reports_failure_when_locked_and_only_stashed_match_exists() {
    let display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-ipc-settings-locked-test".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");
    state.settings_bin_override = Some("/bin/true".to_owned());

    let stashed_win = add_settings_window(&mut state, "Kylver Settings");
    state.dispatch(Action::StashWindow(stashed_win));
    state.dispatch(Action::LockSession);

    match state.open_settings(Some("bar".to_owned())) {
        SettingsLaunchOutcome::Failed { reason } => {
            assert!(reason.contains("Failed to restore"), "unexpected: {reason}");
        }
        other => panic!("expected Failed while locked, got {other:?}"),
    }
    assert!(matches!(
        window_commands::unstash(&mut state, Some(stashed_win.0)),
        ControlResponse::Err { ref message } if message == "session is locked"
    ));
    assert!(matches!(
        window_commands::focus(&mut state, stashed_win.0),
        ControlResponse::Err { ref message } if message == "session is locked"
    ));
    assert!(matches!(
        handle_request(&mut state, ControlRequest::UnstashWindow { id: Some(stashed_win.0) }),
        DispatchOutcome::Immediate(ControlResponse::Err { ref message }) if message == "session is locked"
    ));
    assert!(state.core.is_window_stashed(stashed_win));
    assert!(state.spawned_commands.is_empty());
}

#[test]
fn restore_defaults_to_last_minimized_window_on_current_workspace() {
    let display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-minimize-ipc".into(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("state");
    let first = add_settings_window(&mut state, "First");
    let second = add_settings_window(&mut state, "Second");
    let minimize = |state: &mut KylverState, id| {
        assert!(matches!(
            handle_request(state, ControlRequest::MinimizeWindow { id }),
            DispatchOutcome::Immediate(ControlResponse::Ok { .. })
        ));
    };
    minimize(&mut state, Some(first.0));
    minimize(&mut state, None);
    state.dispatch(Action::SwitchWorkspace(2));
    let other = add_settings_window(&mut state, "Other");
    minimize(&mut state, None);
    state.dispatch(Action::SwitchWorkspace(1));
    assert!(matches!(
        handle_request(&mut state, ControlRequest::RestoreWindow { id: None }),
        DispatchOutcome::Immediate(ControlResponse::Ok { .. })
    ));
    assert_eq!(state.core.focused_window(), Some(second));
    assert_eq!(state.core.minimized_window_order(), &[first, other]);
    state.dispatch(Action::StashWindow(second));
    assert!(matches!(
        handle_request(
            &mut state,
            ControlRequest::RestoreWindow { id: Some(second.0) }
        ),
        DispatchOutcome::Immediate(ControlResponse::Err { .. })
    ));
    assert!(state.core.is_window_stashed(second));
}
