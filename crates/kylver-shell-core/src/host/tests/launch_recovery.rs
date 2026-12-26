// SPDX-License-Identifier: MIT

use super::*;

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

fn setup_launch_test_host(
    hub: ServiceHub,
    stay_awake: PathBuf,
) -> (
    HostRuntime<MockHostTransport>,
    EventLoop<'static, HostRuntime<MockHostTransport>>,
    RecordedCommands,
) {
    let (mut runtime, _records) = new_test_host_with_hub(hub, DisplayCutouts::empty(), stay_awake);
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
    let (reply_tx, reply_rx): (Sender<LaunchOutcome>, Channel<LaunchOutcome>) = channel::channel();
    runtime.launch_reply_tx = Some(reply_tx);
    let event_loop: EventLoop<'static, HostRuntime<MockHostTransport>> =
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
    (runtime, event_loop, commands)
}

fn parse_recorded_payload(
    recorded: &[(String, Vec<String>)],
    idx: usize,
    expected_action: &str,
) -> serde_json::Value {
    assert_eq!(recorded[idx].0, expected_action);
    serde_json::from_str(&recorded[idx].1[0]).expect("parse payload json")
}

#[track_caller]
fn assert_non_empty_error(payload: &serde_json::Value) {
    assert!(
        payload["error"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty()),
        "expected non-empty error string in payload: {payload}"
    );
}

struct TestLaunchHost {
    hub: ServiceHub,
    runtime: HostRuntime<MockHostTransport>,
    event_loop: EventLoop<'static, HostRuntime<MockHostTransport>>,
    commands: RecordedCommands,
}

impl TestLaunchHost {
    fn new(hub: ServiceHub, stay_awake: PathBuf) -> Self {
        let (runtime, event_loop, commands) = setup_launch_test_host(hub.clone(), stay_awake);
        Self {
            hub,
            runtime,
            event_loop,
            commands,
        }
    }

    fn dispatch(&mut self, action: ShellAction, idx: usize) -> serde_json::Value {
        self.runtime.handle_action(action);
        drive_until_commands(
            &mut self.event_loop,
            &mut self.runtime,
            &self.commands,
            idx + 1,
        );
        parse_recorded_payload(
            &self.commands.lock().expect("commands lock"),
            idx,
            "launch-result",
        )
    }
}

#[track_caller]
fn assert_launch_outcome(
    payload: &serde_json::Value,
    expected_kind: &str,
    expected_terminal: bool,
    expected_missing_file: Option<bool>,
) {
    let expect_ok = expected_missing_file.is_none();
    assert_eq!(
        (
            payload["kind"].as_str(),
            payload["terminal"].as_bool(),
            payload["ok"].as_bool(),
        ),
        (
            Some(expected_kind),
            Some(expected_terminal),
            Some(expect_ok)
        )
    );
    if let Some(missing) = expected_missing_file {
        assert_eq!(payload["missing_file"].as_bool(), Some(missing));
        assert_non_empty_error(payload);
    } else {
        assert!(payload["error"].is_null(), "unexpected error: {payload}");
    }
}

#[test]
fn host_reports_app_command_and_missing_file_outcomes_without_stale_overwrite() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let hub = ServiceHub::with_paths(kylver_services::ServicePaths::in_dir(tmp.path()));
    let mut host = TestLaunchHost::new(hub, tmp.path().join("stay-awake"));

    let app_fail = host.dispatch(
        ShellAction::LaunchApp {
            program: "kylver-definitely-missing-binary-435".to_owned(),
            args: Vec::new(),
            terminal: false,
            desktop_id: Some("missing".to_owned()),
        },
        0,
    );
    assert_launch_outcome(&app_fail, "app", false, Some(false));

    let app_ok = host.dispatch(
        ShellAction::LaunchApp {
            program: "true".to_owned(),
            args: Vec::new(),
            terminal: false,
            desktop_id: Some("true".to_owned()),
        },
        1,
    );
    assert_launch_outcome(&app_ok, "app", false, None);

    let cmd_fail = host.dispatch(
        ShellAction::RunCommand {
            command: "kylver-definitely-missing-cmd-435".to_owned(),
            terminal: false,
        },
        2,
    );
    assert_launch_outcome(&cmd_fail, "command", false, Some(false));
    assert!(host.hub.snapshot().launcher.command_history.is_empty());

    let missing_file = tmp.path().join("deleted.md");
    let file_fail = host.dispatch(
        ShellAction::OpenFile(missing_file.to_string_lossy().into_owned()),
        3,
    );
    assert_launch_outcome(&file_fail, "file", false, Some(true));

    let cmd_ok = host.dispatch(
        ShellAction::RunCommand {
            command: "true".to_owned(),
            terminal: false,
        },
        4,
    );
    assert_launch_outcome(&cmd_ok, "command", false, None);
    assert_eq!(
        host.hub.snapshot().launcher.command_history.entries.len(),
        1
    );

    host.runtime
        .handle_launch_outcome(LaunchOutcome::Launch(LaunchResult {
            seq: host.runtime.launch_seq.wrapping_sub(1),
            kind: "command",
            target: "true".to_owned(),
            terminal: false,
            error: Some("stale".to_owned()),
            missing_file: false,
        }));
    assert_eq!(host.commands.lock().expect("commands lock").len(), 5);
}

