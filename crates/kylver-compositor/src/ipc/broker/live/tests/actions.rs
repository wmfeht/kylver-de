// SPDX-License-Identifier: MIT

use std::io::Read;
use std::os::unix::net::UnixStream;

use kylver_core::Action;
use kylver_protocol::automation::ErrorCode;
use kylver_protocol::ipc::OutputSummary;
use kylver_protocol::ipc::broker::live::{
    LIVE_PROTOCOL_VERSION, LiveDesktopAction, LiveEvent, LiveInputEvent, LivePointerButton,
    LiveRequest, LiveWindowAction,
};
use smithay::backend::input::{ButtonState, KeyState, Keycode};

use super::{LiveHarness, all_caps, grant_id, recv_event, send_req};

#[test]
fn snapshot_reports_outputs_windows_focus_and_overview() {
    let mut h = LiveHarness::new("live-snapshot");
    let win = h.map_window("org.kylver.demo", 640, 480);
    let _second = h.state.add_output(OutputSummary {
        name: "HDMI-A-1".to_owned(),
        x: 1280,
        ..h.state.primary_output_info().expect("primary").clone()
    });
    let (peer, _client) = h.activate(3, &["inspect"], 60);
    send_req(
        &peer,
        &LiveRequest::DesktopSnapshot {
            version: LIVE_PROTOCOL_VERSION,
            grant: grant_id(3),
        },
    );
    h.server.poll(&mut h.state);
    let LiveEvent::Snapshot(snap) = recv_event(&peer) else {
        panic!("expected snapshot");
    };
    assert_eq!(snap.outputs.len(), 2);
    assert_eq!(snap.focused_window, Some(win.id.0));
    assert_eq!(snap.keyboard_owner, Some(win.id.0));
    assert!(snap.overview_state.is_none());
    let w = snap.windows.iter().find(|w| w.id == win.id.0).expect("win");
    assert_eq!(w.app_id, "org.kylver.demo");
    assert_eq!(w.title, "title-org.kylver.demo");
    assert!(w.focused && !w.xwayland && w.modal_parent.is_none());

    h.state.dispatch(Action::OpenOverview);
    send_req(
        &peer,
        &LiveRequest::DesktopSnapshot {
            version: LIVE_PROTOCOL_VERSION,
            grant: grant_id(3),
        },
    );
    h.server.poll(&mut h.state);
    let LiveEvent::Snapshot(snap2) = recv_event(&peer) else {
        panic!("expected snapshot");
    };
    assert!(
        snap2
            .overview_state
            .expect("overview")
            .visible_windows
            .contains(&win.id.0)
    );
}

#[test]
fn manage_denies_missing_capability_and_mismatched_grant() {
    let mut h = LiveHarness::new("live-manage-deny");
    let win = h.map_window("org.kylver.deny", 640, 480);
    let out_id = u64::from(h.state.primary_output().expect("primary").id.0);
    let (peer, _client) = h.activate(5, &["inspect"], 60);

    for req in [
        LiveRequest::WindowManage {
            version: LIVE_PROTOCOL_VERSION,
            grant: grant_id(5),
            window_id: win.id.0,
            action: LiveWindowAction::ToggleFloat,
        },
        LiveRequest::DesktopManage {
            version: LIVE_PROTOCOL_VERSION,
            grant: grant_id(5),
            action: LiveDesktopAction::SwitchWorkspace {
                output_id: out_id,
                workspace: 2,
            },
        },
        LiveRequest::WindowManage {
            version: LIVE_PROTOCOL_VERSION,
            grant: grant_id(999),
            window_id: win.id.0,
            action: LiveWindowAction::ToggleFloat,
        },
    ] {
        send_req(&peer, &req);
        h.server.poll(&mut h.state);
        assert!(matches!(
            recv_event(&peer),
            LiveEvent::Error {
                code: ErrorCode::Denied,
                ..
            }
        ));
    }
}

#[test]
fn manage_executes_window_and_desktop_actions_when_granted() {
    let mut h = LiveHarness::new("live-manage-ok");
    let win = h.map_window("org.kylver.manage", 640, 480);
    let out_id = u64::from(h.state.primary_output().expect("primary").id.0);
    let (peer, _client) = h.activate(6, &["window_manage", "desktop_manage"], 60);

    send_req(
        &peer,
        &LiveRequest::WindowManage {
            version: LIVE_PROTOCOL_VERSION,
            grant: grant_id(6),
            window_id: win.id.0,
            action: LiveWindowAction::ToggleFloat,
        },
    );
    h.server.poll(&mut h.state);
    let LiveEvent::ActionResult(res) = recv_event(&peer) else {
        panic!("expected action result");
    };
    assert!(res.ok && res.floating == Some(true));

    send_req(
        &peer,
        &LiveRequest::DesktopManage {
            version: LIVE_PROTOCOL_VERSION,
            grant: grant_id(6),
            action: LiveDesktopAction::SwitchWorkspace {
                output_id: out_id,
                workspace: 2,
            },
        },
    );
    h.server.poll(&mut h.state);
    let LiveEvent::ActionResult(res) = recv_event(&peer) else {
        panic!("expected action result");
    };
    assert_eq!(res.workspace, Some(2));
}

