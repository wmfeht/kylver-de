// SPDX-License-Identifier: MIT

use std::os::fd::AsFd;
use std::os::unix::net::{UnixDatagram, UnixListener};

use kylver_protocol::ipc::broker::{
    panel::{OBSERVATION_BYTES, ObservedPanel, PanelNode},
    scene::{ConsentBar, send_consent},
};
use smithay::backend::input::KeyState;

use super::*;

mod process;
mod refresh;

struct Inspection {
    scene: Scene,
    modal: KylverShellPanelV1,
    modal_frame: u32,
}

impl Inspection {
    fn new() -> Self {
        Self::with_version(14)
    }

    fn with_version(version: u32) -> Self {
        let mut scene = Scene::with_version(version);
        let modal = mount_panel(
            &scene.shell.2,
            &scene.shell.1.handle(),
            "luau-modal",
            PanelRole::Modal,
            PanelLayer::Overlay,
        );
        let id = scene.state.primary_output().expect("primary").id;
        let bar = scene.panel_mut();
        bar.output_id = Some(id);
        bar.output_name = Some("DP-1".into());
        bar.panel_key = "bar:DP-1".into();
        scene.commit_bar(1);
        Self {
            scene,
            modal,
            modal_frame: 1,
        }
    }

    fn caller(&self) -> (UnixStream, UnixStream) {
        let dir = tempfile::tempdir().expect("client directory");
        let path = dir.path().join("client");
        let listener = UnixListener::bind(&path).expect("listener");
        let caller = UnixStream::connect(&path).expect("caller");
        (caller, listener.accept().expect("client").0)
    }

    fn request(&mut self, client: &UnixStream) -> UnixStream {
        let peer = open(&self.scene.server);
        let request = ConsentBar {
            version: VERSION,
            status_bar: self.scene.scope.grant,
        };
        send_consent(&peer, request, client.as_fd()).expect("consent request");
        self.scene.poll();
        self.scene.pump_bar();
        peer
    }

    fn decision(&mut self) -> UnixStream {
        let [(id, _, decision)] = std::mem::take(&mut self.scene.shell.2.consents)
            .try_into()
            .expect("one prompt");
        assert_eq!(id, self.scene.bar_surface_id);
        UnixStream::from(decision)
    }

    fn show(&mut self) {
        self.modal.set_protected(1);
        self.modal.set_visible(1);
        self.modal_frame += 1;
        self.modal
            .commit_frame(0, self.modal_frame, 0, 0, 0, 2048, 128, 0, 255, 0);
        self.scene.pump_bar();
        self.scene.poll();
        assert!(self.scene.state.capture_blocked());
        assert!(!self.scene.state.broker_activity);
    }

    fn hide(&mut self) {
        self.modal.set_visible(0);
        self.scene.pump_bar();
        self.scene.poll();
        assert!(!self.scene.state.capture_blocked());
    }

    fn approve(&mut self) {
        let decision = self.decision();
        self.approve_decision(decision);
    }

    fn approve_decision(&mut self, mut decision: UnixStream) {
        self.show();
        decision.write_all(&[1]).expect("mock approval");
        drop(decision);
        self.scene.poll();
        assert!(!self.scene.state.broker_activity);
        self.hide();
        assert!(self.scene.state.broker_activity);
        assert!(self.scene.shell.2.observations.is_empty());
    }

    fn present(&mut self) -> UnixDatagram {
        self.present_for(self.scene.bar_surface_id)
    }

    fn present_for(&mut self, surface: u32) -> UnixDatagram {
        let epoch = self.scene.state.broker_badge_epoch().expect("badge");
        self.scene.state.record_broker_badge_frames(|_| Some(epoch));
        self.scene.poll();
        self.scene.pump_bar();
        self.take_observation_for(surface)
    }

    fn take_observation(&mut self) -> UnixDatagram {
        self.take_observation_for(self.scene.bar_surface_id)
    }

    fn take_observation_for(&mut self, surface: u32) -> UnixDatagram {
        let [(id, reply)] = std::mem::take(&mut self.scene.shell.2.observations)
            .try_into()
            .expect("one observation");
        assert_eq!(id, surface);
        UnixDatagram::from(reply)
    }

    fn send_tree(&mut self, reply: &UnixDatagram, nodes: Vec<PanelNode>) {
        self.send_frame(reply, 3, nodes);
    }

    fn send_frame(&mut self, reply: &UnixDatagram, seq: u32, nodes: Vec<PanelNode>) {
        self.scene.commit_bar(seq);
        let mut tree = self.scene.tree(seq);
        tree.semantic_revision = u64::from(seq);
        tree.nodes = nodes;
        reply.send(&observation::encode(&tree)).expect("tree");
        self.scene.poll();
    }

