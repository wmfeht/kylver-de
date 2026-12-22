// SPDX-License-Identifier: MIT

mod application;

use std::time::{Duration, Instant};

use application::{POLL, Session, input};
use serde_json::{Value, json};

impl Session {
    fn open(grants: &[&str]) -> Self {
        Self::with_app(grants, &["--app", "zenity"])
    }

    fn result(&mut self) -> Value {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let mut state = self.send(json!({"op":"desktop.snapshot"}));
            assert_eq!(state["ok"], true, "{state}");
            if state["application"]["status"] != "running" {
                return state["application"].take();
            }
            assert!(Instant::now() < deadline, "Zenity never exited");
            std::thread::sleep(POLL);
        }
    }
}

fn verify_refusals(session: &mut Session, target: &Value, other: &Value) {
    let stray = input("wrong", other, json!([{"text":"wrong"}]));
    assert_eq!(session.send(stray)["error"]["code"], "denied");
    let invalid = input(
        "tail",
        target,
        json!([{"text":"invalid"},{"key":"Enter","mods":["super"]}]),
    );
    assert_eq!(session.send(invalid)["error"]["code"], "unsupported");
    let mut dry = input("dry", target, json!([{"text":"dry"},{"key":"Enter"}]));
    dry["dry_run"] = true.into();
    let outcome = session.send(dry);
    assert_eq!(outcome["status"], "rehearsed", "{outcome}");
    assert_eq!(outcome["delivered"], false);
}

#[test]
#[ignore = "requires Zenity and Bubblewrap, run mise run test-zenity"]
fn zenity_receives_exact_text_once() {
    let mut session = Session::open(&["inspect", "window_manage", "foreground_input"]);
    let state = session.send(json!({"op":"desktop.snapshot"}));
    let target = &state["application"]["window"];
    let windows = state["windows"].as_array().expect("windows");
    let find = |app: &str| {
        &windows
            .iter()
            .find(|w| w["app_id"] == app)
            .expect("mapped window")["ref"]
    };
    assert_eq!(target, find("zenity"));
    let focused = session.focus(target);
    verify_refusals(&mut session, target, find("org.kylver.Fixture1"));

    let mut typing = input(
        "type",
        target,
        json!([{"text":"Kylver 42x"},{"key":"Backspace"}]),
    );
    typing["expect_focus"] = target.clone();
    typing["expected_revision"] = focused["structural_revision"].clone();
    for _ in 0..2 {
        let reply = session.send(typing.clone());
        assert_eq!(reply["status"], "accepted", "{reply}");
    }
    let submit = input(
        "submit",
        target,
        json!([{"text":" works!"},{"key":"Enter"}]),
    );
    assert_eq!(session.send(submit.clone())["status"], "accepted");
    let result = session.result();
    assert_eq!(result["window"], *target);
    assert_eq!(result["status"], "submitted", "{result}");
    assert_eq!(result["text"], "Kylver 42 works!");
    assert_eq!(session.send(submit)["status"], "accepted");
    println!("Zenity submitted {}", result["text"]);
}

#[test]
#[ignore = "requires Zenity and Bubblewrap, run mise run test-zenity"]
fn zenity_requires_input_grant() {
    let mut session = Session::open(&["inspect", "window_manage"]);
    let state = session.send(json!({"op":"desktop.snapshot"}));
    let target = &state["application"]["window"];
    session.focus(target);
    let request = input("deny", target, json!([{"key":"Enter"}]));
    assert_eq!(session.send(request)["error"]["code"], "denied");
    let state = session.send(json!({"op":"desktop.snapshot"}));
    assert_eq!(state["application"]["status"], "running");
}

#[test]
#[ignore = "requires Zenity and Bubblewrap, run mise run test-zenity"]
fn zenity_discards_cancelled_text() {
    let mut session = Session::open(&["inspect", "window_manage", "foreground_input"]);
    let state = session.send(json!({"op":"desktop.snapshot"}));
    let target = &state["application"]["window"];
    session.focus(target);
    let cancel = input("cancel", target, json!([{"text":"draft"},{"key":"Escape"}]));
    assert_eq!(session.send(cancel)["status"], "accepted");
    let result = session.result();
    assert_eq!(result["status"], "cancelled", "{result}");
    assert!(result.get("text").is_none());
}

#[test]
#[ignore = "requires Zenity and Bubblewrap, run mise run test-zenity"]
fn zenity_via_operator_executable_keeps_arguments_and_output_private() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().expect("launcher directory");
    let path = root.path().join("launcher");
    fs::write(root.path().join("sibling"), "outside the sandbox").expect("sibling");
    fs::write(
        &path,
        r#"#!/bin/sh
# SPDX-License-Identifier: MIT
set -eu
test "$#" = 2
test "$1" = "--entry"
test "$2" = "a b"
test "$HOME" = /tmp
test ! -e /app/sibling
test -f /tmp/Demo/Projects/Notes.txt
test ! -w /tmp/Demo/Projects/Notes.txt
exec /usr/bin/zenity "$1" --text "$2"
"#,
    )
    .expect("launcher");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).expect("mode");
    let mut session = Session::with_app(
        &["inspect", "window_manage", "foreground_input"],
        &[
            "--clients",
            "0",
            "--app-exec",
            path.to_str().expect("launcher path"),
            "--app-arg=--entry",
            "--app-arg",
            "a b",
            "--demo-files",
        ],
    );
    let state = session.send(json!({"op":"desktop.snapshot"}));
    assert_eq!(state["windows"].as_array().expect("windows").len(), 1);
    assert!(state["application"]["title"].is_string());
    let target = &state["application"]["window"];
    session.focus(target);
    let submit = input(
        "submit",
        target,
        json!([{"text":"private"},{"key":"Enter"}]),
    );
    assert_eq!(session.send(submit)["status"], "accepted");
    let result = session.result();
    assert_eq!(result["status"], "exited", "{result}");
    assert!(result.get("text").is_none());
}
