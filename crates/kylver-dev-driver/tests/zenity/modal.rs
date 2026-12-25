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

fn launch(mode: &str) -> (Session, Value) {
    let mut session = with_companion(&[
        "--app-exec",
        concat!(env!("CARGO_MANIFEST_DIR"), "/tests/zenity/modal.py"),
        "--app-arg",
        mode,
    ]);
    let initial = session.send(json!({"op":"desktop.snapshot"}));
    let root = initial["application"]["window"].clone();
    let ready = session.focus_ready(&root);
    assert_eq!(ready["application"]["title"], "Shared");
    (session, root)
}

fn windows(scene: &Value) -> &[Value] {
    scene["windows"].as_array().expect("windows")
}

fn open_dialog(session: &mut Session, parent: &Value, id: &str) -> Value {
    delivered(session, input(id, parent, json!([{"key":"Enter"}])));
    let scene = wait_scene(session, |s| {
        windows(s)
            .iter()
            .any(|w| w["modal_parent"] == *parent && w["ref"] == s["blocking_modal"]["ref"])
    });
    let dialog = &scene["blocking_modal"]["ref"];
    assert_ne!(dialog, parent);
    let settled = session.settle_window(dialog);
    assert_eq!(settled["application"]["title"], "Shared");
    assert_eq!(settled["blocking_modal"]["ref"], *dialog);
    let entries = windows(&settled);
    let bound = |id: &Value| entries.iter().find(|w| w["ref"] == *id).expect("bound");
    let root = &settled["application"]["window"];
    if bound(parent)["modal_parent"].is_null() {
        assert_eq!(entries.len(), 3);
        assert_eq!(parent, root);
    } else {
        assert_eq!(entries.len(), 4);
        assert_eq!(bound(parent)["modal_parent"], *root);
    }
    assert_eq!(bound(dialog)["modal_parent"], *parent);
    assert_eq!(bound(dialog)["app_id"], bound(parent)["app_id"]);
    dialog.clone()
}

fn manage(window: &Value, action: &str, id: &str) -> Value {
    json!({"op":"window.manage","action":action,"window":window,"request_id":id})
}

fn verify_ancestor(session: &mut Session, parent: &Value) {
    let name = parent.as_str().expect("window");
    refused(
        session,
        input(&format!("key-{name}"), parent, json!([{"key":"Enter"}])),
        "blocked",
    );
    refused(
        session,
        manage(parent, "close", &format!("close-{name}")),
        "blocked",
    );
    refused(
        session,
        json!({"op":"ui.screenshot","window":parent}),
        "blocked",
    );
    refused(session, json!({"op":"ui.inspect","ref":parent}), "blocked");
}

