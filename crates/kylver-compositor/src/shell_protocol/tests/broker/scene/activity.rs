// SPDX-License-Identifier: MIT

use super::*;
use kylver_protocol::ipc::broker::scene::ShowActivity;
use smithay::backend::input::{ButtonState, KeyState};

fn request() -> ShowActivity {
    ShowActivity {
        version: VERSION,
        activity: 42.try_into().expect("activity"),
    }
}

fn start(scene: &mut Scene) -> UnixStream {
    let mut peer = open(&scene.server);
    write_frame(&mut peer, &request(), FRAME_BYTES).expect("request");
    scene.poll();
    peer
}

fn waiting(mut peer: &UnixStream) {
    peer.set_nonblocking(true).expect("nonblocking");
    assert_eq!(
        peer.read(&mut [0]).expect_err("waiting").kind(),
        ErrorKind::WouldBlock
    );
    peer.set_nonblocking(false).expect("blocking");
}

fn present(scene: &mut Scene, peer: &UnixStream) {
    let epoch = scene.state.broker_badge_epoch();
    scene.state.record_broker_badge_frames(|_| epoch);
    scene.poll();
    assert_eq!(
        event(peer),
        Event::Presented {
            activity: request().activity
        }
    );
}

#[test]
fn broker_activity_requires_all_outputs_and_never_grants_panel_access() {
    let mut scene = Scene::new();
    let peer = start(&mut scene);
    assert!(scene.state.broker_activity);
    assert!(scene.server.has_active_io());
    waiting(&peer);
    let epoch = scene.state.broker_badge_epoch();
    let first = scene.state.primary_output().expect("output").id;
    scene
        .state
        .record_broker_badge_frames(|id| if id == first { epoch } else { None });
    scene.poll();
    waiting(&peer);
    revoked(start(&mut scene));
    revoked(scene.inspect(scene.scope));
    present(&mut scene, &peer);
    scene.poll();
    waiting(&peer);
    revoked(start(&mut scene));
    revoked(scene.inspect(scene.scope));
    drop(peer);
    scene.poll();
    assert!(!scene.state.broker_activity);
    assert!(!scene.server.has_active_io());
}

#[test]
fn broker_activity_stop_runs_before_or_after_receipt_and_blocks_epoch_reuse() {
    for sent in [false, true] {
        for pointer in [false, true] {
            let mut scene = Scene::new();
            let peer = start(&mut scene);
            let old = scene.state.broker_badge_epoch();
            if sent {
                present(&mut scene, &peer);
            }
            if pointer {
                scene.state.pointer_location = (960., 20.).into();
                assert!(scene.server.intercept_broker_primary(
                    &scene.state,
                    ButtonState::Pressed,
                    || "pointer".to_owned()
                ));
            } else {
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
            }
            revoked(peer);
            revoked(start(&mut scene));
            assert!(!scene.state.broker_activity);
            let peer = start(&mut scene);
            assert_ne!(old, scene.state.broker_badge_epoch());
            scene.state.record_broker_badge_frames(|_| old);
            scene.poll();
            waiting(&peer);
            present(&mut scene, &peer);
            scene.server.suspend_broker(&scene.state);
            revoked(peer);
        }
    }
}

#[test]
fn broker_activity_audio_click_on_another_output_preserves_the_presented_epoch() {
    let mut scene = Scene::new();
    scene.server.enable_audio_demo_for_test();
    let peer = start(&mut scene);
    let epoch = scene.state.broker_badge_epoch().expect("epoch");
    let first = scene.state.core.focused_output();
    let second = scene.state.outputs.output_by_name("DP-2").expect("DP-2").id;
    assert_ne!(first, second);
    present(&mut scene, &peer);
    scene.state.record_drm_badge_presentation();
    let crossing = (2120., 500.).into();
    let delta = crossing - scene.state.pointer_location;
    scene
        .state
        .apply_relative_pointer_motion(delta, delta, 10, 10_000);
    scene.poll();
    assert_eq!(scene.state.core.focused_output(), first);
    scene.state.apply_pointer_motion((3200., 26.).into(), 20);
    scene.poll();
    assert_eq!(scene.state.broker_badge_epoch(), Some(epoch));
    assert!(scene.state.broker_badge_presented());
    waiting(&peer);
    assert!(
        scene
            .server
            .intercept_broker_primary(&scene.state, ButtonState::Pressed, || "mouse".to_owned())
    );
    revoked(peer);
    scene.poll();
    assert!(!scene.state.broker_activity);
    assert_eq!(scene.state.drm_badge_clear_epoch(), Some(epoch));
    scene.state.apply_pointer_motion(crossing, 30);
    assert_eq!(scene.state.core.focused_output(), second);
}