#[test]
fn input_super_chords_never_trigger_stop_or_global_shortcuts() {
    let mut h = LiveHarness::new("live-input-super");
    let win = h.map_window("org.kylver.keys", 640, 480);
    let (peer, _client) = h.activate(7, &["foreground_input"], 60);
    h.app.keys.clear();

    send_req(
        &peer,
        &LiveRequest::InputPerform {
            version: LIVE_PROTOCOL_VERSION,
            grant: grant_id(7),
            window_id: win.id.0,
            expected_revision: Some(h.state.structural_revision),
            events: vec![LiveInputEvent::Key {
                key: "Escape".to_owned(),
                mods: vec!["super".to_owned()],
            }],
        },
    );
    h.server.poll(&mut h.state);
    let LiveEvent::ActionResult(res) = recv_event(&peer) else {
        panic!("expected action result");
    };
    assert_eq!(res.delivered_events, 1);
    assert!(h.state.broker_activity);
    assert!(h.server.broker_for_test().shows_badge());
    h.pump(4);
    assert!(h.app.keys.iter().any(|&(k, s)| k == 1 && s == 1));
    assert!(h.app.keys.iter().any(|&(k, s)| k == 1 && s == 0));
}

#[test]
fn input_and_manage_block_on_modal_and_stale_revision() {
    let mut h = LiveHarness::new("live-modal-block");
    let win = h.map_window("org.kylver.parent", 640, 480);
    let (peer, _client) = h.activate(8, &["foreground_input", "window_manage"], 60);

    send_req(
        &peer,
        &LiveRequest::InputPerform {
            version: LIVE_PROTOCOL_VERSION,
            grant: grant_id(8),
            window_id: win.id.0,
            expected_revision: Some(h.state.structural_revision + 42),
            events: vec![LiveInputEvent::Text {
                text: "nope".to_owned(),
            }],
        },
    );
    h.server.poll(&mut h.state);
    assert!(matches!(
        recv_event(&peer),
        LiveEvent::Error {
            code: ErrorCode::StaleTarget,
            ..
        }
    ));

    let _modal = h.attach_modal(&win);
    send_req(
        &peer,
        &LiveRequest::WindowManage {
            version: LIVE_PROTOCOL_VERSION,
            grant: grant_id(8),
            window_id: win.id.0,
            action: LiveWindowAction::ToggleFloat,
        },
    );
    h.server.poll(&mut h.state);
    assert!(matches!(
        recv_event(&peer),
        LiveEvent::Error {
            code: ErrorCode::Blocked,
            ..
        }
    ));
}

fn fire_revocation_trigger(
    h: &mut LiveHarness,
    peer: &UnixStream,
    client_end: UnixStream,
    trigger: &str,
) {
    match trigger {
        "super_escape" => {
            assert!(!h.server.intercept_broker_key(
                &h.state,
                Keycode::new(125 + 8),
                KeyState::Pressed,
                || "kbd0".to_owned(),
            ));
            assert!(h.server.intercept_broker_key(
                &h.state,
                Keycode::new(1 + 8),
                KeyState::Pressed,
                || "kbd0".to_owned(),
            ));
            h.server.flush_broker_releases(&mut h.state);
        }
        "badge_click" => {
            let rect = h
                .state
                .broker_badge_rect(h.state.primary_output().expect("out").id, [1280.0, 720.0]);
            h.state.pointer_location = (
                f64::from(rect.x + rect.width * 0.5),
                f64::from(rect.y + rect.height * 0.5),
            )
                .into();
            assert!(h.server.intercept_broker_primary(
                &h.state,
                ButtonState::Pressed,
                || "ptr0".to_owned(),
            ));
            h.server.flush_broker_releases(&mut h.state);
        }
        "client_disconnect" => drop(client_end),
        "revoke_op" => send_req(
            peer,
            &LiveRequest::RevokeSession {
                version: LIVE_PROTOCOL_VERSION,
                grant: grant_id(11),
            },
        ),
        "lock" => h.state.dispatch(Action::LockSession),
        _ => unreachable!(),
    }
}

