// SPDX-License-Identifier: MIT

use std::fs;
use std::process::Command;

use kylver_protocol::automation::geometry::{CoordinateMapper, Transform};
use serde_json::{Value, json};

use super::Client;

const SCENARIO: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/scenarios/audio/annotated-marks-and-mute.jsonl"
);
const DRIVER: &str = env!("CARGO_BIN_EXE_kylver-dev-driver");
const AUDIO_MARKS: [&str; 3] = ["Mute default output", "Mute output", "Mute microphone"];

fn open_audio(grants: &[&str]) -> Client {
    let mut client = Client::open(grants, false);
    let bar = client.send(json!({
        "id": 2, "op": "ui.find", "within": {"surface": "bar"},
        "key": "luau-bar:kylver.audio:audio_bar_btn"
    }));
    assert_eq!(bar["ok"], true, "{bar}");
    let open = client.send(json!({
        "id": 3, "op": "ui.act", "request_id": "open-audio",
        "ref": bar["ref"], "action": "click"
    }));
    assert_eq!(open["ok"], true, "{open}");
    client
}

fn replay_request(variant: &str) -> Value {
    let mut lines =
        include_str!("../../../../tests/scenarios/audio/annotated-marks-and-mute.jsonl")
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).expect("scenario JSONL"));
    let header = lines.next().expect("header");
    json!({
        "id": 10, "op": "harness.replay",
        "header": header, "variant": variant,
        "steps": lines.collect::<Vec<_>>()
    })
}

fn rects_overlap(a: [u32; 4], b: [u32; 4]) -> bool {
    a[0] < b[0] + b[2] && b[0] < a[0] + a[2] && a[1] < b[1] + b[3] && b[1] < a[1] + a[3]
}

fn assert_three_marks_match_tree(marks: &[Value], controls: &[Value], size_px: [u32; 2]) {
    let mut tags = Vec::new();
    for expected_name in AUDIO_MARKS {
        let mark = marks
            .iter()
            .find(|m| m["name"] == expected_name)
            .unwrap_or_else(|| panic!("missing mark {expected_name} in {marks:?}"));
        let control = controls
            .iter()
            .find(|c| c["ref"] == mark["ref"])
            .unwrap_or_else(|| panic!("mark {mark} missing from snapshot controls"));
        assert_eq!(mark["role"], "button");
        assert_eq!(mark["role"], control["role"]);
        assert_eq!(mark["name"], control["name"]);
        assert_eq!(mark["bounds_logical"], control["bounds_logical"]);
        let bounds: [u32; 4] =
            serde_json::from_value(mark["bounds_px"].clone()).expect("bounds_px");
        let logical: [f64; 4] =
            serde_json::from_value(mark["bounds_logical"].clone()).expect("bounds_logical");
        let mapper = CoordinateMapper::new([0.0, 0.0], 120, Transform::Normal, size_px, size_px)
            .expect("mapper");
        let center = mapper
            .pixel_center_logical([bounds[0] + bounds[2] / 2, bounds[1] + bounds[3] / 2])
            .expect("center");
        assert!(
            center[0] >= logical[0] - 2.0
                && center[0] <= logical[0] + logical[2] + 2.0
                && center[1] >= logical[1] - 2.0
                && center[1] <= logical[1] + logical[3] + 2.0,
            "{expected_name}: center {center:?} outside {logical:?}"
        );
        let tag: [u32; 4] =
            serde_json::from_value(mark["tag_bounds_px"].clone()).expect("tag_bounds_px");
        assert!(tag[2] > 0 && tag[3] > 0);
        assert!(tag[0] + tag[2] <= size_px[0] && tag[1] + tag[3] <= size_px[1]);
        for &(other_name, other) in &tags {
            assert!(
                !rects_overlap(tag, other),
                "{expected_name} tag {tag:?} overlaps {other_name} tag {other:?}"
            );
        }
        tags.push((expected_name, tag));
    }
}

