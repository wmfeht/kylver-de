// SPDX-License-Identifier: MIT

//! Locked-session input, control socket and wire-level screencopy checks.

use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use kylver_compositor::{HeadlessHandle, ipc::IpcServer, state::KylverState};
use kylver_core::{KeyChord, KeyModifiers};
use kylver_protocol::ipc::{
    CaptureAction, CaptureTarget, ControlRequest, ControlResponse, DpmsAction, LauncherAction,
    LockAction, send_request,
};
use smithay::{
    backend::input::{ButtonState, KeyState, Keycode},
    reexports::{
        wayland_protocols_wlr::screencopy::v1::server::{
            zwlr_screencopy_frame_v1::ZwlrScreencopyFrameV1,
            zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
        },
        wayland_server::Resource,
    },
    utils::{Logical, Point},
};
use tempfile::TempDir;
use wayland_client::{
    Proxy,
    backend::{
        Backend, ObjectData, ObjectId,
        protocol::{Argument, Message},
    },
};

use super::wayland::Client;

pub(super) fn inject_input(state: &mut KylverState) {
    state.handle_key_event(Keycode::new(38), KeyState::Pressed, 100);
    state.handle_key_event(Keycode::new(38), KeyState::Released, 110);
    // Click over both the bar (y=10) and the window (y=300).
    state.apply_pointer_motion(Point::<f64, Logical>::from((640.0, 10.0)), 120);
    state.apply_pointer_button(0x110, ButtonState::Pressed, 125);
    state.apply_pointer_button(0x110, ButtonState::Released, 130);
    state.apply_pointer_motion(Point::<f64, Logical>::from((640.0, 300.0)), 140);
    state.apply_pointer_button(0x110, ButtonState::Pressed, 145);
    state.apply_pointer_button(0x110, ButtonState::Released, 150);
}

pub(super) fn check_keybinds(handle: &HeadlessHandle) {
    for (key, context) in [("space", "send Mod+Space"), ("w", "send Mod+W")] {
        handle
            .send_key_chord(KeyChord::new(
                KeyModifiers {
                    mod_key: true,
                    shift: false,
                    ctrl: false,
                },
                key,
            ))
            .expect(context);
    }
    thread::sleep(Duration::from_millis(40));
    let locked_snap = handle.compositor_snapshot().expect("snapshot while locked");
    assert!(locked_snap.locked, "compositor must remain locked");
    assert_eq!(
        locked_snap.windows.len(),
        1,
        "Mod+W must NOT close window while locked"
    );
}

pub(super) fn check_blocked_requests(control_sock: &Path) {
    let blocked_requests = [
        ControlRequest::WindowList,
        ControlRequest::Launcher {
            action: LauncherAction::Toggle,
            route: None,
            item_id: None,
        },
        ControlRequest::Capture {
            action: CaptureAction::Screenshot {
                target: CaptureTarget::FullScreen,
                include_cursor: false,
                copy_to_clipboard: false,
                save_path: None,
                annotate: false,
            },
        },
    ];
    for req in &blocked_requests {
        let resp = send_request(control_sock, req).expect("send blocked IPC request");
        let ControlResponse::Err { message } = resp else {
            panic!("expected Err(session is locked) for {req:?}, got {resp:?}");
        };
        assert!(
            message.contains("session is locked"),
            "expected `session is locked` for {req:?}, got `{message}`"
        );
    }
}

pub(super) fn check_status_requests(control_sock: &Path) {
    let lock_status = send_request(
        control_sock,
        &ControlRequest::Lock {
            action: LockAction::Status,
        },
    )
    .expect("Lock::Status IPC");
    assert!(
        lock_status.is_ok(),
        "Lock::Status must succeed while locked"
    );
    let dpms_status = send_request(
        control_sock,
        &ControlRequest::Dpms {
            action: DpmsAction::Status,
            output: None,
        },
    )
    .expect("Dpms::Status IPC");
    assert!(
        dpms_status.is_ok(),
        "Dpms::Status must succeed while locked"
    );
}

