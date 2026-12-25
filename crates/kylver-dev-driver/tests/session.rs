// SPDX-License-Identifier: MIT

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdout, Command, Stdio};

use serde_json::{Value, json};

#[path = "session/adaptive.rs"]
mod adaptive;
#[path = "session/bluetooth.rs"]
mod bluetooth;
#[path = "session/controls.rs"]
mod controls;
#[path = "session/sliders.rs"]
mod sliders;
#[path = "session/visual.rs"]
mod visual;

struct Client {
    child: Child,
    replies: BufReader<ChildStdout>,
}

impl Client {
    fn open(grants: &[&str], dry_run: bool) -> Self {
        Self::launch(
            Command::new(env!("CARGO_BIN_EXE_kylver-dev-driver")),
            grants,
            dry_run,
        )
        .0
    }

    fn launch(mut command: Command, grants: &[&str], dry_run: bool) -> (Self, Value) {
        let mut child = command
            .arg("--stdio")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("driver");
        let replies = BufReader::new(child.stdout.take().expect("stdout"));
        let mut client = Self { child, replies };
        let hello = client
            .send(json!({"id":1,"op":"hello","version":1,"request":grants,"dry_run":dry_run}));
        assert_eq!(hello["environment"], "offline", "{hello}");
        assert_eq!(hello["timing"], "virtual");
        (client, hello)
    }

    fn send(&mut self, value: Value) -> Value {
        self.write(&value);
        self.receive(&value)
    }

    fn write(&mut self, value: &Value) {
        let stdin = self.child.stdin.as_mut().expect("stdin");
        writeln!(stdin, "{value}").expect("request");
    }

    fn receive(&mut self, value: &Value) -> Value {
        let mut line = String::new();
        self.replies.read_line(&mut line).expect("reply");
        let reply: Value = serde_json::from_str(&line).expect("valid JSON");
        assert_eq!(reply["id"], value["id"]);
        reply
    }

    fn audio(&mut self) -> Value {
        self.send(json!({"id":2,"op":"ui.inspect","scope":"audio.default_output"}))
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        let _ = self.child.wait();
    }
}

#[test]
fn session_device_rehearsal_and_idempotency() {
    for dry in [true, false] {
        let mut client = Client::open(&["audio.inspect", "audio.set_muted"], dry);
        let device = client.audio();
        assert_eq!(device["muted"], false);
        let mut action = json!({"id":3,"op":"ui.act","ref":device["ref"],"expected_revision":device["revision"],"request_id":"m1","action":"set_muted","value":true,"dry_run":false});
        let outcome = client.send(action.clone());
        assert_eq!(
            outcome["status"],
            if dry { "rehearsed" } else { "applied" },
            "{outcome}"
        );
        assert_eq!(client.send(action.clone()), outcome);
        action["value"] = json!(false);
        assert_eq!(
            client.send(action.clone())["error"]["code"],
            "request_conflict"
        );
        let next = client.audio();
        assert_eq!(next["muted"], !dry);
        assert_eq!(next["volume_pct"], 68);
        if !dry {
            let waited=client.send(json!({"id":4,"op":"ui.wait","request_id":"m1","until":{"ref":device["ref"],"muted":true}}));
            assert_eq!(waited["status"], "applied");
            action["value"] = json!(true);
            action["request_id"] = json!("m2");
            assert_eq!(client.send(action.clone())["error"]["code"], "stale_target");
            action["expected_revision"] = next["revision"].clone();
            action["request_id"] = json!("m3");
            assert_eq!(client.send(action)["status"], "unchanged");
        }
    }
}

#[test]
fn session_click_then_semantic_action_rejects_stale_and_cross_session_refs() {
    let mut client = Client::open(&["inspect", "semantic_act", "foreground_input"], false);
    let bar=client.send(json!({"id":2,"op":"ui.find","within":{"surface":"bar"},"key":"luau-bar:kylver.audio:audio_bar_btn"}));
    let mut click = json!({"id":3,"op":"input.perform","request_id":"click","ref":bar["ref"],"events":[{"click":true}],"observe_after":"desktop"});
    let applied = client.send(click.clone());
    assert_eq!(applied["observation"]["surface"], "audio", "{applied}");
    assert_eq!(client.send(click.clone()), applied);
    click["request_id"] = json!("other");
    assert_eq!(client.send(click.clone())["error"]["code"], "stale_target");
    let mute=client.send(json!({"id":4,"op":"ui.find","within":{"surface":"audio"},"role":"button","name":"Mute default output"}));
    let result = client
        .send(json!({"id":5,"op":"ui.act","request_id":"mute","action":"click","ref":mute["ref"]}));
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(client.audio()["muted"], true);
    let mut other = Client::open(&["inspect", "foreground_input"], false);
    assert_eq!(other.send(click)["error"]["code"], "stale_target");
    assert_eq!(other.audio()["muted"], false);
}