#[test]
fn audio_marks_match_rune_tree_at_double_fractional_and_rotated_scales() {
    let mut client = Client::open(&["harness.replay", "inspect", "capture"], false);
    for (variant, expected_scale_120, expected_transform, expected_size) in [
        ("double", 240, "normal", [1600, 1200]),
        ("fractional", 180, "normal", [1536, 1152]),
        ("rot90", 180, "90", [1152, 1536]),
        ("rot180", 180, "180", [1536, 1152]),
        ("rot270", 180, "270", [1152, 1536]),
    ] {
        let reply = client.send(replay_request(variant));
        assert_eq!(reply["status"], "passed", "{variant}: {reply}");
        let snap = &reply["trace"][4]["snap"];
        assert_eq!(snap["scale_120"], expected_scale_120, "{variant}: {snap}");
        assert_eq!(snap["transform"], expected_transform, "{variant}: {snap}");
        assert_eq!(snap["size_px"], json!(expected_size), "{variant}: {snap}");
        let after = &reply["trace"][9]["snap"];
        assert_eq!(after["size_px"], json!(expected_size), "{variant}: {after}");
        assert_eq!(after["scale_120"], expected_scale_120, "{variant}: {after}");
        assert_eq!(after["transform"], expected_transform, "{variant}: {after}");
    }

    let mut panel = open_audio(&["inspect", "capture", "semantic_act"]);
    let snapshot = panel.send(json!({"id": 4, "op": "desktop.snapshot"}));
    let controls = snapshot["controls"].as_array().expect("controls");
    let shot = panel.send(json!({
        "id": 5, "op": "ui.screenshot", "surface": "audio",
        "annotate": {"mode": "interactive", "strategy": "deterministic"}
    }));
    assert_eq!(shot["ok"], true, "{shot}");
    let marks = shot["control_map"]["marks"].as_array().expect("marks");
    let size: [u32; 2] = serde_json::from_value(shot["size_px"].clone()).expect("size_px");
    assert_three_marks_match_tree(marks, controls, size);
}

#[test]
fn audio_mark_activation_checks_original_bound_device_and_unmute_label() {
    let mut client = open_audio(&["inspect", "capture", "semantic_act", "audio.inspect"]);
    let original = client.audio();
    assert_eq!(original["muted"], false);
    assert_eq!(original["volume_pct"], 68);
    let shot = client.send(json!({
        "id": 4, "op": "ui.screenshot", "surface": "audio",
        "annotate": {"mode": "interactive", "strategy": "deterministic"}
    }));
    let mute = shot["control_map"]["marks"]
        .as_array()
        .expect("marks")
        .iter()
        .find(|m| m["name"] == "Mute default output")
        .expect("mute mark");
    let act = json!({
        "id": 5, "op": "ui.act", "request_id": "mute-once",
        "capture": shot["capture"], "mark": mute["mark"], "action": "click"
    });
    let applied = client.send(act.clone());
    assert_eq!(applied["ok"], true, "{applied}");
    assert_eq!(client.send(act), applied);

    let bound = client.send(json!({"id": 6, "op": "ui.inspect", "ref": original["ref"]}));
    assert_eq!(bound["muted"], true, "{bound}");
    assert_eq!(bound["volume_pct"], 68, "{bound}");
    let unmute = client.send(json!({
        "id": 7, "op": "ui.find", "within": {"surface": "audio"},
        "role": "button", "name": "Unmute default output"
    }));
    assert_eq!(unmute["ok"], true, "{unmute}");
}

fn find_mute_mark(shot: &Value) -> &Value {
    shot["control_map"]["marks"]
        .as_array()
        .expect("marks")
        .iter()
        .find(|m| m["name"] == "Mute default output")
        .expect("mute mark")
}

#[test]
fn audio_rejects_unsupported_action_and_oob_zoom_crop() {
    let mut client = open_audio(&["inspect", "capture", "semantic_act"]);
    let first = client.send(json!({
        "id": 4, "op": "ui.screenshot", "surface": "audio",
        "max_width_px": 720,
        "annotate": {"mode": "interactive", "strategy": "deterministic"}
    }));
    assert_eq!(first["ok"], true, "{first}");
    let mute = find_mute_mark(&first);

    let unsupported = client.send(json!({
        "id": 5, "op": "ui.act", "request_id": "bad-set-value",
        "capture": first["capture"], "mark": mute["mark"],
        "action": "set_value", "value": 50
    }));
    assert_eq!(unsupported["error"]["code"], "unsupported", "{unsupported}");

    let content = first["control_map"]["content_size_px"]
        .as_array()
        .or_else(|| first["size_px"].as_array())
        .expect("size");
    let w = content[0].as_u64().expect("width");
    let h = content[1].as_u64().expect("height");
    for region in [
        json!([0, 0, w + 1, h]),
        json!([0, 0, w, h + 1]),
        json!([0, 0, 0, 10]),
        json!([u32::MAX, 0, 2, 10]),
    ] {
        let oob = client.send(json!({
            "id": 6, "op": "ui.zoom", "capture": first["capture"], "region_px": region
        }));
        assert_eq!(oob["error"]["code"], "invalid_argument", "{oob}");
    }
}

