// SPDX-License-Identifier: MIT

use std::io::{Read, Write};
use std::num::NonZeroU64;
use std::os::fd::AsFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use kylver_broker::capture::RgbaFrame;
use kylver_protocol::ipc::broker::live::{
    LIVE_FRAME_BYTES, LIVE_MAX_CAPTURE_BYTES, LiveActionResult, LiveDesktopSnapshot, LiveEvent,
    LiveInputEvent, LiveOutputInfo, LiveRequest, LiveWindowInfo, create_sealed_memfd,
    receive_live_frame, send_live_event_with_fd,
};

pub struct CompositorHandle {
    pub last_events: Arc<Mutex<Vec<LiveInputEvent>>>,
    thread: thread::JoinHandle<()>,
}

impl CompositorHandle {
    pub fn join(self) {
        let _ = self.thread.join();
    }
}

pub fn spawn_compositor_for_app(path: PathBuf, pid: u32, app_id: &'static str) -> CompositorHandle {
    let listener = UnixListener::bind(&path).expect("bind compositor");
    let last_events = Arc::new(Mutex::new(Vec::new()));
    let recorded = last_events.clone();
    let thread = thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let Some(LiveRequest::ActivateSession { .. }) = read_live_request(&stream) else {
            return;
        };
        write_event(
            &mut stream,
            &LiveEvent::Presented {
                activity: NonZeroU64::MIN,
                output_count: 1,
            },
        );
        serve_requests(&mut stream, pid, app_id, &recorded);
    });
    CompositorHandle {
        last_events,
        thread,
    }
}

fn serve_requests(
    stream: &mut UnixStream,
    pid: u32,
    app_id: &str,
    recorded: &Mutex<Vec<LiveInputEvent>>,
) {
    while let Some(req) = read_live_request(stream) {
        match req {
            LiveRequest::DesktopSnapshot { .. } => {
                write_event(stream, &LiveEvent::Snapshot(matching_snapshot(pid, app_id)));
            }
            LiveRequest::CaptureWindow { region_px, .. } => send_png_capture(stream, region_px),
            LiveRequest::InputPerform {
                window_id, events, ..
            } => {
                let count = events.len();
                *recorded.lock().expect("events") = events;
                write_event(
                    stream,
                    &LiveEvent::ActionResult(sample_input_result(window_id, count)),
                );
            }
            LiveRequest::RevokeSession { .. } | LiveRequest::ActivateSession { .. } => return,
            _ => {}
        }
    }
}

fn sample_input_result(window_id: u64, delivered_events: usize) -> LiveActionResult {
    LiveActionResult {
        ok: true,
        structural_revision: 5,
        window_id: Some(window_id),
        workspace: Some(1),
        output_id: Some(1),
        floating: Some(false),
        stashed: Some(false),
        close_requested: false,
        layout: Some("dwindle".into()),
        overview_active: None,
        overview_filter: None,
        overview_selected: None,
        delivered_events,
    }
}

fn send_png_capture(stream: &mut UnixStream, region_px: Option<[u32; 4]>) {
    let (width, height) = region_px.map_or((400, 300), |[_, _, w, h]| (w, h));
    let png = RgbaFrame::from_pixel(width, height, [40, 80, 120, 255])
        .expect("frame")
        .encode_png()
        .expect("png");
    let fd = create_sealed_memfd("kylver-atspi-cap", &png, LIVE_MAX_CAPTURE_BYTES).expect("memfd");
    let event = LiveEvent::CaptureReady {
        width,
        height,
        byte_len: png.len() as u64,
        frame_seq: 11,
        structural_revision: 5,
    };
    let _ = stream.set_nonblocking(true);
    send_live_event_with_fd(&*stream, &event, fd.as_fd()).expect("send capture");
    let _ = stream.set_nonblocking(false);
}

fn matching_snapshot(pid: u32, app_id: &str) -> LiveDesktopSnapshot {
    LiveDesktopSnapshot {
        structural_revision: 5,
        output_epoch: 1,
        outputs: vec![LiveOutputInfo {
            id: 1,
            name: "DP-1".into(),
            bounds_logical: [0, 0, 1920, 1080],
            usable_bounds_logical: [0, 0, 1920, 1080],
            scale_120: 120,
            transform: 0,
            active_workspace: 1,
            layout: "dwindle".into(),
        }],
        windows: vec![LiveWindowInfo {
            id: 77,
            pid,
            app_id: app_id.into(),
            title: "Demo Window".into(),
            workspace: 1,
            output_id: 1,
            bounds_logical: [100, 100, 400, 300],
            visual_bounds_logical: [100, 100, 400, 300],
            floating: false,
            stashed: false,
            focused: true,
            modal_parent: None,
            xwayland: false,
        }],
        focused_window: Some(77),
        keyboard_owner: Some(77),
        pointer_target: Some(77),
        blocking_modal: None,
        overview_state: None,
    }
}

fn try_read_initial_fd(stream: &UnixStream, line: &mut Vec<u8>) -> bool {
    let _ = stream.set_nonblocking(true);
    let mut buf = [0u8; 4096];
    let res = receive_live_frame(stream, &mut buf);
    let _ = stream.set_nonblocking(false);
    let Ok((n, fd)) = res else {
        return true;
    };
    drop(fd);
    if n == 0 {
        return false;
    }
    line.extend_from_slice(&buf[..n]);
    true
}

fn read_line_bytes(stream: &UnixStream, line: &mut Vec<u8>) -> Option<()> {
    let mut reader = stream.try_clone().ok()?;
    let mut byte = [0u8; 1];
    while !line.contains(&b'\n') {
        if matches!(reader.read(&mut byte), Ok(1)) {
            line.push(byte[0]);
        } else {
            return None;
        }
    }
    Some(())
}

fn read_live_request(stream: &UnixStream) -> Option<LiveRequest> {
    let mut line = Vec::new();
    if !try_read_initial_fd(stream, &mut line) {
        return None;
    }
    read_line_bytes(stream, &mut line)?;
    let end = line.iter().position(|&b| b == b'\n')?;
    serde_json::from_slice(&line[..end]).ok()
}

fn write_event(stream: &mut UnixStream, event: &LiveEvent) {
    let mut frame = Vec::new();
    kylver_protocol::automation::write_frame(&mut frame, event, LIVE_FRAME_BYTES).expect("frame");
    let _ = stream.write_all(&frame);
    let _ = stream.flush();
}
