// SPDX-License-Identifier: MIT

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use kylver_core::WorkspaceKey;
use serde_json::{Value, json};

const DRIVER: &str = env!("CARGO_BIN_EXE_kylver-dev-driver");

#[test]
fn isolated_rejects_offline_view_checks() {
    let output = Command::new(DRIVER)
        .args(["--isolated", "--check-views"])
        .output()
        .expect("driver");
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
}

#[test]
fn isolated_clients_reject_invalid_counts_and_offline_hosts() {
    for args in [
        &["--stdio", "--isolated", "--clients", "1"][..],
        &["--stdio", "--isolated", "--clients", "5"],
        &["--stdio", "--clients", "2"],
        &["--clients", "3", "--check-views"],
        &["--clients", "3", "--list", "unused.jsonl"],
        &["--clients", "3", "--stdio", "--decisions-socket", "unused"],
    ] {
        let output = Command::new(DRIVER).args(args).output().expect("driver");
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(output.stdout.is_empty());
    }
}

fn ensure_host(name: &str, package: &str) {
    if !Path::new(DRIVER).with_file_name(name).is_file() {
        let status = Command::new(env!("CARGO"))
            .args(["build", "-p", package, "--bin", name])
            .status()
            .expect("build compositor");
        assert!(status.success());
    }
}

