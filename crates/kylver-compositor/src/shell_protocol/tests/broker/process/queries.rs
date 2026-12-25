// SPDX-License-Identifier: MIT

use kylver_broker::panel::PanelInspection;
use kylver_protocol::automation::ErrorCode;
use serde_json::{Value, json};

use super::super::session::Session;
use super::*;

const PRIVATE_FIELDS: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/fixtures/panel-inspection"
);

impl Fixture {
    async fn inspect(&mut self, scope: InspectPanel) -> Option<PanelInspection> {
        let socket = path(self.server.socket_path());
        let generation = self.state.shell.manager_connect_seq();
        self.drive(PanelInspection::open(
            &socket,
            compositor(),
            scope,
            generation,
            Instant::now() + TTL,
        ))
        .await
    }
}

fn redacted_controls(inspect: &Value) -> &Value {
    let frame = inspect.to_string();
    for private in ["fixture-plain", "fixture-secret", "•", "private-"] {
        assert!(!frame.contains(private));
    }
    let controls = inspect["controls"].as_array().expect("controls");
    let mut inputs = 0;
    for field in controls.iter().filter(|c| c["role"] == "textinput") {
        assert_eq!(field["name_status"], "redacted");
        assert!(field["name"].is_null());
        assert_eq!(field["actions"], json!([]));
        inputs += 1;
    }
    assert_eq!(inputs, 2);
    controls
        .iter()
        .find(|c| c["name"] == "Check panel" && c["role"] == "button")
        .expect("public button")
}

#[tokio::test]
#[ignore = "run mise run test-panel-inspection to build the matching shell"]
async fn panel_process_queries_redact_fields_and_stop_on_shell_exit() {
    let mut fixture = Fixture::new();
    let shell = fixture.launch(PRIVATE_FIELDS).await;
    let before = fixture.bar().expect("bar").last_frame_seq;
    let issued = Instant::now();
    let scope = fixture.grant(3);
    let panel = fixture.inspect(scope).await.expect("private panel");
    assert_ne!(fixture.bar().expect("bar").last_frame_seq, before);
    let surface = panel.surface().to_owned();
    let mut session = Session::new(panel, TTL);

    let other = json!({"id":1,"op":"ui.inspect","scope":"other"});
    assert_eq!(session.query(other).await, Err(ErrorCode::Denied));
    let snapshot = session
        .query(json!({"id":2,"op":"desktop.snapshot","scope":surface}))
        .await
        .expect("snapshot");
    let inspect = session
        .query(json!({
            "id":3,"op":"ui.inspect","scope":surface,"include_non_actionable":true,"max_items":128
        }))
        .await
        .expect("controls");
    let button = redacted_controls(&inspect);
    assert!(button["ref"].as_str().is_some_and(|id| id.starts_with('b')));
    let found = session
        .query(json!({
            "id":4,"op":"ui.find","within":{"surface":surface},"role":"button","name":"Check panel"
        }))
        .await
        .expect("unique button");
    assert_eq!(found["ref"], button["ref"]);
    assert!(snapshot["frame_id"].is_u64());
    let stable = fixture
        .drive(session.query(json!({
            "id":5,"op":"ui.wait","until":{"surface":surface,"stable_ms":10}
        })))
        .await
        .expect("stable frame");
    assert_eq!(stable["stable_ms"], 10);
    for reply in [inspect, found, stable] {
        assert_eq!(reply["frame_id"], snapshot["frame_id"]);
        assert_eq!(reply["semantic_revision"], snapshot["semantic_revision"]);
    }

    let wait = json!({"id":6,"op":"ui.wait","until":{"surface":surface,"stable_ms":1000}});
    let (result, ()) = tokio::join!(biased; session.query(wait), async {
        drop(shell);
        fixture.until(|f| !f.state.shell.is_connected()).await;
    });
    assert!(issued.elapsed() < TTL);
    assert_eq!(result, Err(ErrorCode::Revoked));
    let retry = json!({"id":7,"op":"ui.inspect","scope":surface});
    assert_eq!(session.query(retry).await, Err(ErrorCode::Denied));
    assert!(fixture.inspect(scope).await.is_none());
}

#[tokio::test]
#[ignore = "run mise run test-panel-inspection to build the matching shell"]
async fn panel_process_reads_a_bundled_bar() {
    let mut fixture = Fixture::new();
    let _shell = fixture.launch(BUNDLED).await;
    let scope = fixture.grant(4);
    let panel = fixture.inspect(scope).await.expect("bundled panel");
    let request = json!({"id":1,"op":"ui.inspect","scope":panel.surface()});
    let mut session = Session::new(panel, TTL);
    let inspect = session.query(request).await.expect("bundled controls");
    let controls = inspect["controls"].as_array().expect("controls");
    assert!(
        controls
            .iter()
            .any(|c| c["role"] == "button" && c["name"].is_string())
    );
    assert!(fixture.inspect(scope).await.is_none());
}

async fn read_counter(fixture: &mut Fixture, grant: u64) -> u32 {
    let scope = fixture.grant(grant);
    let panel = fixture.inspect(scope).await.expect("updating panel");
    let request = json!({"id":1,"op":"ui.inspect","scope":panel.surface()});
    let mut session = Session::new(panel, TTL);
    let inspect = session.query(request).await.expect("counter controls");
    let full = session
        .query(json!({
            "id":2,"op":"ui.inspect","scope":inspect["surface"],"include_non_actionable":true
        }))
        .await
        .expect("private fields");
    redacted_controls(&full);
    inspect["controls"]
        .as_array()
        .expect("controls")
        .iter()
        .filter(|c| c["role"] == "button")
        .find_map(|c| c["name"].as_str()?.strip_prefix("Tick "))
        .expect("counter button")
        .parse()
        .expect("numeric counter")
}

#[tokio::test]
#[ignore = "run mise run test-panel-inspection to build the matching shell"]
async fn panel_process_offline_counter_changes_between_observations() {
    let mut fixture = Fixture::new();
    let extensions = tempfile::tempdir().expect("extensions");
    let updates = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/panel-updates"
    );
    for (dir, id) in [
        (PRIVATE_FIELDS, "fixture.inspection"),
        (updates, "fixture.updates"),
    ] {
        let target = extensions.path().join(id);
        std::fs::create_dir(&target).expect("extension");
        for file in ["init.luau", "manifest.toml"] {
            let source = PathBuf::from(dir).join(id).join(file);
            std::fs::copy(source, target.join(file)).expect("fixture");
        }
    }
    let _shell = fixture
        .launch(extensions.path().to_str().expect("path"))
        .await;
    let first = read_counter(&mut fixture, 1).await;
    let frame = fixture.bar().expect("bar").last_frame_seq;
    fixture
        .until(|f| f.bar().is_some_and(|bar| bar.last_frame_seq != frame))
        .await;
    fixture.wait_for_settled_bar().await;
    assert!(read_counter(&mut fixture, 2).await > first);
}
