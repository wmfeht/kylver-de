// SPDX-License-Identifier: MIT

use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};

use rustix::io::{FdFlags, fcntl_getfd};

use super::*;
use crate::automation::read_frame;

fn named_client_pair() -> (UnixStream, UnixStream) {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("live-client");
    let listener = UnixListener::bind(&path).expect("bind");
    let client = UnixStream::connect(path).expect("connect");
    let (accepted, _) = listener.accept().expect("accept");
    (client, accepted)
}

fn sample_snapshot(window_count: usize) -> LiveDesktopSnapshot {
    let outputs = vec![LiveOutputInfo {
        id: 1,
        name: "DP-1".to_owned(),
        bounds_logical: [0, 0, 1920, 1080],
        usable_bounds_logical: [0, 32, 1920, 1048],
        scale_120: 120,
        transform: 0,
        active_workspace: 1,
        layout: "tile".to_owned(),
    }];
    let windows = (0..window_count)
        .map(|i| LiveWindowInfo {
            id: (i as u64) + 1,
            pid: 1000 + u32::try_from(i).expect("pid"),
            app_id: "org.example.app".to_owned(),
            title: format!("Window {i}"),
            workspace: 1,
            output_id: 1,
            bounds_logical: [0, 32, 960, 524],
            visual_bounds_logical: [0, 32, 960, 524],
            floating: false,
            stashed: false,
            focused: i == 0,
            modal_parent: None,
            xwayland: false,
        })
        .collect();
    LiveDesktopSnapshot {
        structural_revision: 42,
        output_epoch: 3,
        outputs,
        windows,
        focused_window: (window_count > 0).then_some(1),
        keyboard_owner: (window_count > 0).then_some(1),
        pointer_target: (window_count > 0).then_some(1),
        blocking_modal: None,
        overview_state: Some(LiveOverviewInfo {
            filter: String::new(),
            visible_windows: (0..window_count.min(4)).map(|i| (i as u64) + 1).collect(),
            selected_window: (window_count > 0).then_some(1),
        }),
    }
}

#[test]
fn live_paths_use_broker_live_suffix() {
    let control = Path::new("/run/user/1000/kylver-wayland-1.sock");
    let expected = PathBuf::from("/run/user/1000/kylver-wayland-1.sock.broker.live");
    assert_eq!(path(control), expected);
    assert_eq!(live_channel_socket_path(control), expected);
}

#[test]
fn validates_capabilities_duration_isolation_and_session_id() {
    let all: Vec<String> = LIVE_ALLOWED_CAPABILITIES
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    assert_eq!(validate_capabilities(&all), Ok(()));
    assert!(validate_capabilities(&[]).is_err());
    assert!(validate_capabilities(&["unknown".to_owned()]).is_err());
    assert!(validate_capabilities(&["inspect".to_owned(), "inspect".to_owned()]).is_err());
    let too_many: Vec<String> = (0..=LIVE_MAX_CAPABILITIES)
        .map(|i| format!("cap{i}"))
        .collect();
    assert!(validate_capabilities(&too_many).is_err());

    assert_eq!(validate_duration_s(1), Ok(1));
    assert_eq!(
        validate_duration_s(LIVE_DEFAULT_DURATION_S),
        Ok(LIVE_DEFAULT_DURATION_S)
    );
    assert_eq!(
        validate_duration_s(LIVE_MAX_DURATION_S),
        Ok(LIVE_MAX_DURATION_S)
    );
    assert!(validate_duration_s(0).is_err());
    assert!(validate_duration_s(LIVE_MAX_DURATION_S + 1).is_err());

    assert_eq!(normalize_isolation("sandboxed"), Ok("sandboxed"));
    assert_eq!(
        normalize_isolation("local-unconfined"),
        Ok("local-unconfined")
    );
    assert!(normalize_isolation("unconfined").is_err());
    assert!(normalize_isolation("").is_err());

    assert!(is_valid_session_id("live-session_01.ok"));
    assert!(!is_valid_session_id(""));
    assert!(!is_valid_session_id("."));
    assert!(!is_valid_session_id(".."));
    assert!(!is_valid_session_id(".hidden"));
    assert!(!is_valid_session_id("bad/id"));
    assert!(!is_valid_session_id(&"a".repeat(129)));
}

