// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn copy_to_clipboard_action_records_in_offline_clipboard_history() {
    let (mut runtime, _records) = new_test_host(DisplayCutouts::empty());
    assert!(runtime.hub.clipboard().list().is_empty());

    runtime.handle_action(ShellAction::CopyToClipboard {
        text: "42".to_owned(),
        feedback: "Copied 42".to_owned(),
    });

    let deadline = Instant::now() + Duration::from_secs(2);
    while runtime.hub.clipboard().list().is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    let entries = runtime.hub.clipboard().list();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].text.as_deref(), Some("42"));
}

type RecordedCommands = Arc<Mutex<Vec<(String, Vec<String>)>>>;

fn drive_until_commands(
    event_loop: &mut EventLoop<'_, HostRuntime<MockHostTransport>>,
    runtime: &mut HostRuntime<MockHostTransport>,
    commands: &RecordedCommands,
    expected: usize,
) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while commands.lock().expect("commands lock").len() < expected && Instant::now() < deadline {
        event_loop
            .dispatch(Some(Duration::from_millis(20)), runtime)
            .expect("dispatch calloop");
    }
}

fn write_wl_copy_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    std::fs::write(&path, body).expect("write fake wl-copy");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))
        .expect("chmod fake wl-copy");
    path
}

fn mount_recording_launcher(runtime: &mut HostRuntime<MockHostTransport>) -> RecordedCommands {
    let commands: RecordedCommands = Arc::new(Mutex::new(Vec::new()));
    let commands_cb = Arc::clone(&commands);
    let panel = RunePanelComponent::new(
        SurfaceSpec::launcher(DEFAULT_LAUNCHER_PANEL_ID),
        (),
        |_, _| el(),
    )
    .expect("create mock launcher")
    .with_on_command(move |_state, action, args, _disp| {
        commands_cb
            .lock()
            .expect("commands lock")
            .push((action.to_owned(), args.to_vec()));
        Ok(serde_json::json!({ "ok": true }))
    });
    runtime
        .mount_panel(Box::new(panel), None)
        .expect("mount mock launcher");
    commands
}

fn install_mock_wl_copy(
    runtime: &mut HostRuntime<MockHostTransport>,
    state_dir: &Path,
    script_path: &Path,
) {
    runtime.clipboard_override = Some(Arc::new(
        kylver_services::ClipboardHistoryService::offline_with_programs(
            kylver_services::ClipboardHistoryPaths::from_root(state_dir.to_path_buf()),
            kylver_services::clipboard_history::DEFAULT_MAX_ENTRIES,
            script_path.to_string_lossy().into_owned(),
            "wl-paste",
        ),
    ));
}

fn setup_clipboard_test_host() -> (
    HostRuntime<MockHostTransport>,
    EventLoop<'static, HostRuntime<MockHostTransport>>,
    RecordedCommands,
) {
    let (mut runtime, _records) = new_test_host(DisplayCutouts::empty());
    let commands = mount_recording_launcher(&mut runtime);
    let (reply_tx, reply_rx): (Sender<ClipboardCopyResult>, Channel<ClipboardCopyResult>) =
        channel::channel();
    runtime.clipboard_reply_tx = Some(reply_tx);
    let event_loop: EventLoop<'static, HostRuntime<MockHostTransport>> =
        EventLoop::try_new().expect("create calloop EventLoop");
    event_loop
        .handle()
        .insert_source(
            reply_rx,
            |event, _, rt: &mut HostRuntime<MockHostTransport>| {
                if let ChannelEvent::Msg(result) = event {
                    rt.handle_clipboard_copy_result(result);
                }
            },
        )
        .expect("insert clipboard_reply_rx");
    (runtime, event_loop, commands)
}

fn parse_clipboard_payload(recorded: &[(String, Vec<String>)], idx: usize) -> serde_json::Value {
    assert_eq!(recorded[idx].0, "clipboard-result");
    serde_json::from_str(&recorded[idx].1[0]).expect("parse clipboard-result json")
}

