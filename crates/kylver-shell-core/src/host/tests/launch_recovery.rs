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

#[test]
fn host_reports_app_command_and_missing_file_outcomes_without_stale_overwrite() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let paths = kylver_services::ServicePaths::in_dir(tmp.path());
    let hub = ServiceHub::with_paths(paths);
    let (mut runtime, mut event_loop, commands) =
        setup_launch_test_host(hub.clone(), tmp.path().join("stay-awake"));

    runtime.handle_action(ShellAction::LaunchApp {
        program: "kylver-definitely-missing-binary-435".to_owned(),
        args: Vec::new(),
        terminal: false,
    });
    drive_until_commands(&mut event_loop, &mut runtime, &commands, 1);
    let app_fail =
        parse_recorded_payload(&commands.lock().expect("commands lock"), 0, "launch-result");
    assert_eq!(app_fail["kind"], "app");
    assert_eq!(app_fail["ok"], false);
    assert_eq!(app_fail["missing_file"], false);

    runtime.handle_action(ShellAction::RunCommand {
        command: "kylver-definitely-missing-cmd-435".to_owned(),
        terminal: false,
    });
    drive_until_commands(&mut event_loop, &mut runtime, &commands, 2);
    let cmd_fail =
        parse_recorded_payload(&commands.lock().expect("commands lock"), 1, "launch-result");
    assert_eq!(cmd_fail["kind"], "command");
    assert_eq!(cmd_fail["ok"], false);
    assert!(hub.snapshot().launcher.command_history.is_empty());

    let missing_file = tmp.path().join("deleted.md");
    runtime.handle_action(ShellAction::OpenFile(
        missing_file.to_string_lossy().into_owned(),
    ));
    drive_until_commands(&mut event_loop, &mut runtime, &commands, 3);
    let file_fail =
        parse_recorded_payload(&commands.lock().expect("commands lock"), 2, "launch-result");
    assert_eq!(file_fail["kind"], "file");
    assert_eq!(file_fail["ok"], false);
    assert_eq!(file_fail["missing_file"], true);

    runtime.handle_action(ShellAction::RunCommand {
        command: "true".to_owned(),
        terminal: false,
    });
    drive_until_commands(&mut event_loop, &mut runtime, &commands, 4);
    let cmd_ok =
        parse_recorded_payload(&commands.lock().expect("commands lock"), 3, "launch-result");
    assert_eq!(cmd_ok["kind"], "command");
    assert_eq!(cmd_ok["ok"], true);
    assert_eq!(hub.snapshot().launcher.command_history.entries.len(), 1);

    runtime.handle_launch_outcome(LaunchOutcome::Launch(LaunchResult {
        seq: runtime.launch_seq.wrapping_sub(1),
        kind: "command",
        target: "true".to_owned(),
        terminal: false,
        error: Some("stale".to_owned()),
        missing_file: false,
    }));
    assert_eq!(commands.lock().expect("commands lock").len(), 4);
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
    assert_eq!(empty["completed"], true);
    assert_eq!(empty["apps"], 0);
    assert_eq!(empty["recent"], 0);
    assert_eq!(empty["recent_status"], "empty");
    assert_eq!(commands.lock().expect("commands lock").len(), 1);

    std::fs::create_dir_all(&xbel_path).expect("create unreadable xbel dir");
    let err = runtime
        .handle_launcher_refresh()
        .expect_err("unavailable xbel must fail");
    assert!(
        err.contains("recently-used.xbel"),
        "unexpected error: {err}"
    );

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
}