#[test]
fn broker_activity_only_records_drm_proof_for_an_opted_in_demo() {
    for (demo, presented) in [(false, true), (true, false)] {
        let mut scene = Scene::new();
        if demo {
            scene.server.enable_audio_demo_for_test();
        }
        let peer = start(&mut scene);
        if presented {
            present(&mut scene, &peer);
        }
        scene.state.record_drm_badge_presentation();
        drop(peer);
        scene.poll();
        assert!(!scene.state.broker_activity);
        assert!(scene.state.drm_badge_clear_epoch().is_none());
    }
}

#[test]
fn broker_activity_loses_authority_on_display_or_trust_changes() {
    for case in 0..6 {
        let mut scene = Scene::new();
        let mut peer = start(&mut scene);
        present(&mut scene, &peer);
        match case {
            0 => scene.protect(),
            1 => {
                scene.state.dispatch(Action::LockSession);
            }
            2 => {
                scene.state.record_broker_badge_frames(|_| None);
            }
            3 => {
                let second = scene
                    .state
                    .outputs
                    .output_by_name("DP-2")
                    .expect("output")
                    .id;
                scene.state.remove_output(second).expect("unplug");
                let epoch = scene.state.broker_badge_epoch();
                scene.state.record_broker_badge_frames(|_| epoch);
            }
            4 => peer.write_all(b"!").expect("unexpected byte"),
            _ => {
                drop(scene.shell);
                scene
                    .display
                    .dispatch_clients(&mut scene.state)
                    .expect("disconnect");
            }
        }
        scene.server.poll(&mut scene.state);
        revoked(peer);
        assert!(!scene.state.broker_activity);
    }
}

#[test]
fn broker_activity_rejects_protected_and_late_requests() {
    let mut scene = Scene::new();
    let peer = start(&mut scene);
    std::thread::sleep(HANDSHAKE);
    let epoch = scene.state.broker_badge_epoch();
    scene.state.record_broker_badge_frames(|_| epoch);
    scene.poll();
    revoked(peer);
    let peer = start(&mut scene);
    scene.protect();
    scene.poll();
    revoked(peer);
    revoked(start(&mut scene));
    assert!(!scene.state.broker_activity);
}

#[test]
fn broker_activity_stop_retires_even_unaccepted_socket_requests() {
    let mut scene = Scene::new();
    let queued: Vec<_> = (0..6)
        .map(|_| {
            let mut peer = open(&scene.server);
            write_frame(&mut peer, &request(), FRAME_BYTES).expect("request");
            peer
        })
        .collect();
    for code in [125_u32, 1] {
        scene.server.intercept_broker_key(
            &scene.state,
            (code + 8).into(),
            KeyState::Pressed,
            || "keyboard".to_owned(),
        );
    }
    assert!(scene.server.needs_poll(&scene.state));
    scene.poll();
    scene.poll();
    assert!(!scene.server.needs_poll(&scene.state));
    for peer in queued {
        revoked(peer);
    }
    let peer = start(&mut scene);
    present(&mut scene, &peer);
}

fn escape(scene: &mut Scene, transition: KeyState) -> bool {
    scene
        .server
        .intercept_broker_key(&scene.state, 9_u32.into(), transition, || {
            "keyboard".to_owned()
        })
}

#[test]
fn broker_activity_nested_escape_requires_opt_in_and_an_active_demo() {
    let mut scene = Scene::new();
    let peer = start(&mut scene);
    present(&mut scene, &peer);
    assert!(!escape(&mut scene, KeyState::Pressed));
    assert!(!escape(&mut scene, KeyState::Released));
    waiting(&peer);

    scene.server.enable_nested_stop_escape();
    assert!(escape(&mut scene, KeyState::Pressed));
    revoked(peer);
    scene.poll();
    assert!(escape(&mut scene, KeyState::Pressed));
    assert!(escape(&mut scene, KeyState::Released));
    assert!(!escape(&mut scene, KeyState::Pressed));
    assert!(!escape(&mut scene, KeyState::Released));

    let panel = scene.subscribe();
    assert!(!escape(&mut scene, KeyState::Pressed));
    assert!(!escape(&mut scene, KeyState::Released));
    waiting(&panel);
}

#[test]
fn broker_activity_nested_escape_leaves_protected_dialog_input_alone() {
    let mut scene = Scene::new();
    scene.server.enable_nested_stop_escape();
    let peer = start(&mut scene);
    present(&mut scene, &peer);
    scene.protect();
    assert!(!escape(&mut scene, KeyState::Pressed));
    assert!(!escape(&mut scene, KeyState::Released));
    scene.poll();
    revoked(peer);
}

#[test]
fn broker_activity_nested_escape_survives_interruption_without_eating_the_next_press() {
    let mut scene = Scene::new();
    scene.server.enable_nested_stop_escape();
    let peer = start(&mut scene);
    assert!(escape(&mut scene, KeyState::Pressed));
    revoked(peer);
    scene.server.suspend_broker(&scene.state);
    assert!(!escape(&mut scene, KeyState::Pressed));
    assert!(!escape(&mut scene, KeyState::Released));
}