#[test]
fn session_audio_after_requires_only_the_observed_scope() {
    let mut client = Client::open(&["audio.inspect", "audio.set_muted"], false);
    let device = client.audio();
    let mut action = json!({
        "id":3,"op":"ui.act","ref":device["ref"],"action":"set_muted","value":true,
        "request_id":"too-wide","observe_after":"desktop"
    });
    let denied = client.send(action.clone());
    assert_eq!(denied["error"]["code"], "denied");
    assert_eq!(client.audio(), device);
    action["request_id"] = json!("scoped");
    action["observe_after"] = json!("ui");
    let applied = client.send(action);
    assert_eq!(applied["status"], "applied");
    assert_eq!(applied["observation"]["ref"], device["ref"]);
    assert_eq!(applied["observation"]["muted"], true);
}

#[test]
fn session_audio_refs_survive_default_switch_without_retargeting() {
    let mut client = Client::open(&["inspect", "foreground_input", "audio.set_muted"], false);
    let original = client.audio();
    for (surface, key) in [
        ("bar", "luau-bar:kylver.audio:audio_bar_btn"),
        ("audio", "luau:kylver.audio:sink:41"),
    ] {
        let control =
            client.send(json!({"id":3,"op":"ui.find","within":{"surface":surface},"key":key}));
        assert_eq!(control["ok"], true, "{control}");
        let click = client.send(json!({"id":4,"op":"input.perform","request_id":surface,"ref":control["ref"],"events":[{"click":true}]}));
        assert_eq!(click["ok"], true, "{click}");
    }
    let current = client.audio();
    assert_eq!(current["volume_pct"], 55);
    assert_ne!(current["ref"], original["ref"]);
    let mut action = json!({
        "op":"ui.act","id":5,"ref":original["ref"],"action":"set_muted","value":true,
        "request_id":"guarded","preconditions":{"still_default":true},"observe_after":"ui"
    });
    let refused = client.send(action.clone());
    assert_eq!(refused["error"]["code"], "stale_target", "{refused}");
    assert_eq!(client.audio(), current);
    action["request_id"] = json!("bound");
    action["preconditions"]["still_default"] = json!(false);
    let result = client.send(action);
    assert_eq!(result["status"], "applied");
    assert_eq!(result["observation"]["ref"], original["ref"]);
    assert_eq!(result["observation"]["muted"], true);
    assert_eq!(result["observation"]["volume_pct"], 68);
    assert_eq!(client.audio()["muted"], false);
    let inspect = client.send(json!({"id":6,"op":"ui.inspect","ref":original["ref"]}));
    assert_eq!(inspect["muted"], true);
    assert_eq!(
        inspect["revision"],
        current["revision"].as_u64().expect("revision") + 1
    );
}

#[test]
fn session_socket_retires_after_accept_and_preserves_replacement() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixStream;
    use std::time::{Duration, Instant};

    let dir = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()
        .expect("private directory");
    let path = dir.path().join("driver.sock");
    let mut child = Command::new(env!("CARGO_BIN_EXE_kylver-dev-driver"))
        .arg("--socket")
        .arg(&path)
        .spawn()
        .expect("driver");
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut client = loop {
        match UnixStream::connect(&path) {
            Ok(stream) => break stream,
            Err(err) if Instant::now() < deadline => {
                assert!(child.try_wait().expect("child status").is_none(), "{err}");
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(err) => panic!("socket unavailable: {err}"),
        }
    };
    client
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("timeout");
    writeln!(client, "{}", json!({"id":1,"op":"hello","version":1})).expect("hello");
    let mut line = String::new();
    BufReader::new(&client).read_line(&mut line).expect("reply");
    let reply: Value = serde_json::from_str(&line).expect("valid JSON");
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(
        UnixStream::connect(&path)
            .expect_err("one connection only")
            .kind(),
        std::io::ErrorKind::NotFound
    );
    fs::write(&path, b"replacement").expect("reuse socket path");
    drop(client);
    assert!(child.wait().expect("driver exit").success());
    assert_eq!(fs::read(&path).expect("replacement file"), b"replacement");
}

fn decoded(image: &Value) -> Vec<u8> {
    use base64::prelude::*;
    BASE64_STANDARD
        .decode(image["data"].as_str().expect("base64 payload"))
        .expect("base64")
}

