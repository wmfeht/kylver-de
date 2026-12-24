// SPDX-License-Identifier: MIT

use std::io::Write;
use std::num::NonZeroU64;
use std::time::{Duration, Instant};

use kylver_core::{Action, OutputId, OutputInsets};
use kylver_protocol::{
    automation::write_frame,
    ipc::broker::scene::{Event, FRAME_BYTES, HANDSHAKE, InspectOutput, InspectWindow, VERSION},
};

use super::super::super::hdr::map_wayland_toplevel;
use super::{Scene, event, open};
use crate::ipc::BadgeSceneGrant;

fn present_badge(scene: &mut Scene) {
    scene.state.set_broker_activity(true);
    let epoch = scene.state.broker_badge_epoch().expect("badge epoch");
    scene.state.record_broker_badge_frames(|_| Some(epoch));
    assert!(scene.state.broker_badge_presented());
}

fn settle_frames(scene: &mut Scene) {
    let start = scene.state.last_tick;
    for i in 1..=90 {
        scene
            .state
            .tick_animations_at(start + Duration::from_millis(16 * i));
    }
}

fn output_scope(output: OutputId) -> InspectOutput {
    InspectOutput {
        version: VERSION,
        grant: NonZeroU64::new(41).expect("grant"),
        output: NonZeroU64::new(u64::from(output.0)).expect("output"),
    }
}

fn window_scope(id: u64) -> InspectWindow {
    InspectWindow {
        version: VERSION,
        grant: NonZeroU64::new(42).expect("grant"),
        window: id,
    }
}

fn watch_output(scene: &mut Scene, scope: InspectOutput) -> std::os::unix::net::UnixStream {
    let mut peer = open(&scene.server);
    write_frame(&mut peer, &scope, FRAME_BYTES).expect("send output scope");
    scene.server.poll(&mut scene.state);
    peer
}

fn watch_window(scene: &mut Scene, scope: InspectWindow) -> std::os::unix::net::UnixStream {
    let mut peer = open(&scene.server);
    write_frame(&mut peer, &scope, FRAME_BYTES).expect("send window scope");
    scene.server.poll(&mut scene.state);
    peer
}

#[test]
fn output_scene_requires_presented_badge_and_reports_geometry_and_insets() {
    let mut scene = Scene::new();
    let output_id = scene.state.core.focused_output();
    let scope = output_scope(output_id);
    let deadline = Instant::now() + HANDSHAKE;

    assert!(!scene.server.broker_for_test().grant_badge_scene(
        &scene.state,
        BadgeSceneGrant::Output(scope),
        deadline
    ));
    scene.state.set_broker_activity(true);
    assert!(!scene.server.broker_for_test().grant_badge_scene(
        &scene.state,
        BadgeSceneGrant::Output(scope),
        deadline
    ));

    present_badge(&mut scene);
    scene.state.dispatch(Action::SetOutputInsets {
        output: output_id,
        insets: OutputInsets::new(36, 12, 8, 4),
    });
    assert!(scene.server.broker_for_test().grant_badge_scene(
        &scene.state,
        BadgeSceneGrant::Output(scope),
        deadline
    ));

    let peer = watch_output(&mut scene, scope);
    let Event::Output(out) = event(&peer) else {
        panic!("expected Event::Output");
    };
    assert_eq!(out.scope, scope);
    assert_eq!(out.output_id, u64::from(output_id.0));
    assert_eq!(out.exclusive_zones, [36, 4, 12, 8]);
    assert_eq!(out.scale_120, 120);
    assert_eq!(out.transform, 0);
    assert_eq!(out.active_workspace, 1);
    assert_eq!(out.bounds_logical[2] - 8 - 4, out.usable_bounds_logical[2]);
    assert_eq!(
        out.bounds_logical[3] - 36 - 12,
        out.usable_bounds_logical[3]
    );

    scene.state.dispatch(Action::SetOutputInsets {
        output: output_id,
        insets: OutputInsets::new(48, 0, 0, 0),
    });
    scene.server.poll(&mut scene.state);
    assert_eq!(event(&peer), Event::Revoked);
}

