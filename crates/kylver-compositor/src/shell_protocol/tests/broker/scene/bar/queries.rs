// SPDX-License-Identifier: MIT

use kylver_broker::panel::PanelInspection;
use kylver_protocol::automation::ErrorCode;
use serde_json::json;

use super::*;
use crate::shell_protocol::tests::broker::session::Session;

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
    let mut session = Session::new(panel, WATCH_TTL);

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
