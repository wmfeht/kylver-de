// SPDX-License-Identifier: MIT

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::application::{POLL, Session, input};

pub(super) fn with_companion(primary: &[&str]) -> Session {
    let root = tempfile::tempdir().expect("launcher directory");
    let path = root.path().join("second");
    fs::write(
        &path,
        r#"#!/bin/sh
# SPDX-License-Identifier: MIT
set -eu
test ! -e /tmp/Demo
exec /usr/bin/zenity --entry --title=Shared --text=Secondary
"#,
    )
    .expect("launcher");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).expect("mode");
    let mut args = vec!["--clients", "0"];
    args.extend_from_slice(primary);
    args.extend(["--with-settings", path.to_str().expect("launcher path")]);
    Session::with_app(
        &["inspect", "window_manage", "capture", "foreground_input"],
        &args,
    )
}

fn check_label(session: &mut Session, window: &Value, name: &str, other: &str) {
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        let tree = session.send(json!({"op":"ui.inspect","ref":window}));
        if tree["ok"] == true {
            let labels = tree["controls"].as_array().expect("controls");
            assert!(labels.iter().all(|c| c["name"] != other), "{tree}");
            if labels.iter().any(|c| c["name"] == name) {
                return;
            }
        }
        assert!(Instant::now() < deadline, "missing {name}: {tree}");
        std::thread::sleep(POLL);
    }
}

#[test]
#[ignore = "requires Zenity and Bubblewrap, run mise run test-zenity"]
fn zenity_keeps_identical_windows_and_their_captures_separate() {
    let mut session = with_companion(&[
        "--app-exec",
        "/usr/bin/sh",
        "--app-arg=-c",
        "--app-arg",
        "/usr/bin/zenity --entry --title=Shared --text=Primary; exec /usr/bin/zenity --entry --title=Shared --text=Replacement",
        "--demo-files",
    ]);
    let state = session.send(json!({"op":"desktop.snapshot"}));
    let apps = state["applications"].as_array().expect("both apps");
    assert_eq!(apps.len(), 2);
    assert_eq!(apps[0], state["application"]);
    let primary = &apps[0]["window"];
    let secondary = &apps[1]["window"];
    assert_ne!(primary, secondary);
    session.focus(primary);
    check_label(&mut session, primary, "Primary", "Secondary");
    session.settle_window(primary);
    let shot = session.send(json!({"op":"ui.screenshot","window":primary,"delivery":"handle"}));
    assert_eq!(shot["surface"], *primary, "{shot}");
    let focus = session.send(
        json!({"op":"window.manage","action":"focus","window":secondary,"request_id":"second"}),
    );
    assert_eq!(focus["delivered"], true, "{focus}");
    let focused = session.send(json!({"op":"ui.wait","until":{"settled":true},"timeout_ms":5000}));
    assert_eq!(focused["focused_window"], *secondary);
    check_label(&mut session, secondary, "Secondary", "Primary");
    session.settle_window(secondary);
    let click = |id: &str| json!({"op":"input.perform","request_id":id,"capture":shot["capture"],"events":[{"click_px":[5,5]}]});
    let blocked = session.send(click("misdirect"));
    assert_eq!(blocked["error"]["code"], "blocked", "{blocked}");
    assert_eq!(
        session.send(input("stray", primary, json!([{"text":"no"}])))["error"]["code"],
        "blocked"
    );
    let second = session.send(json!({"op":"ui.screenshot","window":secondary,"delivery":"handle"}));
    assert_eq!(second["surface"], *secondary, "{second}");
    assert_eq!(
        session.send(click("superseded"))["error"]["code"],
        "stale_capture"
    );
    let typed = session.send(input("type", secondary, json!([{"text":"yes"}])));
    assert_eq!(typed["delivered"], true, "{typed}");
    replacement(&mut session, primary, secondary);
}

fn replacement(session: &mut Session, primary: &Value, secondary: &Value) {
    let close = session
        .send(json!({"op":"window.manage","action":"close","window":primary,"request_id":"close"}));
    assert_eq!(close["delivered"], true, "{close}");
    let deadline = Instant::now() + Duration::from_secs(5);
    let new = loop {
        let state = session.send(json!({"op":"desktop.snapshot"}));
        assert_eq!(state["application"]["window"], *primary);
        if let Some(unknown) = state["windows"]
            .as_array()
            .expect("windows")
            .iter()
            .find(|w| w["ref"] != *primary && w["ref"] != *secondary)
        {
            break unknown["ref"].clone();
        }
        assert!(Instant::now() < deadline, "missing replacement: {state}");
        std::thread::sleep(POLL);
    };
    let refused = session.send(input("replacement", &new, json!([{"text":"no"}])));
    assert_eq!(refused["error"]["code"], "denied", "{refused}");
    let manage = session
        .send(json!({"op":"window.manage","action":"focus","window":new,"request_id":"new"}));
    assert_eq!(manage["error"]["code"], "ambiguous", "{manage}");
    let ambiguous = session.send(json!({"op":"ui.inspect","ref":secondary}));
    assert_eq!(ambiguous["error"]["code"], "ambiguous", "{ambiguous}");
}
