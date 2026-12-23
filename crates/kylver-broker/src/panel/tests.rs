// SPDX-License-Identifier: MIT

use std::num::{NonZeroU32, NonZeroU64};

use kylver_protocol::automation::{Isolation, NameStatus, read_frame, write_frame};
use kylver_protocol::ipc::broker::{
    panel::{OBSERVATION_BYTES, ObservePanel, ObservedPanel, PanelNode},
    scene::{Event, FRAME_BYTES, VERSION},
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};

use super::*;
use crate::grants::Grants;

#[cfg(debug_assertions)]
mod consent;
mod routing;
#[cfg(debug_assertions)]
mod updates;

const TTL: Duration = Duration::from_secs(5);

fn scene() -> PanelScene {
    PanelScene {
        scope: InspectPanel {
            version: VERSION,
            grant: NonZeroU64::MIN,
            panel: NonZeroU64::MIN,
        },
        structural_revision: 14,
        shell_generation: 2,
        wl_surface_id: 27,
        output_id: 1,
        output_epoch: 8,
        origin_logical: [-8, 32],
        size_logical: [640, 32],
        scale_120: 150,
        last_frame_seq: Some(71),
        routing: Default::default(),
    }
}

fn tree() -> PanelTree {
    let nodes = [
        "Bluetooth · Connected\nSony WH-1000XM5 · 85%",
        "More",
        "More",
        "Text",
    ]
    .into_iter()
    .enumerate()
    .map(|(i, name)| PanelNode {
        node: 1000 + i as u64,
        depth: 1 + i as u8,
        role: if i == 3 { "label" } else { "button" }.to_owned(),
        name: Some(name.to_owned()),
        name_status: NameStatus::Ok,
        bounds_logical: [12.25 + i as f64 * 13., 3., 5., 6.],
        states: vec![],
        actions: if i == 3 { vec![] } else { vec!["click".into()] },
    })
    .collect();
    PanelTree {
        wl_surface_id: 27,
        frame_seq: 71,
        semantic_revision: 11,
        size_logical: [640, 32],
        scale_120: 150,
        nodes,
    }
}

fn trusted() -> TrustedExecutable {
    let executable = std::env::current_exe().expect("test binary");
    TrustedExecutable::sibling("kylver", Some(&executable)).expect("trusted")
}

fn observation(change: impl FnOnce(&mut ObservedPanel)) -> Vec<u8> {
    let mut observation = ObservedPanel {
        scene: scene(),
        tree: tree(),
    };
    change(&mut observation);
    let mut response = Vec::new();
    write_frame(&mut response, &observation, OBSERVATION_BYTES).expect("observation");
    assert!(response.len() > FRAME_BYTES);
    response
}

async fn serve_observation(listener: UnixListener, response: &[u8], close: bool) -> UnixStream {
    let (mut peer, _) = listener.accept().await.expect("connection");
    let mut bytes = Vec::new();
    BufReader::new(&mut peer)
        .read_until(b'\n', &mut bytes)
        .await
        .expect("request");
    let request = read_frame::<ObservePanel>(&mut bytes.as_slice(), FRAME_BYTES)
        .expect("valid request")
        .expect("complete request");
    assert_eq!(request.observe, scene().scope);
    peer.write_all(response).await.expect("send");
    if close {
        peer.shutdown().await.expect("close");
    }
    peer
}

async fn observe(response: &[u8], close: bool) -> (Option<PanelInspection>, UnixStream) {
    let dir = tempfile::tempdir().expect("temp");
    let path = dir.path().join("scene");
    let listener = UnixListener::bind(&path).expect("socket");
    let connect = PanelInspection::open(
        &path,
        trusted(),
        scene().scope,
        scene().shell_generation,
        Instant::now() + TTL,
    );
    let serve = serve_observation(listener, response, close);
    tokio::join!(connect, serve)
}