#[test]
fn audio_rejects_stale_zoom_parent_and_clicks_after_move_or_recapture() {
    let mut client = open_audio(&["inspect", "capture", "semantic_act"]);
    let shot_req = json!({
        "id": 4, "op": "ui.screenshot", "surface": "audio",
        "annotate": {"mode": "interactive", "strategy": "deterministic"}
    });
    let first = client.send(shot_req.clone());
    let mute_first = find_mute_mark(&first)["mark"].clone();
    let second = client.send(shot_req);
    assert_eq!(second["ok"], true, "{second}");

    let stale_zoom = client.send(json!({
        "id": 8, "op": "ui.zoom", "capture": first["capture"], "region_px": [0, 0, 100, 50]
    }));
    assert_eq!(stale_zoom["error"]["code"], "stale_capture", "{stale_zoom}");

    let stale_click = client.send(json!({
        "id": 9, "op": "ui.act", "request_id": "stale-mark-click",
        "capture": first["capture"], "mark": mute_first, "action": "click"
    }));
    assert_eq!(
        stale_click["error"]["code"], "stale_capture",
        "{stale_click}"
    );

    let now = second["virtual_ms"].as_u64().expect("virtual_ms");
    let moved = client.send(json!({"id": 10, "op": "ui.wait", "until": {"virtual_ms": now + 16}}));
    assert_eq!(moved["ok"], true, "{moved}");
    let mute_second = find_mute_mark(&second)["mark"].clone();
    let stale_after_move = client.send(json!({
        "id": 11, "op": "ui.act", "request_id": "after-move",
        "capture": second["capture"], "mark": mute_second, "action": "click"
    }));
    assert_eq!(
        stale_after_move["error"]["code"], "stale_frame",
        "{stale_after_move}"
    );

    let fresh_mute = client.send(json!({
        "id": 12, "op": "ui.find", "within": {"surface": "audio"},
        "role": "button", "name": "Mute default output"
    }));
    let ok = client.send(json!({
        "id": 13, "op": "ui.act", "request_id": "real-mute",
        "ref": fresh_mute["ref"], "action": "click"
    }));
    assert_eq!(ok["ok"], true, "{ok}");
    let stale_ref = client.send(json!({
        "id": 14, "op": "ui.act", "request_id": "stale-ref-click",
        "ref": fresh_mute["ref"], "action": "click"
    }));
    assert_eq!(stale_ref["error"]["code"], "stale_target", "{stale_ref}");
}

#[test]
fn snap_negative_control_writes_failure_bundle_evidence() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mismatched = fs::read_to_string(SCENARIO).expect("scenario").replace(
        "Mute default output\",\"has_tag\":true",
        "Wrong mute label\",\"has_tag\":true",
    );
    let path = dir.path().join("mismatched.jsonl");
    fs::write(&path, mismatched).expect("write scenario");

    let output = Command::new(DRIVER)
        .current_dir(dir.path())
        .args(["--select", "annotated-marks-and-mute/fractional"])
        .arg(&path)
        .output()
        .expect("run driver");
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("Wrong mute label"), "{stderr}");

    let bundle = dir
        .path()
        .join("target/scenario-failures/annotated-marks-and-mute/fractional");
    let surface = image::open(bundle.join("surface.png"))
        .expect("surface.png")
        .to_rgba8();
    let crop = image::open(bundle.join("crop.png"))
        .expect("crop.png")
        .to_rgba8();
    let report: Value =
        serde_json::from_slice(&fs::read(bundle.join("failure.json")).expect("failure.json"))
            .expect("valid json");
    let [x, y, w, h]: [u32; 4] =
        serde_json::from_value(report["crop_px"].clone()).expect("crop_px");
    assert!(w > 0 && h > 0 && w < surface.width() && h < surface.height());
    assert_eq!(
        crop,
        image::imageops::crop_imm(&surface, x, y, w, h).to_image()
    );
    assert!(report["actual"]["snap"]["control_map"]["marks"].is_array());
    assert!(
        report["actual"]["snap_errors"]
            .as_array()
            .is_some_and(|errors| !errors.is_empty())
    );
}

#[test]
fn snap_rejects_headless_scenario_at_preflight() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("headless-snap.jsonl");
    fs::write(
        &path,
        r#"{"version":1,"scenario":"headless-snap","host":"isolated","backend":"headless"}
{"snap":{"surface":"bar","annotate":{"mode":"interactive"}}}"#,
    )
    .expect("write scenario");
    let output = Command::new(DRIVER)
        .current_dir(dir.path())
        .arg(&path)
        .output()
        .expect("run driver");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("placeholder pixels cannot satisfy visual assertions"),
        "{stderr}"
    );
}