#[test]
fn session_image_modes_deliver_identical_bytes_and_expire_on_disconnect() {
    use std::os::unix::fs::PermissionsExt;
    let mut client = Client::open(&["capture"], false);
    let mut req = json!({"id":2,"op":"ui.screenshot","scope":"bar","region_px":[1,1,180,16],"delivery":"inline"});
    let inline = client.send(req.clone());
    assert_eq!(inline["ok"], true, "{inline}");
    let bytes = decoded(&inline["image"]);
    assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
    req["delivery"] = json!("file");
    let file = client.send(req.clone());
    let path = std::path::Path::new(file["image"]["path"].as_str().expect("file"));
    assert_eq!(
        path.metadata().expect("metadata").permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(std::fs::read(path).expect("export"), bytes);
    req["delivery"] = json!("handle");
    let image = client.send(req);
    let handle = &image["image"]["handle"];
    let mut chunked = Vec::new();
    loop {
        let chunk = client.send(
            json!({"id":3,"op":"image.read","handle":handle,"offset":chunked.len(),"max_bytes":73}),
        );
        chunked.extend(decoded(&chunk));
        if chunk["next_offset"].is_null() {
            break;
        }
        assert_eq!(chunk["next_offset"], chunked.len());
    }
    assert_eq!(chunked, bytes);
    for (offset, count) in [(bytes.len() + 1, 10), (0, 0), (0, 49153)] {
        let invalid = client.send(
            json!({"id":3,"op":"image.read","handle":handle,"offset":offset,"max_bytes":count}),
        );
        assert_eq!(invalid["error"]["code"], "invalid_argument");
    }
    let mut other = Client::open(&["capture"], false);
    assert_eq!(
        other.send(json!({"id":3,"op":"image.read","handle":handle,"offset":0}))["error"]["code"],
        "stale_capture"
    );
    drop(client);
    assert!(!path.exists());
}

#[test]
fn session_image_grants_and_native_zoom() {
    let mut no_pixels = Client::open(&["inspect"], false);
    assert_eq!(
        no_pixels.send(json!({"id":3,"op":"ui.screenshot"}))["error"]["code"],
        "denied"
    );
    let mut client = Client::open(&["capture"], false);
    let annotated =
        client.send(json!({"id":3,"op":"ui.screenshot","annotate":{"mode":"accessibility"}}));
    assert_eq!(annotated["error"]["code"], "denied");
    let native = client
        .send(json!({"id":3,"op":"ui.screenshot","region_px":[10,2,160,20],"delivery":"inline"}));
    let preview = client
        .send(json!({"id":4,"op":"ui.screenshot","region_px":[10,2,160,20],"max_width_px":80}));
    assert_eq!(preview["size_px"], json!([80, 10]));
    let mut zoom = json!({"id":5,"op":"ui.zoom","capture":preview["capture"],"region_px":[0,0,81,10],"delivery":"inline"});
    assert_eq!(
        client.send(zoom.clone())["error"]["code"],
        "invalid_argument"
    );
    zoom["region_px"] = json!([0, 0, 80, 10]);
    let child = client.send(zoom.clone());
    assert_eq!(child["parent"], preview["capture"]);
    assert_eq!(child["origin_logical"], native["origin_logical"]);
    assert_eq!(decoded(&child["image"]), decoded(&native["image"]));
    assert_eq!(client.send(zoom)["error"]["code"], "stale_capture");
}

#[test]
fn session_strength_errors_precede_mark_and_sequence_resolution() {
    let mut client = Client::open(&["capture", "semantic_act"], false);
    for (strength, code) in [
        ("presented", "unsupported"),
        ("unknown", "invalid_argument"),
        ("rendered_offline", "stale_capture"),
    ] {
        let reply = client.send(json!({
            "id":2,"op":"ui.act","request_id":strength,"require_strength":strength,
            "capture":"stale","mark":1,"action":"click"
        }));
        assert_eq!(reply["error"]["code"], code, "{reply}");
    }
    let rejected = client.send(json!({
        "id":3,"op":"sequence","request_id":"sequence","require_strength":"presented","steps":[]
    }));
    assert_eq!(rejected["error"]["code"], "unsupported", "{rejected}");
    assert_eq!(rejected["delivered"], false);
}

#[test]
fn session_image_marks_are_scoped_and_never_replayed() {
    let mut client = Client::open(
        &["inspect", "semantic_act", "capture", "foreground_input"],
        false,
    );
    let bar=client.send(json!({"id":2,"op":"ui.find","within":{"surface":"bar"},"key":"luau-bar:kylver.audio:audio_bar_btn"}));
    let click=client.send(json!({"id":3,"op":"input.perform","request_id":"click","ref":bar["ref"],"events":[{"click":true}]}));
    assert_eq!(click["ok"], true, "{click}");
    let req = json!({"id":4,"op":"ui.screenshot","surface":"audio","annotate":{"mode":"interactive","strategy":"deterministic"}});
    let first = client.send(req.clone());
    let image = client.send(req);
    assert_eq!(image["ok"], true, "{image}");
    let map: &Value = &image["control_map"];
    let marks = map["marks"].as_array().expect("control map");
    assert!(marks.len() >= 3, "{map}");
    let mute = marks
        .iter()
        .find(|mark| mark["name"] == "Mute default output")
        .expect("mute");
    assert!(mute["tag_bounds_px"].is_array(), "{map}");
    assert!(map.get("content_size_px").is_none());
    assert_eq!(first["control_map"]["marks"], map["marks"]);
    let mut inspect =
        json!({"id":5,"op":"ui.inspect","capture":first["capture"],"mark":mute["mark"]});
    assert_eq!(
        client.send(inspect.clone())["error"]["code"],
        "stale_capture"
    );
    inspect["capture"] = image["capture"].clone();
    assert_eq!(client.send(inspect.clone())["ref"], mute["ref"]);
    let mut action = json!({"id":6,"op":"ui.act","capture":first["capture"],"mark":mute["mark"],"request_id":"stale","action":"click"});
    let stale = client.send(action.clone());
    assert_eq!(stale["error"]["code"], "stale_capture");
    assert_eq!(client.send(action.clone()), stale);
    action["capture"] = image["capture"].clone();
    assert_eq!(
        client.send(action.clone())["error"]["code"],
        "request_conflict"
    );
    assert_eq!(client.audio()["muted"], false);
    action["request_id"] = json!("m1");
    let result = client.send(action.clone());
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(client.send(action), result);
    assert_eq!(client.audio()["muted"], true);
    assert_eq!(client.send(inspect)["error"]["code"], "stale_frame");
    let audit=client.send(json!({"id":7,"op":"ui.screenshot","annotate":{"mode":"accessibility","strategy":"raw","max_marks":3}}));
    assert_eq!(
        audit["control_map"]["marks"]
            .as_array()
            .expect("audit")
            .len(),
        3
    );
}

#[test]
fn session_image_tiny_preview_and_pointer_only_mark() {
    let mut client = Client::open(&["inspect", "capture", "foreground_input"], true);
    let mut shot = json!({"id":2,"op":"ui.screenshot","max_width_px":1,"annotate":{"mode":"interactive","strategy":"raw","max_marks":1,"action":"pointer"}});
    let first = client.send(shot.clone());
    assert_eq!(first["size_px"], json!([1, 1]), "{first}");
    let map = &first["control_map"];
    let _: kylver_protocol::automation::ControlMap =
        serde_json::from_value(map.clone()).expect("typed control map");
    assert_eq!(map["marks"][0]["bounds_px"], json!([0, 0, 1, 1]), "{map}");
    assert_eq!(map["marks"][0].get("tag_bounds_px"), Some(&Value::Null));
    assert!(map.get("content_size_px").is_none());
    let pointer = json!({"id":3,"op":"input.perform","request_id":"p","capture":first["capture"],"mark":1,"events":[{"click":true}]});
    let rehearsal = client.send(pointer);
    assert_eq!(rehearsal["status"], "rehearsed", "{rehearsal}");
    if let Some(offset) = map["next_offset"].as_u64() {
        shot["annotate"]["offset"] = json!(offset);
        let next = client.send(shot);
        assert_ne!(
            next["control_map"]["marks"][0]["ref"],
            map["marks"][0]["ref"]
        );
    }
    let unsupported = client.send(json!({"id":4,"op":"ui.screenshot","delivery":"url"}));
    assert_eq!(unsupported["error"]["code"], "unsupported");
}

fn bar_click(client: &mut Client) -> Value {
    let bar = client.send(json!({
        "id":3, "op":"ui.find","within":{"surface":"bar"},
        "key":"luau-bar:kylver.audio:audio_bar_btn"
    }));
    assert_eq!(bar["ok"], true, "{bar}");
    json!({"op":"input.perform","ref":bar["ref"],"events":[{"click":true}]})
}

fn mute_step(device: &Value, muted: bool) -> Value {
    json!({"op":"ui.act","ref":device["ref"],"action":"set_muted","value":muted})
}

#[test]
fn session_sequence_invalid_final_step_rejects_before_first_click() {
    let mut client = Client::open(&["inspect", "foreground_input"], false);
    let click = bar_click(&mut client);
    let mute = mute_step(&client.audio(), true);
    for (index, (step, code)) in [
        (json!({"op":"sequence","steps":[]}), "unsupported"),
        (json!({"op":"input.perform","ref":"missing","events":[{"click":true}]}), "stale_target"),
        (json!({"op":"input.perform","ref":click["ref"],"events":[{"click":true}],"dry_run":true}), "invalid_argument"),
        (mute,"denied")
    ].into_iter().enumerate() {
        let mut request = json!({"op":"sequence","id":4,"request_id":format!("bad{index}"),"steps":[click,step]});
        let rejected = client.send(request.clone());
        assert_eq!(rejected["error"]["code"],code,"{rejected}");
        assert_eq!(rejected["completed"],json!([]));
        assert_eq!(rejected["delivered"],false);
        assert_eq!(client.send(request.clone()),rejected);
        request["steps"] = json!([click]);
        assert_eq!(client.send(request)["error"]["code"],"request_conflict");
    }
    let snapshot = client.send(json!({"id":5,"op":"desktop.snapshot"}));
    assert_eq!(snapshot["surface"], "bar");
    assert_eq!(snapshot["structural_revision"], 1);
}

#[test]
fn session_sequence_rejects_positional_preconditions_before_changing_audio() {
    let mut client = Client::open(&["audio.inspect", "audio.set_muted"], false);
    let device = client.audio();
    let mut tail = mute_step(&device, false);
    tail["preconditions"] = json!([true]);
    let mut request = json!({"id":3,"op":"sequence","request_id":"malformed",
        "steps":[mute_step(&device,true),tail]});
    let rejected = client.send(request.clone());
    assert_eq!(rejected["error"]["code"], "invalid_argument", "{rejected}");
    assert_eq!(rejected["completed"], json!([]));
    assert_eq!(rejected["delivered"], false);
    assert_eq!(client.send(request.clone()), rejected);
    request["steps"][1]["preconditions"] = json!({"still_default":true});
    assert_eq!(client.send(request)["error"]["code"], "request_conflict");
    assert_eq!(client.audio(), device);
}

#[test]
fn session_sequence_panel_change_stops_before_audio_and_replays_prefix() {
    let mut client = Client::open(&["inspect", "foreground_input", "audio.set_muted"], false);
    let device = client.audio();
    let request = json!({"id":4,"op":"sequence","request_id":"change","observe_after":"desktop",
        "steps":[bar_click(&mut client),mute_step(&device,true)]});
    let interrupted = client.send(request.clone());
    assert_eq!(interrupted["ok"], false, "{interrupted}");
    assert_eq!(interrupted["error"]["code"], "interrupted");
    assert_eq!(interrupted["status"], "interrupted");
    assert_eq!(interrupted["completed"], json!([0]));
    assert_eq!(interrupted["stopped_before"], 1);
    assert_eq!(interrupted["observation"]["surface"], "audio");
    assert_eq!(client.send(request), interrupted);
    assert_eq!(client.audio(), device);
}

#[test]
fn session_sequence_audio_revalidates_and_deduplicates_whole_request() {
    for dry in [true, false] {
        let mut client = Client::open(&["audio.inspect", "audio.set_muted"], dry);
        let device = client.audio();
        let mut request = json!({"id":3,"op":"sequence","request_id":"audio","observe_after":"ui",
            "steps":[mute_step(&device,true),mute_step(&device,false)]});
        let outcome = client.send(request.clone());
        assert_eq!(
            outcome["status"],
            if dry { "rehearsed" } else { "applied" },
            "{outcome}"
        );
        assert_eq!(
            outcome["completed"],
            if dry { json!([]) } else { json!([0, 1]) }
        );
        assert_eq!(outcome["observation"]["ref"], device["ref"]);
        assert_eq!(outcome["observation"]["muted"], false);
        assert_eq!(outcome["observation"]["volume_pct"], 68);
        assert_eq!(outcome["observation"]["revision"], if dry { 1 } else { 3 });
        assert_eq!(client.send(request.clone()), outcome);
        request["steps"][1]["value"] = json!(true);
        assert_eq!(client.send(request)["error"]["code"], "request_conflict");
        assert_eq!(
            client.audio()["revision"],
            outcome["observation"]["revision"]
        );
    }
}

#[test]
fn session_sequence_limits_and_observation_grant_are_preflighted() {
    let mut client = Client::open(&["audio.inspect", "audio.set_muted"], false);
    let device = client.audio();
    let step = mute_step(&device, true);
    for (index, (count, timeout, after, code)) in [
        (0, 5000, "none", "invalid_argument"),
        (17, 5000, "none", "invalid_argument"),
        (1, 5001, "none", "invalid_argument"),
        (1, 0, "none", "invalid_argument"),
        (1, 5000, "desktop", "denied"),
    ]
    .into_iter()
    .enumerate()
    {
        let request = json!({"id":4,"op":"sequence","request_id":format!("limits{index}"),"timeout_ms":timeout,
            "observe_after":after,"steps":vec![step.clone();count]});
        let response = client.send(request);
        assert_eq!(response["error"]["code"], code, "{response}");
        assert_eq!(response["completed"], json!([]));
    }
    assert_eq!(client.audio(), device);
    let request = json!({"id":5,"op":"sequence","request_id":"timeout","timeout_ms":16,
        "steps":[step,mute_step(&device,false)]});
    let response = client.send(request);
    assert_eq!(response["reason"], "timeout", "{response}");
    assert_eq!(response["completed"], json!([0]));
    assert_eq!(client.audio()["muted"], true);
}

#[test]
fn session_sequence_rechecks_revision_before_second_step() {
    let mut client = Client::open(&["audio.inspect", "audio.set_muted"], false);
    let device = client.audio();
    let mut stale = mute_step(&device, false);
    stale["expected_revision"] = device["revision"].clone();
    let mut request = json!({"id":4,"op":"sequence","request_id":"guard","observe_after":"ui",
        "steps":[mute_step(&device,true),stale],"dry_run":true});
    let rehearsal = client.send(request.clone());
    assert_eq!(rehearsal["status"], "rehearsed");
    assert_eq!(rehearsal["observation"]["muted"], false);
    request["dry_run"] = json!(false);
    request["request_id"] = json!("deliver");
    let result = client.send(request);
    assert_eq!(result["status"], "interrupted");
    assert_eq!(result["reason"], "stale_target");
    assert_eq!(result["completed"], json!([0]));
    assert_eq!(result["observation"]["muted"], true);
    assert_eq!(result["observation"]["volume_pct"], 68);
}

#[test]
fn session_sequence_deadline_must_allow_for_pointer_motion_before_press() {
    let mut client = Client::open(&["inspect", "foreground_input"], false);
    let request = json!({"id":4,"op":"sequence","request_id":"short","timeout_ms":16,
        "steps":[bar_click(&mut client)]});
    let rejected = client.send(request);
    assert_eq!(rejected["error"]["code"], "timeout", "{rejected}");
    assert_eq!(rejected["completed"], json!([]));
    let snapshot = client.send(json!({"id":5,"op":"desktop.snapshot"}));
    assert_eq!(snapshot["surface"], "bar");
    assert_eq!(snapshot["structural_revision"], 1);
}

fn audio_replay() -> Value {
    let mut lines = include_str!("../../../tests/scenarios/audio/mute-preserves-volume.jsonl")
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("audio JSONL"));
    let header = lines.next().expect("header");
    json!({"id":3,"op":"harness.replay","header":header,"variant":"compact","steps":lines.collect::<Vec<_>>()})
}

