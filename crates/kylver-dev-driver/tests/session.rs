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
