// SPDX-License-Identifier: MIT

use super::*;

fn observed(peer: &UnixStream) -> ObservedPanel {
    read_frame(&mut BufReader::new(peer), OBSERVATION_BYTES)
        .expect("response")
        .expect("tree")
}

fn approved() -> (Inspection, UnixStream, UnixStream) {
    let mut demo = Inspection::new();
    let (caller, peer) = demo.start();
    demo.approve();
    let reply = demo.present();
    demo.send_tree(&reply, vec![]);
    assert_eq!(observed(&peer).tree, demo.scene.tree(3));
    (demo, caller, peer)
}

fn refresh(demo: &mut Inspection, peer: &UnixStream, seq: u32) -> UnixDatagram {
    demo.scene.commit_bar(seq);
    demo.scene.poll();
    assert_eq!(event(peer), Event::Refreshing);
    demo.scene.pump_bar();
    demo.take_observation()
}

#[test]
fn broker_scene_refresh_observes_each_external_change_once() {
    let (mut demo, _caller, peer) = approved();
    for seq in [4, 6] {
        let reply = refresh(&mut demo, &peer, seq);
        demo.send_frame(&reply, seq + 1, vec![]);
        let panel = observed(&peer);
        assert_eq!(panel.scene.scope, demo.scene.scope);
        assert_eq!(panel.tree.frame_seq, seq + 1);
        assert_eq!(panel.tree.semantic_revision, u64::from(seq + 1));
        demo.scene.poll();
        demo.scene.pump_bar();
        assert!(demo.scene.shell.2.observations.is_empty());
        assert!(demo.scene.state.broker_activity);
    }
    demo.stop();
    revoked(peer);
}

#[test]
fn broker_scene_refresh_invalidates_immediately_and_waits_for_ingestion() {
    let (mut demo, _caller, peer) = approved();
    demo.scene.state.track_renderer_buffers = true;
    demo.scene.commit_bar(4);
    demo.scene.poll();
    assert_eq!(event(&peer), Event::Refreshing);
    demo.scene.poll();
    demo.scene.pump_bar();
    assert!(demo.scene.shell.2.observations.is_empty());

    demo.scene.state.track_renderer_buffers = false;
    demo.scene.commit_bar(5);
    let id = demo.scene.panel_mut().id;
    demo.scene.state.shell.queue_frame_done(id, 0, 5);
    demo.scene.poll();
    demo.scene.pump_bar();
    assert!(demo.scene.shell.2.observations.is_empty());
    demo.scene.state.shell.flush_frame_dones();
    demo.scene.poll();
    demo.scene.pump_bar();
    let reply = demo.take_observation();
    demo.send_frame(&reply, 6, vec![]);
    assert_eq!(observed(&peer).tree.frame_seq, 6);
}

#[test]
fn broker_scene_refresh_invalidates_pending_commits_only_until_the_original_deadline() {
    let (mut demo, _caller, peer) = approved();
    demo.scene.state.track_renderer_buffers = true;
    demo.scene.commit_bar(4);
    demo.scene.poll();
    assert_eq!(event(&peer), Event::Refreshing);
    std::thread::sleep(HANDSHAKE);
    demo.scene.state.track_renderer_buffers = false;
    demo.scene.commit_bar(5);
    demo.scene.poll();
    revoked(peer);
    demo.scene.pump_bar();
    assert!(demo.scene.shell.2.observations.is_empty());
}

#[test]
fn broker_scene_refresh_rejects_replayed_or_backwards_frames() {
    let (mut demo, _caller, peer) = approved();
    demo.scene.commit_bar(2);
    demo.scene.poll();
    revoked(peer);

    let (mut demo, _caller, peer) = approved();
    let reply = refresh(&mut demo, &peer, 4);
    reply
        .send(&observation::encode(&demo.scene.tree(4)))
        .expect("replay");
    demo.scene.poll();
    revoked(peer);
}

#[test]
fn broker_scene_refresh_drops_queued_reply_when_authorization_changes() {
    for cause in [
        "stop",
        "resize",
        "protection",
        "receipt",
        "disconnect",
        "revision",
    ] {
        let (mut demo, caller, peer) = approved();
        let reply = refresh(&mut demo, &peer, 4);
        demo.scene.commit_bar(5);
        reply
            .send(&observation::encode(&demo.scene.tree(5)))
            .expect("tree");
        match cause {
            "stop" => demo.stop(),
            "resize" => demo.scene.panel_mut().geometry.width += 1,
            "protection" => demo.scene.protect(),
            "receipt" => demo.scene.state.record_broker_badge_frames(|_| None),
            "disconnect" => drop(caller),
            _ => demo.scene.state.structural_revision += 1,
        }
        demo.scene.poll();
        revoked(peer);
        assert!(!demo.scene.state.broker_activity);
    }
}