#[test]
fn harness_replay_is_private_and_compares_the_first_difference() {
    let mut client = Client::open(&["harness.replay", "audio.inspect"], false);
    let before = client.audio();
    let mut request = audio_replay();
    let reply = client.send(request.clone());
    assert_eq!(reply["status"], "passed", "{reply}");
    assert_eq!(reply["variant"]["id"], "compact");
    assert_eq!(reply["first_divergence"], Value::Null);
    let trace = &reply["trace"];
    assert_eq!(trace[7]["default_output"]["muted"], true);
    assert_eq!(trace[7]["default_output"]["volume_pct"], 68);
    assert_eq!(trace[7]["surface"], "audio");
    assert_eq!(trace[2]["renderer"], "production-panel-driver");
    assert_eq!(trace[2]["view_mode"], "interactive");
    assert_eq!(trace[2]["config"]["variant"]["size"], json!([800, 600]));
    assert_eq!(trace[2]["config"]["fixture"], "rich");
    assert!(trace[2]["config"]["theme_preset"].is_string());
    assert_eq!(trace[2]["changes"]["surface"], json!(["bar", "audio"]));
    assert_eq!(trace[4]["resolved"]["key"], trace[4]["recipient"]);
    assert_eq!(trace[4]["resolved"]["name"], "Mute default output");
    assert!(trace[4]["frame_id"].is_number());
    assert!(
        trace[4]["effects"]
            .as_array()
            .is_some_and(|entries| !entries.is_empty())
    );
    assert_eq!(trace[4]["changes"]["outputs"]["after"][0]["muted"], true);
    request["expected_trace"] = trace.clone();
    assert_eq!(client.send(request.clone()), reply);
    request["expected_trace"][2]["recipient"] = json!("wrong");
    request["expected_trace"][3]["at_ms"] = json!(0);
    let mismatch = client.send(request);
    assert_eq!(mismatch["status"], "diverged");
    assert_eq!(mismatch["first_divergence"], 4);
    assert_eq!(mismatch["trace"].as_array().expect("trace").len(), 3);
    assert_eq!(client.audio(), before);
}

