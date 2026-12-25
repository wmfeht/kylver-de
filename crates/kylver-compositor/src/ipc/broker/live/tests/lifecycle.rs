// SPDX-License-Identifier: MIT

use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use kylver_core::{Action, Size};
use kylver_protocol::automation::{ErrorCode, write_frame};
use kylver_protocol::ipc::ControlResponse;
use kylver_protocol::ipc::broker::{
    live::{
        LIVE_FRAME_BYTES, LIVE_PROTOCOL_VERSION, LiveEvent, LiveRequest, path as live_path,
        send_frame_with_fd, send_live_request_with_fd,
    },
    scene::HANDSHAKE,
};
use smithay::reexports::wayland_server::Display;

use super::{LiveHarness, grant_id, recv_event, send_req};
use crate::ipc::IpcServer;
use crate::ipc::broker::live::dispatch;
use crate::state::KylverState;

struct ActivateMsg<'a> {
    grant: u64,
    session_id: &'a str,
    caps: &'a [&'a str],
    duration_s: u64,
}

fn send_activate(peer: &UnixStream, msg: ActivateMsg<'_>) -> UnixStream {
    let (client_keepalive, client_end) = UnixStream::pair().expect("pair");
    let req = LiveRequest::ActivateSession {
        version: LIVE_PROTOCOL_VERSION,
        session_id: msg.session_id.to_owned(),
        grant: grant_id(msg.grant),
        capabilities: msg.caps.iter().map(|s| (*s).to_owned()).collect(),
        duration_s: msg.duration_s,
    };
    send_live_request_with_fd(peer, &req, client_end.as_fd()).expect("activate");
    client_keepalive
}

fn send_raw_activate(peer: &UnixStream, req: &LiveRequest) -> UnixStream {
    let (client_keepalive, client_end) = UnixStream::pair().expect("pair");
    let mut frame = Vec::new();
    write_frame(&mut frame, req, LIVE_FRAME_BYTES).expect("encode");
    send_frame_with_fd(peer, &frame, client_end.as_fd()).expect("send raw");
    client_keepalive
}

fn present_and_assert(h: &mut LiveHarness, peer: &UnixStream, grant: u64) {
    let epoch = h.state.broker_badge_epoch().expect("epoch");
    h.state.record_broker_badge_frames(|_| Some(epoch));
    h.server.poll(&mut h.state);
    assert_eq!(
        recv_event(peer),
        LiveEvent::Presented {
            activity: grant_id(grant),
            output_count: 1,
        }
    );
}

#[test]
fn activation_waits_for_badge_presentation_and_blocks_concurrent_session() {
    let mut h = LiveHarness::new("live-activate");
    let peer = h.connect_live();
    let client_a = send_activate(
        &peer,
        ActivateMsg {
            grant: 1,
            session_id: "sess-wait",
            caps: &["inspect"],
            duration_s: 30,
        },
    );
    h.server.poll(&mut h.state);
    assert!(h.state.broker_activity && !h.state.broker_badge_presented());

    let snap_req = LiveRequest::DesktopSnapshot {
        version: LIVE_PROTOCOL_VERSION,
        grant: grant_id(1),
    };
    send_req(&peer, &snap_req);
    h.server.poll(&mut h.state);
    assert_error_code(&peer, ErrorCode::Blocked);

    present_and_assert(&mut h, &peer, 1);

    let second = h.connect_live();
    let _c2 = send_activate(
        &second,
        ActivateMsg {
            grant: 2,
            session_id: "sess-two",
            caps: &["inspect"],
            duration_s: 30,
        },
    );
    h.server.poll(&mut h.state);
    assert_error_code(&second, ErrorCode::Blocked);

    send_req(&peer, &snap_req);
    h.server.poll(&mut h.state);
    assert!(matches!(recv_event(&peer), LiveEvent::Snapshot(_)));
    drop(client_a);
    h.server.poll(&mut h.state);
    assert!(matches!(recv_event(&peer), LiveEvent::Revoked { .. }));
    assert_badge_state(&mut h, false);
}

