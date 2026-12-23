// SPDX-License-Identifier: MIT

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::application::{POLL, Session, input};
use super::group::with_companion;

fn wait_scene(session: &mut Session, matches: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let scene = session.send(json!({"op":"desktop.snapshot"}));
        assert_eq!(scene["ok"], true, "{scene}");
        if matches(&scene) {
            return scene;
        }
        assert!(Instant::now() < deadline, "unexpected scene: {scene}");
        std::thread::sleep(POLL);
    }
}

fn delivered(session: &mut Session, request: Value) {
    let result = session.send(request);
    assert_eq!(result["delivered"], true, "{result}");
}

fn refused(session: &mut Session, request: Value, code: &str) {
    let result = session.send(request);
    assert_eq!(result["ok"], false, "{result}");
    assert_ne!(result["delivered"], true, "{result}");
    assert_eq!(result["error"]["code"], code, "{result}");
}

fn open_dialog(session: &mut Session, parent: &Value, id: &str) -> Value {
    delivered(session, input(id, parent, json!([{"key":"Enter"}])));
    let scene = wait_scene(session, |s| s["blocking_modal"]["ref"].is_string());
    let dialog = &scene["blocking_modal"]["ref"];
    assert_ne!(dialog, parent);
    let settled = session.settle_window(dialog);
    assert_eq!(settled["application"]["window"], *parent);
    assert_eq!(settled["application"]["title"], "Shared");
    assert_eq!(settled["blocking_modal"]["ref"], *dialog);
    let windows = settled["windows"].as_array().expect("windows");
    let bound = |id: &Value| windows.iter().find(|w| w["ref"] == *id).expect("bound");
    assert_eq!(windows.len(), 3);
    assert_eq!(bound(dialog)["modal_parent"], *parent);
    assert_eq!(bound(dialog)["app_id"], bound(parent)["app_id"]);
    dialog.clone()
}

fn manage(window: &Value, action: &str, id: &str) -> Value {
    json!({"op":"window.manage","action":action,"window":window,"request_id":id})
}

fn verify_modal_scope(session: &mut Session, parent: &Value, dialog: &Value) {
    refused(session, manage(dialog, "stash", "modal-stash"), "blocked");
    refused(
        session,
        input("parent-key", parent, json!([{"key":"Enter"}])),
        "blocked",
    );
    refused(session, manage(parent, "close", "parent-close"), "blocked");
    refused(
        session,
        json!({"op":"ui.screenshot","window":parent}),
        "blocked",
    );
    refused(session, json!({"op":"ui.inspect","ref":parent}), "blocked");
    refused(
        session,
        json!({"op":"ui.inspect","ref":dialog}),
        "ambiguous",
    );
    refused(
        session,
        json!({"op":"ui.screenshot","window":dialog,"annotate":{"mode":"accessibility"}}),
        "ambiguous",
    );
}

fn select(session: &mut Session, dialog: &Value) -> Value {
    let shot = session.send(json!({"op":"ui.screenshot","window":dialog,"delivery":"handle"}));
    assert_eq!(shot["surface"], *dialog, "{shot}");
    let center = [0, 1].map(|i| shot["size_px"][i].as_u64().expect("size") / 2);
    delivered(
        session,
        json!({"op":"input.perform","capture":shot["capture"], "request_id":"select",
        "expect_focus":dialog,"events":[{"click_px":center}]}),
    );
    wait_scene(session, |s| s["application"]["title"] == "Selected");
    session.settle_window(dialog);
    shot["capture"].clone()
}

fn verify_closed(session: &mut Session, dialog: &Value, capture: &Value) {
    refused(session, manage(dialog, "focus", "closed-focus"), "denied");
    refused(
        session,
        input("closed", dialog, json!([{"text":"old"}])),
        "denied",
    );
    refused(
        session,
        json!({"op":"ui.screenshot","window":dialog}),
        "denied",
    );
    refused(
        session,
        json!({"op":"input.perform","request_id":"old-click","capture":capture,
        "events":[{"click_px":[60,60]}]}),
        "denied",
    );
}

#[test]
#[ignore = "requires Zenity, Bubblewrap, Python with GTK4, run mise run test-zenity"]
fn zenity_group_binds_and_replaces_a_same_process_modal() {
    let mut session = with_companion(&[
        "--app-exec",
        concat!(env!("CARGO_MANIFEST_DIR"), "/tests/zenity/modal.py"),
    ]);
    let initial = session.send(json!({"op":"desktop.snapshot"}));
    let parent = &initial["application"]["window"];
    session.focus_ready(parent);
    let dialog = open_dialog(&mut session, parent, "open");
    verify_modal_scope(&mut session, parent, &dialog);
    let capture = select(&mut session, &dialog);
    delivered(
        &mut session,
        input("confirm", &dialog, json!([{"text":"42"},{"key":"Enter"}])),
    );
    wait_scene(&mut session, |s| {
        s["blocking_modal"].is_null()
            && s["application"]["title"] == "Confirmed 42"
            && s["windows"]
                .as_array()
                .is_some_and(|windows| windows.len() == 2)
    });
    session.settle_window(parent);
    let replacement = open_dialog(&mut session, parent, "reopen");
    assert_ne!(replacement, dialog);
    verify_closed(&mut session, &dialog, &capture);
    delivered(&mut session, manage(&replacement, "close", "dismiss"));
    wait_scene(&mut session, |s| {
        s["blocking_modal"].is_null()
            && s["windows"]
                .as_array()
                .is_some_and(|windows| windows.len() == 2)
    });
    session.settle_window(parent);
    let restored = session.send(json!({"op":"ui.screenshot","window":parent,"delivery":"handle"}));
    assert_eq!(restored["surface"], *parent, "{restored}");
}