#[test]
fn harness_replay_failed_assertion_stops_before_remaining_steps() {
    let mut client = Client::open(&["harness.replay"], false);
    let mut request = audio_replay();
    request["steps"][1] = json!({"expect":{"device":{"ref":"speakers","muted":true}},"message":"fixture starts muted"});
    let reply = client.send(request);
    assert_eq!(reply["first_divergence"], 3);
    assert_eq!(reply["trace"][1]["ok"], false);
    assert_eq!(reply["trace"].as_array().expect("trace").len(), 2);
}

#[test]
fn harness_replay_preflights_host_variant_limits_and_every_step() {
    let mut client = Client::open(&["harness.replay"], false);
    for (path, value) in [
        ("/header/host", json!("live")),
        ("/variant", json!("unknown")),
        ("/steps/7", json!({"tick":{"ms":1},"extra":true})),
        ("/steps/7", json!({"tick":{"ms":15000}})),
        ("/steps", json!(vec![json!({"tick":{"ms":1}}); 17])),
        ("/steps/7/message", json!("x".repeat(16384))),
    ] {
        let mut request = audio_replay();
        *request.pointer_mut(path).expect("scenario field") = value;
        assert_eq!(
            client.send(request)["error"]["code"],
            "invalid_argument",
            "{path}"
        );
    }
    let mut external = audio_replay();
    external["path"] = json!("/etc/passwd");
    assert_eq!(client.send(external)["error"]["code"], "invalid_argument");
}