pub(super) fn check_crashed_ipc(state: &mut KylverState) -> (TempDir, IpcServer) {
    let ipc_tmp = TempDir::new().expect("ipc tempdir");
    let ctl_path = ipc_tmp.path().join("kylver-ctl.sock");
    let mut ipc_server = IpcServer::bind(ctl_path.clone()).expect("bind IpcServer");
    let client_handle = thread::spawn(move || send_request(&ctl_path, &ControlRequest::WindowList));
    let ipc_deadline = Instant::now() + Duration::from_secs(3);
    while !client_handle.is_finished() && Instant::now() < ipc_deadline {
        let _ = ipc_server.poll(state);
        thread::sleep(Duration::from_millis(5));
    }
    let ipc_resp = client_handle
        .join()
        .expect("ipc client thread")
        .expect("send WindowList over IPC");
    let ControlResponse::Err { message } = ipc_resp else {
        panic!("expected Err(session is locked) during LockedCrashed, got {ipc_resp:?}");
    };
    assert!(
        message.contains("session is locked"),
        "expected session is locked error during LockedCrashed, got `{message}`"
    );
    (ipc_tmp, ipc_server)
}

#[derive(Default)]
struct ScreencopyFrame {
    failed: AtomicBool,
    non_failed_events: AtomicUsize,
}

impl ObjectData for ScreencopyFrame {
    fn event(
        self: Arc<Self>,
        _backend: &Backend,
        msg: Message<ObjectId, std::os::fd::OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        let iface = ZwlrScreencopyFrameV1::interface();
        let event_name = iface
            .events
            .get(usize::from(msg.opcode))
            .map(|desc| desc.name);
        if event_name == Some("failed") {
            self.failed.store(true, Ordering::Release);
        } else {
            self.non_failed_events.fetch_add(1, Ordering::AcqRel);
        }
        None
    }

    fn destroyed(&self, _object_id: ObjectId) {}
}

struct ScreencopyManager;

impl ObjectData for ScreencopyManager {
    fn event(
        self: Arc<Self>,
        _backend: &Backend,
        _msg: Message<ObjectId, std::os::fd::OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        None
    }

    fn destroyed(&self, _object_id: ObjectId) {}
}

fn capture_output(client: &Client) -> Arc<ScreencopyFrame> {
    let (mgr_name, mgr_ver) = client
        .events
        .screencopy_global
        .expect("zwlr_screencopy_manager_v1 global must be advertised");
    let wl_output = client.events.output.clone().expect("wl_output bound");
    let backend = client.conn.backend();
    let mgr_iface = ZwlrScreencopyManagerV1::interface();
    let frame_iface = ZwlrScreencopyFrameV1::interface();
    let mgr_id = backend
        .send_request(
            Message {
                sender_id: client.registry.id(),
                opcode: 0, // wl_registry::bind
                args: [
                    Argument::Uint(mgr_name),
                    Argument::Str(Some(Box::new(
                        std::ffi::CString::new("zwlr_screencopy_manager_v1").expect("cstr"),
                    ))),
                    Argument::Uint(mgr_ver.min(3)),
                    Argument::NewId(ObjectId::null()),
                ]
                .into_iter()
                .collect(),
            },
            Some(Arc::new(ScreencopyManager)),
            Some((mgr_iface, mgr_ver.min(3))),
        )
        .expect("bind zwlr_screencopy_manager_v1");

    let frame = Arc::new(ScreencopyFrame::default());
    let _frame_id = backend
        .send_request(
            Message {
                sender_id: mgr_id,
                opcode: 0, // zwlr_screencopy_manager_v1::capture_output
                args: [
                    Argument::NewId(ObjectId::null()),
                    Argument::Int(0), // overlay_cursor = 0
                    Argument::Object(wl_output.id()),
                ]
                .into_iter()
                .collect(),
            },
            Some(frame.clone()),
            Some((frame_iface, mgr_ver.min(3))),
        )
        .expect("send zwlr_screencopy_manager_v1::capture_output");
    frame
}

pub(super) fn check_screencopy(client: &mut Client) {
    let frame = capture_output(client);
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && !frame.failed.load(Ordering::Acquire) {
        let _ = client.queue.roundtrip(&mut client.events);
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        frame.failed.load(Ordering::Acquire),
        "zwlr_screencopy_manager_v1::capture_output MUST receive `failed` while session is locked"
    );
    assert_eq!(
        frame.non_failed_events.load(Ordering::Acquire),
        0,
        "locked screencopy frame must emit zero buffer/ready events"
    );
}
