// SPDX-License-Identifier: MIT

mod application;

#[path = "zenity/group.rs"]
mod group;
#[path = "zenity/modal.rs"]
mod modal;

use std::time::{Duration, Instant};

use application::{POLL, Session, input};
use serde_json::{Value, json};

impl Session {
    fn wait_for_first_frame(&mut self, window: &Value) {
        // Layout can settle before GTK commits its first buffer.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let remaining = deadline
                .saturating_duration_since(Instant::now())
                .as_millis();
            assert!(remaining > 0, "no first frame for {window}");
            let state = self.send(
                json!({"op":"ui.wait","until":{"surface":window,"stable_ms":1},"timeout_ms":remaining}),
            );
            if state["ok"] == true {
                return;
            }
            assert_eq!(state["error"]["code"], "blocked", "{state}");
            std::thread::sleep(POLL);
        }
    }

    fn stable_surface(&mut self, window: &Value) -> Value {
        let state = self.send(
            json!({"op":"ui.wait","until":{"surface":window,"stable_ms":150},"timeout_ms":5000}),
        );
        assert_eq!(state["ok"], true, "{state}");
        state
    }

    fn focus_ready(&mut self, window: &Value) -> Value {
        self.focus(window);
        self.wait_for_first_frame(window);
        self.settle_window(window)
    }

    fn settle_window(&mut self, window: &Value) -> Value {
        let state = self.stable_surface(window);
        assert_eq!(state["focused_window"], *window, "{state}");
        let state = self.send(json!({"op":"ui.wait","until":{"settled":true},"timeout_ms":5000}));
        assert_eq!(state["focused_window"], *window, "{state}");
        assert_eq!(state["keyboard_owner"]["ref"], *window, "{state}");
        state
    }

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
    let focused = session.focus_ready(target);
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
    session.focus_ready(target);
    assert_eq!(
        session.send(json!({"op":"ui.screenshot","window":target}))["error"]["code"],
        "denied"
    );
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
    session.focus_ready(target);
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
test ! -e /tmp/Workspace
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
    session.focus_ready(target);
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

#[test]
#[ignore = "requires Zenity and Bubblewrap, run mise run test-zenity"]
fn zenity_window_capture_is_bound_to_the_focused_application() {
    use base64::prelude::*;
    let mut session = Session::open(&["inspect", "capture", "window_manage", "foreground_input"]);
    let scene = session.send(json!({"op":"desktop.snapshot"}));
    let window = &scene["application"]["window"];
    let other = scene["windows"]
        .as_array()
        .expect("windows")
        .iter()
        .find(|w| &w["ref"] != window)
        .expect("fixture");
    session.focus_ready(window);
    for (target, code) in [
        (other["ref"].clone(), "denied"),
        (json!("missing"), "stale_target"),
    ] {
        let denied = session.send(json!({"op":"ui.screenshot","window":target}));
        assert_eq!(denied["error"]["code"], code, "{denied}");
    }
    let full = session.send(json!({"op":"ui.screenshot","window":window}));
    assert_eq!(full["surface"], *window, "{full}");
    let first =
        session.send(json!({"op":"image.read","handle":full["image"]["handle"],"offset":0}));
    let png = BASE64_STANDARD
        .decode(first["data"].as_str().expect("base64"))
        .expect("PNG bytes");
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    let outside =
        session.send(json!({"op":"ui.screenshot","window":window,"region_px":[2048,0,1,1]}));
    assert_eq!(outside["error"]["code"], "invalid_argument", "{outside}");
    let preview =
        json!({"op":"ui.screenshot","surface":window,"delivery":"inline","max_width_px":160});
    let before = session.send(preview.clone());
    assert_eq!(before["size_px"][0], 160, "{before}");
    let typing = input("type", window, json!([{"text":"Screenshot"}]));
    assert_eq!(session.send(typing)["status"], "accepted");
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let after = session.send(preview.clone());
        let bytes = BASE64_STANDARD
            .decode(after["image"]["data"].as_str().expect("inline"))
            .expect("PNG bytes");
        assert_eq!(
            image::load_from_memory(&bytes).expect("valid PNG").width(),
            160
        );
        if after["image"]["data"] != before["image"]["data"]
            && after["frame_id"].as_u64() > before["frame_id"].as_u64()
        {
            break;
        }
        assert!(Instant::now() < deadline, "no new GTK frame");
        std::thread::sleep(POLL);
    }
    let close = input("cancel", window, json!([{"key":"Escape"}]));
    assert_eq!(session.send(close)["status"], "accepted");
    assert_eq!(session.result()["status"], "cancelled");
    assert_eq!(session.send(preview)["ok"], false);
}