#[test]
fn harness_replay_needs_explicit_grant_and_refuses_dry_runs() {
    let mut denied = Client::open(&["inspect", "semantic_act", "foreground_input"], false);
    assert_eq!(denied.send(audio_replay())["error"]["code"], "denied");
    for session_dry in [true, false] {
        let mut client = Client::open(&["harness.replay"], session_dry);
        let mut request = audio_replay();
        request["dry_run"] = json!(!session_dry);
        assert_eq!(client.send(request)["error"]["code"], "unsupported");
    }
}

#[test]
fn session_bar_tags_are_outside_content_and_zoom_uses_only_content() {
    let mut client = Client::open(&["inspect", "capture"], false);
    let mut req = json!({"id":2, "op":"ui.screenshot","region_px":[11,0,437,30],"max_width_px":393,"delivery":"inline"});
    let plain = client.send(req.clone());
    assert_eq!(plain["ok"], true);
    req["annotate"] = json!({"mode":"accessibility"});
    let shot = client.send(req.clone());
    let map = &shot["control_map"];
    assert_eq!(map["content_size_px"], plain["size_px"]);
    assert_eq!(shot["preview_scale"], plain["preview_scale"]);
    assert_eq!(shot["origin_logical"], plain["origin_logical"]);
    let h = plain["size_px"][1].as_u64().expect("height");
    let png = image::load_from_memory(&decoded(&shot["image"])).expect("png");
    assert_eq!(shot["size_px"], json!([png.width(), png.height()]));
    assert_eq!(shot["size_px"], json!([393, h + 20]));
    assert_eq!(map["marks"][0]["bounds_px"][0], 0);
    for mark in map["marks"].as_array().expect("marks") {
        assert!(mark["tag_bounds_px"][1].as_u64().expect("tag y") >= h);
    }
    let repeated = client.send(req);
    assert_eq!(repeated["image"], shot["image"]);
    let mut zoom =
        json!({"id":3,"op":"ui.zoom","capture":repeated["capture"],"region_px":[0,h,10,1]});
    assert_eq!(
        client.send(zoom.clone())["error"]["code"],
        "invalid_argument"
    );
    zoom["region_px"] = json!([0, 0, 393, h]);
    assert_eq!(client.send(zoom)["size_px"], json!([437, 30]));
}

