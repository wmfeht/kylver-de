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
use kylver_broker::live_session::{
    LiveAudioBackend, LiveAudioError, LiveAudioInfo, LiveMuteOutcome,
};
use kylver_protocol::ipc::broker::live::{
    LIVE_FRAME_BYTES, LIVE_MAX_CAPTURE_BYTES, LiveActionResult, LiveDesktopSnapshot, LiveEvent,
    LiveOutputInfo, LiveOverviewInfo, LiveRequest, LiveWindowInfo, create_sealed_memfd,
    receive_live_frame, send_live_event_with_fd,
};
use zbus::Address;

#[derive(Default)]
pub struct AudioState {
    pub muted: bool,
    pub volume_pct: u32,
    pub device_id: String,
    pub revoked: bool,
}

pub struct MockAudio(pub Arc<Mutex<AudioState>>);

impl LiveAudioBackend for MockAudio {
    fn is_current(&self) -> bool {
        !self.0.lock().expect("state").revoked
    }

    fn inspect_default_audio(&mut self) -> Result<LiveAudioInfo, LiveAudioError> {
        let state = self.0.lock().expect("state");
        Ok(LiveAudioInfo {
            muted: state.muted,
            volume_pct: state.volume_pct,
            device_id: state.device_id.clone(),
        })
    }

    fn set_default_audio_muted(
        &mut self,
        device_id: &str,
        muted: bool,
        still_default: bool,
    ) -> Result<LiveMuteOutcome, LiveAudioError> {
        let mut state = self.0.lock().expect("state");
        if !still_default || state.device_id != device_id {
            return Err(LiveAudioError::StaleTarget);
        }
        let changed = state.muted != muted;
        state.muted = muted;
        Ok(LiveMuteOutcome {
            changed,
            volume_pct: state.volume_pct,
        })
    }

    fn revoke(&mut self) {
        self.0.lock().expect("state").revoked = true;
    }
}

pub struct PrivateDir {
    pub address: Address,
    pub dir: tempfile::TempDir,
}

impl PrivateDir {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().expect("dir");
        let address: Address = format!("unix:path={}/nonexistent-bus", dir.path().display())
            .parse()
            .expect("parse");
        Self { address, dir }
    }

    pub fn client_socket(&self, name: &str) -> (UnixStream, UnixStream) {
        let path = self.dir.path().join(name);
        let listener = UnixListener::bind(&path).expect("bind");
        let peer = UnixStream::connect(&path).expect("connect");
        let (server, _) = listener.accept().expect("accept");
        (server, peer)
    }
}

#[derive(Clone, Copy)]
pub enum CompositorMode {
    Normal,
    FailPresent,
    RevokeAfterCapture,
    RevokeAfterInput,
    IgnoreWaitSettled,
    UnsealedCapture,
    OversizedCapture,
    EmptySecondSnapshot,
}

pub fn spawn_mock_compositor(path: PathBuf, mode: CompositorMode) -> thread::JoinHandle<()> {
    let listener = UnixListener::bind(&path).expect("bind compositor");
    thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let Some(first) = read_live_request(&stream) else {
            return;
        };
        if !matches!(first, LiveRequest::ActivateSession { .. }) {
            return;
        }
        if matches!(mode, CompositorMode::FailPresent) {
            write_event(
                &mut stream,
                &LiveEvent::Revoked {
                    reason: "present_failed".into(),
                },
            );
            return;
        }
        write_event(
            &mut stream,
            &LiveEvent::Presented {
                activity: NonZeroU64::MIN,
                output_count: 1,
            },
        );
        serve_compositor_requests(&mut stream, mode);
    })
}

fn try_read_initial_fd(stream: &UnixStream, line: &mut Vec<u8>) -> Option<bool> {
    let _ = stream.set_nonblocking(true);
    let mut buf = [0u8; 4096];
    let res = receive_live_frame(stream, &mut buf);
    let _ = stream.set_nonblocking(false);
    let (n, fd) = res.ok()?;
    drop(fd);
    if n == 0 {
        return Some(false);
    }
    line.extend_from_slice(&buf[..n]);
    Some(true)
}

fn read_live_request(stream: &UnixStream) -> Option<LiveRequest> {
    let _ = stream.set_nonblocking(false);
    let mut line = Vec::new();
    if let Some(false) = try_read_initial_fd(stream, &mut line) {
        return None;
    }
    let mut reader = stream.try_clone().ok()?;
    let mut byte = [0u8; 1];
    while !line.contains(&b'\n') {
        if matches!(reader.read(&mut byte), Ok(1)) {
            line.push(byte[0]);
        } else {
            return None;
        }
    }
    let end = line.iter().position(|&b| b == b'\n')?;
    serde_json::from_slice(&line[..end]).ok()
}

fn write_event(stream: &mut UnixStream, event: &LiveEvent) {
    let mut frame = Vec::new();
    kylver_protocol::automation::write_frame(&mut frame, event, LIVE_FRAME_BYTES).expect("frame");
    let _ = stream.write_all(&frame);
    let _ = stream.flush();
}

