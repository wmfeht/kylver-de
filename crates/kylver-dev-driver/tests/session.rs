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
