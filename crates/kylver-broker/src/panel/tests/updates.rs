// SPDX-License-Identifier: MIT

use super::*;
use kylver_protocol::ipc::broker::scene::ConsentBar;

fn marker() -> Vec<u8> {
    let mut bytes = Vec::new();
    write_frame(&mut bytes, &Event::Refreshing, FRAME_BYTES).expect("marker");
    bytes
}

fn update(grant: NonZeroU64, seq: u32, change: impl FnOnce(&mut ObservedPanel)) -> Vec<u8> {
    let mut bytes = marker();
    bytes.extend(observation(|o| {
        o.scene.scope.grant = grant;
        o.scene.last_frame_seq = Some(seq);
        o.tree.frame_seq = seq;
        change(o);
    }));
    bytes
}

async fn session(initial_update: bool) -> (Session, UnixStream, NonZeroU64) {
    let (_client, accepted) = consent::pair();
    let dir = tempfile::tempdir().expect("temp");
    let path = dir.path().join("scene");
    let listener = UnixListener::bind(&path).expect("socket");
    let connect = SceneWatch::consent_panel(
        &path,
        trusted(),
        &accepted,
        crate::consent::panel::PanelMode::Bar,
        Instant::now() + TTL,
    );
    let serve = async {
        let (mut peer, _) = listener.accept().await.expect("accept");
        let mut request = Vec::new();
        BufReader::new(&mut peer)
            .read_until(b'\n', &mut request)
            .await
            .expect("read");
        let request: ConsentBar = serde_json::from_slice(&request).expect("request");
        let grant = request.status_bar;
        let mut bytes = observation(|o| o.scene.scope.grant = grant);
        if initial_update {
            bytes.extend(update(grant, 72, |_| {}));
        }
        peer.write_all(&bytes).await.expect("send");
        (peer, grant)
    };
    let (connected, (peer, grant)) = tokio::join!(connect, serve);
    let (watch, tree) = connected.expect("watch");
    let scope = watch.current().expect("scene").scope;
    let panel = PanelInspection::new(scope, scene().shell_generation, watch, tree).expect("panel");
    (Session::with_panel(8, panel), peer, grant)
}

#[tokio::test]
async fn snapshot_retains_only_issued_cursors_for_four_observations() {
    let (mut s, mut peer, grant) = session(true).await;
    assert_eq!(s.panel.tree.frame_seq, 72);
    let snapshot = json!({"op":"desktop.snapshot","scope":s.panel.surface()});
    let mut query = snapshot.clone();
    let initial = s.read(snapshot.clone()).await.expect("snapshot");
    query["changes_since"] = initial["cursor"].clone();
    assert_eq!(
        s.read(query.clone()).await.expect("unchanged")["unchanged"],
        true
    );
    let changes: Vec<_> = (73..=75)
        .flat_map(|seq| update(grant, seq, |_| {}))
        .collect();
    peer.write_all(&changes).await.expect("updates");
    let latest = s.read(query.clone()).await.expect("changed");
    assert_ne!(latest["cursor"], initial["cursor"]);
    assert_ne!(latest["frame_id"], initial["frame_id"]);
    assert_eq!(latest["bounds_logical"], initial["bounds_logical"]);
    assert!(latest.get("unchanged").is_none());
    assert_eq!(s.panel.tree.frame_seq, 75);
    peer.write_all(&update(grant, 76, |_| {}))
        .await
        .expect("update");
    assert_eq!(s.read(query.clone()).await, Err(ErrorCode::CursorExpired));
    query["changes_since"] = json!(latest["cursor"].as_u64().expect("cursor") + 1);
    assert_eq!(s.read(query.clone()).await, Err(ErrorCode::CursorExpired));
    query["changes_since"] = latest["cursor"].clone();
    let current = s.read(query).await.expect("retained");
    assert_eq!(s.read(snapshot).await.expect("fresh"), current);
}