fn invalid_activation_cases() -> [(u32, &'static str, &'static [&'static str], u64, ErrorCode); 6] {
    [
        (
            LIVE_PROTOCOL_VERSION + 1,
            "ok-id",
            &["inspect"],
            30,
            ErrorCode::UnsupportedVersion,
        ),
        (
            LIVE_PROTOCOL_VERSION,
            ".hidden",
            &["inspect"],
            30,
            ErrorCode::InvalidArgument,
        ),
        (
            LIVE_PROTOCOL_VERSION,
            "ok-id",
            &["unknown"],
            30,
            ErrorCode::InvalidArgument,
        ),
        (
            LIVE_PROTOCOL_VERSION,
            "ok-id",
            &["inspect", "inspect"],
            30,
            ErrorCode::InvalidArgument,
        ),
        (
            LIVE_PROTOCOL_VERSION,
            "ok-id",
            &["inspect"],
            0,
            ErrorCode::InvalidArgument,
        ),
        (
            LIVE_PROTOCOL_VERSION,
            "ok-id",
            &["inspect"],
            3601,
            ErrorCode::InvalidArgument,
        ),
    ]
}

#[test]
fn activation_rejects_invalid_fields_and_missing_fd() {
    let mut h = LiveHarness::new("live-invalid");
    for (version, sid, caps, duration_s, expected_code) in invalid_activation_cases() {
        let p = h.connect_live();
        let req = LiveRequest::ActivateSession {
            version,
            session_id: sid.to_owned(),
            grant: grant_id(9),
            capabilities: caps.iter().map(|s| (*s).to_owned()).collect(),
            duration_s,
        };
        let _keep = send_raw_activate(&p, &req);
        h.server.poll(&mut h.state);
        assert_error_code(&p, expected_code);
    }

    let p = h.connect_live();
    send_req(
        &p,
        &LiveRequest::ActivateSession {
            version: LIVE_PROTOCOL_VERSION,
            session_id: "no-fd".to_owned(),
            grant: grant_id(10),
            capabilities: vec!["inspect".to_owned()],
            duration_s: 30,
        },
    );
    h.server.poll(&mut h.state);
    assert_error_code(&p, ErrorCode::Denied);
}

#[test]
fn live_channel_rejects_unauthenticated_peer() {
    let dir = tempfile::tempdir().expect("dir");
    let display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "live-unauth".to_owned(),
        Size::new(800, 600),
        false,
        None,
        None,
        None,
    )
    .expect("state");
    let mut server =
        IpcServer::bind_with_broker(dir.path().join("control"), Some(Path::new("/bin/true")))
            .expect("bind");
    let mut peer = UnixStream::connect(live_path(server.socket_path())).expect("connect");
    peer.set_read_timeout(Some(Duration::from_secs(1)))
        .expect("timeout");
    let _keep = send_activate(
        &peer,
        ActivateMsg {
            grant: 1,
            session_id: "unauth",
            caps: &["inspect"],
            duration_s: 30,
        },
    );
    server.poll(&mut state);
    assert!(!state.broker_activity);
    let res = peer.read(&mut [0]);
    assert!(
        matches!(res, Ok(0))
            || matches!(res, Err(ref e) if e.kind() == std::io::ErrorKind::ConnectionReset),
        "unexpected unauthenticated read result: {res:?}"
    );
}

#[test]
fn capture_fails_closed_on_headless_protected_and_lock() {
    let mut h_headless = LiveHarness::new("live-headless");
    h_headless.state.headless_mode = true;
    let p = h_headless.connect_live();
    let _keep = send_activate(
        &p,
        ActivateMsg {
            grant: 20,
            session_id: "headless",
            caps: &["capture"],
            duration_s: 30,
        },
    );
    h_headless.server.poll(&mut h_headless.state);
    assert_error_code(&p, ErrorCode::Blocked);
    assert_badge_state(&mut h_headless, false);

    let mut h = LiveHarness::new("live-capture-prot");
    let win = h.map_window("org.kylver.cap", 640, 480);
    let (peer, _client) = h.activate(21, &["capture"], 60);
    let _panel = h.mount_protected_panel();
    send_req(
        &peer,
        &LiveRequest::CaptureWindow {
            version: LIVE_PROTOCOL_VERSION,
            grant: grant_id(21),
            window_id: win.id.0,
            region_px: None,
        },
    );
    h.server.poll(&mut h.state);
    assert!(matches!(recv_event(&peer), LiveEvent::Revoked { .. }));
}

#[test]
fn queue_capture_validates_region_headless_and_lock() {
    let mut h = LiveHarness::new("live-capture-direct");
    let win = h.map_window("org.kylver.cap2", 640, 480);
    let alive = || true;
    let ctx = dispatch::ActiveContext {
        grant: grant_id(22),
        capabilities: &["capture".to_owned()],
        deadline: Instant::now() + Duration::from_secs(30),
        peer_alive: &alive,
    };
    assert_eq!(
        dispatch::queue_capture_window(&ctx, &mut h.state, win.id.0, Some([0, 0, 0, 10]))
            .err()
            .map(|e| e.code),
        Some(ErrorCode::InvalidArgument)
    );
    h.state.headless_mode = true;
    assert_eq!(
        dispatch::queue_capture_window(&ctx, &mut h.state, win.id.0, None)
            .err()
            .map(|e| e.code),
        Some(ErrorCode::Blocked)
    );
    h.state.headless_mode = false;
    h.state.dispatch(Action::LockSession);
    assert_eq!(
        dispatch::queue_capture_window(&ctx, &mut h.state, win.id.0, None)
            .err()
            .map(|e| e.code),
        Some(ErrorCode::SessionLocked)
    );
}

#[test]
fn wait_settled_returns_settled_or_revoked_on_stop() {
    let mut h = LiveHarness::new("live-wait");
    let win = h.map_window("org.kylver.wait", 640, 480);
    let (peer, _client) = h.activate(30, &["inspect"], 60);
    send_req(
        &peer,
        &LiveRequest::WaitSettled {
            version: LIVE_PROTOCOL_VERSION,
            grant: grant_id(30),
            window_id: Some(win.id.0),
            stable_ms: 0,
            timeout_ms: 500,
        },
    );
    h.server.poll(&mut h.state);
    assert!(matches!(recv_event(&peer), LiveEvent::Settled { .. }));

    send_req(
        &peer,
        &LiveRequest::WaitSettled {
            version: LIVE_PROTOCOL_VERSION,
            grant: grant_id(30),
            window_id: Some(win.id.0),
            stable_ms: 5000,
            timeout_ms: 10000,
        },
    );
    h.server.poll(&mut h.state);
    assert!(h.server.broker_for_test().live.revoke("click"));
    h.server.poll(&mut h.state);
    assert!(matches!(recv_event(&peer), LiveEvent::Revoked { .. }));
    assert_badge_state(&mut h, false);
}

#[test]
fn ordinary_control_socket_rejects_live_broker_requests() {
    let mut h = LiveHarness::new("live-ordinary-control");
    let mut stream = UnixStream::connect(h.server.socket_path()).expect("connect control");
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("timeout");
    writeln!(
        stream,
        r#"{{"op":"activate_session","version":1,"session_id":"bad","grant":1,"capabilities":["inspect"],"duration_s":30}}"#
    )
    .expect("write");
    h.server.poll(&mut h.state);
    let mut line = String::new();
    BufReader::new(&stream).read_line(&mut line).expect("read");
    let resp: ControlResponse = serde_json::from_str(line.trim()).expect("parse");
    assert!(!resp.is_ok());
    assert_badge_state(&mut h, false);
}

fn recv_from(reader: &mut BufReader<&UnixStream>) -> LiveEvent {
    kylver_protocol::automation::read_frame::<LiveEvent>(reader, LIVE_FRAME_BYTES)
        .expect("read frame")
        .expect("event present")
}

#[test]
fn malformed_and_oversized_frames_drain_and_revoke_without_looping() {
    let mut h = LiveHarness::new("live-malformed-active");
    let (peer, _client) = h.activate(40, &["inspect"], 60);
    let mut writer = &peer;
    writer.write_all(b"{not-json}\n").expect("write malformed");
    h.server.poll(&mut h.state);
    let mut reader = BufReader::new(&peer);
    assert!(matches!(
        recv_from(&mut reader),
        LiveEvent::Error {
            code: ErrorCode::MalformedFrame,
            ..
        }
    ));
    assert!(matches!(recv_from(&mut reader), LiveEvent::Revoked { .. }));
    assert_badge_state(&mut h, false);

    let (peer2, _client2) = h.activate(41, &["inspect"], 60);
    let oversized = format!("{{\"op\":\"{}\"}}\n", "a".repeat(LIVE_FRAME_BYTES + 128));
    let mut writer2 = &peer2;
    let _ = writer2.write_all(oversized.as_bytes());
    h.server.poll(&mut h.state);
    assert!(matches!(recv_event(&peer2), LiveEvent::Revoked { .. }));
    assert_badge_state(&mut h, false);
}

#[test]
fn snapshot_and_wait_settled_require_inspect_capability() {
    let mut h = LiveHarness::new("live-inspect-cap");
    let win = h.map_window("org.kylver.caponly", 640, 480);
    let (peer, _client) = h.activate(42, &["capture"], 60);
    for req in [
        LiveRequest::DesktopSnapshot {
            version: LIVE_PROTOCOL_VERSION,
            grant: grant_id(42),
        },
        LiveRequest::WaitSettled {
            version: LIVE_PROTOCOL_VERSION,
            grant: grant_id(42),
            window_id: Some(win.id.0),
            stable_ms: 0,
            timeout_ms: 100,
        },
    ] {
        send_req(&peer, &req);
        h.server.poll(&mut h.state);
        assert_error_code(&peer, ErrorCode::Denied);
    }
}

#[test]
fn revoke_and_reactivate_in_same_poll_rejects_stale_badge_epoch() {
    let mut h = LiveHarness::new("live-same-poll-reactivate");
    let (peer_a, _client_a) = h.activate(43, &["inspect"], 60);
    let peer_b = h.connect_live();
    send_req(
        &peer_a,
        &LiveRequest::RevokeSession {
            version: LIVE_PROTOCOL_VERSION,
            grant: grant_id(43),
        },
    );
    let _client_b = send_activate(
        &peer_b,
        ActivateMsg {
            grant: 44,
            session_id: "sess-b",
            caps: &["inspect"],
            duration_s: 30,
        },
    );
    h.server.poll(&mut h.state);
    assert!(matches!(recv_event(&peer_a), LiveEvent::Revoked { .. }));
    assert_error_code(&peer_b, ErrorCode::Blocked);
}

#[test]
fn wait_settled_rejects_concurrent_wait_with_request_conflict() {
    let mut h = LiveHarness::new("live-wait-conflict");
    let win = h.map_window("org.kylver.wait2", 640, 480);
    let (peer, _client) = h.activate(45, &["inspect"], 60);
    let wait_req = LiveRequest::WaitSettled {
        version: LIVE_PROTOCOL_VERSION,
        grant: grant_id(45),
        window_id: Some(win.id.0),
        stable_ms: 5000,
        timeout_ms: 10000,
    };
    send_req(&peer, &wait_req);
    h.server.poll(&mut h.state);
    send_req(&peer, &wait_req);
    h.server.poll(&mut h.state);
    assert_error_code(&peer, ErrorCode::RequestConflict);
}

#[test]
fn queued_frame_executes_even_if_broker_closes_immediately() {
    let mut h = LiveHarness::new("live-queued-eof");
    let (peer, _client) = h.activate(46, &["inspect"], 60);
    send_req(
        &peer,
        &LiveRequest::DesktopSnapshot {
            version: LIVE_PROTOCOL_VERSION,
            grant: grant_id(46),
        },
    );
    peer.shutdown(std::net::Shutdown::Write).expect("shutdown");
    h.server.poll(&mut h.state);
    h.server.poll(&mut h.state);
    let mut reader = BufReader::new(&peer);
    assert!(matches!(recv_from(&mut reader), LiveEvent::Snapshot(_)));
    assert!(matches!(recv_from(&mut reader), LiveEvent::Revoked { .. }));
}

fn assert_badge_state(h: &mut LiveHarness, shown: bool) {
    assert_eq!(h.state.broker_activity, shown);
    assert_eq!(h.server.broker_for_test().shows_badge_for_test(), shown);
}

fn assert_error_code(peer: &UnixStream, expected: ErrorCode) {
    assert!(
        matches!(recv_event(peer), LiveEvent::Error { code, .. } if code == expected),
        "expected {expected:?}"
    );
}

#[test]
fn activation_waits_for_protected_modal_hide_before_showing_badge() {
    let mut h = LiveHarness::new("live-await-clear");
    let panel = h.mount_protected_panel();
    assert!(h.state.capture_blocked());

    let peer = h.connect_live();
    let _client = send_activate(
        &peer,
        ActivateMsg {
            grant: 50,
            session_id: "sess-clear",
            caps: &["inspect"],
            duration_s: 30,
        },
    );
    h.server.poll(&mut h.state);
    assert_badge_state(&mut h, false);
    assert!(h.server.needs_poll(&h.state));

    send_req(
        &peer,
        &LiveRequest::DesktopSnapshot {
            version: LIVE_PROTOCOL_VERSION,
            grant: grant_id(50),
        },
    );
    h.server.poll(&mut h.state);
    assert_error_code(&peer, ErrorCode::ProtectedSurface);
    assert_badge_state(&mut h, false);

    panel.set_visible(0);
    h.pump(4);
    assert!(!h.state.capture_blocked());
    h.server.poll(&mut h.state);
    assert_badge_state(&mut h, true);
    assert!(!h.state.broker_badge_presented());

    present_and_assert(&mut h, &peer, 50);
}

#[test]
fn activation_fails_closed_when_protected_modal_exceeds_handshake() {
    let mut h = LiveHarness::new("live-clear-timeout");
    let _panel = h.mount_protected_panel();
    assert!(h.state.capture_blocked());

    let peer = h.connect_live();
    let _client = send_activate(
        &peer,
        ActivateMsg {
            grant: 51,
            session_id: "sess-timeout",
            caps: &["inspect"],
            duration_s: 30,
        },
    );
    h.server.poll(&mut h.state);
    assert_badge_state(&mut h, false);

    std::thread::sleep(HANDSHAKE + Duration::from_millis(20));
    h.server.poll(&mut h.state);
    assert_error_code(&peer, ErrorCode::ProtectedSurface);
    assert_badge_state(&mut h, false);
    assert!(!h.server.has_active_io());
}

#[test]
fn activation_rejects_locked_session_immediately_even_with_protected_modal() {
    let mut h = LiveHarness::new("live-locked");
    let _panel = h.mount_protected_panel();
    h.state.dispatch(Action::LockSession);
    assert!(h.state.core.is_locked() && h.state.capture_blocked());

    let peer = h.connect_live();
    let _client = send_activate(
        &peer,
        ActivateMsg {
            grant: 52,
            session_id: "sess-locked",
            caps: &["inspect"],
            duration_s: 30,
        },
    );
    h.server.poll(&mut h.state);
    assert_error_code(&peer, ErrorCode::SessionLocked);
    assert_badge_state(&mut h, false);
    assert!(!h.server.has_active_io());
}

#[test]
fn active_session_revokes_and_clears_badge_on_new_protected_surface() {
    let mut h = LiveHarness::new("live-revoke-protected");
    let (peer, _client) = h.activate(53, &["inspect"], 60);
    assert_badge_state(&mut h, true);

    let _panel = h.mount_protected_panel();
    assert!(h.state.capture_blocked());
    h.server.poll(&mut h.state);
    assert_eq!(
        recv_event(&peer),
        LiveEvent::Revoked {
            reason: "protected_surface".to_owned(),
        }
    );
    assert_badge_state(&mut h, false);
}
