// SPDX-License-Identifier: MIT

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};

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