#[tokio::test]
async fn refresh_retires_old_pages_and_references_even_for_same_semantic_revision() {
    let (mut s, mut peer, grant) = session(false).await;
    let mut page = json!({"op":"ui.inspect","scope":s.panel.surface(),"max_items":1});
    let old = s.read(page.clone()).await.expect("first");
    page["cursor"] = old["next_cursor"].clone();
    peer.write_all(&update(grant, 72, |o| {
        o.tree.nodes[0].name = Some("New".into())
    }))
    .await
    .expect("update");
    assert_eq!(s.read(page).await, Err(ErrorCode::CursorExpired));
    let new = s.read(json!({"op":"ui.find","within":{"surface":s.panel.surface()},"role":"button","name":"New"})).await.expect("found");
    assert_ne!(new["ref"], old["controls"][0]["ref"]);
    assert_eq!(new["actions"], json!([]));
    let page = s
        .read(json!({"op":"ui.inspect","scope":s.panel.surface()}))
        .await
        .expect("inspect");
    assert_eq!(page["controls"][0]["ref"], new["ref"]);
    assert_eq!(page["frame_id"], new["frame_id"]);
}

#[tokio::test]
async fn fragmented_refresh_resets_stability_and_preserves_deadline() {
    let (mut s, mut peer, grant) = session(false).await;
    let wait = json!({"op":"ui.wait","until":{"surface":s.panel.surface(),"stable_ms":60},"timeout_ms":1000});
    let send = async {
        let bytes = update(grant, 72, |_| {});
        peer.write_all(&bytes[..4]).await.expect("fragment");
        tokio::time::sleep(Duration::from_millis(30)).await;
        peer.write_all(&bytes[4..]).await.expect("rest");
        Instant::now()
    };
    let (reply, sent) = tokio::join!(biased; s.read(wait.clone()), send);
    assert_eq!(reply.expect("wait")["stable_ms"], 60);
    assert!(sent.elapsed() >= Duration::from_millis(60));
    let mut short = wait;
    short["timeout_ms"] = json!(60);
    let bytes = update(grant, 73, |_| {});
    let split = bytes.len() / 2;
    peer.write_all(&bytes[..split]).await.expect("partial");
    assert_eq!(s.read(short).await, Err(ErrorCode::Timeout));
    assert_eq!(s.panel.check_watch(&mut s.refs), Err(ErrorCode::StaleFrame));
    peer.write_all(&bytes[split..]).await.expect("finish");
    s.read(json!({"op":"desktop.snapshot","scope":s.panel.surface()}))
        .await
        .expect("resume");
    assert_eq!(s.panel.tree.frame_seq, 73);
}

#[tokio::test]
async fn refresh_rejects_wrong_scope_stale_frame_and_untrusted_tree() {
    for modify in [
        |o: &mut ObservedPanel| o.scene.scope.panel = NonZeroU64::new(2).expect("panel"),
        |o: &mut ObservedPanel| o.scene.structural_revision += 1,
        |o: &mut ObservedPanel| o.scene.output_epoch += 1,
        |o: &mut ObservedPanel| o.scene.origin_logical[0] += 1,
        |o: &mut ObservedPanel| o.tree.nodes[0].name_status = NameStatus::Redacted,
        |o: &mut ObservedPanel| o.tree.frame_seq += 1,
        |o: &mut ObservedPanel| {
            o.scene.last_frame_seq = Some(71);
            o.tree.frame_seq = 71;
        },
    ] {
        let (mut s, mut peer, grant) = session(false).await;
        peer.write_all(&update(grant, 72, modify))
            .await
            .expect("update");
        let inspect = json!({"op":"ui.inspect","scope":s.panel.surface()});
        assert_eq!(s.read(inspect.clone()).await, Err(ErrorCode::Revoked));
        assert_eq!(s.read(inspect).await, Err(ErrorCode::Denied));
    }
}

#[tokio::test]
async fn malformed_updates_and_stop_never_expose_old_or_buffered_content() {
    let mut revoked = Vec::new();
    write_frame(&mut revoked, &Event::Revoked, FRAME_BYTES).expect("revoke");
    let (mut fixed, mut peer) = Session::new(1).await;
    peer.write_all(&update(scene().scope.grant, 72, |_| {}))
        .await
        .expect("unexpected refresh");
    assert_eq!(
        fixed
            .read(json!({"op":"ui.inspect","scope":fixed.panel.surface()}))
            .await,
        Err(ErrorCode::Revoked)
    );
    for case in 0..5 {
        let (mut s, mut peer, grant) = session(false).await;
        let bytes = match case {
            0 => [marker(), revoked.clone()].concat(),
            1 => [update(grant, 72, |_| {}), revoked.clone()].concat(),
            2 => [marker(), marker()].concat(),
            3 => observation(|o| o.scene.scope.grant = grant),
            _ => vec![b' '; FRAME_BYTES],
        };
        let wait = json!({"op":"ui.wait","until":{"surface":s.panel.surface(),"stable_ms":500}});
        let (result, sent) = tokio::join!(biased; s.read(wait), peer.write_all(&bytes));
        sent.expect("send");
        assert_eq!(result, Err(ErrorCode::Revoked));
    }
}