#[test]
fn session_filtered_panel_tags_clear_even_unselected_controls() {
    let mut client = Client::open(&["inspect", "capture", "foreground_input"], false);
    let mut open = bar_click(&mut client);
    open["id"] = json!(2);
    open["request_id"] = json!("panel");
    assert_eq!(client.send(open)["ok"], true);
    let mut request = json!({"id":4,"op":"ui.screenshot","annotate":{"mode":"accessibility"}});
    let full = client.send(request.clone());
    let zones = full["control_map"]["marks"]
        .as_array()
        .expect("all controls");
    request["annotate"]["role"] = json!("button");
    let filtered = client.send(request);
    let buttons = filtered["control_map"]["marks"]
        .as_array()
        .expect("buttons");
    assert!(buttons.len() < zones.len());
    let rect =
        |bounds: &Value| serde_json::from_value::<[u32; 4]>(bounds.clone()).expect("rectangle");
    for name in ["Mute output", "Mute microphone"] {
        let mute = zones
            .iter()
            .find(|m| m["name"] == name)
            .expect("mute button");
        let [x, y, w, h] = rect(&mute["bounds_px"]);
        let [a, b, u, v] = rect(&mute["tag_bounds_px"]);
        assert!(a + u <= x || x + w <= a, "{name} tag must sit to the side");
        assert!(
            b >= y && b + v <= y + h,
            "{name} tag must clear the heading"
        );
    }
    let microphone = buttons
        .iter()
        .find(|m| m["name"] == "Rode NT-USB Microphone")
        .expect("microphone");
    assert!(microphone["tag_bounds_px"].is_array());
    for button in buttons {
        if button["test_key"] == "luau-panel-backdrop" {
            assert_eq!(button["tag_bounds_px"], Value::Null);
            continue;
        }
        let [x, y, w, h] = rect(&button["tag_bounds_px"]);
        for zone in zones
            .iter()
            .filter(|z| z["test_key"] != "luau-panel-backdrop")
        {
            let [a, b, u, v] = rect(&zone["bounds_px"]);
            assert!(
                x + w <= a || a + u <= x || y + h <= b || b + v <= y,
                "{button} overlaps {zone}"
            );
        }
    }
}

#[test]
fn harness_replay_restores_recorded_gaps_and_bounds_the_complete_schedule() {
    let mut client = Client::open(&["harness.replay"], false);
    let mut req = audio_replay();
    req["steps"] = json!([
        {"remember":{"device":"default_output"},"as":"first"},
        {"tick":{"ms":64}},
        {"remember":{"device":"default_output"},"as":"second"}
    ]);
    let reply = client.send(req.clone());
    let trace = &reply["trace"];
    req["steps"].as_array_mut().expect("steps").remove(1);
    req["expected_trace"] = json!([trace[0], trace[2]]);
    req["expected_trace"][1]["line"] = json!(3);
    assert_eq!(client.send(req.clone())["first_divergence"], 3);
    req["preserve_timing"] = json!(true);
    let replay = client.send(req.clone());
    assert_eq!(replay["status"], "passed", "{replay}");
    assert_eq!(replay["trace"], req["expected_trace"]);
    for (start, end) in [
        (95, 95),
        (200, 199),
        (15200, 15200),
        (u64::MAX, u64::MAX),
        (160, u64::MAX),
    ] {
        let mut invalid = req.clone();
        invalid["expected_trace"][1]["start_ms"] = json!(start);
        invalid["expected_trace"][1]["at_ms"] = json!(end);
        invalid["expected_trace"][0]["recipient"] = json!("earlier divergence");
        assert_eq!(client.send(invalid)["error"]["code"], "invalid_argument");
    }
    req["expected_trace"] = Value::Null;
    assert_eq!(client.send(req)["error"]["code"], "invalid_argument");
}

#[test]
fn harness_replay_records_audio_control_changes_on_each_service_frame() {
    let mut client = Client::open(&["harness.replay"], false);
    let mut req = audio_replay();
    let mut steps = vec![json!({"remember":{"device":"default_output"},"as":"device"})];
    for muted in [true, false].into_iter().cycle().take(12) {
        steps.push(json!({"activate":{"ref":"device","action":"set_muted","value":muted}}));
    }
    req["steps"] = json!(steps);
    let reply = client.send(req.clone());
    assert_eq!(reply["status"], "passed", "{reply}");
    let trace = reply["trace"].as_array().expect("trace");
    assert_eq!(trace.len(), steps.len());
    for (index, frame) in trace.iter().enumerate().skip(1) {
        assert_eq!(frame["changes"]["controls_changed"], true, "{frame}");
        assert_eq!(frame["default_output"]["muted"], index % 2 == 1);
        assert_eq!(frame["at_ms"], 96 + index * 16);
    }
    req["expected_trace"] = reply["trace"].clone();
    req["preserve_timing"] = json!(true);
    assert_eq!(client.send(req), reply);
}

