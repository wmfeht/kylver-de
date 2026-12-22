// SPDX-License-Identifier: MIT

use std::num::NonZeroU32;

use kylver_broker::{
    grants::{Caller, Grants},
    panel::PanelInspection,
    references::References,
};
use kylver_protocol::automation::{ErrorCode, Isolation, Request};
use serde_json::{Value, json};

use super::*;

struct Session {
    caller: Caller,
    refs: References,
    panel: PanelInspection,
}

impl Session {
    fn new(panel: PanelInspection) -> Self {
        let caller = Caller {
            uid: 1000,
            pid: NonZeroU32::MIN,
            process_generation: 1,
            session: "offline-bar".into(),
            isolation: Isolation::Sandboxed,
        };
        let now = Instant::now();
        let deadline = now + WATCH_TTL;
        let mut refs = References::new(Grants::new(caller.clone(), deadline).expect("grants"));
        let consent = refs
            .request(&caller, panel.access(), 8, deadline, now)
            .expect("scoped request");
        refs.decide(&caller, consent, true, now)
            .expect("test grant");
        Self {
            caller,
            refs,
            panel,
        }
    }

    async fn query(&mut self, json: Value) -> Result<Value, ErrorCode> {
        let request: Request = serde_json::from_value(json).expect("request");
        let reply = self
            .panel
            .query(&mut self.refs, &self.caller, request)
            .await?;
        assert!(reply.ok);
        let fields = Value::Object(reply.fields);
        assert_eq!(fields["surface"], self.panel.surface());
        assert_public(&fields);
        Ok(fields)
    }
}

fn assert_public(value: &Value) {
    let fields = value.as_object().expect("reply or control");
    for key in [
        "test_key",
        "author_id",
        "value",
        "node",
        "wl_surface_id",
        "grant",
        "panel",
        "output_id",
        "frame_seq",
        "shell_generation",
    ] {
        assert!(!fields.contains_key(key), "private field {key}");
    }
    if fields.contains_key("role") {
        assert_eq!(fields["actions"], json!([]));
    }
    if let Some(controls) = value["controls"].as_array() {
        controls.iter().for_each(assert_public);
    }
}

#[tokio::test]
async fn scoped_panel_queries_share_one_bar_frame_until_replacement() {
    let mut scene = Scene::new();
    let mut panels = offline_bar();
    let start = Instant::now();
    let (tree, watch) = scene.observe_bar(&mut panels).await;
    let revision = tree.semantic_revision;
    let frame_seq = tree.frame_seq;
    let generation = scene.state.shell.manager_connect_seq();
    let panel = PanelInspection::new(scene.scope, generation, watch, tree).expect("matched bar");
    let surface = panel.surface().to_owned();
    let mut session = Session::new(panel);

    let other = json!({"id":1,"op":"ui.inspect","scope":"other"});
    assert_eq!(session.query(other).await, Err(ErrorCode::Denied));
    let snapshot = session
        .query(json!({"id":2,"op":"desktop.snapshot","scope":surface}))
        .await
        .expect("snapshot");
    assert_eq!(snapshot["bounds_logical"], json!([0, 0, 1920, 30]));
    assert_eq!(snapshot["semantic_revision"], revision);
    assert!(snapshot["frame_id"].is_u64());

    let inspect = session
        .query(json!({"id":3,"op":"ui.inspect","scope":surface,"max_items":128}))
        .await
        .expect("inspect");
    let button = inspect["controls"]
        .as_array()
        .expect("controls")
        .iter()
        .find(|c| c["name"] == BLUETOOTH && c["role"] == "button")
        .expect("Bluetooth");
    assert!(button["ref"].as_str().is_some_and(|id| id.starts_with('b')));
    let find = session
        .query(json!({
            "id":4,"op":"ui.find","within":{"surface":surface},"role":"button","name":BLUETOOTH
        }))
        .await
        .expect("unique button");
    assert_eq!(find["ref"], button["ref"]);
    assert_eq!(find["revision"], revision);
    let stable = session
        .query(json!({"id":5,"op":"ui.wait","until":{"surface":surface,"stable_ms":10}}))
        .await
        .expect("stable");
    assert_eq!(stable["stable_ms"], 10);
    for reply in [inspect, find, stable] {
        assert_eq!(reply["frame_id"], snapshot["frame_id"]);
        assert_eq!(reply["semantic_revision"], revision);
    }

    let wait = json!({"id":6,"op":"ui.wait","until":{"surface":surface,"stable_ms":500}});
    let (result, ()) = tokio::join!(biased; session.query(wait), async {
        assert_ne!(scene.render_bar(&mut panels).frame_seq, frame_seq);
        scene.poll();
    });
    assert!(start.elapsed() < WATCH_TTL);
    assert_eq!(result, Err(ErrorCode::Revoked));
    let retry = json!({"id":7,"op":"ui.inspect","scope":surface});
    assert_eq!(session.query(retry).await, Err(ErrorCode::Denied));
}