fn sample_input_events() -> Vec<LiveInputEvent> {
    vec![
        LiveInputEvent::Text {
            text: "hello".to_owned(),
        },
        LiveInputEvent::Key {
            key: "Return".to_owned(),
            mods: vec!["ctrl".to_owned()],
        },
        LiveInputEvent::PointerMove { x: 1.5, y: 2.5 },
        LiveInputEvent::PointerClick {
            x: 10.0,
            y: 20.0,
            button: LivePointerButton::Primary,
            count: 2,
        },
        LiveInputEvent::PointerScroll {
            x: 10.0,
            y: 20.0,
            dx: 0.0,
            dy: -1.0,
        },
        LiveInputEvent::PointerDrag {
            from: [1.0, 2.0],
            to: [5.0, 6.0],
            button: LivePointerButton::Secondary,
        },
        LiveInputEvent::KeyDown {
            key: "a".to_owned(),
            mods: vec![],
        },
        LiveInputEvent::KeyUp {
            key: "a".to_owned(),
            mods: vec![],
        },
        LiveInputEvent::PointerDown {
            x: 3.0,
            y: 4.0,
            button: LivePointerButton::Middle,
        },
        LiveInputEvent::PointerUp {
            x: 3.0,
            y: 4.0,
            button: LivePointerButton::Middle,
        },
        LiveInputEvent::ReleaseAll,
    ]
}

fn sample_requests(grant: NonZeroU64) -> Vec<LiveRequest> {
    vec![
        LiveRequest::ActivateSession {
            version: LIVE_PROTOCOL_VERSION,
            session_id: "sess-1".to_owned(),
            grant,
            capabilities: vec!["inspect".to_owned(), "audio.inspect".to_owned()],
            duration_s: LIVE_DEFAULT_DURATION_S,
        },
        LiveRequest::DesktopSnapshot {
            version: LIVE_PROTOCOL_VERSION,
            grant,
        },
        LiveRequest::WindowManage {
            version: LIVE_PROTOCOL_VERSION,
            grant,
            window_id: 7,
            action: LiveWindowAction::MoveWorkspace { workspace: 2 },
        },
        LiveRequest::WindowManage {
            version: LIVE_PROTOCOL_VERSION,
            grant,
            window_id: 7,
            action: LiveWindowAction::MoveOutput { output_id: 3 },
        },
        LiveRequest::DesktopManage {
            version: LIVE_PROTOCOL_VERSION,
            grant,
            action: LiveDesktopAction::SetLayout {
                output_id: 1,
                layout: "tile".to_owned(),
            },
        },
        LiveRequest::DesktopManage {
            version: LIVE_PROTOCOL_VERSION,
            grant,
            action: LiveDesktopAction::OverviewClose { confirm: true },
        },
        LiveRequest::DesktopManage {
            version: LIVE_PROTOCOL_VERSION,
            grant,
            action: LiveDesktopAction::LauncherToggle,
        },
        LiveRequest::InputPerform {
            version: LIVE_PROTOCOL_VERSION,
            grant,
            window_id: 7,
            expected_revision: Some(9),
            events: sample_input_events(),
        },
        LiveRequest::CaptureWindow {
            version: LIVE_PROTOCOL_VERSION,
            grant,
            window_id: 7,
            region_px: Some([0, 0, 100, 100]),
        },
        LiveRequest::WaitSettled {
            version: LIVE_PROTOCOL_VERSION,
            grant,
            window_id: Some(7),
            stable_ms: 150,
            timeout_ms: 2000,
        },
        LiveRequest::RevokeSession {
            version: LIVE_PROTOCOL_VERSION,
            grant,
        },
    ]
}

