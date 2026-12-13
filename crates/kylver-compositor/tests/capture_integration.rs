//! End-to-end integration tests for compositor screen/video capture IPC, `kylver_shell_v1`
//! `capture_event` delivery, and `zwlr_screencopy_manager_v1` global advertisement + `grim`
//! compatibility against a live headless `kylver` compositor.

use std::{
    process::Command,
    thread,
    time::{Duration, Instant},
};

use kylver_compositor::{BackendKind, CompositorConfig, spawn_headless};
use kylver_core::Size;
use kylver_protocol::{
    ipc::{
        CaptureAction, CaptureAudioMode, CaptureEventPayload, CaptureStatusSnapshot, CaptureTarget,
        ControlRequest, ControlResponse, send_request,
    },
    wayland::client::kylver_shell_manager_v1::{self, KylverShellManagerV1},
};
use wayland_client::{
    Connection, Dispatch, QueueHandle,
    protocol::wl_registry::{self, WlRegistry},
};

#[derive(Default)]
struct RegistryProbe {
    screencopy_version: Option<u32>,
    shell_manager: Option<KylverShellManagerV1>,
    capture_events: Vec<CaptureEventPayload>,
}

impl Dispatch<WlRegistry, ()> for RegistryProbe {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _data: &(),
        _conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            if interface == "zwlr_screencopy_manager_v1" {
                state.screencopy_version = Some(version);
            } else if interface == "kylver_shell_manager_v1" && state.shell_manager.is_none() {
                state.shell_manager =
                    Some(registry.bind::<KylverShellManagerV1, _, _>(name, version.min(1), qh, ()));
            }
        }
    }
}

impl Dispatch<KylverShellManagerV1, ()> for RegistryProbe {
    fn event(
        state: &mut Self,
        _proxy: &KylverShellManagerV1,
        event: kylver_shell_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let kylver_shell_manager_v1::Event::CaptureEvent { event_json } = event
            && let Ok(parsed) = serde_json::from_str::<CaptureEventPayload>(&event_json)
        {
            state.capture_events.push(parsed);
        }
    }
}

