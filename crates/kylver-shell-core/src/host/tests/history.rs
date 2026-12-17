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
