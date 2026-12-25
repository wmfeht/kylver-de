// SPDX-License-Identifier: MIT

use std::io::{BufRead, BufReader, Read, Write};
use std::num::NonZeroU64;
use std::os::fd::AsFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use kylver_broker::capture::RgbaFrame;
use kylver_protocol::ipc::broker::live::{
    LIVE_FRAME_BYTES, LIVE_MAX_CAPTURE_BYTES, LiveActionResult, LiveDesktopSnapshot, LiveEvent,
    LiveOutputInfo, LiveOverviewInfo, LiveRequest, LiveWindowInfo, create_sealed_memfd,
    receive_live_frame, send_live_event_with_fd,
};
use zbus::{Address, Connection, connection::Builder};

const NAME: &str = "org.kylver.Shell.AgentConsent";
const PATH: &str = "/org/kylver/Shell/AgentConsent";

#[derive(Default)]
pub struct AudioState {
    pub muted: bool,
    pub volume_pct: u32,
    pub device_id: String,
    pub revoked_tickets: Vec<String>,
    pub allow: bool,
    pub ticket: String,
}

struct MockShell(Arc<Mutex<AudioState>>);

#[zbus::interface(name = "org.kylver.Shell.AgentConsent")]
impl MockShell {
    async fn request_live_session(
        &self,
        _client_socket: zbus::zvariant::OwnedFd,
        _isolation: String,
        _capabilities: Vec<String>,
        _duration_s: u64,
    ) -> (bool, String) {
        let state = self.0.lock().expect("state");
        if state.allow {
            (true, state.ticket.clone())
        } else {
            (false, String::new())
        }
    }

    async fn inspect_default_audio(&self, _ticket: String) -> (bool, bool, u32, String, String) {
        let state = self.0.lock().expect("state");
        (
            true,
            state.muted,
            state.volume_pct,
            state.device_id.clone(),
            String::new(),
        )
    }

    async fn set_default_audio_muted(
        &self,
        _ticket: String,
        device_id: String,
        muted: bool,
        still_default: bool,
    ) -> (bool, bool, u32, String) {
        let mut state = self.0.lock().expect("state");
        if !still_default || state.device_id != device_id {
            return (false, false, state.volume_pct, "stale_target".into());
        }
        let changed = state.muted != muted;
        state.muted = muted;
        (true, changed, state.volume_pct, String::new())
    }

    async fn revoke_live_session(&self, ticket: String) {
        self.0.lock().expect("state").revoked_tickets.push(ticket);
    }
}

pub struct PrivateBus {
    child: Child,
    pub address: Address,
    pub dir: tempfile::TempDir,
    _conn: Connection,
    _rt: tokio::runtime::Runtime,
}

impl Drop for PrivateBus {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl PrivateBus {
    pub fn start(state: Arc<Mutex<AudioState>>) -> Self {
        let dir = tempfile::tempdir().expect("dir");
        let mut child = Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--print-address=1"])
            .arg(format!("--address=unix:path={}/bus", dir.path().display()))
            .stdout(Stdio::piped())
            .spawn()
            .expect("dbus-daemon");
        let address: Address = BufReader::new(child.stdout.take().expect("stdout"))
            .lines()
            .next()
            .expect("line")
            .expect("address")
            .parse()
            .expect("parse");
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("rt");
        let conn = rt.block_on(async {
            Builder::address(address.clone())
                .expect("builder")
                .serve_at(PATH, MockShell(state))
                .expect("serve")
                .name(NAME)
                .expect("name")
                .build()
                .await
                .expect("conn")
        });
        Self {
            child,
            address,
            dir,
            _conn: conn,
            _rt: rt,
        }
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

pub fn wait_for_ticket_revocation(state: &Arc<Mutex<AudioState>>, expected: &str) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if state
            .lock()
            .expect("state")
            .revoked_tickets
            .iter()
            .any(|t| t == expected)
        {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!(
        "expected revocation of {expected}, got {:?}",
        state.lock().expect("state").revoked_tickets
    );
}