#[test]
fn output_scene_revokes_on_lock_protected_panel_stop_and_disconnect() {
    for reason in ["lock", "protected", "stop", "epoch", "trailing_bytes"] {
        let mut scene = Scene::new();
        let output_id = scene.state.core.focused_output();
        let scope = output_scope(output_id);
        present_badge(&mut scene);
        assert!(scene.server.broker_for_test().grant_badge_scene(
            &scene.state,
            BadgeSceneGrant::Output(scope),
            Instant::now() + HANDSHAKE,
        ));
        let mut peer = watch_output(&mut scene, scope);
        assert!(matches!(event(&peer), Event::Output(_)));

        match reason {
            "lock" => scene.state.dispatch(Action::LockSession),
            "protected" => scene.protect(),
            "stop" => scene.state.invalidate_broker_badge(),
            "epoch" => {
                let mut info = scene
                    .state
                    .outputs
                    .get(output_id)
                    .expect("output")
                    .info
                    .clone();
                info.refresh_mhz += 1_000;
                scene
                    .state
                    .reconfigure_output(output_id, info)
                    .expect("reconfigure");
            }
            "trailing_bytes" => {
                let _ = peer.write_all(b"x");
            }
            _ => unreachable!(),
        }
        scene.server.poll(&mut scene.state);
        assert_eq!(event(&peer), Event::Revoked, "expected revoke for {reason}");
    }
}

#[test]
fn window_scene_requires_presented_badge_and_revokes_on_protected_or_stop() {
    let mut scene = Scene::new();
    let app = map_wayland_toplevel(&mut scene.display, &mut scene.state, "app.test", "Secret");
    scene
        .state
        .dispatch(Action::FocusWindow { id: app.window_id });
    settle_frames(&mut scene);
    let scope = window_scope(app.window_id.0);
    let deadline = Instant::now() + HANDSHAKE;

    assert!(!scene.server.broker_for_test().grant_badge_scene(
        &scene.state,
        BadgeSceneGrant::Window(scope),
        deadline
    ));

    present_badge(&mut scene);
    let projection = scene.state.window_scene(scope).expect("projection");
    assert!(projection.scene.focused);
    assert_eq!(projection.detail.modal_parent, None);
    assert!(projection.detail.content_bounds_logical[2] > 0);
    assert!(projection.detail.content_bounds_logical[3] > 0);

    assert!(scene.server.broker_for_test().grant_badge_scene(
        &scene.state,
        BadgeSceneGrant::Window(scope),
        deadline
    ));
    let peer = watch_window(&mut scene, scope);
    let Event::Window(win) = event(&peer) else {
        panic!("expected Event::Window");
    };
    assert_eq!(win.scope, scope);
    assert!(win.focused);

    scene.protect();
    assert!(scene.state.window_scene(scope).is_none());
    scene.server.poll(&mut scene.state);
    assert_eq!(event(&peer), Event::Revoked);
}

#[test]
fn window_scene_revokes_on_lock_and_badge_invalidation() {
    for lock in [false, true] {
        let mut scene = Scene::new();
        let app = map_wayland_toplevel(
            &mut scene.display,
            &mut scene.state,
            "app.test",
            "Window Title",
        );
        scene
            .state
            .dispatch(Action::FocusWindow { id: app.window_id });
        settle_frames(&mut scene);
        present_badge(&mut scene);
        let scope = window_scope(app.window_id.0);
        assert!(scene.server.broker_for_test().grant_badge_scene(
            &scene.state,
            BadgeSceneGrant::Window(scope),
            Instant::now() + HANDSHAKE,
        ));
        let peer = watch_window(&mut scene, scope);
        assert!(matches!(event(&peer), Event::Window(_)));
        if lock {
            scene.state.dispatch(Action::LockSession);
        } else {
            scene.state.invalidate_broker_badge();
        }
        scene.server.poll(&mut scene.state);
        assert_eq!(event(&peer), Event::Revoked);
    }
}

