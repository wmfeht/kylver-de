// SPDX-License-Identifier: MIT

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use kylver_core::MAX_OVERVIEW_FILTER_CHARS;
use serde_json::{Value, json};

const DRIVER: &str = env!("CARGO_BIN_EXE_kylver-dev-driver");

fn session(grants: &[&str], run: impl FnOnce(&mut dyn FnMut(Value) -> Value)) {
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
    let hello = send(json!({"id":1,"op":"hello","version":1,"request":grants}));
    assert_eq!(hello["environment"], "isolated", "{hello}");
    run(&mut send);
    drop(input);
    assert!(child.wait().expect("driver exit").success());
}

fn action(id: &str, name: &str) -> Value {
    json!({"id":id,"request_id":id,"op":"desktop.manage","action":format!("overview.{name}"),"observe_after":"desktop"})
}

fn filter(id: &str, value: &str) -> Value {
    let mut cmd = action(id, "set_filter");
    cmd["filter"] = json!(value);
    cmd
}

fn movement(id: &str, direction: &str) -> Value {
    let mut cmd = action(id, "move_selection");
    cmd["direction"] = json!(direction);
    cmd
}

#[test]
fn isolated_overview_uses_window_references() {
    session(&["inspect", "desktop_manage"], |send| {
        let open = send(action("open", "open"));
        let state = &open["observation"];
        assert_eq!(state["overview"], true, "{open}");
        let windows = state["windows"].as_array().expect("windows");
        assert_eq!(windows.len(), 2);
        let target = &windows
            .iter()
            .find(|w| w["app_id"] == "org.kylver.Fixture1")
            .expect("first")["ref"];
        let mut dry = filter("dry", "Fixture1");
        dry["dry_run"] = json!(true);
        let rehearsal = send(dry);
        assert_eq!(rehearsal["delivered"], false);
        assert_eq!(
            rehearsal["observation"]["overview_state"],
            state["overview_state"]
        );
        let one = send(filter("one", "Fixture1"));
        let selection = &one["observation"]["overview_state"];
        assert_eq!(
            selection,
            &json!({"filter":"Fixture1","visible_windows":[target],"selected_window":target}),
            "{one}"
        );

        let both = send(filter("all", "Fixture"));
        let row = &both["observation"]["overview_state"];
        let visible = row["visible_windows"].as_array().expect("visible");
        assert_eq!(visible.len(), 2);
        assert!(windows.iter().all(|w| visible.contains(&w["ref"])));
        let (direction, next) = if row["selected_window"] == visible[0] {
            ("right", &visible[1])
        } else {
            ("left", &visible[0])
        };
        let command = movement("move", direction);
        let moved = send(command.clone());
        assert_eq!(
            &moved["observation"]["overview_state"]["selected_window"], next,
            "{moved}"
        );
        let unmatched = send(filter("empty", "missing"));
        let empty = &unmatched["observation"]["overview_state"];
        assert_eq!(empty["visible_windows"], json!([]));
        assert!(empty["selected_window"].is_null());
        assert_eq!(send(command), moved);
        assert_eq!(
            send(filter("move", "Fixture2"))["error"]["code"],
            "request_conflict"
        );
        assert_eq!(
            &send(json!({"id":3,"op":"desktop.snapshot"}))["overview_state"],
            empty
        );
        let cleared = send(filter("clear", ""));
        assert_eq!(cleared["observation"]["overview_state"]["filter"], "");
        let closed = send(action("close", "close"));
        assert_eq!(closed["observation"]["overview"], false);
        assert!(closed["observation"]["overview_state"].is_null());
    });
}

#[test]
fn isolated_overview_preflight() {
    session(&["inspect", "desktop_manage", "window_manage"], |send| {
        let mut dry = movement("dry", "up");
        dry["dry_run"] = json!(true);
        for cmd in [dry, movement("down", "down"), filter("blocked", "Fixture")] {
            assert_eq!(send(cmd)["error"]["code"], "blocked");
        }
        assert_eq!(send(action("open", "open"))["status"], "accepted");
        let mut extra = filter("extra", "foo");
        extra["output"] = Value::Null;
        let mut wrong = movement("wrong", "left");
        wrong["op"] = json!("window.manage");
        let mut stray = action("stray", "close");
        stray["filter"] = json!("foo");
        for cmd in [
            extra,
            wrong,
            stray,
            movement("invalid", "back"),
            action("missing", "set_filter"),
            filter("long", &"é".repeat(MAX_OVERVIEW_FILTER_CHARS + 1)),
            filter("control", "A\nB"),
            filter("space", " leading"),
        ] {
            let reply = send(cmd);
            assert_eq!(reply["error"]["code"], "invalid_argument", "{reply}");
        }
        assert_eq!(
            send(action("refuse", "confirm_pull"))["error"]["code"],
            "unsupported"
        );
        let state = send(json!({"id":3,"op":"desktop.snapshot"}));
        assert_eq!(state["overview"], true);
        assert_eq!(state["overview_state"]["filter"], "");
    });
    session(&["inspect"], |send| {
        assert_eq!(send(filter("denied", "Fixture"))["error"]["code"], "denied");
    });
    session(&["desktop_manage"], |send| {
        assert_eq!(send(action("read", "open"))["error"]["code"], "denied");
        let mut blind = movement("blind", "up");
        blind["observe_after"] = json!("none");
        assert_eq!(send(blind)["error"]["code"], "blocked");
    });
}