fn sample_events(grant: NonZeroU64) -> Vec<LiveEvent> {
    vec![
        LiveEvent::Presented {
            activity: grant,
            output_count: 2,
        },
        LiveEvent::Snapshot(sample_snapshot(2)),
        LiveEvent::ActionResult(LiveActionResult {
            ok: true,
            structural_revision: 43,
            window_id: Some(7),
            workspace: Some(2),
            output_id: Some(1),
            floating: Some(false),
            stashed: Some(false),
            close_requested: false,
            layout: Some("tile".to_owned()),
            overview_active: Some(false),
            overview_filter: None,
            overview_selected: None,
            delivered_events: 1,
        }),
        LiveEvent::CaptureReady {
            width: 800,
            height: 600,
            byte_len: 1024,
            frame_seq: 11,
            structural_revision: 43,
        },
        LiveEvent::Settled {
            structural_revision: 43,
            frame_seq: Some(11),
        },
        LiveEvent::Error {
            code: ErrorCode::Denied,
            message: "denied".to_owned(),
        },
        LiveEvent::Revoked {
            reason: "stop".to_owned(),
        },
    ]
}

#[test]
fn requests_round_trip_deny_unknown_fields_and_forbid_power_actions() {
    let grant = NonZeroU64::MIN;
    for req in sample_requests(grant) {
        let mut buf = Vec::new();
        write_frame(&mut buf, &req, LIVE_FRAME_BYTES).expect("encode request");
        assert_eq!(
            read_frame::<LiveRequest>(&mut buf.as_slice(), LIVE_FRAME_BYTES).expect("decode"),
            Some(req.clone())
        );
        assert_eq!(req.version(), LIVE_PROTOCOL_VERSION);
        assert_eq!(req.grant(), grant);
        let mut extra = serde_json::to_value(&req).expect("value");
        extra["unexpected"] = true.into();
        assert!(serde_json::from_value::<LiveRequest>(extra).is_err());
    }
    for forbidden in ["lock", "logout", "reboot", "shutdown", "suspend"] {
        let json = format!(
            r#"{{"op":"desktop_manage","version":1,"grant":1,"action":{{"kind":"{forbidden}"}}}}"#
        );
        assert!(serde_json::from_str::<LiveRequest>(&json).is_err());
    }
}

#[test]
fn events_round_trip_and_deny_unknown_fields() {
    for event in sample_events(NonZeroU64::MIN) {
        let mut buf = Vec::new();
        write_frame(&mut buf, &event, LIVE_FRAME_BYTES).expect("encode event");
        assert_eq!(
            read_frame::<LiveEvent>(&mut buf.as_slice(), LIVE_FRAME_BYTES).expect("decode"),
            Some(event.clone())
        );
        let mut extra = serde_json::to_value(&event).expect("value");
        extra["unexpected"] = true.into();
        assert!(serde_json::from_value::<LiveEvent>(extra).is_err());
    }
}

#[test]
fn snapshot_with_128_windows_fits_live_frame_bounds() {
    let event = LiveEvent::Snapshot(sample_snapshot(128));
    let mut buf = Vec::new();
    write_frame(&mut buf, &event, LIVE_FRAME_BYTES).expect("128 windows fit");
    assert!(buf.len() <= LIVE_FRAME_BYTES);
    assert_eq!(
        read_frame::<LiveEvent>(&mut buf.as_slice(), LIVE_FRAME_BYTES).expect("decode"),
        Some(event)
    );
    assert!(read_frame::<LiveEvent>(&mut buf.as_slice(), 512).is_err());
}

