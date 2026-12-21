// SPDX-License-Identifier: MIT

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdout, Command, Stdio};

use serde_json::{Value, json};

struct Client {
    child: Child,
    replies: BufReader<ChildStdout>,
}

impl Client {
    fn open(grants: &[&str], dry_run: bool) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_kylver-dev-driver"))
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
        client
    }

    fn send(&mut self, value: Value) -> Value {
        let stdin = self.child.stdin.as_mut().expect("stdin");
        writeln!(stdin, "{value}").expect("request");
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
