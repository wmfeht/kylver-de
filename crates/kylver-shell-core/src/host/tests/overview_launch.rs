// SPDX-License-Identifier: MIT

use std::os::unix::fs::PermissionsExt;

use kylver_services::launcher::{AppBadge, DesktopApp};

use super::launch::spawn_desktop_app_scoped;
use super::*;

fn seed_missing_exec_catalog_entry(host: &mut TestHost, desktop_id: &str, missing_exec: &str) {
    let mut snap = (*host.latest_snapshot).clone();
    Arc::make_mut(&mut snap.launcher).apps.push(DesktopApp {
        id: format!("apps.{desktop_id}"),
        desktop_id: desktop_id.to_owned(),
        name: "Missing Exec App".to_owned(),
        generic_name: String::new(),
        comment: String::new(),
        exec: missing_exec.to_owned(),
        raw_exec: missing_exec.to_owned(),
        icon_name: String::new(),
        icon_path: None,
        keywords: Vec::new(),
        categories: Vec::new(),
        terminal: false,
        prefers_non_default_gpu: false,
        startup_wm_class: None,
        badge: AppBadge::None,
        desktop_file: PathBuf::from(format!("/usr/share/applications/{desktop_id}.desktop")),
    });
    host.latest_snapshot = Arc::new(snap);
}

#[test]
fn tracked_spawn_failure_round_trips_through_launch_outcome() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let hub = ServiceHub::offline();
    let (mut host, records) =
        new_test_host_with_hub(hub, DisplayCutouts::empty(), tmp.path().join("stay-awake"));

    let missing_exec = "/nonexistent/kylver-issue-456-async-missing-bin";
    seed_missing_exec_catalog_entry(&mut host, "org.example.MissingExec", missing_exec);

    let (reply_tx, reply_rx): (Sender<LaunchOutcome>, Channel<LaunchOutcome>) = channel::channel();
    host.launch_reply_tx = Some(reply_tx);
    let mut event_loop: EventLoop<'static, HostRuntime<MockHostTransport>> =
        EventLoop::try_new().expect("create calloop EventLoop");
    event_loop
        .handle()
        .insert_source(
            reply_rx,
            |event, _, rt: &mut HostRuntime<MockHostTransport>| {
                if let ChannelEvent::Msg(outcome) = event {
                    rt.handle_launch_outcome(outcome);
                }
            },
        )
        .expect("insert launch_reply_rx");

    host.wayland.push_event(WaylandEvent::LaunchDesktopApp {
        request_id: Some(77),
        desktop_id: "org.example.MissingExec".to_owned(),
        target_workspace: 3,
    });
    host.process_wayland_events();

    let deadline = Instant::now() + Duration::from_secs(3);
    while records
        .lock()
        .expect("records lock")
        .launch_desktop_app_results
        .is_empty()
        && Instant::now() < deadline
    {
        event_loop
            .dispatch(Some(Duration::from_millis(20)), &mut host)
            .expect("dispatch calloop");
    }

    let results = records
        .lock()
        .expect("records lock")
        .launch_desktop_app_results
        .clone();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].0, 77);
    assert!(!results[0].1);
    assert!(
        results[0].2.contains(missing_exec),
        "expected error mentioning missing executable, got: {}",
        results[0].2
    );
}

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

fn write_script_with_mode(dir: &std::path::Path, name: &str, mode: u32) -> String {
    let path = dir.join(name);
    std::fs::write(&path, "#!/bin/sh\n").expect("write file");
    let mut perms = std::fs::metadata(&path).expect("metadata").permissions();
    perms.set_mode(mode);
    std::fs::set_permissions(&path, perms).expect("chmod");
    path.to_string_lossy().into_owned()
}

fn assert_scoped_launch_err(desktop_id: &str, program: &str, displays: &Displays, expected: &str) {
    let err = spawn_desktop_app_scoped(
        desktop_id,
        AppCommand {
            program,
            args: &[],
            terminal: false,
            configured_terminal: None,
        },
        displays,
    )
    .expect_err("invalid executable must fail");
    assert!(
        err.contains(expected),
        "expected error containing `{expected}`, got `{err}`"
    );
}

#[test]
fn scoped_desktop_app_launch_rejects_missing_or_non_executable_targets() {
    let displays = Displays {
        wayland_display: Some("wayland-test".to_owned()),
        xwayland_display: None,
    };
    let missing_path = "/nonexistent/kylver-issue-456-missing-bin";
    assert_scoped_launch_err(
        "org.example.MissingBin",
        missing_path,
        &displays,
        missing_path,
    );

    let tmp = tempfile::tempdir().expect("tempdir");
    let non_exec_str = write_script_with_mode(tmp.path(), "not-executable", 0o644);
    assert_scoped_launch_err(
        "org.example.NonExec",
        &non_exec_str,
        &displays,
        "not executable",
    );

    let missing_cmd = "kylver_nonexistent_cmd_issue_456";
    assert_scoped_launch_err(
        "org.example.MissingCmd",
        missing_cmd,
        &displays,
        missing_cmd,
    );

    if !rustix::process::geteuid().is_root() {
        let other_exec_str = write_script_with_mode(tmp.path(), "other-only-exec", 0o001);
        assert_scoped_launch_err(
            "org.example.OtherExec",
            &other_exec_str,
            &displays,
            "not executable",
        );
    }
}

#[test]
fn scoped_command_builds_systemd_scope_and_annotator_reports_missing_binary() {
    let displays = Displays {
        wayland_display: Some("wayland-test".to_owned()),
        xwayland_display: None,
    };
    for label in ["kylver-settings", "annotator", "command"] {
        let cmd = launch::build_scoped_desktop_app_command(
            label,
            AppCommand {
                program: "/usr/bin/true",
                args: &["--flag".to_owned()],
                terminal: false,
                configured_terminal: None,
            },
            &displays,
            true,
        )
        .expect("build scoped command");
        assert_eq!(cmd.get_program(), "systemd-run");
        let argv: Vec<String> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(&argv[..4], ["--user", "--scope", "--quiet", "--collect"]);
        assert!(argv[4].starts_with(&format!("--unit=app-kylver-{label}-")));
        assert_eq!(&argv[5..], ["--", "/usr/bin/true", "--flag"]);
    }

    let err = launch::spawn_annotator("kylver_nonexistent_annotator_bin", &[], &displays)
        .expect_err("missing annotator must fail");
    assert!(
        err.contains("is not installed"),
        "expected annotator missing message, got: {err}"
    );
}