fn setup_injected_launch_host(
    tmp: &tempfile::TempDir,
) -> (TestLaunchHost, Arc<Mutex<Result<(), String>>>) {
    let hub = ServiceHub::with_paths(kylver_services::ServicePaths::in_dir(tmp.path()));
    let mut host = TestLaunchHost::new(hub, tmp.path().join("stay-awake-injected"));
    let next_result: Arc<Mutex<Result<(), String>>> = Arc::new(Mutex::new(Ok(())));
    let next_result_cb = Arc::clone(&next_result);
    host.runtime.launch_override = Some(Arc::new(move |_kind, _target, _terminal| {
        next_result_cb.lock().expect("result lock").clone()
    }));
    (host, next_result)
}

#[test]
fn host_reports_terminal_app_and_command_outcomes_via_injected_spawner() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let (mut host, next_result) = setup_injected_launch_host(&tmp);

    *next_result.lock().expect("result lock") = Err("no terminal emulator".to_owned());
    let term_app_fail = host.dispatch(
        ShellAction::LaunchApp {
            program: "btop".to_owned(),
            args: Vec::new(),
            terminal: true,
            desktop_id: Some("btop".to_owned()),
        },
        0,
    );
    assert_launch_outcome(&term_app_fail, "app", true, Some(false));

    *next_result.lock().expect("result lock") = Ok(());
    let term_app_ok = host.dispatch(
        ShellAction::LaunchApp {
            program: "btop".to_owned(),
            args: Vec::new(),
            terminal: true,
            desktop_id: Some("btop".to_owned()),
        },
        1,
    );
    assert_launch_outcome(&term_app_ok, "app", true, None);

    *next_result.lock().expect("result lock") = Err("terminal exited".to_owned());
    let term_cmd_fail = host.dispatch(
        ShellAction::RunCommand {
            command: "htop".to_owned(),
            terminal: true,
        },
        2,
    );
    assert_launch_outcome(&term_cmd_fail, "command", true, Some(false));
    assert!(host.hub.snapshot().launcher.command_history.is_empty());

    *next_result.lock().expect("result lock") = Ok(());
    let term_cmd_ok = host.dispatch(
        ShellAction::RunCommand {
            command: "htop".to_owned(),
            terminal: true,
        },
        3,
    );
    assert_launch_outcome(&term_cmd_ok, "command", true, None);
    assert_eq!(
        host.hub.snapshot().launcher.command_history.entries.len(),
        1
    );
}

#[test]
fn host_reports_existing_file_outcomes_via_injected_spawner() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let (mut host, next_result) = setup_injected_launch_host(&tmp);
    let existing_file = tmp.path().join("present.md");
    std::fs::write(&existing_file, "# present\n").expect("write existing file");
    let existing_path = existing_file.to_string_lossy().into_owned();

    *next_result.lock().expect("result lock") = Err("xdg-open failed".to_owned());
    let file_fail = host.dispatch(ShellAction::OpenFile(existing_path.clone()), 0);
    assert_launch_outcome(&file_fail, "file", false, Some(false));

    *next_result.lock().expect("result lock") = Ok(());
    let file_ok = host.dispatch(ShellAction::OpenFile(existing_path), 1);
    assert_launch_outcome(&file_ok, "file", false, None);
}

#[test]
fn host_open_file_non_not_found_metadata_error_is_not_missing() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let hub = ServiceHub::with_paths(kylver_services::ServicePaths::in_dir(tmp.path()));
    let mut host = TestLaunchHost::new(hub, tmp.path().join("stay-awake-enotdir"));
    let blocker = tmp.path().join("not-a-dir");
    std::fs::write(&blocker, "file").expect("write blocker file");
    let child_path = blocker.join("child.md");

    let file_fail = host.dispatch(
        ShellAction::OpenFile(child_path.to_string_lossy().into_owned()),
        0,
    );
    assert_launch_outcome(&file_fail, "file", false, Some(false));

    let (not_found_msg, not_found_missing) = crate::host::launcher::classify_file_metadata_error(
        "/tmp/missing.md",
        &std::io::Error::from(std::io::ErrorKind::NotFound),
    );
    assert!(not_found_missing);
    assert!(not_found_msg.contains("does not exist"));

    let (perm_msg, perm_missing) = crate::host::launcher::classify_file_metadata_error(
        "/tmp/secret.md",
        &std::io::Error::from(std::io::ErrorKind::PermissionDenied),
    );
    assert!(!perm_missing);
    assert!(perm_msg.contains("cannot access"));
}