#[test]
fn isolated_clients_map_three_distinct_windows_on_stdio() {
    ensure_host("kylver", "kylver");
    let mut child = Command::new(DRIVER)
        .args(["--isolated", "--clients", "3", "--stdio"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("driver");
    let mut input = child.stdin.take().expect("stdin");
    let hello = json!({"id":1,"op":"hello","version":1,"request":["inspect"]});
    let snapshot = json!({"id":2,"op":"desktop.snapshot"});
    writeln!(input, "{hello}\n{snapshot}").expect("write");
    drop(input);
    let output = child.wait_with_output().expect("driver exit");
    assert!(output.status.success());
    let mut replies = serde_json::Deserializer::from_slice(&output.stdout).into_iter::<Value>();
    let hello = replies.next().expect("hello").expect("JSONL");
    assert_eq!(hello["environment"], "isolated");
    let state = replies.next().expect("snapshot").expect("JSONL");
    let windows = state["windows"].as_array().expect("windows");
    let refs = windows
        .iter()
        .map(|window| window["ref"].as_str().expect("window ref"))
        .collect::<std::collections::HashSet<_>>();
    assert_eq!(windows.len(), 3);
    assert_eq!(refs.len(), 3);
}

fn driver() -> (std::process::Child, impl FnMut(Value) -> Value) {
    let mut child = Command::new(DRIVER)
        .args(["--isolated", "--stdio"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("driver");
    let mut input = child.stdin.take().expect("stdin");
    let mut output = BufReader::new(child.stdout.take().expect("stdout"));
    let send = move |value: Value| {
        writeln!(input, "{value}").expect("write");
        let mut line = String::new();
        output.read_line(&mut line).expect("read");
        let data: Value = serde_json::from_str(&line).expect("JSONL");
        assert_eq!(data["id"], value["id"]);
        data
    };
    (child, send)
}

#[test]
fn isolated_compositor_round_trip() {
    ensure_host("kylver", "kylver");
    let (mut child, mut send) = driver();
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
    assert_eq!(
        focus["observation"]["keyboard_owner"]["ref"], *target,
        "{focus}"
    );
    let realtime_move = send(move_workspace(target, "realtime", 2));
    assert_eq!(
        realtime_move["error"]["code"], "unsupported",
        "{realtime_move}"
    );
    assert_wait_refusals(&mut send);
    let revision = snapshot["structural_revision"].as_u64().expect("revision");
    for layout in ["dwindle", "scroll", "floating", "master"] {
        let change = json!({"id":6,"op":"desktop.manage","request_id":layout,"action":"set_layout","output":output,"layout":layout,"observe_after":"desktop"});
        let result = send(change.clone());
        assert_eq!(
            result["observation"]["outputs"][0]["active_layout"],
            format!("kylver.{layout}"),
            "{result}"
        );
        assert_eq!(send(change), result);
        let settled = send(json!({
            "id":17,"op":"ui.wait","until":{"settled":true},
            "timeout_ms":5000,"require_strength":"committed"
        }));
        assert_layout(&settled, layout);
        if layout == "master" {
            assert!(settled["structural_revision"].as_u64().expect("revision") > revision);
        }
    }
    assert_matching_refusals(&mut send, output, target);
    assert_strength_preflight(&mut send, output);
    assert_invalid_id_preflight(&mut send, output);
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
    drop(send);
    assert!(child.wait().expect("driver exit").success());
    assert_wait_requires_inspect();
}

fn assert_wait_requires_inspect() {
    let (mut child, mut send) = driver();
    send(json!({"id":1,"op":"hello","version":1,"request":["window_manage"]}));
    let wait = send(json!({"id":2,"op":"ui.wait","until":{"settled":true}}));
    assert_eq!(wait["error"]["code"], "denied", "{wait}");
    let change = send(move_workspace(&json!("unknown"), "no-inspect", 2));
    assert_eq!(change["error"]["code"], "denied", "{change}");
    drop(send);
    assert!(child.wait().expect("driver exit").success());
}

fn move_workspace(window: &Value, request_id: &str, workspace: u32) -> Value {
    json!({"id":10,"op":"window.manage","window":window,"request_id":request_id,
        "action":"move_workspace","workspace":workspace,"observe_after":"desktop"})
}

#[test]
fn isolated_null_fields_do_not_expand_queries_or_allow_management() {
    ensure_host("kylver-test-host", "kylver-compositor");
    let (mut child, mut send) = driver();
    send(json!({"id":1,"op":"hello","version":1,"timing":"virtual",
        "request":["inspect","window_manage","desktop_manage"]}));
    let before = settled(&mut send);
    let output = &before["outputs"][0]["ref"];
    let target = &before["windows"][0]["ref"];
    for key in ["scope", "changes_since", "max_items"] {
        let snapshot = send(json!({"id":3,"op":"desktop.snapshot",(key):null}));
        assert_eq!(snapshot["error"]["code"], "unsupported", "{snapshot}");
        assert!(snapshot.get("windows").is_none() && snapshot.get("outputs").is_none());
    }
    for key in ["until", "timeout_ms", "observation"] {
        for request in [
            json!({"id":4, "op":"window.manage", "action":"close", "window":target,
                   "request_id":format!("close-{key}"), (key):null}),
            json!({"id":5, "op":"desktop.manage", "action":"switch_workspace",
                   "output":output, "workspace":2, "request_id":format!("switch-{key}"), (key):null}),
        ] {
            let rejected = send(request.clone());
            assert_eq!(rejected["error"]["code"], "invalid_argument", "{rejected}");
            assert_ne!(rejected["delivered"], true);
            assert_eq!(send(request.clone()), rejected);
            let mut retry = request;
            retry.as_object_mut().expect("request").remove(key);
            assert_eq!(send(retry)["error"]["code"], "request_conflict");
        }
    }
    let after = settled(&mut send);
    assert_eq!(after["outputs"][0]["active_workspace"], 1);
    assert_on_active_workspace(&after, output);
    drop(send);
    assert!(child.wait().expect("driver exit").success());
}

#[test]
fn isolated_relocation_requires_window_grant() {
    ensure_host("kylver-test-host", "kylver-compositor");
    let (mut child, mut send) = driver();
    send(
        json!({"id":1,"op":"hello","version":1,"request":["inspect","desktop_manage"],"timing":"virtual"}),
    );
    let before = send(json!({"id":2,"op":"desktop.snapshot"}));
    let denied = send(move_workspace(&before["windows"][0]["ref"], "no-grant", 2));
    assert_eq!(denied["error"]["code"], "denied", "{denied}");
    drop(send);
    assert!(child.wait().expect("driver exit").success());
}

#[test]
fn isolated_relocation_moves_only_the_explicit_fixture_and_caches_results() {
    ensure_host("kylver-test-host", "kylver-compositor");
    let (mut child, mut send) = driver();
    let hello = send(
        json!({"id":1,"op":"hello","version":1,"request":["inspect","window_manage"],"timing":"virtual"}),
    );
    assert_eq!(hello["timing"], "virtual", "{hello}");
    let before = settled(&mut send);
    let output = &before["outputs"][0]["ref"];
    let target = &before["windows"]
        .as_array()
        .expect("windows")
        .iter()
        .find(|w| w["ref"] != before["focused_window"])
        .expect("unfocused")["ref"];
    assert!(output.is_string());
    assert_eq!(before["windows"][0]["output"], *output, "{before}");
    assert_invalid_destinations(&mut send, target, output);
    assert_relocation_round_trip(&mut send, &before, target, output);
    assert_stashed_relocation_blocked(&mut send, target);
    drop(send);
    assert!(child.wait().expect("driver exit").success());
}

fn settled(send: &mut impl FnMut(Value) -> Value) -> Value {
    let scene = send(json!({"id":2,"op":"ui.wait","until":{"settled":true},"timeout_ms":5000}));
    assert_eq!(scene["settling"], false, "{scene}");
    scene
}

fn assert_on_active_workspace(scene: &Value, output: &Value) {
    let windows = scene["windows"].as_array().expect("windows");
    assert_eq!(windows.len(), 2);
    assert!(
        windows
            .iter()
            .all(|w| w["workspace"] == 1 && w["output"] == *output),
        "{scene}"
    );
}

fn assert_relocation_round_trip(
    send: &mut impl FnMut(Value) -> Value,
    before: &Value,
    target: &Value,
    output: &Value,
) {
    let mut rehearsal = move_workspace(target, "rehearse", 2);
    rehearsal["dry_run"] = json!(true);
    let preview = send(rehearsal);
    assert_eq!(preview["status"], "rehearsed", "{preview}");
    assert_eq!(preview["delivered"], false);
    assert_on_active_workspace(&preview["observation"], output);
    let request = move_workspace(target, "out", 2);
    let result = send(request.clone());
    assert_eq!(result["status"], "accepted", "{result}");
    let scene = &result["observation"];
    assert_eq!(scene["focused_window"], before["focused_window"]);
    assert_eq!(scene["outputs"][0]["active_workspace"], 1);
    for w in scene["windows"].as_array().expect("windows") {
        assert_eq!(
            w["workspace"],
            if w["ref"] == *target { 2 } else { 1 },
            "{w}"
        );
        assert_eq!(w["output"], *output, "{w}");
    }
    settled(send);
    let back = send(json!({"id":12,"op":"window.manage","action":"move_output",
        "request_id":"back","window":target,"output":output,"observe_after":"desktop"}));
    assert_eq!(back["status"], "accepted", "{back}");
    assert_eq!(send(request), result);
    let conflict = send(move_workspace(target, "out", 3));
    assert_eq!(conflict["error"]["code"], "request_conflict");
    assert_on_active_workspace(&back["observation"], output);
    assert_on_active_workspace(&settled(send), output);
}

fn assert_stashed_relocation_blocked(send: &mut impl FnMut(Value) -> Value, target: &Value) {
    let stash = send(
        json!({"id":13,"op":"window.manage","action":"stash","request_id":"stash","window":target}),
    );
    assert_eq!(stash["status"], "accepted", "{stash}");
    for dry in [true, false] {
        let mut request = move_workspace(target, &format!("blocked-{dry}"), 2);
        request["dry_run"] = json!(dry);
        let denied = send(request);
        assert_eq!(denied["error"]["code"], "blocked", "{denied}");
    }
}

fn assert_invalid_destinations(
    send: &mut impl FnMut(Value) -> Value,
    target: &Value,
    output: &Value,
) {
    for workspace in [0, WorkspaceKey::MAX_INDEX + 1] {
        let invalid = send(move_workspace(
            target,
            &format!("invalid-{workspace}"),
            workspace,
        ));
        assert_eq!(invalid["error"]["code"], "invalid_argument", "{invalid}");
    }
    let wrong_type = send(move_workspace(output, "wrong-type", 2));
    assert_eq!(wrong_type["error"]["code"], "stale_target", "{wrong_type}");
    for (i, bad) in [target.clone(), json!("kylver-1"), json!("oexpired-1")]
        .iter()
        .enumerate()
    {
        let stale = send(json!({"id":11,"op":"window.manage","action":"move_output",
            "request_id":format!("stale-{i}"),"window":target,"output":bad}));
        assert_eq!(stale["error"]["code"], "stale_target", "{stale}");
    }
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

fn assert_invalid_id_preflight(send: &mut impl FnMut(Value) -> Value, output: &Value) {
    let mut switch = json!({
        "id":19, "op":"desktop.manage", "request_id":"   ",
        "action":"switch_workspace", "output":output, "workspace":2
    });
    let rejected = send(switch.clone());
    assert_eq!(rejected["error"]["code"], "invalid_argument");
    assert_eq!(send(switch.clone()), rejected);
    switch["workspace"] = json!(3);
    assert_eq!(send(switch)["error"]["code"], "request_conflict");
    let current = send(json!({"id":20,"op":"desktop.snapshot"}));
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

fn assert_wait_refusals(send: &mut impl FnMut(Value) -> Value) {
    let mut wait =
        json!({"id":18,"op":"ui.wait","until":{"settled":true},"require_strength":"presented"});
    assert_eq!(send(wait.clone())["error"]["code"], "unsupported");
    wait["require_strength"] = json!("committed");
    for timeout in [0, 15001] {
        wait["timeout_ms"] = json!(timeout);
        assert_eq!(send(wait.clone())["error"]["code"], "invalid_argument");
    }
    wait["timeout_ms"] = json!(1000);
    for predicate in [
        json!({"settled": false}),
        json!({"settled":true,"other":1}),
        json!({}),
    ] {
        wait["until"] = predicate;
        assert_eq!(send(wait.clone())["error"]["code"], "invalid_argument");
    }
}

fn assert_layout(scene: &Value, layout: &str) {
    assert_eq!(scene["ok"], true, "{scene}");
    assert_eq!(scene["settling"], false);
    assert_eq!(scene["max_outcome_strength"], "committed");
    assert_eq!(
        scene["outputs"][0]["active_layout"],
        format!("kylver.{layout}")
    );
    let windows = scene["windows"].as_array().expect("windows");
    assert_eq!(windows.len(), 2);
    for window in windows {
        assert_eq!(window["settling"], false);
        assert_eq!(
            window["desired_bounds_logical"],
            window["visual_bounds_logical"]
        );
        assert_eq!(window["visual_bounds_logical"], window["bounds_logical"]);
        assert_eq!(window["modal_parent"], Value::Null);
        assert!(window.get("id").is_none());
    }
    for field in ["keyboard_owner", "pointer_target"] {
        if !scene[field].is_null() {
            assert!(windows.iter().any(|w| w["ref"] == scene[field]["ref"]));
            assert!(scene[field].get("window_id").is_none());
        }
    }
    assert!(scene["blocking_modal"].is_null());
    if layout != "floating" {
        let bounds = |w: &Value| {
            serde_json::from_value::<[i32; 4]>(w["bounds_logical"].clone()).expect("bounds")
        };
        let [x, y, w, h] = bounds(&windows[0]);
        let [a, b, c, d] = bounds(&windows[1]);
        assert!(w > 0 && h > 0 && c > 0 && d > 0);
        assert!(
            x + w <= a || a + c <= x || y + h <= b || b + d <= y,
            "{scene}"
        );
    }
}