fn sample_snapshot() -> LiveDesktopSnapshot {
    LiveDesktopSnapshot {
        structural_revision: 7,
        output_epoch: 2,
        outputs: vec![LiveOutputInfo {
            id: 101,
            name: "DP-1".into(),
            bounds_logical: [0, 0, 1920, 1080],
            usable_bounds_logical: [0, 32, 1920, 1048],
            scale_120: 120,
            transform: 0,
            active_workspace: 1,
            layout: "dwindle".into(),
        }],
        windows: vec![LiveWindowInfo {
            id: 501,
            pid: 4242,
            app_id: "org.example.Demo".into(),
            title: "Demo Window".into(),
            workspace: 1,
            output_id: 101,
            bounds_logical: [100, 100, 800, 600],
            visual_bounds_logical: [100, 100, 800, 600],
            floating: false,
            stashed: false,
            focused: true,
            modal_parent: None,
            xwayland: false,
        }],
        focused_window: Some(501),
        keyboard_owner: Some(501),
        pointer_target: Some(501),
        blocking_modal: None,
        overview_state: Some(LiveOverviewInfo {
            filter: String::new(),
            visible_windows: vec![501],
            selected_window: Some(501),
        }),
    }
}

fn sample_action_result(window_id: Option<u64>, delivered_events: usize) -> LiveActionResult {
    LiveActionResult {
        ok: true,
        structural_revision: 8,
        window_id,
        workspace: Some(1),
        output_id: Some(101),
        floating: Some(false),
        stashed: Some(false),
        close_requested: false,
        layout: Some("dwindle".into()),
        overview_active: Some(true),
        overview_filter: Some(String::new()),
        overview_selected: window_id,
        delivered_events,
    }
}

fn send_capture(stream: &mut UnixStream, png: &[u8], mode: CompositorMode) {
    let (fd, byte_len) = match mode {
        CompositorMode::UnsealedCapture => {
            let name = std::ffi::CString::new("kylver-unsealed").expect("name");
            let fd = rustix::fs::memfd_create(
                &name,
                rustix::fs::MemfdFlags::CLOEXEC | rustix::fs::MemfdFlags::ALLOW_SEALING,
            )
            .expect("memfd");
            let file = std::fs::File::from(fd);
            use std::os::unix::fs::FileExt;
            file.write_all_at(png, 0).expect("write");
            (std::os::fd::OwnedFd::from(file), png.len() as u64)
        }
        CompositorMode::OversizedCapture => (
            create_sealed_memfd("kylver-test-cap", png, LIVE_MAX_CAPTURE_BYTES).expect("memfd"),
            LIVE_MAX_CAPTURE_BYTES as u64 + 1,
        ),
        _ => (
            create_sealed_memfd("kylver-test-cap", png, LIVE_MAX_CAPTURE_BYTES).expect("memfd"),
            png.len() as u64,
        ),
    };
    let event = LiveEvent::CaptureReady {
        width: 4,
        height: 4,
        byte_len,
        frame_seq: 99,
        structural_revision: 7,
    };
    let _ = stream.set_nonblocking(true);
    send_live_event_with_fd(&*stream, &event, fd.as_fd()).expect("send capture");
    let _ = stream.set_nonblocking(false);
}

fn empty_snapshot() -> LiveDesktopSnapshot {
    let mut snap = sample_snapshot();
    snap.structural_revision = 8;
    snap.windows.clear();
    snap.focused_window = None;
    snap.keyboard_owner = None;
    snap.pointer_target = None;
    snap.overview_state = None;
    snap
}

struct CompositorState<'a> {
    stream: &'a mut UnixStream,
    png: &'a [u8],
    mode: CompositorMode,
    snapshots: u32,
}

fn serve_compositor_requests(stream: &mut UnixStream, mode: CompositorMode) {
    let png = RgbaFrame::from_pixel(4, 4, [20, 120, 220, 255])
        .expect("frame")
        .encode_png()
        .expect("png");
    let mut state = CompositorState {
        stream,
        png: &png,
        mode,
        snapshots: 0,
    };
    while let Some(req) = read_live_request(state.stream) {
        if handle_compositor_request(&mut state, req) {
            return;
        }
    }
}

fn revoke_and_stop(stream: &mut UnixStream) -> bool {
    write_event(
        stream,
        &LiveEvent::Revoked {
            reason: "stop_badge".into(),
        },
    );
    true
}

fn handle_compositor_request(state: &mut CompositorState<'_>, req: LiveRequest) -> bool {
    match req {
        LiveRequest::DesktopSnapshot { .. } => {
            state.snapshots += 1;
            let use_empty =
                matches!(state.mode, CompositorMode::EmptySecondSnapshot) && state.snapshots >= 2;
            let snap = if use_empty {
                empty_snapshot()
            } else {
                sample_snapshot()
            };
            write_event(state.stream, &LiveEvent::Snapshot(snap));
        }
        LiveRequest::WindowManage { window_id, .. } => {
            write_event(
                state.stream,
                &LiveEvent::ActionResult(sample_action_result(Some(window_id), 1)),
            );
        }
        LiveRequest::DesktopManage { .. } => {
            write_event(
                state.stream,
                &LiveEvent::ActionResult(sample_action_result(None, 1)),
            );
        }
        LiveRequest::InputPerform {
            window_id, events, ..
        } => {
            write_event(
                state.stream,
                &LiveEvent::ActionResult(sample_action_result(Some(window_id), events.len())),
            );
            if matches!(state.mode, CompositorMode::RevokeAfterInput) {
                return revoke_and_stop(state.stream);
            }
        }
        LiveRequest::CaptureWindow { .. } => {
            send_capture(state.stream, state.png, state.mode);
            if matches!(state.mode, CompositorMode::RevokeAfterCapture) {
                return revoke_and_stop(state.stream);
            }
        }
        LiveRequest::WaitSettled { .. } => {
            if !matches!(state.mode, CompositorMode::IgnoreWaitSettled) {
                write_event(
                    state.stream,
                    &LiveEvent::Settled {
                        structural_revision: 7,
                        frame_seq: Some(99),
                    },
                );
            }
        }
        LiveRequest::RevokeSession { .. } | LiveRequest::ActivateSession { .. } => return true,
    }
    false
}