#[test]
fn headless_capture_ipc_screenshot_recording_and_screencopy_work() {
    let dir = tempfile::tempdir().expect("tempdir");
    let control_sock = dir.path().join("kylver-capture-test.sock");
    let shot_path = dir.path().join("region-shot.png");
    let rec_path = dir.path().join("screen-rec.mp4");

    let handle = spawn_headless(CompositorConfig {
        backend: BackendKind::Headless,
        initial_size: Size::new(1280, 720),
        control_socket: Some(control_sock.clone()),
        shell_ownership: kylver_compositor::ShellOwnershipMode::Disabled,
        ..CompositorConfig::default()
    })
    .expect("spawn headless compositor");

    // 1. Connect as a trusted shell client to verify both `zwlr_screencopy_manager_v1` global
    //    advertisement and `capture_event` delivery.
    let shell_stream = handle
        .connect_trusted_shell()
        .expect("connect trusted shell");
    let conn = Connection::from_socket(shell_stream).expect("Wayland connection");
    let mut queue = conn.new_event_queue::<RegistryProbe>();
    let qh = queue.handle();
    let _registry = conn.display().get_registry(&qh, ());
    let mut probe = RegistryProbe::default();
    queue.roundtrip(&mut probe).expect("initial roundtrip");

    assert_eq!(
        probe.screencopy_version,
        Some(3),
        "compositor must advertise zwlr_screencopy_manager_v1 v3"
    );
    assert!(
        probe.shell_manager.is_some(),
        "trusted shell client must bind kylver_shell_manager_v1"
    );

    // 2. Request a region screenshot via Control IPC and verify PNG output + ScreenshotSaved event.
    let shot_resp = send_request(
        &control_sock,
        &ControlRequest::Capture {
            action: CaptureAction::Screenshot {
                target: CaptureTarget::Region {
                    x: 16,
                    y: 24,
                    width: 120,
                    height: 80,
                },
                include_cursor: false,
                copy_to_clipboard: false,
                save_path: Some(shot_path.to_string_lossy().into_owned()),
            },
        },
    )
    .expect("send screenshot IPC");
    assert!(
        shot_resp.is_ok(),
        "unexpected screenshot error: {shot_resp:?}"
    );

    let deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < deadline {
        let _ = queue.roundtrip(&mut probe);
        if probe
            .capture_events
            .iter()
            .any(|ev| matches!(ev, CaptureEventPayload::ScreenshotSaved { .. }))
        {
            break;
        }
        thread::sleep(Duration::from_millis(15));
    }

    assert!(
        probe.capture_events.iter().any(|ev| matches!(
            ev,
            CaptureEventPayload::ScreenshotSaved {
                width: 120,
                height: 80,
                ..
            }
        )),
        "expected ScreenshotSaved event over kylver_shell_v1, got {:?}",
        probe.capture_events
    );
    let img = image::open(&shot_path).expect("saved screenshot PNG must decode cleanly");
    assert_eq!((img.width(), img.height()), (120, 80));

    // 3. Start recording -> query status -> stop recording.
    let start_resp = send_request(
        &control_sock,
        &ControlRequest::Capture {
            action: CaptureAction::RecordStart {
                target: CaptureTarget::Region {
                    x: 0,
                    y: 0,
                    width: 320,
                    height: 180,
                },
                include_cursor: true,
                audio: CaptureAudioMode::None,
                fps: 30,
                save_path: Some(rec_path.to_string_lossy().into_owned()),
            },
        },
    )
    .expect("send record-start IPC");
    assert!(start_resp.is_ok(), "record-start failed: {start_resp:?}");

    let status_resp = send_request(
        &control_sock,
        &ControlRequest::Capture {
            action: CaptureAction::Status,
        },
    )
    .expect("send capture status IPC");
    let ControlResponse::Ok {
        data: Some(status_data),
        ..
    } = status_resp
    else {
        panic!("expected Ok capture status with data, got {status_resp:?}");
    };
    let status: CaptureStatusSnapshot =
        serde_json::from_value(status_data).expect("decode CaptureStatusSnapshot");
    assert!(status.recording);
    assert_eq!(status.region, Some([0, 0, 320, 180]));
    assert_eq!(status.fps, 30);

    thread::sleep(Duration::from_millis(60));
    let stop_resp = send_request(
        &control_sock,
        &ControlRequest::Capture {
            action: CaptureAction::RecordStop,
        },
    )
    .expect("send record-stop IPC");
    assert!(stop_resp.is_ok(), "record-stop failed: {stop_resp:?}");

    let _ = queue.roundtrip(&mut probe);
    assert!(
        probe
            .capture_events
            .iter()
            .any(|ev| matches!(ev, CaptureEventPayload::RecordingStarted { .. })),
        "expected RecordingStarted event"
    );
    assert!(
        probe
            .capture_events
            .iter()
            .any(|ev| matches!(ev, CaptureEventPayload::RecordingStopped { .. })),
        "expected RecordingStopped event"
    );

    // 4. If `grim` is installed on the host, test real external `zwlr_screencopy_manager_v1`
    //    capture end-to-end against this live headless compositor!
    if Command::new("grim").arg("-h").output().is_ok() {
        let grim_out = dir.path().join("grim-screencopy.png");
        let runtime_dir = handle
            .socket_path()
            .parent()
            .expect("socket parent dir")
            .to_path_buf();
        let grim_status = Command::new("grim")
            .args(["-g", "10,12 96x64"])
            .arg(&grim_out)
            .env("XDG_RUNTIME_DIR", &runtime_dir)
            .env("WAYLAND_DISPLAY", handle.socket_name())
            .env_remove("WAYLAND_SOCKET")
            .output()
            .expect("invoke grim");
        assert!(
            grim_status.status.success(),
            "grim failed against kylver zwlr_screencopy_manager_v1: stderr={}",
            String::from_utf8_lossy(&grim_status.stderr)
        );
        let grim_img = image::open(&grim_out).expect("grim PNG must decode cleanly");
        assert_eq!((grim_img.width(), grim_img.height()), (96, 64));
    }

    handle.stop().expect("stop headless compositor");
}