fn assert_revoked_and_closed(h: &mut LiveHarness, peer: &mut UnixStream, trigger: &str) {
    assert!(matches!(recv_event(peer), LiveEvent::Revoked { .. }));
    assert_eq!(h.server.broker_for_test().actions.held_counts(), (0, 0));
    assert!(!h.server.broker_for_test().shows_badge());
    assert!(!h.state.broker_activity);
    let mut writer = &*peer;
    let _ = kylver_protocol::automation::write_frame(
        &mut writer,
        &LiveRequest::DesktopSnapshot {
            version: LIVE_PROTOCOL_VERSION,
            grant: grant_id(11),
        },
        kylver_protocol::ipc::broker::live::LIVE_FRAME_BYTES,
    );
    h.server.poll(&mut h.state);
    let after = peer.read(&mut [0]);
    assert!(
        matches!(after, Ok(0))
            || matches!(after, Err(ref e) if e.kind() == std::io::ErrorKind::ConnectionReset),
        "revoked peer must be closed for {trigger}: {after:?}"
    );
}

#[test]
fn stop_revokes_and_releases_mid_chord_and_mid_drag() {
    for trigger in [
        "super_escape",
        "badge_click",
        "client_disconnect",
        "revoke_op",
        "lock",
    ] {
        let mut h = LiveHarness::new(&format!("live-stop-{trigger}"));
        let win = h.map_window("org.kylver.drag", 800, 600);
        let pose = h.state.visual_pose(win.id).expect("pose");
        let cx = f64::from(pose.rect.x + pose.rect.width * 0.5);
        let cy = f64::from(pose.rect.y + pose.rect.height * 0.5);
        let (mut peer, client_end) = h.activate(11, &all_caps(), 60);
        h.app.keys.clear();
        h.app.pointer_buttons.clear();

        send_req(
            &peer,
            &LiveRequest::InputPerform {
                version: LIVE_PROTOCOL_VERSION,
                grant: grant_id(11),
                window_id: win.id.0,
                expected_revision: None,
                events: vec![
                    LiveInputEvent::KeyDown {
                        key: "a".to_owned(),
                        mods: vec!["ctrl".to_owned()],
                    },
                    LiveInputEvent::PointerDown {
                        x: cx,
                        y: cy,
                        button: LivePointerButton::Primary,
                    },
                ],
            },
        );
        h.server.poll(&mut h.state);
        assert!(matches!(recv_event(&peer), LiveEvent::ActionResult(_)));
        assert_eq!(h.server.broker_for_test().actions.held_counts(), (2, 1));
        h.pump(3);

        fire_revocation_trigger(&mut h, &peer, client_end, trigger);
        h.server.poll(&mut h.state);
        if trigger != "lock" {
            h.pump(4);
            assert!(h.app.keys.iter().any(|&(_, s)| s == 0));
            assert!(
                h.app
                    .pointer_buttons
                    .iter()
                    .any(|&(b, s)| b == 0x110 && s == 0)
            );
        }
        assert_revoked_and_closed(&mut h, &mut peer, trigger);
    }
}

#[test]
fn cross_window_input_releases_held_keys_and_rejects_switch() {
    let mut h = LiveHarness::new("live-cross-win-input");
    let win_a = h.map_window("org.kylver.wina", 640, 480);
    let win_b = h.map_window("org.kylver.winb", 640, 480);
    assert!(h.state.focus_window(win_a.id));
    h.pump(3);
    h.settle();
    let (peer, _client) = h.activate(50, &["foreground_input"], 60);
    h.app.keys.clear();

    send_req(
        &peer,
        &LiveRequest::InputPerform {
            version: LIVE_PROTOCOL_VERSION,
            grant: grant_id(50),
            window_id: win_a.id.0,
            expected_revision: None,
            events: vec![LiveInputEvent::KeyDown {
                key: "a".to_owned(),
                mods: vec!["ctrl".to_owned()],
            }],
        },
    );
    h.server.poll(&mut h.state);
    assert!(matches!(recv_event(&peer), LiveEvent::ActionResult(_)));
    assert_eq!(h.server.broker_for_test().actions.held_counts(), (2, 0));

    send_req(
        &peer,
        &LiveRequest::InputPerform {
            version: LIVE_PROTOCOL_VERSION,
            grant: grant_id(50),
            window_id: win_b.id.0,
            expected_revision: None,
            events: vec![LiveInputEvent::KeyDown {
                key: "b".to_owned(),
                mods: vec![],
            }],
        },
    );
    h.server.poll(&mut h.state);
    assert!(matches!(
        recv_event(&peer),
        LiveEvent::Error {
            code: ErrorCode::RequestConflict,
            ..
        }
    ));
    assert_eq!(h.server.broker_for_test().actions.held_counts(), (0, 0));
    h.pump(4);
    assert!(h.app.keys.iter().any(|&(_, s)| s == 0));
}
