// SPDX-License-Identifier: MIT

use std::os::unix::net::UnixDatagram;

use kylver_protocol::ipc::broker::panel::{
    OBSERVATION_BYTES, ObservePanel, ObservedPanel, PanelTree, TREE_BYTES,
};
use smithay::backend::input::KeyState;

use super::*;

impl Scene {
    fn observe(&mut self, scope: InspectPanel) -> UnixStream {
        let mut peer = open(&self.server);
        write_frame(&mut peer, &ObservePanel { observe: scope }, FRAME_BYTES).expect("request");
        self.poll();
        self.pump_bar();
        peer
    }

    fn request_tree(&mut self) -> (UnixStream, UnixDatagram) {
        self.grant();
        let peer = self.observe(self.scope);
        assert!(self.state.broker_activity);
        assert!(self.server.has_active_io());
        let (id, fd) = self.shell.2.observations.pop().expect("observation");
        assert_eq!(id, self.bar_surface_id);
        assert!(self.shell.2.observations.is_empty());
        (peer, UnixDatagram::from(fd))
    }

    pub(super) fn tree(&self, frame_seq: u32) -> PanelTree {
        PanelTree {
            wl_surface_id: self.bar_surface_id,
            frame_seq,
            semantic_revision: 3,
            size_logical: [320, 30],
            scale_120: 120,
            nodes: vec![],
        }
    }
}

pub(super) fn encode(tree: &PanelTree) -> Vec<u8> {
    let mut bytes = Vec::new();
    write_frame(&mut bytes, tree, TREE_BYTES).expect("tree");
    bytes
}

#[test]
fn broker_scene_observes_only_a_new_accepted_frame_then_watches_it() {
    let mut scene = Scene::with_version(12);
    scene.commit_bar(1);
    let (peer, reply) = scene.request_tree();
    revoked(scene.observe(scene.scope));
    assert!(scene.shell.2.observations.is_empty());
    scene.state.track_renderer_buffers = true;
    scene.commit_bar(2);
    scene.poll();
    assert!(scene.server.has_active_io());
    scene.state.track_renderer_buffers = false;
    scene.commit_bar(3);
    let tree = scene.tree(3);
    reply.send(&encode(&tree)).expect("send");
    scene.poll();
    let observed: ObservedPanel = read_frame(&mut BufReader::new(&peer), OBSERVATION_BYTES)
        .expect("frame")
        .expect("observed");
    assert_eq!(observed.scene.scope, scene.scope);
    assert_eq!(observed.tree, tree);
    assert!(tree.validate(&observed.scene).is_ok());
    assert!(reply.send(&encode(&tree)).is_err());
    scene.commit_bar(4);
    scene.poll();
    revoked(peer);
    assert!(!scene.state.broker_activity);
}

#[test]
fn broker_scene_refuses_observation_without_matching_grant_or_manager_version() {
    for version in [11, 12] {
        let mut scene = Scene::with_version(version);
        revoked(scene.observe(scene.scope));
        scene.grant();
        let mut other = scene.scope;
        other.grant = 37.try_into().expect("grant");
        revoked(scene.observe(other));
        assert!(scene.shell.2.observations.is_empty());
        if version == 11 {
            revoked(scene.observe(scene.scope));
            revoked(scene.inspect(scene.scope));
            assert!(scene.shell.2.observations.is_empty());
        } else {
            assert!(matches!(
                event(&scene.inspect(scene.scope)),
                Event::Panel(_)
            ));
        }
    }
}

#[test]
fn broker_scene_rejects_invalid_or_repeated_replies_without_content() {
    let mut scene = Scene::with_version(12);
    let first = scene.tree(1);
    let wrong_id = PanelTree {
        wl_surface_id: 99,
        ..first.clone()
    };
    let mut oversized = encode(&first);
    oversized.pop();
    oversized.resize(TREE_BYTES - 1, b' ');
    oversized.extend_from_slice(b"\n!");
    for bytes in [
        b"{}\n".to_vec(),
        oversized,
        encode(&wrong_id),
        encode(&scene.tree(2)),
    ] {
        let mut scene = Scene::with_version(12);
        let (peer, reply) = scene.request_tree();
        scene.commit_bar(1);
        reply.send(&bytes).expect("send");
        scene.poll();
        revoked(peer);
        assert!(!scene.server.has_active_io());
    }
    scene.commit_bar(1);
    let (peer, reply) = scene.request_tree();
    reply.send(&encode(&first)).expect("old frame");
    scene.poll();
    revoked(peer);

    let (peer, reply) = scene.request_tree();
    scene.commit_bar(2);
    for _ in 0..2 {
        reply.send(&encode(&scene.tree(2))).expect("duplicate");
    }
    scene.poll();
    revoked(peer);
}

#[test]
fn broker_scene_pending_reply_dies_on_disconnect_protection_and_geometry_change() {
    let mut scene = Scene::with_version(12);
    let (peer, reply) = scene.request_tree();
    drop(peer);
    scene.poll();
    assert!(reply.send(b"late").is_err());
    assert!(!scene.server.has_active_io());

    let (peer, reply) = scene.request_tree();
    scene.panel_mut().geometry.x += 1;
    scene.poll();
    revoked(peer);
    assert!(reply.send(b"late").is_err());

    let (peer, reply) = scene.request_tree();
    scene.commit_bar(1);
    reply.send(&encode(&scene.tree(1))).expect("queued");
    scene.protect();
    scene.poll();
    revoked(peer);
}

#[test]
fn broker_scene_stop_closes_pending_reply_even_during_renderer_commit() {
    let mut scene = Scene::with_version(12);
    let (peer, reply) = scene.request_tree();
    scene.state.track_renderer_buffers = true;
    scene.commit_bar(1);
    let mut press = |code: u32| {
        scene.server.intercept_broker_key(
            &scene.state,
            (code + 8).into(),
            KeyState::Pressed,
            || "keyboard".to_owned(),
        )
    };
    assert!(!press(125));
    assert!(press(1));
    revoked(peer);
    assert!(reply.send(b"late").is_err());
    scene.poll();
    assert!(!scene.state.broker_activity);
}

#[test]
fn broker_scene_pending_shell_reply_expires() {
    let mut scene = Scene::with_version(12);
    let (peer, reply) = scene.request_tree();
    std::thread::sleep(HANDSHAKE);
    scene.poll();
    revoked(peer);
    assert!(reply.send(b"late").is_err());
}

#[test]
fn broker_scene_observation_refuses_an_early_reply_or_replaced_shell() {
    let mut scene = Scene::with_version(12);
    let (peer, reply) = scene.request_tree();
    scene.state.track_renderer_buffers = true;
    scene.commit_bar(1);
    reply.send(&encode(&scene.tree(1))).expect("early");
    scene.poll();
    revoked(peer);

    let mut scene = Scene::with_version(12);
    let (peer, reply) = scene.request_tree();
    scene.commit_bar(1);
    reply.send(&encode(&scene.tree(1))).expect("queued");
    let _replacement = connect_client(&mut scene.display, &mut scene.state, 12);
    scene.poll();
    revoked(peer);
}