fn verify_modal_scope(session: &mut Session, parent: &Value, dialog: &Value) {
    verify_ancestor(session, parent);
    refused(session, manage(dialog, "stash", "modal-stash"), "blocked");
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
    let mut relocation = manage(dialog, "move_workspace", "closed-move");
    relocation["workspace"] = json!(2);
    refused(session, relocation, "denied");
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

fn exercise_leaf(session: &mut Session, root: &Value, parent: &Value) {
    let returned = |s: &Value| {
        if root == parent {
            s["blocking_modal"].is_null() && windows(s).len() == 2
        } else {
            s["blocking_modal"]["ref"] == *parent && windows(s).len() == 3
        }
    };
    let dialog = open_dialog(session, parent, "open");
    if root != parent {
        verify_ancestor(session, root);
    }
    verify_modal_scope(session, parent, &dialog);
    let capture = select(session, &dialog);
    delivered(
        session,
        input("confirm", &dialog, json!([{"text":"42"},{"key":"Enter"}])),
    );
    wait_scene(session, |s| {
        returned(s) && s["application"]["title"] == "Confirmed 42"
    });
    session.settle_window(parent);
    let replacement = open_dialog(session, parent, "reopen");
    assert_ne!(replacement, dialog);
    verify_closed(session, &dialog, &capture);
    delivered(session, manage(&replacement, "close", "dismiss"));
    wait_scene(session, returned);
    session.settle_window(parent);
    let restored = session.send(json!({"op":"ui.screenshot","window":parent,"delivery":"handle"}));
    assert_eq!(restored["surface"], *parent, "{restored}");
}

#[test]
#[ignore = "requires Zenity, Bubblewrap, Python with GTK4, run mise run test-zenity"]
fn zenity_group_binds_and_replaces_a_same_process_modal() {
    let (mut session, root) = launch("direct");
    exercise_leaf(&mut session, &root, &root);
}

#[test]
#[ignore = "requires Zenity, Bubblewrap, Python with GTK4, run mise run test-zenity"]
fn zenity_group_replaces_nested_dialog_and_restores_each_parent() {
    let (mut session, root) = launch("nested");
    let parent = open_dialog(&mut session, &root, "open-parent");
    exercise_leaf(&mut session, &root, &parent);
    delivered(&mut session, manage(&parent, "close", "dismiss-parent"));
    wait_scene(&mut session, |s| {
        s["blocking_modal"].is_null() && windows(s).len() == 2
    });
    session.settle_window(&root);
}

#[test]
#[ignore = "requires Zenity, Bubblewrap, Python with GTK4, run mise run test-zenity"]
fn zenity_group_refuses_sibling_modals_even_when_one_is_focused() {
    let (mut session, root) = launch("siblings");
    delivered(&mut session, input("open", &root, json!([{"key":"Enter"}])));
    let siblings = |s: &Value| {
        windows(s)
            .iter()
            .filter(|w| w["modal_parent"] == root)
            .count()
    };
    let state = wait_scene(&mut session, |s| {
        siblings(s) == 2
            && s["blocking_modal"]["ref"].is_string()
            && s["focused_window"] == s["blocking_modal"]["ref"]
            && s["keyboard_owner"]["ref"] == s["focused_window"]
    });
    let focus = &state["blocking_modal"]["ref"];
    assert!(
        windows(&state)
            .iter()
            .any(|w| w["ref"] == *focus && w["modal_parent"] == root)
    );
    refused(
        &mut session,
        input("key", focus, json!([{"key":"Enter"}])),
        "ambiguous",
    );
    refused(
        &mut session,
        json!({"op":"ui.screenshot","window":focus}),
        "ambiguous",
    );
    refused(&mut session, manage(focus, "close", "dismiss"), "ambiguous");
    refused(&mut session, manage(&root, "focus", "refocus"), "ambiguous");
}

#[test]
#[ignore = "requires Zenity, Bubblewrap, Python with GTK4, run mise run test-zenity"]
fn zenity_group_refuses_same_process_root_replacement_and_original_capture() {
    let (mut session, root) = launch("replace");
    let before = session.send(json!({"op":"desktop.snapshot"}));
    let original = windows(&before)
        .iter()
        .find(|w| w["ref"] == root)
        .expect("original");
    let shot = session.send(json!({"op":"ui.screenshot","window":root,"delivery":"handle"}));
    assert_eq!(shot["surface"], root, "{shot}");
    delivered(
        &mut session,
        input("replace", &root, json!([{"key":"Enter"}])),
    );
    let scene = wait_scene(&mut session, |s| {
        windows(s).len() == 2 && windows(s).iter().all(|w| w["ref"] != root)
    });
    assert_eq!(scene["application"]["window"], root);
    let replacement = windows(&scene)
        .iter()
        .find(|w| w["ref"] != scene["applications"][1]["window"])
        .expect("replacement");
    assert_eq!(replacement["app_id"], original["app_id"]);
    assert!(replacement["modal_parent"].is_null());
    let new = &replacement["ref"];
    refused(
        &mut session,
        input("old-window", &root, json!([{"text":"no"}])),
        "ambiguous",
    );
    refused(
        &mut session,
        json!({"op":"input.perform","request_id":"old-capture","capture":shot["capture"],
        "events":[{"click_px":[5,5]}]}),
        "ambiguous",
    );
    refused(
        &mut session,
        input("new-window", new, json!([{"text":"no"}])),
        "denied",
    );
    refused(
        &mut session,
        manage(new, "focus", "focus-replacement"),
        "ambiguous",
    );
}

#[test]
#[ignore = "requires Bubblewrap and Python with GTK4, run mise run test-zenity"]
fn zenity_wait_for_first_buffer_obeys_the_real_deadline_and_keeps_capture_blocked() {
    let mut session = Session::start(
        &["inspect", "window_manage", "capture"],
        &[
            "--clients",
            "0",
            "--app-exec",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/zenity/modal.py"),
            "--app-arg",
            "pending",
        ],
        Some("hybrid"),
    );
    let state = session.send(json!({"op":"desktop.snapshot"}));
    let target = &state["application"]["window"];
    let before = session.focus(target);
    let start = Instant::now();
    refused(
        &mut session,
        json!({"op":"ui.wait","until":{"surface":target,"stable_ms":50},"timeout_ms":200}),
        "timeout",
    );
    assert!(start.elapsed() >= Duration::from_millis(200));
    refused(
        &mut session,
        json!({"op":"ui.screenshot","window":target}),
        "blocked",
    );
    let after = session.send(json!({"op":"desktop.snapshot"}));
    assert_eq!(after["virtual_ms"], before["virtual_ms"], "{after}");
}