#[test]
fn harness_replay_delay_exposes_first_reply_timing_divergence() {
    let mut client = Client::open(&["harness.replay"], false);
    let mut req = audio_replay();
    req["steps"] = json!([
        {"remember":{"device":"default_output"},"as":"device"},
        {"fault":"delay_reply"},
        {"activate":{"ref":"device","action":"set_muted","value":true}},
        {"activate":{"ref":"device","action":"set_muted","value":false}}
    ]);
    let reply = client.send(req.clone());
    let trace = &reply["trace"];
    assert_eq!(trace[2]["at_ms"], 272);
    assert_eq!(trace[3]["at_ms"], 288);
    assert_eq!(trace[2]["effects"][0]["status"], "applied");
    assert_eq!(
        trace[2]["resolved"]["device"],
        trace[0]["resolved"]["device"]
    );
    assert_eq!(trace[2]["semantic_revision"], 2);
    req["expected_trace"] = trace.clone();
    req["preserve_timing"] = json!(true);
    assert_eq!(client.send(req.clone()), reply);
    req["expected_trace"][2]["at_ms"] = json!(112);
    let mismatch = client.send(req);
    assert_eq!(mismatch["first_divergence"], 4);
    assert_eq!(mismatch["trace"].as_array().expect("steps").len(), 3);
}

#[test]
fn harness_replay_distinguishes_intercepted_actions_from_observed_changes() {
    let mut client = Client::open(&["harness.replay"], false);
    let mut req = audio_replay();
    req["steps"] = json!([
        {"remember":{"device":"default_output"},"as":"device"},
        {"fault":"suppress_service_update"},
        {"activate":{"ref":"device","action":"set_muted","value":true}},
        {"expect":{"device":{"ref":"device","muted":true}},"message":"must change"}
    ]);
    let reply = client.send(req);
    assert_eq!(reply["first_divergence"], 5);
    let muted = &reply["trace"][2];
    assert_eq!(muted["effects"][0]["status"], "accepted");
    assert_eq!(muted["changes"], json!({}));
    assert_eq!(muted["default_output"]["muted"], false);
    assert_eq!(reply["trace"][3]["effects"], json!([]));
}

#[test]
fn session_clock_virtual_waits_are_repeatable_and_use_absolute_time() {
    let mut samples = Vec::new();
    for _ in 0..2 {
        let mut client = Client::open(&["inspect", "capture"], false);
        let start = client.send(json!({"id":2,"op":"desktop.snapshot"}));
        let now = start["virtual_ms"].as_u64().expect("virtual time");
        let advance = json!({"id":3,"op":"ui.wait","until":{"virtual_ms":now+33}});
        let next = client.send(advance.clone());
        assert_eq!(next["virtual_ms"], now + 33, "{next}");
        assert_eq!(client.send(advance), next);
        let stable=client.send(json!({"id":4,"op":"ui.wait","until":{"surface":"bar","stable_ms":150},"timeout_ms":500}));
        assert_eq!(stable["ok"], true, "{stable}");
        assert!(stable["virtual_ms"].as_u64().expect("time") >= now + 183);
        let shot=client.send(json!({"id":5,"op":"ui.screenshot","surface":"bar","delivery":"inline","region_px":[0,0,150,20]}));
        assert_eq!(shot["virtual_ms"], stable["virtual_ms"], "{shot}");
        assert!(shot["image"]["data"].is_string());
        samples.push((stable["virtual_ms"].clone(), shot["image"]["data"].clone()));
    }
    assert_eq!(samples[0], samples[1]);
}

#[test]
fn session_clock_virtual_wait_rejects_unreachable_targets_without_advancing() {
    let mut client = Client::open(&["inspect"], false);
    let start = client.send(json!({"id":2,"op":"desktop.snapshot"}));
    let now = start["virtual_ms"].as_u64().expect("virtual time");
    for (until, code) in [
        (json!({"virtual_ms":now-1}), "invalid_argument"),
        (json!({"virtual_ms":u64::MAX}), "timeout"),
        (json!({"virtual_ms":now+21}), "timeout"),
        (json!({"surface":"missing","stable_ms":20}), "stale_target"),
        (json!({"surface":"bar","stable_ms":21}), "invalid_argument"),
    ] {
        let result = client.send(json!({"id":3,"op":"ui.wait","until":until,"timeout_ms":20}));
        assert_eq!(result["error"]["code"], code, "{result}");
    }
    assert_eq!(client.send(json!({"id":2,"op":"desktop.snapshot"})), start);
    let mut denied = Client::open(&["capture"], false);
    let result = denied.send(json!({"id":4,"op":"ui.wait","until":{"virtual_ms":now+1}}));
    assert_eq!(result["error"]["code"], "denied");
}