#[test]
fn control_socket_rejects_broker_scene_requests_and_never_mints_grants() {
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixStream;

    let mut scene = Scene::new();
    let app = map_wayland_toplevel(&mut scene.display, &mut scene.state, "app.test", "Private");
    scene
        .state
        .dispatch(Action::FocusWindow { id: app.window_id });
    settle_frames(&mut scene);
    present_badge(&mut scene);

    for payload in [
        format!(
            "{{\"version\":1,\"grant\":1,\"output\":{}}}\n",
            scene.state.core.focused_output().0
        ),
        format!(
            "{{\"version\":1,\"grant\":1,\"window\":{}}}\n",
            app.window_id.0
        ),
        "{\"version\":1,\"grant\":1,\"panel\":1}\n".to_owned(),
    ] {
        let mut client = UnixStream::connect(scene.server.socket_path()).expect("control socket");
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("timeout");
        client.write_all(payload.as_bytes()).expect("write");
        let mut reply = String::new();
        let mut reader = BufReader::new(&client);
        for _ in 0..8 {
            scene.server.poll(&mut scene.state);
            if reader.read_line(&mut reply).is_ok_and(|n| n > 0) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let parsed: kylver_protocol::ipc::ControlResponse =
            serde_json::from_str(&reply).expect("control error reply");
        assert!(
            matches!(parsed, kylver_protocol::ipc::ControlResponse::Err { .. }),
            "payload={payload}, reply={reply}"
        );
    }

    let output_id = scene.state.core.focused_output();
    let output_peer = watch_output(&mut scene, output_scope(output_id));
    assert_eq!(event(&output_peer), Event::Revoked);
    let window_peer = watch_window(&mut scene, window_scope(app.window_id.0));
    assert_eq!(event(&window_peer), Event::Revoked);
}

#[test]
fn snapshot_geometry_fields_populate_and_round_trip_optionally() {
    use kylver_protocol::ipc::{OutputSummary, WindowSummary};

    let mut scene = Scene::new();
    let app = map_wayland_toplevel(&mut scene.display, &mut scene.state, "app.geo", "Geometry");
    let output_id = scene.state.core.focused_output();
    scene.state.dispatch(Action::SetOutputInsets {
        output: output_id,
        insets: OutputInsets::new(32, 8, 6, 4),
    });
    scene
        .state
        .dispatch(Action::FocusWindow { id: app.window_id });
    settle_frames(&mut scene);

    let snap = scene.state.compositor_snapshot();
    let out = snap
        .outputs
        .iter()
        .find(|o| o.name == scene.state.outputs.get(output_id).expect("out").info.name)
        .expect("output summary");
    assert_eq!(out.exclusive_zones, Some([32, 4, 8, 6]));
    let usable = out.usable_bounds_logical.expect("usable bounds");
    assert_eq!(usable[0], 6);
    assert_eq!(usable[1], 32);

    let win = snap
        .windows
        .iter()
        .find(|w| w.id == app.window_id.0)
        .expect("window summary");
    let insets = win.decoration_insets.expect("decoration insets");
    let content = win.content_bounds_logical.expect("content bounds");
    assert_eq!(content[2], (win.geometry[2] - insets[1] - insets[3]).max(0));
    assert_eq!(content[3], (win.geometry[3] - insets[0] - insets[2]).max(0));

    let out_json = serde_json::to_value(OutputSummary::default()).expect("default out");
    assert!(out_json.get("exclusive_zones").is_none());
    assert!(out_json.get("usable_bounds_logical").is_none());
    let win_json = serde_json::to_value(WindowSummary::default()).expect("default win");
    assert!(win_json.get("decoration_insets").is_none());
    assert!(win_json.get("content_bounds_logical").is_none());
}

#[test]
fn content_bounds_follow_scaled_pose_in_scene_and_snapshot() {
    use kylver_core::{
        Anchor, LayoutEngine, LayoutInput, LayoutOutput, Rect, WindowPose, reduce_with_layout,
    };

    struct ScaledPoseLayout;

    impl LayoutEngine for ScaledPoseLayout {
        fn compute(&mut self, input: &LayoutInput) -> Result<LayoutOutput, String> {
            let mut poses = LayoutOutput::new();
            for win in &input.windows {
                poses.insert(
                    win.id,
                    WindowPose {
                        rect: Rect::new(100.0, 80.0, 400.0, 300.0),
                        scale: 0.5,
                        anchor: Anchor { x: 0.25, y: 0.5 },
                        ..WindowPose::default()
                    },
                );
            }
            Ok(poses)
        }
    }

    let mut scene = Scene::new();
    let app = map_wayland_toplevel(&mut scene.display, &mut scene.state, "app.scale", "Scaled");
    scene
        .state
        .dispatch(Action::FocusWindow { id: app.window_id });
    settle_frames(&mut scene);

    let mut layout = ScaledPoseLayout;
    let _ = reduce_with_layout(&mut scene.state.core, Action::Relayout, Some(&mut layout));
    scene
        .state
        .reconciler
        .reconcile_with_animations(&scene.state.core, 1.0 / 60.0, false);

    let projection = scene
        .state
        .window_scene(window_scope(app.window_id.0))
        .expect("window projection");
    let snap = scene.state.compositor_snapshot();
    let win = snap
        .windows
        .iter()
        .find(|w| w.id == app.window_id.0)
        .expect("window summary");

    assert_eq!(projection.scene.bounds_logical, [150, 155, 200, 150]);
    assert_eq!(win.geometry, [150, 155, 200, 150]);
    let insets = projection.detail.decoration_insets;
    assert_eq!(win.decoration_insets, Some(insets));
    let expected = [
        150 + insets[3],
        155 + insets[0],
        (200 - insets[1] - insets[3]).max(0),
        (150 - insets[0] - insets[2]).max(0),
    ];
    assert_eq!(projection.detail.content_bounds_logical, expected);
    assert_eq!(win.content_bounds_logical, Some(expected));
}

#[test]
fn disabled_and_mirrored_outputs_omit_exclusive_zones_and_usable_bounds() {
    use kylver_protocol::ipc::OutputSummary;

    let mut scene = Scene::new();
    let primary_id = scene.state.core.focused_output();
    let primary_name = scene
        .state
        .outputs
        .get(primary_id)
        .expect("primary")
        .info
        .name
        .clone();

    let disabled_id = scene.state.add_output(OutputSummary {
        name: "HDMI-DISABLED".into(),
        width: 1280,
        height: 720,
        refresh_mhz: 60_000,
        scale_120: 120,
        enabled: false,
        x: 1280,
        y: 0,
        ..OutputSummary::default()
    });
    let mirror_id = scene.state.add_output(OutputSummary {
        name: "DP-MIRROR".into(),
        width: 1280,
        height: 720,
        refresh_mhz: 60_000,
        scale_120: 120,
        enabled: true,
        mirror_of: Some(primary_name.clone()),
        x: 0,
        y: 0,
        ..OutputSummary::default()
    });
    for id in [disabled_id, mirror_id] {
        scene.state.dispatch(Action::SetOutputInsets {
            output: id,
            insets: OutputInsets::new(24, 4, 8, 6),
        });
    }

    let summaries = scene.state.enriched_output_summaries();
    let primary = summaries
        .iter()
        .find(|o| o.name == primary_name)
        .expect("primary summary");
    assert!(primary.exclusive_zones.is_some());
    assert!(primary.usable_bounds_logical.is_some());

    for name in ["HDMI-DISABLED", "DP-MIRROR"] {
        let out = summaries.iter().find(|o| o.name == name).expect(name);
        assert_eq!(
            out.exclusive_zones, None,
            "{name} should omit exclusive_zones"
        );
        assert_eq!(
            out.usable_bounds_logical, None,
            "{name} should omit usable_bounds_logical"
        );
    }
}