#[tokio::test]
async fn complete_refresh_during_wait_cannot_extend_original_timeout() {
    let (mut s, mut peer, grant) = session(false).await;
    let wait = json!({"op":"ui.wait","until":{"surface":s.panel.surface(),"stable_ms":80},"timeout_ms":80});
    let bytes = update(grant, 72, |_| {});
    let (result, sent) = tokio::join!(biased; s.read(wait), peer.write_all(&bytes));
    sent.expect("refresh");
    assert_eq!(result, Err(ErrorCode::Timeout));
    assert_eq!(s.panel.tree.frame_seq, 72);
    assert_eq!(s.panel.check_watch(&mut s.refs), Ok(()));
}

#[tokio::test]
async fn refresh_at_delivery_withholds_the_reply_without_revoking_or_issuing_its_cursor() {
    use std::io::Write;
    for fragmented in [false, true] {
        let (mut s, peer, grant) = session(false).await;
        let mut peer = peer.into_std().expect("scene socket");
        let snapshot = json!({"id":1, "op":"desktop.snapshot","scope":s.panel.surface()});
        let request = serde_json::from_value(snapshot.clone()).expect("request");
        let (reply, pending) = s
            .panel
            .pending_reply(&mut s.refs, &s.caller, request)
            .await
            .expect("prepared");
        assert_eq!(
            reply.fields["cursor"],
            json!(pending.expect("unpublished cursor"))
        );
        let bytes = update(grant, 72, |_| {});
        let split = if fragmented { 4 } else { bytes.len() };
        let mut outgoing = reply.clone();
        let (frame, publish) = s
            .panel
            .delivery_frame(&mut s.refs, &mut outgoing, pending, || {
                peer.write_all(&bytes[..split]).expect("marker");
                true
            })
            .expect("data-free reply");
        assert!(publish.is_none());
        let refused: Reply = serde_json::from_slice(&frame).expect("reply");
        assert_eq!(refused, outgoing);
        assert_eq!(
            refused.error.expect("stale frame").code,
            ErrorCode::StaleFrame
        );
        assert!(refused.fields.is_empty());
        peer.write_all(&bytes[split..]).expect("remainder");
        let mut delta = snapshot.clone();
        delta["changes_since"] = reply.fields["cursor"].clone();
        assert_eq!(s.read(delta).await, Err(ErrorCode::CursorExpired));
        let fresh = s.read(snapshot).await.expect("fresh snapshot");
        assert_ne!(fresh["frame_id"], reply.fields["frame_id"]);
        assert_ne!(fresh["cursor"], reply.fields["cursor"]);
        assert_eq!(s.panel.tree.frame_seq, 72);
    }
}

#[tokio::test]
async fn delivery_rejects_stop_disconnect_and_invalid_updates_even_behind_a_valid_one() {
    let mut revoked = Vec::new();
    write_frame(&mut revoked, &Event::Revoked, FRAME_BYTES).expect("revoke");
    for suffix in [revoked, b"{}\n".to_vec(), vec![]] {
        let (mut s, mut peer, grant) = session(false).await;
        let snapshot = json!({"op":"desktop.snapshot","scope":s.panel.surface()});
        let mut bytes = update(grant, 72, |_| {});
        bytes.extend_from_slice(&suffix);
        peer.write_all(&bytes).await.expect("update");
        if suffix.is_empty() {
            peer.shutdown().await.expect("shutdown");
        }
        assert_eq!(s.panel.check_watch(&mut s.refs), Err(ErrorCode::Revoked));
        assert_eq!(s.read(snapshot).await, Err(ErrorCode::Denied));
    }
}

#[tokio::test]
async fn refresh_at_delivery_preserves_a_data_free_timeout() {
    let (mut s, mut peer, grant) = session(false).await;
    let timeout = Reply::failure(json!(1), ErrorCode::Timeout, "timed out");
    peer.write_all(&update(grant, 72, |_| {}))
        .await
        .expect("refresh");
    let (frame, pending) = s
        .panel
        .delivery_frame(&mut s.refs, &mut timeout.clone(), None, || true)
        .expect("timeout");
    assert_eq!(
        serde_json::from_slice::<Reply>(&frame).expect("reply"),
        timeout
    );
    assert!(pending.is_none());
    s.read(json!({"op":"desktop.snapshot","scope":s.panel.surface()}))
        .await
        .expect("next read");
    assert_eq!(s.panel.tree.frame_seq, 72);
}