    fn stop(&mut self) {
        self.scene.server.enable_nested_stop_escape();
        assert!(self.scene.server.intercept_broker_key(
            &self.scene.state,
            9_u32.into(),
            KeyState::Pressed,
            || "fixture".into(),
        ));
    }

    fn start(&mut self) -> (UnixStream, UnixStream) {
        self.scene.server.enable_panel_consent_for_test();
        let (caller, client) = self.caller();
        let peer = self.request(&client);
        (caller, peer)
    }
}

#[test]
fn broker_scene_consent_requires_opt_in_and_only_one_prompt() {
    let mut demo = Inspection::new();
    let (_caller, client) = demo.caller();
    revoked(demo.request(&client));
    assert!(demo.scene.shell.2.consents.is_empty());
    demo.scene.server.enable_panel_consent_for_test();
    let first = demo.request(&client);
    revoked(demo.request(&client));
    let mut decision = demo.decision();
    demo.show();
    decision.write_all(&[0]).expect("deny");
    demo.scene.poll();
    revoked(first);
    demo.hide();
    assert!(!demo.scene.state.broker_activity);
    revoked(demo.scene.inspect(demo.scene.scope));
}

#[test]
fn broker_scene_consent_observes_after_hide_and_all_receipts_then_revokes_on_stop() {
    let mut demo = Inspection::new();
    let (_caller, peer) = demo.start();
    demo.approve();
    let epoch = demo.scene.state.broker_badge_epoch();
    let first = demo.scene.state.primary_output().expect("primary").id;
    demo.scene
        .state
        .record_broker_badge_frames(|id| (id == first).then_some(epoch).flatten());
    demo.scene.poll();
    demo.scene.pump_bar();
    assert!(demo.scene.shell.2.observations.is_empty());
    revoked(demo.scene.inspect(demo.scene.scope));
    let reply = demo.present();
    demo.send_tree(&reply, vec![]);
    let observation: ObservedPanel = read_frame(&mut BufReader::new(&peer), OBSERVATION_BYTES)
        .expect("response")
        .expect("tree");
    assert_eq!(probe(&mut demo.scene.server, &mut demo.scene.state), READY);
    assert!(demo.scene.state.broker_activity);
    assert_eq!(observation.scene.scope, demo.scene.scope);
    assert_eq!(observation.tree, demo.scene.tree(3));
    demo.stop();
    revoked(peer);
    demo.scene.poll();
    assert!(!demo.scene.state.broker_activity);
}

#[test]
fn broker_scene_consent_refuses_unprotected_or_malformed_decisions() {
    for (visible, bytes) in [(false, &[1][..]), (true, &[1, 1]), (true, &[])] {
        let mut demo = Inspection::new();
        let (_caller, peer) = demo.start();
        let mut decision = demo.decision();
        if visible {
            demo.show();
        }
        decision.write_all(bytes).expect("choice");
        drop(decision);
        demo.scene.poll();
        revoked(peer);
        assert!(!demo.scene.state.broker_activity);
    }
}

#[test]
fn broker_scene_consent_cancelled_by_caller_or_broker_exit() {
    for caller_exits in [true, false] {
        let mut demo = Inspection::new();
        let (caller, peer) = demo.start();
        let mut decision = demo.decision();
        demo.show();
        let _remaining = if caller_exits {
            drop(caller);
            peer
        } else {
            drop(peer);
            caller
        };
        demo.scene.poll();
        assert_eq!(decision.read(&mut [0]).expect("cancelled"), 0);
        assert!(!demo.scene.server.has_active_io());
    }
}

#[test]
fn broker_scene_consent_cancels_on_lock_or_target_change() {
    for lock in [true, false] {
        let mut demo = Inspection::new();
        let (_caller, peer) = demo.start();
        let mut decision = demo.decision();
        demo.show();
        if lock {
            demo.scene.state.dispatch(Action::LockSession);
        } else {
            demo.scene.panel_mut().geometry.width += 1;
        }
        decision.write_all(&[1]).expect("mock approval");
        drop(decision);
        demo.scene.poll();
        revoked(peer);
        assert!(!demo.scene.state.broker_activity);
    }
}