async fn watch() -> (SceneWatch, UnixStream) {
    let dir = tempfile::tempdir().expect("temp");
    let path = dir.path().join("scene");
    let listener = UnixListener::bind(&path).expect("socket");
    let connect = SceneWatch::open(&path, trusted(), scene().scope, Instant::now() + TTL);
    let serve = async {
        let (mut peer, _) = listener.accept().await.expect("connection");
        let mut request = Vec::new();
        BufReader::new(&mut peer)
            .read_until(b'\n', &mut request)
            .await
            .expect("request");
        let mut response = Vec::new();
        write_frame(&mut response, &Event::Panel(scene()), FRAME_BYTES).expect("response");
        peer.write_all(&response).await.expect("send");
        peer
    };
    let (watch, peer) = tokio::join!(connect, serve);
    (watch.expect("watch"), peer)
}

struct Session {
    panel: PanelInspection,
    caller: Caller,
    refs: References,
}

impl Session {
    async fn new(uses: u16) -> (Self, UnixStream) {
        let (panel, peer) = observe(&observation(|_| {}), false).await;
        (Self::with_panel(uses, panel.expect("panel")), peer)
    }

    fn with_panel(uses: u16, panel: PanelInspection) -> Self {
        let caller = Caller {
            uid: 1000,
            pid: NonZeroU32::MIN,
            process_generation: 1,
            session: "session".into(),
            isolation: Isolation::Sandboxed,
        };
        let now = Instant::now();
        let mut refs = References::new(Grants::new(caller.clone(), now + TTL).expect("grants"));
        if uses > 0 {
            let consent = refs
                .request(&caller, panel.access(), uses, now + TTL, now)
                .expect("request");
            refs.decide(&caller, consent, true, now).expect("approve");
        }
        Self {
            panel,
            caller,
            refs,
        }
    }

    async fn read(&mut self, mut args: Value) -> Result<Value, ErrorCode> {
        args["id"] = json!(1);
        let request = serde_json::from_value(args).expect("request");
        let reply = self
            .panel
            .query(&mut self.refs, &self.caller, request)
            .await?;
        Ok(Value::Object(reply.fields))
    }
}

#[tokio::test]
async fn rejects_mismatched_scene_or_invalid_projection() {
    for modify in [
        |t: &mut PanelTree| t.frame_seq += 1,
        |t: &mut PanelTree| t.wl_surface_id += 1,
        |t: &mut PanelTree| t.size_logical[0] += 1,
        |t: &mut PanelTree| t.scale_120 = 120,
    ] {
        let mut t = tree();
        modify(&mut t);
        assert_eq!(t.validate(&scene()), Err(ErrorCode::StaleFrame));
    }
    for modify in [
        |t: &mut PanelTree| t.nodes[0].name_status = NameStatus::Redacted,
        |t: &mut PanelTree| t.nodes[0].bounds_logical[0] = f64::NAN,
        |t: &mut PanelTree| t.nodes[0].bounds_logical[2] = 645.,
        |t: &mut PanelTree| t.nodes[0].depth = 33,
        |t: &mut PanelTree| t.nodes[0].role = "passwordinput".into(),
        |t: &mut PanelTree| t.nodes[0].node = t.nodes[1].node,
    ] {
        let mut t = tree();
        modify(&mut t);
        assert_eq!(t.validate(&scene()), Err(ErrorCode::InvalidArgument));
    }
    let mut other = scene().scope;
    other.grant = 4.try_into().expect("grant");
    for (scope, generation) in [(other, 2), (scene().scope, 3)] {
        let (watch, _peer) = watch().await;
        assert!(matches!(
            PanelInspection::new(scope, generation, watch, tree()),
            Err(ErrorCode::Denied)
        ));
    }
}

#[tokio::test]
async fn requires_exact_grant_and_spends_it_even_on_empty_results() {
    let (mut s, _peer) = Session::new(3).await;
    let surface = s.panel.surface().to_owned();
    for request in [
        json!({"op":"ui.inspect","scope":"other"}),
        json!({"op":"desktop.snapshot"}),
    ] {
        assert_eq!(s.read(request).await, Err(ErrorCode::Denied));
    }
    let empty = json!({"op":"ui.inspect","scope":surface,"depth":0});
    assert_eq!(
        s.read(empty.clone()).await.expect("ok")["controls"],
        json!([])
    );
    assert_eq!(s.read(empty).await, Err(ErrorCode::Denied));
}