#[tokio::test]
async fn stop_during_client_validation_withholds_the_snapshot_and_cursor() {
    let (mut s, peer, _) = session(false).await;
    let snapshot = json!({"id":1, "op":"desktop.snapshot","scope":s.panel.surface()});
    let request = serde_json::from_value(snapshot.clone()).expect("request");
    let (mut reply, pending) = s
        .panel
        .pending_reply(&mut s.refs, &s.caller, request)
        .await
        .expect("prepared");
    let mut peer = peer.into_std().expect("scene socket");
    let delivery = s
        .panel
        .delivery_frame(&mut s.refs, &mut reply, pending, || {
            write_frame(&mut peer, &Event::Revoked, FRAME_BYTES).expect("stop");
            true
        });
    assert_eq!(delivery, Err(ErrorCode::Revoked));
    assert!(!s.panel.snapshots.contains(&pending));
    assert_eq!(s.read(snapshot).await, Err(ErrorCode::Denied));
}

#[tokio::test]
async fn timed_out_wait_can_resume_a_queued_refresh_after_the_caller_was_idle() {
    let mut sessions = Vec::new();
    for complete in [true, false] {
        let (mut s, mut peer, grant) = session(false).await;
        let wait = json!({"op":"ui.wait","until":{"surface":s.panel.surface(),"stable_ms":40},"timeout_ms":40});
        let bytes = update(grant, 72, |_| {});
        let split = bytes.len() / 2;
        peer.write_all(&bytes[..split]).await.expect("partial");
        assert_eq!(s.read(wait).await, Err(ErrorCode::Timeout));
        if complete {
            peer.write_all(&bytes[split..]).await.expect("finish");
        }
        sessions.push((s, peer, complete));
    }
    tokio::time::sleep(HANDSHAKE).await;
    for (mut s, _peer, complete) in sessions {
        let snapshot = json!({"op":"desktop.snapshot","scope":s.panel.surface()});
        let result = tokio::time::timeout(Duration::from_millis(250), s.read(snapshot))
            .await
            .expect("no second handshake");
        if complete {
            result.expect("queued update");
            assert_eq!(s.panel.tree.frame_seq, 72);
        } else {
            assert_eq!(result, Err(ErrorCode::Revoked));
        }
    }
}

#[tokio::test]
async fn routing_changes_require_a_new_frame_and_retire_shared_control_references() {
    use kylver_protocol::automation::ControlState::{Focused, Selected};
    let (mut s, mut peer, grant) = session(false).await;
    let snapshot = json!({"op":"desktop.snapshot","scope":s.panel.surface()});
    let initial = s.read(snapshot.clone()).await.expect("snapshot");
    let mut changes = snapshot.clone();
    changes["changes_since"] = initial["cursor"].clone();
    let same = s.read(changes.clone()).await.expect("unchanged");
    assert_eq!(same["unchanged"], true);
    assert!(same.get("keyboard_owner").is_none());
    assert!(same.get("selected_item").is_none());

    let route = |seq, keyboard| {
        update(grant, seq, |o| {
            o.scene.routing.keyboard_owner = keyboard;
            o.scene.routing.pointer_target = !keyboard;
            o.tree.nodes[1].states = vec![Focused, Selected];
        })
    };
    peer.write_all(&route(72, true)).await.expect("focus");
    let focused = s.read(changes.clone()).await.expect("changed");
    assert!(focused["selected_item"].is_string());
    assert_eq!(focused["keyboard_owner"]["ref"], focused["selected_item"]);
    changes["changes_since"] = focused["cursor"].clone();
    peer.write_all(&route(73, false)).await.expect("pointer");
    let pointed = s.read(changes).await.expect("changed");
    assert_eq!(pointed["pointer_target"]["ref"], pointed["surface"]);
    assert_eq!(pointed.get("keyboard_owner"), Some(&Value::Null));
    assert!(pointed["selected_item"].is_string());
    assert_ne!(focused["selected_item"], pointed["selected_item"]);
    peer.write_all(&route(73, true))
        .await
        .expect("invalid update");
    assert_eq!(s.read(snapshot).await, Err(ErrorCode::Revoked));
}