#[test]
fn copy_to_clipboard_reports_wl_copy_failure_and_success_after_completion() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let fail_script = write_wl_copy_script(tmp.path(), "fail-wl-copy.sh", "#!/bin/sh\nexit 1\n");
    let ok_script =
        write_wl_copy_script(tmp.path(), "ok-wl-copy.sh", "#!/bin/sh\ncat >/dev/null\n");
    let (mut runtime, mut event_loop, commands) = setup_clipboard_test_host();

    install_mock_wl_copy(&mut runtime, &tmp.path().join("fail-state"), &fail_script);
    runtime.handle_action(ShellAction::CopyToClipboard {
        text: "42".to_owned(),
        feedback: "Copied 42".to_owned(),
    });
    assert!(commands.lock().expect("commands lock").is_empty());

    drive_until_commands(&mut event_loop, &mut runtime, &commands, 1);
    let fail_payload = parse_clipboard_payload(&commands.lock().expect("commands lock"), 0);
    assert_eq!(fail_payload["text"], "42");
    assert_eq!(fail_payload["feedback"], "Copied 42");
    assert_eq!(fail_payload["ok"], false);
    assert!(
        fail_payload["error"]
            .as_str()
            .is_some_and(|e| !e.is_empty())
    );

    install_mock_wl_copy(&mut runtime, &tmp.path().join("ok-state"), &ok_script);
    runtime.handle_action(ShellAction::CopyToClipboard {
        text: "42".to_owned(),
        feedback: "Copied 42".to_owned(),
    });
    drive_until_commands(&mut event_loop, &mut runtime, &commands, 2);
    let ok_payload = parse_clipboard_payload(&commands.lock().expect("commands lock"), 1);
    assert_eq!(ok_payload["ok"], true);
    assert!(ok_payload["error"].is_null());

    runtime.handle_clipboard_copy_result(ClipboardCopyResult {
        seq: runtime.clipboard_copy_seq.wrapping_sub(1),
        text: "42".to_owned(),
        feedback: "Copied 42".to_owned(),
        error: Some("stale failure".to_owned()),
    });
    assert_eq!(commands.lock().expect("commands lock").len(), 2);
}

#[test]
fn run_command_records_history_and_clear_command_history_clears_it() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let paths = kylver_services::ServicePaths::in_dir(tmp.path());
    let hist_path = paths
        .command_history
        .clone()
        .expect("in_dir command_history path");
    let hub = ServiceHub::with_paths(paths);
    let (mut host, _records) = new_test_host_with_hub(
        hub.clone(),
        DisplayCutouts::empty(),
        tmp.path().join("stay-awake"),
    );

    host.handle_action(ShellAction::RunCommand {
        command: "true --wp09-4-test".to_owned(),
        terminal: false,
    });

    let deadline = Instant::now() + Duration::from_secs(2);
    // The worker publishes the snapshot before persisting it. Wait for both
    // before asserting and clearing the store.
    while Instant::now() < deadline {
        if !hub.snapshot().launcher.command_history.is_empty() && hist_path.is_file() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    let snap = hub.snapshot();
    assert_eq!(snap.launcher.command_history.entries.len(), 1);
    assert_eq!(
        snap.launcher.command_history.entries[0].command,
        "true --wp09-4-test"
    );
    assert!(!snap.launcher.command_history.entries[0].terminal);
    assert!(hist_path.is_file());

    let cleared = host
        .handle_settings_command("clear-command-history", &[])
        .expect("clear-command-history");
    assert_eq!(cleared, serde_json::json!({ "ok": true, "cleared": 1 }));
    assert!(hub.snapshot().launcher.command_history.is_empty());
    assert!(
        kylver_services::CommandHistoryStore::load_from_path(&hist_path).is_empty(),
        "clear-command-history must persist cleared store"
    );
}

#[test]
fn paste_to_window_invokes_paste_window_skips_missing_and_falls_back_to_focus() {
    let (mut runtime, records) = new_test_host(DisplayCutouts::empty());
    let mut raw = runtime.hub.snapshot().compositor.raw().clone();
    raw.windows = vec![
        kylver_protocol::ipc::WindowSummary {
            id: 77,
            title: "Editor".to_owned(),
            app_id: "code".to_owned(),
            workspace_id: 1,
            focused: true,
            geometry: [0, 0, 800, 600],
            ..kylver_protocol::ipc::WindowSummary::default()
        },
        kylver_protocol::ipc::WindowSummary {
            id: 88,
            title: "Stashed".to_owned(),
            app_id: "foot".to_owned(),
            workspace_id: 1,
            stashed: true,
            geometry: [0, 0, 800, 600],
            ..kylver_protocol::ipc::WindowSummary::default()
        },
    ];
    runtime.hub.update_compositor_snapshot(raw);

    runtime.handle_action(ShellAction::PasteToWindow {
        window_id: 999,
        entry_id: "e1".to_owned(),
    });
    runtime.handle_action(ShellAction::PasteToWindow {
        window_id: 88,
        entry_id: "e1".to_owned(),
    });
    {
        let rec = records.lock().expect("records lock");
        assert!(rec.paste_windows.is_empty());
        assert!(rec.focused_windows.is_empty());
    }

    runtime.handle_action(ShellAction::PasteToWindow {
        window_id: 77,
        entry_id: "e1".to_owned(),
    });
    {
        let rec = records.lock().expect("records lock");
        assert_eq!(rec.paste_windows, vec![77]);
        assert!(rec.focused_windows.is_empty());
    }

    records.lock().expect("records lock").fail_paste_window = true;
    runtime.handle_action(ShellAction::PasteToWindow {
        window_id: 77,
        entry_id: "e2".to_owned(),
    });
    let rec = records.lock().expect("records lock");
    assert_eq!(rec.paste_windows, vec![77, 77]);
    assert_eq!(rec.focused_windows, vec![77]);
}