#[tokio::test]
async fn exposes_only_current_page_and_opaque_controls() {
    let (mut s, _peer) = Session::new(6).await;
    let surface = s.panel.surface().to_owned();
    let mut q = json!({"op":"ui.inspect","scope":surface,"max_items":1,"depth":2});
    let first = s.read(q.clone()).await.expect("page");
    let control = &first["controls"][0];
    assert_eq!(
        control["name"],
        "Bluetooth · Connected\nSony WH-1000XM5 · 85%"
    );
    assert_eq!(control["actions"], json!([]));
    assert_eq!(control["bounds_logical"], json!([4.25, 35., 5., 6.]));
    assert_eq!(control["bounds_px"], json!([15, 3, 7, 9]));
    for key in [
        "test_key",
        "value",
        "node",
        "wl_surface_id",
        "grant",
        "panel",
        "output_id",
        "frame_seq",
    ] {
        assert!(first.get(key).is_none() && control.get(key).is_none());
    }
    assert_eq!(first["controls"].as_array().expect("controls").len(), 1);
    q["cursor"] = first["next_cursor"].clone();
    q["depth"] = json!(3);
    assert_eq!(s.read(q.clone()).await, Err(ErrorCode::CursorExpired));
    q["depth"] = json!(2);
    let second = s.read(q.clone()).await.expect("second");
    assert_eq!(second["controls"][0]["name"], "More");
    assert!(second.get("next_cursor").is_none());
    assert_eq!(s.read(q).await, Err(ErrorCode::CursorExpired));
    let all = s
        .read(json!({"op":"ui.inspect","scope":surface,"include_non_actionable":true}))
        .await
        .expect("all");
    assert_eq!(all["controls"][3]["role"], "label");
    let find = json!({"op":"ui.find","within":{"surface":surface},"role":"button","name":"Bluetooth · Connected\nSony WH-1000XM5 · 85%"});
    let found = s.read(find).await.expect("find");
    assert_eq!(found["ref"], control["ref"]);
    assert_eq!(found["revision"], 11);
    assert_eq!(found["frame_id"], first["frame_id"]);
}

#[tokio::test]
async fn find_requires_a_unique_public_match() {
    let (mut s, _peer) = Session::new(2).await;
    let surface = s.panel.surface().to_owned();
    for (name, err) in [
        ("More", ErrorCode::Ambiguous),
        ("Missing", ErrorCode::NotFound),
    ] {
        let find = json!({"op":"ui.find","within":{"surface":surface},"role":"button","name":name});
        assert_eq!(s.read(find).await, Err(err));
    }
    let key = json!({"op":"ui.find","within":{"surface":surface},"key":"testing"});
    assert_eq!(s.read(key).await, Err(ErrorCode::Unsupported));
}

#[tokio::test]
async fn snapshot_is_scoped_to_one_immutable_frame_and_wait_stops_on_watch_loss() {
    let (mut s, mut peer) = Session::new(6).await;
    let surface = s.panel.surface().to_owned();
    let mut q = json!({"op":"desktop.snapshot","scope":surface});
    let first = s.read(q.clone()).await.expect("snapshot");
    assert_eq!(first["bounds_logical"], json!([-8, 32, 640, 32]));
    assert!(first.get("controls").is_none());
    q["changes_since"] = json!(0);
    assert_eq!(s.read(q.clone()).await, Err(ErrorCode::CursorExpired));
    q["changes_since"] = first["cursor"].clone();
    assert_eq!(s.read(q.clone()).await.expect("same")["unchanged"], true);
    let mut wait = json!({"op":"ui.wait","until":{"surface":surface,"stable_ms":1}});
    assert_eq!(
        s.read(wait.clone()).await.expect("wait")["frame_id"],
        first["frame_id"]
    );
    wait["until"]["stable_ms"] = json!(500);
    let (result, ()) =
        tokio::join!(biased; s.read(wait), async { peer.write_all(b"!").await.expect("revoke"); });
    assert_eq!(result, Err(ErrorCode::Revoked));
    assert_eq!(s.read(q).await, Err(ErrorCode::Denied));
}