#[test]
#[ignore = "requires Zenity, Bubblewrap, dbus-daemon and at-spi2-registryd, run mise run test-zenity"]
fn zenity_discovers_private_atspi_controls() {
    let mut session = Session::open(&["inspect", "window_manage", "foreground_input"]);
    let state = session.send(json!({"op":"desktop.snapshot"}));
    let window = &state["application"]["window"];
    let other = state["windows"]
        .as_array()
        .expect("windows")
        .iter()
        .find(|w| w["ref"] != *window)
        .expect("fixture");
    let denied = session.send(json!({"op":"ui.inspect","ref":other["ref"]}));
    assert_eq!(denied["error"]["code"], "denied");
    session.focus_ready(window);
    let typing = input("type", window, json!([{"text":"private draft"}]));
    assert_eq!(session.send(typing)["status"], "accepted");
    let deadline = Instant::now() + Duration::from_secs(4);
    let tree = loop {
        let reply = session.send(json!({"op":"ui.inspect","ref":window}));
        if reply["ok"] == true {
            break reply;
        }
        assert!(
            Instant::now() < deadline,
            "AT-SPI discovery failed: {reply}"
        );
        std::thread::sleep(POLL);
    };
    assert_eq!(tree["source"], "atspi");
    assert_eq!(tree["truncated"], false);
    assert!(!tree.to_string().contains("private draft"));
    assert!(
        tree["controls"]
            .as_array()
            .expect("controls")
            .iter()
            .any(|control| control["name"] == "Submit a message" && control["role"] == "text")
    );
    let limited = session.send(json!({"op":"ui.inspect","ref":window,"max_items":1}));
    assert_eq!(limited["truncated"], true, "{limited}");
    assert_eq!(limited["controls"].as_array().expect("controls").len(), 1);
    let found = session
        .send(json!({"op":"ui.find","within":{"window":window},"role":"button","name":"OK"}));
    assert_eq!(found["name"], "OK", "{found}");
    assert_eq!(found["surface"], *window);
    let bounds = found["bounds_px"].as_array().expect("window-local bounds");
    assert_eq!(bounds.len(), 4);
    assert!(
        bounds[2..]
            .iter()
            .all(|n| n.as_u64().is_some_and(|v| v > 0))
    );
    assert!(
        tree["controls"]
            .as_array()
            .expect("controls")
            .iter()
            .any(|node| {
                node["name"] == "OK"
                    && node["role"] == "button"
                    && node["bounds_px"] == found["bounds_px"]
            })
    );
    println!(
        "Private AT-SPI discovered {} at {}",
        found["name"], found["bounds_px"]
    );
}

#[test]
#[ignore = "requires Zenity and Bubblewrap, run mise run test-zenity"]
fn zenity_discovery_requires_inspection() {
    let mut session = Session::open(&["window_manage"]);
    let denied = session.send(json!({"op":"ui.inspect","ref":"w1"}));
    assert_eq!(denied["error"]["code"], "denied");
}

#[test]
#[ignore = "requires Zenity and Bubblewrap, run mise run test-zenity"]
fn zenity_replaces_selection_and_navigates_text() {
    let mut session = Session::open(&["inspect", "window_manage", "foreground_input"]);
    let state = session.send(json!({"op":"desktop.snapshot"}));
    let target = &state["application"]["window"];
    session.focus_ready(target);
    let select = input(
        "select",
        target,
        json!([{"text":"draft"},{"key":"a","mods":["ctrl"]}]),
    );
    assert_eq!(session.send(select)["status"], "accepted");
    let edit = input(
        "edit",
        target,
        json!([
            {"text":"XY"},{"key":"Home"},{"key":"Delete"},{"text":"A"},
            {"key":"End"},{"key":"ArrowLeft"},{"key":"Space"},{"key":"Enter"}
        ]),
    );
    assert_eq!(session.send(edit)["status"], "accepted");
    assert_eq!(session.result()["text"], "A Y");
}