#[test]
fn broker_scene_consent_lost_receipt_blocks_tree_and_revokes_watch() {
    for delivered in [true, false] {
        let mut demo = Inspection::new();
        let (_caller, peer) = demo.start();
        demo.approve();
        let reply = demo.present();
        if delivered {
            demo.send_tree(&reply, vec![]);
            let _: ObservedPanel = read_frame(&mut BufReader::new(&peer), OBSERVATION_BYTES)
                .expect("response")
                .expect("tree");
        }
        demo.scene.state.record_broker_badge_frames(|_| None);
        demo.scene.poll();
        revoked(peer);
        assert!(!demo.scene.state.broker_activity);
    }
}

#[test]
fn broker_scene_consent_requires_descriptor_on_first_byte() {
    let mut demo = Inspection::new();
    demo.scene.server.enable_panel_consent_for_test();
    let (_caller, client) = demo.caller();
    let request = ConsentBar {
        version: VERSION,
        status_bar: demo.scene.scope.grant,
    };
    let mut missing = open(&demo.scene.server);
    write_frame(&mut missing, &request, FRAME_BYTES).expect("request");
    let mut late = open(&demo.scene.server);
    late.write_all(b" ").expect("prefix");
    send_consent(&late, request, client.as_fd()).expect("late descriptor");
    demo.scene.poll();
    demo.scene.pump_bar();
    for mut peer in [missing, late] {
        assert_eq!(peer.read(&mut [0]).expect("closed"), 0);
    }
    assert!(demo.scene.shell.2.consents.is_empty());
}

#[test]
fn broker_scene_consent_stop_cancels_queued_requests_and_pending_decisions() {
    let mut demo = Inspection::new();
    let (_caller, peer) = demo.start();
    let mut decision = demo.decision();
    let queued = open(&demo.scene.server);
    let (_other, client) = demo.caller();
    let request = ConsentBar {
        version: VERSION,
        status_bar: demo.scene.scope.grant,
    };
    send_consent(&queued, request, client.as_fd()).expect("queued consent");
    demo.scene.server.suspend_broker(&demo.scene.state);
    demo.scene.poll();
    revoked(peer);
    revoked(queued);
    assert_eq!(decision.read(&mut [0]).expect("closed decision"), 0);
    demo.scene.pump_bar();
    assert!(demo.scene.shell.2.consents.is_empty());
}

#[test]
fn panel_badge_can_be_clicked_across_outputs_without_hover_revoking_the_watch() {
    use smithay::backend::input::ButtonState;

    let mut demo = Inspection::new();
    let (_caller, peer) = demo.start();
    demo.approve();
    let reply = demo.present();
    demo.send_tree(&reply, vec![]);
    let observation: ObservedPanel = read_frame(&mut BufReader::new(&peer), OBSERVATION_BYTES)
        .expect("response")
        .expect("tree");
    let scene = &mut demo.scene;
    let primary = scene.state.core.focused_output();
    let second = scene.state.outputs.output_by_name("DP-2").expect("DP-2").id;
    assert_ne!(primary, second);
    let crossing = (2120., 500.).into();
    let delta = crossing - scene.state.pointer_location;
    scene
        .state
        .apply_relative_pointer_motion(delta, delta, 10, 10_000);
    scene.poll();
    assert_eq!(scene.state.pointer_location, crossing);
    assert_eq!(scene.state.core.focused_output(), primary);
    assert_eq!(
        scene.state.structural_revision,
        observation.scene.structural_revision
    );

    scene.state.apply_pointer_motion((3200., 26.).into(), 20);
    scene.poll();
    assert!(scene.state.broker_badge_presented());
    assert!(
        scene
            .server
            .intercept_broker_primary(&scene.state, ButtonState::Pressed, || "mouse".into(),)
    );
    revoked(peer);
    scene.poll();
    assert!(!scene.state.broker_activity);
    scene.state.apply_pointer_motion(crossing, 30);
    assert_eq!(scene.state.core.focused_output(), second);
}

#[test]
fn panel_badge_still_revokes_on_explicit_output_focus_change() {
    use smithay::backend::input::ButtonState;

    let mut demo = Inspection::new();
    let (_caller, peer) = demo.start();
    demo.approve();
    let _reply = demo.present();
    let scene = &mut demo.scene;
    let second = scene.state.outputs.output_by_name("DP-2").expect("DP-2").id;
    scene.state.apply_pointer_motion((2120., 500.).into(), 10);
    scene.poll();
    assert!(scene.state.broker_badge_presented());
    scene
        .state
        .apply_pointer_button(0x110, ButtonState::Pressed, 20);
    assert_eq!(scene.state.core.focused_output(), second);
    scene.poll();
    revoked(peer);
    assert!(!scene.state.broker_activity);
}
