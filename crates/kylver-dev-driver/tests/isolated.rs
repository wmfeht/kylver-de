// SPDX-License-Identifier: MIT

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use kylver_core::WorkspaceKey;
use serde_json::{Value, json};

const DRIVER: &str = env!("CARGO_BIN_EXE_kylver-dev-driver");

#[test]
fn isolated_compositor_round_trip() {
    if !Path::new(DRIVER).with_file_name("kylver").is_file() {
        let status = Command::new(env!("CARGO"))
            .args(["build", "-p", "kylver"])
            .status()
            .expect("build compositor");
        assert!(status.success());
    }
    let mut child = Command::new(DRIVER)
        .args(["--isolated", "--stdio"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("driver");
    let mut input = child.stdin.take().expect("stdin");
    let mut output = BufReader::new(child.stdout.take().expect("stdout"));
    let mut send = |value: Value| {
        writeln!(input, "{value}").expect("write");
        let mut line = String::new();
        output.read_line(&mut line).expect("read");
        let data: Value = serde_json::from_str(&line).expect("JSONL");
        assert_eq!(data["id"], value["id"]);
        data
    };
    let hello = send(
        json!({"id":1,"op":"hello","version":1,"request":["inspect","window_manage","desktop_manage"]}),
    );
    assert_eq!(hello["environment"], "isolated", "{hello}");
    assert_eq!(hello["max_outcome_strength"], "committed");
    assert_eq!(
        send(json!({"id":2,"op":"desktop.snapshot","require_strength":"composited"}))["error"]["code"],
        "unsupported"
    );
    let snapshot = send(json!({"id":3,"op":"desktop.snapshot"}));
    assert_eq!(snapshot["windows"].as_array().expect("windows").len(), 2);
    let output = &snapshot["outputs"][0]["ref"];
    let target = &snapshot["windows"][0]["ref"];
    assert_eq!(
        send(json!({"id":4,"op":"window.manage","action":"focus","request_id":"missing"}))["error"]
            ["code"],
        "invalid_argument"
    );
    let focus = send(
        json!({"id":5,"op":"window.manage","action":"focus","window":target,"request_id":"focus","observe_after":"desktop"}),
    );
    assert_eq!(focus["observation"]["focused_window"], *target, "{focus}");
    for layout in ["dwindle", "scroll", "floating", "master"] {
        let change = json!({"id":6,"op":"desktop.manage","request_id":layout,"action":"set_layout","output":output,"layout":layout,"observe_after":"desktop"});
        let result = send(change.clone());
        assert_eq!(
            result["observation"]["outputs"][0]["active_layout"],
            format!("kylver.{layout}"),
            "{result}"
        );
        assert_eq!(send(change), result);
    }
    assert_matching_refusals(&mut send, output, target);
    assert_strength_preflight(&mut send, output);
    assert_stashed_focus_refused(&mut send, target);
    close_fixture(&mut send, target, &snapshot["windows"][1]["ref"]);
    for dry in [true, false] {
        let change = send(
            json!({"id":7,"op":"desktop.manage","request_id":format!("switch-{dry}"),"action":"switch_workspace","output":output,"workspace":2,"observe_after":"desktop","dry_run":dry}),
        );
        assert_eq!(
            change["observation"]["outputs"][0]["active_workspace"],
            if dry { 1 } else { 2 },
            "{change}"
        );
    }
    drop(input);
    assert!(child.wait().expect("driver exit").success());
}

fn assert_matching_refusals(send: &mut impl FnMut(Value) -> Value, output: &Value, target: &Value) {
    for dry in [true, false] {
        let unstash = send(json!({
            "id":8, "op":"window.manage", "request_id":format!("unstash-{dry}"),
            "action":"unstash", "window":target, "dry_run":dry
        }));
        assert_eq!(unstash["error"]["code"], "blocked", "{unstash}");
        let switch = send(json!({
            "id":9, "op":"desktop.manage", "request_id":format!("invalid-workspace-{dry}"),
            "action":"switch_workspace", "output":output, "workspace":WorkspaceKey::MAX_INDEX + 1, "dry_run":dry
        }));
        assert_eq!(switch["error"]["code"], "invalid_argument", "{switch}");
    }
}

fn assert_strength_preflight(send: &mut impl FnMut(Value) -> Value, output: &Value) {
    let mut switch = json!({
        "id":10, "op":"desktop.manage", "request_id":"strength", "require_strength":"committed",
        "action":"switch_workspace", "output":output, "workspace":2
    });
    assert_eq!(send(switch.clone())["error"]["code"], "unsupported");
    switch["require_strength"] = json!("accepted");
    assert_eq!(send(switch)["error"]["code"], "request_conflict");
    let current = send(json!({"id":11,"op":"desktop.snapshot","require_strength":"committed"}));
    assert_eq!(current["outputs"][0]["active_workspace"], 1, "{current}");
}

fn assert_stashed_focus_refused(send: &mut impl FnMut(Value) -> Value, target: &Value) {
    let stash = send(json!({
        "id":14, "op":"window.manage", "request_id":"stash", "action":"stash", "window":target
    }));
    assert_eq!(stash["status"], "accepted", "{stash}");
    for dry in [true, false] {
        let focus = send(json!({
            "id":15, "op":"window.manage", "request_id":format!("focus-stashed-{dry}"),
            "action":"focus", "window":target, "dry_run":dry
        }));
        assert_eq!(focus["error"]["code"], "blocked", "{focus}");
    }
    let restore = send(json!({
        "id":16, "op":"window.manage", "request_id":"restore", "action":"unstash", "window":target
    }));
    assert_eq!(restore["status"], "accepted", "{restore}");
}

fn close_fixture(send: &mut impl FnMut(Value) -> Value, target: &Value, remaining: &Value) {
    let close = send(json!({
        "id":12, "op":"window.manage", "request_id":"close", "require_strength":"accepted",
        "action":"close", "window":target
    }));
    assert_eq!(close["status"], "accepted", "{close}");
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let current = send(json!({"id":13,"op":"desktop.snapshot"}));
        let windows = current["windows"].as_array().expect("windows");
        if windows.len() == 1 {
            assert_eq!(windows[0]["ref"], *remaining);
            break;
        }
        assert!(
            Instant::now() < deadline,
            "fixture remained open: {current}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}