#[test]
#[ignore = "requires Zenity and Bubblewrap, run mise run test-zenity"]
fn zenity_surface_wait_tracks_real_time_and_checks_references() {
    for timing in ["hybrid", "realtime"] {
        let mut session = Session::start(
            &["inspect", "window_manage"],
            &["--app", "zenity"],
            Some(timing),
        );
        let state = session.send(json!({"op":"desktop.snapshot"}));
        let target = &state["application"]["window"];
        session.focus(target);
        session.wait_for_first_frame(target);
        // Zenity can trigger another layout animation after the compositor first settles.
        let before = session.stable_surface(target);
        let start = Instant::now();
        let stable = session.stable_surface(target);
        assert!(start.elapsed() >= Duration::from_millis(150));
        assert_eq!(stable["focused_window"], *target, "{stable}");
        assert_eq!(stable["application"]["window"], *target);
        assert_eq!(stable["timing"], timing);
        assert_eq!(stable["virtual_ms"], before["virtual_ms"]);
        assert_eq!(stable["virtual_ms"].is_u64(), timing == "hybrid");
        let stale = session.send(json!({"op":"ui.wait","until":{"surface":"w4","stable_ms":150}}));
        assert_eq!(stale["error"]["code"], "stale_target");
        let invalid = session.send(
            json!({"op":"ui.wait","until":{"surface":target,"stable_ms":150},"timeout_ms":149}),
        );
        assert_eq!(invalid["error"]["code"], "invalid_argument");
    }
}

#[test]
#[ignore = "requires the private test host built by mise run test-zenity"]
fn zenity_host_can_step_fixture_only_virtual_time() {
    let mut session = Session::start(&["inspect"], &[], Some("virtual"));
    let initial = session.send(json!({"op":"desktop.snapshot"}));
    assert_eq!(initial["virtual_ms"], 0, "{initial}");
    let advance = json!({"op":"ui.wait","until":{"virtual_ms":31}});
    assert_eq!(session.send(advance.clone())["virtual_ms"], 31);
    assert_eq!(session.send(advance)["virtual_ms"], 31);
    let backwards = session.send(json!({"op":"ui.wait","until":{"virtual_ms":30}}));
    assert_eq!(backwards["error"]["code"], "invalid_argument");
    let too_far = session.send(json!({"op":"ui.wait","until":{"virtual_ms":100},"timeout_ms":50}));
    assert_eq!(too_far["error"]["code"], "timeout");
    let scene = session.send(json!({"op":"ui.wait","until":{"settled":true}}));
    let now = scene["virtual_ms"].as_u64().expect("virtual clock");
    let target = &scene["focused_window"];
    let stable = session.send(json!({"op":"ui.wait","until":{"surface":target,"stable_ms":150}}));
    assert_eq!(stable["virtual_ms"], now + 150, "{stable}");
}

#[test]
#[ignore = "requires Zenity and Bubblewrap, run mise run test-zenity"]
fn zenity_wait_timeout_preserves_the_host_and_virtual_clock() {
    let mut session = Session::open(&["inspect"]);
    let wait = json!({"op":"ui.wait","until":{"settled":true},"timeout_ms":1});
    let first = session.send(wait);
    assert!(
        first["ok"] == true || first["error"]["code"] == "timeout",
        "{first}"
    );
    let settled = session.send(json!({"op":"ui.wait","until":{"settled":true},"timeout_ms":5000}));
    let window = &settled["application"]["window"];
    session.wait_for_first_frame(window);
    let now = session.stable_surface(window)["virtual_ms"]
        .as_u64()
        .expect("virtual clock after retry");
    let elapsed = session
        .send(json!({"op":"ui.wait","until":{"surface":window,"stable_ms":50},"timeout_ms":50}));
    assert_eq!(elapsed["error"]["code"], "timeout", "{elapsed}");
    let retry = session
        .send(json!({"op":"ui.wait","until":{"surface":window,"stable_ms":50},"timeout_ms":5000}));
    assert_eq!(retry["application"]["window"], *window, "{retry}");
    let advance = session.send(json!({"op":"ui.wait","until":{"virtual_ms":now+16}}));
    assert_eq!(advance["virtual_ms"], now + 16, "{advance}");
}

#[test]
#[ignore = "requires Zenity, Bubblewrap, dbus-daemon and at-spi2-registryd, run mise run test-zenity"]
fn zenity_captures_accessibility_marks_without_changing_application_pixels() {
    let mut session = Session::open(&["inspect", "capture", "window_manage"]);
    let scene = session.send(json!({"op":"desktop.snapshot"}));
    let window = &scene["application"]["window"];
    session.focus_ready(window);
    let plain =
        json!({"op":"ui.screenshot","window":window,"delivery":"inline","max_width_px":160});
    let mut annotated = plain.clone();
    annotated["annotate"] = json!({"mode":"accessibility","role":"button"});
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(Instant::now() < deadline, "no stable annotated GTK frame");
        let overlay = session.send(annotated.clone());
        if matches!(
            overlay["error"]["code"].as_str(),
            Some("unavailable" | "stale_target" | "stale_frame")
        ) {
            std::thread::sleep(POLL);
            continue;
        }
        assert_eq!(overlay["ok"], true, "{overlay}");
        let raw = session.send(plain.clone());
        assert_eq!(raw["ok"], true, "{raw}");
        if raw["frame_id"] != overlay["frame_id"] {
            continue;
        }
        let marks = overlay["control_map"]["marks"].as_array().expect("marks");
        assert!(marks.iter().any(|m| m["name"] == "OK"), "{marks:?}");
        assert!(marks.iter().all(|m| m["role"] == "button"));
        assert!(raw.get("control_map").is_none());
        assert_eq!(raw["size_px"], overlay["size_px"]);
        assert_ne!(raw["image"]["data"], overlay["image"]["data"]);
        break;
    }
}