#[test]
fn scm_rights_transfers_client_socket_and_sealed_png_memfd() {
    let (tx, rx) = UnixStream::pair().expect("pair");
    let (mut caller, accepted) = named_client_pair();
    let creds = sockopt::socket_peercred(&accepted).expect("creds");
    let req = LiveRequest::ActivateSession {
        version: LIVE_PROTOCOL_VERSION,
        session_id: "live-1".to_owned(),
        grant: NonZeroU64::MIN,
        capabilities: vec!["inspect".to_owned(), "capture".to_owned()],
        duration_s: 60,
    };
    send_live_request_with_fd(&tx, &req, accepted.as_fd()).expect("send req");
    drop(accepted);

    let mut bytes = vec![0; LIVE_FRAME_BYTES];
    let (first, fd) = receive_live_frame(&rx, &mut bytes[..1]).expect("prefix");
    let (rest, extra) = receive_live_frame(&rx, &mut bytes[first..]).expect("body");
    assert!(extra.is_none());
    assert_eq!(
        read_frame::<LiveRequest>(&mut &bytes[..first + rest], LIVE_FRAME_BYTES).expect("decode"),
        Some(req)
    );
    let mut forwarded = UnixStream::from(fd.expect("client fd"));
    assert!(is_named_stream_socket(forwarded.as_fd()));
    assert_eq!(sockopt::socket_peercred(&forwarded), Ok(creds));
    assert!(
        fcntl_getfd(&forwarded)
            .expect("fd flags")
            .contains(FdFlags::CLOEXEC)
    );
    caller.write_all(b"ping").expect("write");
    let mut ping = [0; 4];
    forwarded.read_exact(&mut ping).expect("read");
    assert_eq!(&ping, b"ping");

    let png_bytes = b"\x89PNG\r\n\x1a\npayload";
    let memfd =
        create_sealed_memfd("kylver-live-capture", png_bytes, LIVE_MAX_CAPTURE_BYTES).expect("fd");
    let ready = LiveEvent::CaptureReady {
        width: 1,
        height: 1,
        byte_len: png_bytes.len() as u64,
        frame_seq: 5,
        structural_revision: 12,
    };
    send_live_event_with_fd(&tx, &ready, memfd.as_fd()).expect("send capture");
    drop(memfd);

    let (n, received_fd) = receive_live_frame(&rx, &mut bytes).expect("recv capture");
    assert_eq!(
        read_frame::<LiveEvent>(&mut &bytes[..n], LIVE_FRAME_BYTES).expect("decode"),
        Some(ready)
    );
    let cap_fd = received_fd.expect("memfd");
    assert_eq!(
        is_sealed_memfd_within(cap_fd.as_fd(), LIVE_MAX_CAPTURE_BYTES as u64).expect("sealed"),
        png_bytes.len() as u64
    );
    assert!(is_sealed_memfd_within(cap_fd.as_fd(), (png_bytes.len() - 1) as u64).is_err());
    let mut out = vec![0; png_bytes.len()];
    File::from(cap_fd).read_exact_at(&mut out, 0).expect("read");
    assert_eq!(out, png_bytes);
}

#[test]
fn memfd_checks_reject_oversized_and_unsealed_descriptors() {
    assert!(create_sealed_memfd("too-big", &[0; 16], 8).is_err());
    let unsealed =
        memfd_create(c"unsealed", MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING).expect("memfd");
    assert!(is_sealed_memfd_within(unsealed.as_fd(), 1024).is_err());
}

#[test]
fn receive_live_frame_rejects_duplicate_and_unexpected_ancillary_data() {
    for count in [2, 4] {
        let (tx, rx) = UnixStream::pair().expect("pair");
        let (mut caller, accepted) = named_client_pair();
        let fds = vec![accepted.as_fd(); count];
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(4))];
        let mut control = SendAncillaryBuffer::new(&mut space);
        assert!(control.push(SendAncillaryMessage::ScmRights(&fds)));
        sendmsg(
            &tx,
            &[IoSlice::new(b"x")],
            &mut control,
            SendFlags::DONTWAIT,
        )
        .expect("send");
        drop(accepted);
        let mut buf = [0; 64];
        assert_eq!(
            receive_live_frame(&rx, &mut buf)
                .expect_err("extra fds")
                .kind(),
            ErrorKind::InvalidData
        );
        caller.set_nonblocking(true).expect("nonblocking");
        assert_eq!(caller.read(&mut [0]).expect("all copies closed"), 0);
    }

    let (mut tx, rx) = UnixStream::pair().expect("pair");
    sockopt::set_socket_passcred(&rx, true).expect("passcred");
    tx.write_all(b"x").expect("write");
    let mut buf = [0; 64];
    assert_eq!(
        receive_live_frame(&rx, &mut buf).expect_err("creds").kind(),
        ErrorKind::InvalidData
    );
}
