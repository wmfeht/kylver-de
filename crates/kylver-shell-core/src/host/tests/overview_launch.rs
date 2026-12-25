// SPDX-License-Identifier: MIT

use std::os::unix::fs::PermissionsExt;

use super::launch::spawn_desktop_app_scoped;
use super::*;

#[test]
fn tracked_missing_catalog_entry_reports_failure_result() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let hub = ServiceHub::offline();
    let (mut host, records) =
        new_test_host_with_hub(hub, DisplayCutouts::empty(), tmp.path().join("stay-awake"));

    host.wayland.push_event(WaylandEvent::LaunchDesktopApp {
        request_id: Some(42),
        desktop_id: "org.example.Missing".to_owned(),
        target_workspace: 3,
    });
    host.process_wayland_events();

    let results = records
        .lock()
        .expect("records lock")
        .launch_desktop_app_results
        .clone();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].0, 42);
    assert!(!results[0].1);
    assert!(results[0].2.contains("org.example.Missing"));
}

#[test]
fn scoped_desktop_app_launch_rejects_missing_or_non_executable_targets() {
    let displays = Displays {
        wayland_display: Some("wayland-test".to_owned()),
        xwayland_display: None,
    };
    let missing_path = "/nonexistent/kylver-issue-456-missing-bin";
    let err = spawn_desktop_app_scoped(
        "org.example.MissingBin",
        AppCommand {
            program: missing_path,
            args: &[],
            terminal: false,
        },
        &displays,
    )
    .expect_err("missing executable path must fail");
    assert!(err.contains(missing_path));

    let tmp = tempfile::tempdir().expect("tempdir");
    let non_exec = tmp.path().join("not-executable");
    std::fs::write(&non_exec, "#!/bin/sh\n").expect("write file");
    let mut perms = std::fs::metadata(&non_exec)
        .expect("metadata")
        .permissions();
    perms.set_mode(0o644);
    std::fs::set_permissions(&non_exec, perms).expect("chmod");
    let non_exec_str = non_exec.to_string_lossy().into_owned();
    let err = spawn_desktop_app_scoped(
        "org.example.NonExec",
        AppCommand {
            program: &non_exec_str,
            args: &[],
            terminal: false,
        },
        &displays,
    )
    .expect_err("non-executable file must fail");
    assert!(err.contains("not executable"));

    let missing_cmd = "kylver_nonexistent_cmd_issue_456";
    let err = spawn_desktop_app_scoped(
        "org.example.MissingCmd",
        AppCommand {
            program: missing_cmd,
            args: &[],
            terminal: false,
        },
        &displays,
    )
    .expect_err("missing command in PATH must fail");
    assert!(err.contains(missing_cmd));
}