#[test]
fn host_remove_recent_file_reports_failure_and_success() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let mut paths = kylver_services::ServicePaths::in_dir(tmp.path());
    let dir_xbel = tmp.path().join("xbel-dir");
    std::fs::create_dir(&dir_xbel).expect("create dir xbel");
    paths.recent_xbel = Some(dir_xbel);
    let fail_hub = ServiceHub::with_paths(paths);
    let (mut runtime, mut event_loop, commands) =
        setup_launch_test_host(fail_hub, tmp.path().join("stay-awake-fail"));

    let target = tmp.path().join("gone.txt");
    runtime.handle_action(ShellAction::RemoveRecentFile(
        target.to_string_lossy().into_owned(),
    ));
    drive_until_commands(&mut event_loop, &mut runtime, &commands, 1);
    let fail_payload = parse_recorded_payload(
        &commands.lock().expect("commands lock"),
        0,
        "remove-recent-result",
    );
    assert_eq!(fail_payload["ok"], false);
    assert_eq!(fail_payload["removed"], false);
    assert_non_empty_error(&fail_payload);

    let ok_dir = tempfile::TempDir::new().expect("ok tempdir");
    let ok_paths = kylver_services::ServicePaths::in_dir(ok_dir.path());
    let xbel_path = ok_paths.recent_xbel.clone().expect("xbel path");
    std::fs::create_dir_all(xbel_path.parent().expect("xbel parent")).expect("mkdir data");
    std::fs::write(
        &xbel_path,
        format!(
            "<xbel>\n  <bookmark href=\"file://{}\" modified=\"2026-12-02T17:50:00Z\"/>\n</xbel>\n",
            target.display()
        ),
    )
    .expect("write xbel");
    let ok_hub = ServiceHub::with_paths(ok_paths);
    let (mut ok_rt, mut ok_loop, ok_commands) =
        setup_launch_test_host(ok_hub, ok_dir.path().join("stay-awake-ok"));
    ok_rt.handle_action(ShellAction::RemoveRecentFile(
        target.to_string_lossy().into_owned(),
    ));
    drive_until_commands(&mut ok_loop, &mut ok_rt, &ok_commands, 1);
    let ok_payload = parse_recorded_payload(
        &ok_commands.lock().expect("commands lock"),
        0,
        "remove-recent-result",
    );
    assert_eq!(ok_payload["ok"], true);
    assert_eq!(ok_payload["removed"], true);
    assert!(
        !std::fs::read_to_string(&xbel_path)
            .expect("read")
            .contains("gone.txt")
    );
}

#[test]
fn host_launcher_refresh_distinguishes_empty_success_from_rescan_failure() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let paths = kylver_services::ServicePaths::in_dir(tmp.path());
    let xbel_path = paths.recent_xbel.clone().expect("xbel path");
    let pins_path = paths.pins.clone().expect("pins path");
    let hub = ServiceHub::with_paths(paths);
    let (mut runtime, _loop, commands) = setup_launch_test_host(hub, tmp.path().join("stay-awake"));

    let empty = runtime.handle_launcher_refresh().expect("empty refresh ok");
    assert_eq!(
        (
            empty["completed"].as_bool(),
            empty["apps"].as_u64(),
            empty["recent"].as_u64(),
            empty["recent_status"].as_str(),
        ),
        (Some(true), Some(0), Some(0), Some("empty"))
    );
    assert_eq!(commands.lock().expect("commands lock").len(), 1);

    std::fs::create_dir_all(&xbel_path).expect("create unreadable xbel dir");
    let err = runtime
        .handle_launcher_refresh()
        .expect_err("unavailable xbel must fail");
    assert!(
        err.contains("recently-used.xbel"),
        "unexpected error: {err}"
    );
    assert_eq!(commands.lock().expect("commands lock").len(), 1);

    std::fs::remove_dir(&xbel_path).expect("remove dir");
    std::fs::create_dir_all(pins_path.parent().expect("pins parent")).expect("mkdir pins parent");
    std::fs::write(&pins_path, "not valid = [toml").expect("write malformed pins");
    let pins_err = runtime
        .handle_launcher_refresh()
        .expect_err("malformed pins must fail");
    assert!(
        pins_err.contains("pins.toml"),
        "unexpected error: {pins_err}"
    );
    assert_eq!(commands.lock().expect("commands lock").len(), 1);

    std::fs::remove_file(&pins_path).expect("remove malformed pins");
    let bad_app_dir = tmp.path().join("not-a-dir");
    std::fs::write(&bad_app_dir, "file").expect("write file as app dir");
    let mut bad_paths = kylver_services::ServicePaths::in_dir(tmp.path());
    bad_paths.app_dirs = vec![bad_app_dir.clone()];
    let bad_hub = ServiceHub::with_paths(bad_paths);
    let (mut bad_rt, _bad_loop, bad_cmds) =
        setup_launch_test_host(bad_hub, tmp.path().join("stay-awake-bad-app-dir"));
    let app_dir_err = bad_rt
        .handle_launcher_refresh()
        .expect_err("unreadable app dir must fail");
    assert!(
        app_dir_err.contains(&bad_app_dir.display().to_string()),
        "unexpected error: {app_dir_err}"
    );
    assert!(bad_cmds.lock().expect("commands lock").is_empty());
}