#[test]
#[ignore = "requires Zenity and Bubblewrap, run mise run test-zenity"]
fn zenity_starts_with_a_fresh_writable_demo_workspace() {
    let check_files = r#"
cd /tmp/Workspace/Projects
test ! -e Renamed.txt
test ! -w /tmp/Demo/Projects
test ! -w /tmp/Demo/Projects/Notes.txt
test "$(cat Notes.txt)" = "$(cat /tmp/Demo/Projects/Notes.txt)"
printf 'Draft\n' > New.txt
mv New.txt Renamed.txt
test ! -e New.txt
test "$(cat Renamed.txt)" = Draft
printf 'Changed\n' > Notes.txt
test "$(cat Notes.txt)" = Changed
test "$(cat /tmp/Demo/Projects/Notes.txt)" = "Open this file in the preview pane."
test ! -e /tmp/Demo/Projects/Renamed.txt
exec /usr/bin/zenity --entry --title="Workspace verified"
"#;
    for _ in 0..2 {
        let mut session = Session::with_app(
            &["inspect"],
            &[
                "--clients",
                "0",
                "--app-exec",
                "/usr/bin/sh",
                "--app-arg=-euc",
                "--app-arg",
                check_files,
                "--demo-files",
                "--writable-demo",
            ],
        );
        let state = session.send(json!({"op":"desktop.snapshot"}));
        assert_eq!(
            state["application"]["title"], "Workspace verified",
            "{state}"
        );
    }
}

fn verify_project(mode: &str, action: &str, expected: bool) {
    let command = format!(
        r#"
test "$1" = 'separate $(false) argument'
cd /tmp/Workspace/Projects
/usr/bin/zenity --entry --title='Sample project'
{action}
"#
    );
    let mut session = Session::with_app(
        &["inspect", "window_manage", "foreground_input"],
        &[
            "--clients",
            "0",
            "--app-exec",
            "/usr/bin/sh",
            "--app-arg=-euc",
            "--app-arg",
            &command,
            "--app-arg=fixture",
            "--app-arg=separate $(false) argument",
            "--demo-files",
            "--writable-demo",
            "--verify-demo",
            mode,
        ],
    );
    let state = session.send(json!({"op":"desktop.snapshot"}));
    let app = &state["application"];
    let target = &app["window"];
    assert_eq!(app["title"], "Sample project", "{state}");
    assert!(app.get("workspace_verified").is_none());
    session.focus_ready(target);
    let submit = input(
        "finish",
        target,
        json!([{"text":"private"},{"key":"Enter"}]),
    );
    let reply = session.send(submit);
    assert_eq!(reply["status"], "accepted", "{mode}: {action}: {reply}");
    let result = json!({"status":"exited","window":target,"workspace_verified":expected});
    assert_eq!(session.result(), result, "{mode}: {action}");
    assert_eq!(session.result(), result);
}

#[test]
#[ignore = "requires Zenity and Bubblewrap, run mise run test-zenity"]
fn zenity_checks_workspace_paths_after_application_exit() {
    verify_project("create", "touch Report.txt", true);
    verify_project("rename", "mv Launch.txt Brief.txt", true);
    for action in [
        "touch Report.txt; exit 1",
        "echo changed > Report.txt",
        "touch Report.txt; echo changed > Notes.txt",
        "ln -s /dev/null Report.txt",
        "touch /tmp/empty; ln -s /tmp/empty Report.txt",
        "mkfifo Report.txt",
        "touch Report.txt; cd ..; cp -r Projects /tmp/links; rm -r Projects; ln -s /tmp/links Projects",
    ] {
        verify_project("create", action, false);
    }
    for action in [
        "cp Launch.txt Brief.txt",
        "mv Launch.txt Brief.txt; echo changed >> Brief.txt",
        "mv Launch.txt Brief.txt; ln -s missing Launch.txt",
    ] {
        verify_project("rename", action, false);
    }
}