#[test]
fn headless_screenshot_to_clipboard_serves_exact_png_over_ext_data_control() {
    use std::{collections::HashMap, io::Read, os::fd::AsFd};

    use smithay::reexports::rustix::pipe::{PipeFlags, pipe_with};
    use wayland_client::protocol::wl_seat;
    use wayland_protocols::ext::data_control::v1::client::{
        ext_data_control_device_v1, ext_data_control_manager_v1, ext_data_control_offer_v1,
    };

    #[derive(Default)]
    struct ClipWatcher {
        seat: Option<wl_seat::WlSeat>,
        dc_mgr: Option<ext_data_control_manager_v1::ExtDataControlManagerV1>,
        dc_dev: Option<ext_data_control_device_v1::ExtDataControlDeviceV1>,
        offer_mimes: HashMap<wayland_client::backend::ObjectId, Vec<String>>,
        current_offer: Option<ext_data_control_offer_v1::ExtDataControlOfferV1>,
        shell_manager: Option<KylverShellManagerV1>,
        capture_events: Vec<CaptureEventPayload>,
    }

    impl Dispatch<WlRegistry, ()> for ClipWatcher {
        fn event(
            s: &mut Self,
            reg: &WlRegistry,
            ev: wl_registry::Event,
            _: &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = ev
            {
                match interface.as_str() {
                    "wl_seat" => s.seat = Some(reg.bind(name, version.min(5), qh, ())),
                    "ext_data_control_manager_v1" => {
                        s.dc_mgr = Some(reg.bind(name, version.min(1), qh, ()));
                    }
                    "kylver_shell_manager_v1" if s.shell_manager.is_none() => {
                        s.shell_manager = Some(reg.bind(name, version.min(1), qh, ()));
                    }
                    _ => {}
                }
            }
        }
    }
    impl Dispatch<wl_seat::WlSeat, ()> for ClipWatcher {
        fn event(
            _: &mut Self,
            _: &wl_seat::WlSeat,
            _: wl_seat::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<ext_data_control_manager_v1::ExtDataControlManagerV1, ()> for ClipWatcher {
        fn event(
            _: &mut Self,
            _: &ext_data_control_manager_v1::ExtDataControlManagerV1,
            _: ext_data_control_manager_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<ext_data_control_device_v1::ExtDataControlDeviceV1, ()> for ClipWatcher {
        fn event(
            s: &mut Self,
            _: &ext_data_control_device_v1::ExtDataControlDeviceV1,
            ev: ext_data_control_device_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match ev {
                ext_data_control_device_v1::Event::DataOffer { id } => {
                    s.offer_mimes
                        .insert(wayland_client::Proxy::id(&id), Vec::new());
                }
                ext_data_control_device_v1::Event::Selection { id } => {
                    s.current_offer = id;
                }
                _ => {}
            }
        }
        wayland_client::event_created_child!(ClipWatcher, ext_data_control_device_v1::ExtDataControlDeviceV1, [
            ext_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ext_data_control_offer_v1::ExtDataControlOfferV1, ()),
        ]);
    }
    impl Dispatch<ext_data_control_offer_v1::ExtDataControlOfferV1, ()> for ClipWatcher {
        fn event(
            s: &mut Self,
            proxy: &ext_data_control_offer_v1::ExtDataControlOfferV1,
            ev: ext_data_control_offer_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let ext_data_control_offer_v1::Event::Offer { mime_type } = ev {
                s.offer_mimes
                    .entry(wayland_client::Proxy::id(proxy))
                    .or_default()
                    .push(mime_type);
            }
        }
    }
    impl Dispatch<KylverShellManagerV1, ()> for ClipWatcher {
        fn event(
            s: &mut Self,
            _: &KylverShellManagerV1,
            ev: kylver_shell_manager_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let kylver_shell_manager_v1::Event::CaptureEvent { event_json } = ev
                && let Ok(parsed) = serde_json::from_str::<CaptureEventPayload>(&event_json)
            {
                s.capture_events.push(parsed);
            }
        }
    }

    let dir = tempfile::tempdir().expect("tempdir");
    let control_sock = dir.path().join("kylver-clip-shot.sock");
    let shot_path = dir.path().join("clipboard-shot.png");

    let handle = spawn_headless(CompositorConfig {
        backend: BackendKind::Headless,
        initial_size: Size::new(1280, 720),
        control_socket: Some(control_sock.clone()),
        shell_ownership: kylver_compositor::ShellOwnershipMode::Disabled,
        ..CompositorConfig::default()
    })
    .expect("spawn headless compositor");

    let stream = handle
        .connect_trusted_shell()
        .expect("connect trusted shell");
    let conn = Connection::from_socket(stream).expect("Wayland connection");
    let mut queue = conn.new_event_queue::<ClipWatcher>();
    let qh = queue.handle();
    let _registry = conn.display().get_registry(&qh, ());
    let mut watcher = ClipWatcher::default();
    queue.roundtrip(&mut watcher).expect("initial roundtrip");

    let seat = watcher.seat.as_ref().expect("wl_seat").clone();
    let dc_mgr = watcher
        .dc_mgr
        .as_ref()
        .expect("ext_data_control_manager_v1")
        .clone();
    watcher.dc_dev = Some(dc_mgr.get_data_device(&seat, &qh, ()));
    queue
        .roundtrip(&mut watcher)
        .expect("data device roundtrip");

    let resp = send_request(
        &control_sock,
        &ControlRequest::Capture {
            action: CaptureAction::Screenshot {
                target: CaptureTarget::Region {
                    x: 4,
                    y: 4,
                    width: 64,
                    height: 48,
                },
                include_cursor: false,
                copy_to_clipboard: true,
                save_path: Some(shot_path.to_string_lossy().into_owned()),
            },
        },
    )
    .expect("send screenshot IPC");
    assert!(resp.is_ok(), "unexpected error: {resp:?}");

    let deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < deadline {
        let _ = queue.roundtrip(&mut watcher);
        if watcher.current_offer.is_some()
            && watcher
                .capture_events
                .iter()
                .any(|ev| matches!(ev, CaptureEventPayload::ScreenshotSaved { .. }))
        {
            break;
        }
        thread::sleep(Duration::from_millis(15));
    }

    assert!(
        watcher.capture_events.iter().any(|ev| matches!(
            ev,
            CaptureEventPayload::ScreenshotSaved {
                width: 64,
                height: 48,
                copied_to_clipboard: true,
                ..
            }
        )),
        "expected ScreenshotSaved {{ copied_to_clipboard: true }}, got {:?}",
        watcher.capture_events
    );

    let offer = watcher
        .current_offer
        .clone()
        .expect("ext-data-control-v1 selection offer must be published");
    let mimes = watcher
        .offer_mimes
        .get(&wayland_client::Proxy::id(&offer))
        .cloned()
        .unwrap_or_default();
    assert_eq!(mimes, vec!["image/png".to_owned()]);

    let (read_fd, write_fd) = pipe_with(PipeFlags::CLOEXEC).expect("pipe");
    offer.receive("image/png".to_owned(), write_fd.as_fd());
    drop(write_fd);
    queue.roundtrip(&mut watcher).expect("receive roundtrip");

    let mut clip_png = Vec::new();
    std::fs::File::from(read_fd)
        .read_to_end(&mut clip_png)
        .expect("read clipboard PNG");
    let disk_png = std::fs::read(&shot_path).expect("read disk PNG");
    assert_eq!(
        clip_png, disk_png,
        "clipboard image/png bytes must match saved PNG file byte-for-byte"
    );

    handle.stop().expect("stop headless compositor");
}