#[tokio::test]
async fn a_replacement_grant_or_reconnect_cannot_reuse_the_same_view() {
    for reconnect in [false, true] {
        let (mut s, _peer) = Session::new(2).await;
        let request = json!({"op":"ui.inspect","scope":s.panel.surface()});
        s.read(request.clone()).await.expect("original");
        let now = Instant::now();
        let deadline = now + TTL;
        if reconnect {
            s.refs = References::new(Grants::new(s.caller.clone(), deadline).expect("reconnect"));
        }
        let consent = s
            .refs
            .request(
                &s.caller,
                s.panel.access(),
                1,
                deadline - Duration::from_secs(1),
                now,
            )
            .expect("renew");
        s.refs
            .decide(&s.caller, consent, true, now)
            .expect("approve");
        assert_eq!(s.read(request).await, Err(ErrorCode::Denied));
    }
}

#[tokio::test]
async fn observation_rejects_wrong_identity_or_stale_frame() {
    for change in [
        |o: &mut ObservedPanel| o.scene.scope.grant = NonZeroU64::new(3).expect("lease"),
        |o: &mut ObservedPanel| o.scene.scope.panel = NonZeroU64::new(3).expect("panel"),
        |o: &mut ObservedPanel| o.scene.shell_generation += 1,
        |o: &mut ObservedPanel| o.tree.frame_seq += 1,
        |o: &mut ObservedPanel| o.tree.wl_surface_id += 1,
        |o: &mut ObservedPanel| o.tree.nodes[0].name_status = NameStatus::Redacted,
    ] {
        assert!(observe(&observation(change), false).await.0.is_none());
    }
}

#[tokio::test]
async fn observation_requires_one_bounded_frame_and_a_live_connection() {
    let valid = observation(|_| {});
    let mut oversized = valid[..valid.len() - 1].to_vec();
    oversized.resize(OBSERVATION_BYTES, b' ');
    oversized.push(b'\n');
    for response in [
        b"bad\n".as_slice(),
        b"{\"event\":\"revoked\"}\n",
        &oversized,
        &[&valid[..], &valid[..]].concat(),
    ] {
        assert!(observe(response, false).await.0.is_none());
    }
    assert!(observe(&valid[..valid.len() - 1], true).await.0.is_none());
    assert!(observe(&valid, true).await.0.is_none());
    let (mut session, peer) = Session::new(1).await;
    drop(peer);
    let request = json!({"op":"ui.inspect","scope":session.panel.surface()});
    assert_eq!(session.read(request).await, Err(ErrorCode::Revoked));
}

#[tokio::test]
async fn observation_checks_peer_before_sending_and_bounds_stalled_requests() {
    let dir = tempfile::tempdir().expect("temp");
    let path = dir.path().join("scene");
    let listener = UnixListener::bind(&path).expect("socket");
    let untrusted =
        TrustedExecutable::sibling("kylver", Some(Path::new("/usr/bin/false"))).expect("binary");
    let open = |peer, deadline| {
        PanelInspection::open(
            &path,
            peer,
            scene().scope,
            scene().shell_generation,
            deadline,
        )
    };
    assert!(open(untrusted, Instant::now() + TTL).await.is_none());
    let (mut peer, _) = listener.accept().await.expect("connection");
    assert_eq!(peer.read(&mut [0; 1]).await.expect("closed"), 0);
    let deadline = Instant::now() + Duration::from_millis(50);
    assert!(open(trusted(), deadline).await.is_none());
    assert!(Instant::now() >= deadline);
    assert!(open(trusted(), deadline).await.is_none());
}
