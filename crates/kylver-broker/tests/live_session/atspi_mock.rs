// SPDX-License-Identifier: MIT

use std::io::{BufRead, BufReader, Read, Write};
use std::num::NonZeroU64;
use std::os::fd::AsFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use kylver_broker::capture::RgbaFrame;
use kylver_broker::live_session::atspi::is_password_role;
use kylver_protocol::ipc::broker::live::{
    LIVE_FRAME_BYTES, LIVE_MAX_CAPTURE_BYTES, LiveActionResult, LiveDesktopSnapshot, LiveEvent,
    LiveOutputInfo, LiveRequest, LiveWindowInfo, create_sealed_memfd, receive_live_frame,
    send_live_event_with_fd,
};
use zbus::{Address, Connection, connection::Builder, zvariant::OwnedObjectPath};

use crate::mock::{AudioState, PrivateBus};

pub const ROOT_PATH: &str = "/org/a11y/atspi/accessible/root";
pub const FRAME_PATH: &str = "/org/example/win/1";
pub const SAVE_PATH: &str = "/org/example/btn/save";
pub const SEARCH_PATH: &str = "/org/example/entry/search";
pub const HIDDEN_PATH: &str = "/org/example/btn/hidden";
pub const ZERO_PATH: &str = "/org/example/btn/zero";
pub const PASSWORD_PATH: &str = "/org/example/entry/password";

const STATE_SHOWING: u32 = 1 << 25;
const STATE_VISIBLE: u32 = 1 << 30;
const VIS_SHOW: u32 = STATE_VISIBLE | STATE_SHOWING;

type Extents = (i32, i32, i32, i32);

const CYCLE_NODE_PATH: &str = "/org/example/node/cycle";

#[derive(Default)]
pub struct AtSpiMetrics {
    pub password_name_reads: AtomicUsize,
    pub get_address_calls: AtomicUsize,
}

struct MockA11yBus {
    address: String,
    metrics: Arc<AtSpiMetrics>,
}

#[zbus::interface(name = "org.a11y.Bus")]
impl MockA11yBus {
    fn get_address(&self) -> String {
        self.metrics
            .get_address_calls
            .fetch_add(1, Ordering::SeqCst);
        self.address.clone()
    }
}

struct MockRegistry {
    app_bus_name: String,
}

#[zbus::interface(name = "org.a11y.atspi.Accessible")]
impl MockRegistry {
    fn get_children(&self) -> Vec<(String, OwnedObjectPath)> {
        vec![(
            self.app_bus_name.clone(),
            OwnedObjectPath::try_from(ROOT_PATH).expect("root path"),
        )]
    }

    #[zbus(property)]
    fn name(&self) -> &str {
        "Registry"
    }
}

#[derive(Clone)]
struct MockNodeSpec {
    role: &'static str,
    name: &'static str,
    state: Vec<u32>,
    extents: (Extents, Extents),
    children: Vec<&'static str>,
}

impl MockNodeSpec {
    fn leaf(role: &'static str, name: &'static str, extents: (Extents, Extents)) -> Self {
        Self {
            role,
            name,
            state: vec![VIS_SHOW, 0],
            extents,
            children: Vec::new(),
        }
    }

    fn hidden(mut self) -> Self {
        self.state = vec![STATE_VISIBLE, 0];
        self
    }

    fn with_children(mut self, children: Vec<&'static str>) -> Self {
        self.children = children;
        self
    }
}

struct MockAccessible {
    bus_name: String,
    spec: MockNodeSpec,
    metrics: Arc<AtSpiMetrics>,
}

#[zbus::interface(name = "org.a11y.atspi.Accessible")]
impl MockAccessible {
    fn get_children(&self) -> Vec<(String, OwnedObjectPath)> {
        self.spec
            .children
            .iter()
            .map(|path| {
                (
                    self.bus_name.clone(),
                    OwnedObjectPath::try_from(*path).expect("child path"),
                )
            })
            .collect()
    }

    fn get_role_name(&self) -> &str {
        self.spec.role
    }

    fn get_state(&self) -> Vec<u32> {
        self.spec.state.clone()
    }

    #[zbus(property)]
    fn name(&self) -> &str {
        if is_password_role(self.spec.role) {
            self.metrics
                .password_name_reads
                .fetch_add(1, Ordering::SeqCst);
        }
        self.spec.name
    }
}

struct MockComponent {
    extents: (Extents, Extents),
}

#[zbus::interface(name = "org.a11y.atspi.Component")]
impl MockComponent {
    fn get_extents(&self, coord_type: u32) -> Extents {
        if coord_type == 1 {
            self.extents.0
        } else {
            self.extents.1
        }
    }
}

pub struct AtSpiHarness {
    pub session_bus: PrivateBus,
    pub metrics: Arc<AtSpiMetrics>,
    a11y_daemon: Child,
    _dir: tempfile::TempDir,
    _session_a11y: Connection,
    _registry: Connection,
    _app: Connection,
    _rt: tokio::runtime::Runtime,
}

impl Drop for AtSpiHarness {
    fn drop(&mut self) {
        let _ = self.a11y_daemon.kill();
        let _ = self.a11y_daemon.wait();
    }
}

impl AtSpiHarness {
    pub fn start() -> Self {
        Self::start_with_nodes(demo_nodes())
    }

    pub fn start_cyclic() -> Self {
        Self::start_with_nodes(cyclic_nodes())
    }

    fn start_with_nodes(nodes: Vec<(&'static str, MockNodeSpec)>) -> Self {
        let state = Arc::new(Mutex::new(AudioState {
            allow: true,
            ticket: "tok-atspi-1".into(),
            device_id: "alsa_output.atspi".into(),
            ..Default::default()
        }));
        let metrics = Arc::new(AtSpiMetrics::default());
        let session_bus = PrivateBus::start(state);
        let dir = tempfile::tempdir().expect("a11y dir");
        let (a11y_daemon, a11y_addr) = spawn_dbus_daemon(&dir, "a11y-bus");
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("rt");
        let (session_a11y, app, registry) = rt.block_on(start_servers(
            &session_bus.address,
            &a11y_addr,
            nodes,
            metrics.clone(),
        ));
        Self {
            session_bus,
            metrics,
            a11y_daemon,
            _dir: dir,
            _session_a11y: session_a11y,
            _registry: registry,
            _app: app,
            _rt: rt,
        }
    }
}

async fn start_servers(
    session_addr: &Address,
    a11y_addr: &Address,
    nodes: Vec<(&'static str, MockNodeSpec)>,
    metrics: Arc<AtSpiMetrics>,
) -> (Connection, Connection, Connection) {
    let session_a11y = Builder::address(session_addr.clone())
        .expect("session builder")
        .serve_at(
            "/org/a11y/bus",
            MockA11yBus {
                address: a11y_addr.to_string(),
                metrics: metrics.clone(),
            },
        )
        .expect("serve bus")
        .name("org.a11y.Bus")
        .expect("bus name")
        .build()
        .await
        .expect("session a11y conn");
    let app = serve_mock_app(a11y_addr, nodes, metrics).await;
    let app_bus_name = app.unique_name().expect("app unique").to_string();
    let registry = Builder::address(a11y_addr.clone())
        .expect("registry builder")
        .serve_at(ROOT_PATH, MockRegistry { app_bus_name })
        .expect("serve registry")
        .name("org.a11y.atspi.Registry")
        .expect("registry name")
        .build()
        .await
        .expect("registry conn");
    (session_a11y, app, registry)
}

fn spawn_dbus_daemon(dir: &tempfile::TempDir, sock_name: &str) -> (Child, Address) {
    let mut child = Command::new("dbus-daemon")
        .args(["--session", "--nofork", "--print-address=1"])
        .arg(format!(
            "--address=unix:path={}/{sock_name}",
            dir.path().display()
        ))
        .stdout(Stdio::piped())
        .spawn()
        .expect("dbus-daemon");
    let raw = BufReader::new(child.stdout.take().expect("stdout"))
        .lines()
        .next()
        .expect("address line")
        .expect("read address");
    (child, raw.parse().expect("parse dbus address"))
}

fn demo_nodes() -> Vec<(&'static str, MockNodeSpec)> {
    let controls = vec![
        SAVE_PATH,
        SEARCH_PATH,
        HIDDEN_PATH,
        ZERO_PATH,
        PASSWORD_PATH,
    ];
    vec![
        (
            ROOT_PATH,
            MockNodeSpec::leaf(
                "application",
                "org.example.AtSpiDemo",
                ((0, 0, 0, 0), (0, 0, 0, 0)),
            )
            .with_children(vec![FRAME_PATH]),
        ),
        (
            FRAME_PATH,
            MockNodeSpec::leaf(
                "frame",
                "Demo Window",
                ((0, 0, 400, 300), (100, 100, 400, 300)),
            )
            .with_children(controls),
        ),
        (
            SAVE_PATH,
            MockNodeSpec::leaf(
                "push button",
                "Save",
                ((20, 30, 100, 32), (120, 130, 100, 32)),
            ),
        ),
        (
            SEARCH_PATH,
            MockNodeSpec::leaf("entry", "Search query", ((0, 0, 0, 0), (120, 180, 200, 28))),
        ),
        (
            HIDDEN_PATH,
            MockNodeSpec::leaf(
                "push button",
                "Hidden",
                ((20, 220, 100, 32), (120, 320, 100, 32)),
            )
            .hidden(),
        ),
        (
            ZERO_PATH,
            MockNodeSpec::leaf(
                "push button",
                "ZeroSize",
                ((20, 260, 0, 20), (120, 360, 0, 20)),
            ),
        ),
        (
            PASSWORD_PATH,
            MockNodeSpec::leaf(
                "password text",
                "super-secret-password",
                ((20, 120, 200, 28), (120, 220, 200, 28)),
            ),
        ),
    ]
}

fn cyclic_nodes() -> Vec<(&'static str, MockNodeSpec)> {
    vec![
        (
            ROOT_PATH,
            MockNodeSpec::leaf(
                "application",
                "org.example.AtSpiCycle",
                ((0, 0, 0, 0), (0, 0, 0, 0)),
            )
            .with_children(vec![FRAME_PATH]),
        ),
        (
            FRAME_PATH,
            MockNodeSpec::leaf(
                "frame",
                "Cycle Window",
                ((0, 0, 400, 300), (100, 100, 400, 300)),
            )
            .with_children(vec![CYCLE_NODE_PATH]),
        ),
        (
            CYCLE_NODE_PATH,
            MockNodeSpec::leaf("panel", "Loop", ((0, 0, 100, 100), (100, 100, 100, 100)))
                .with_children(vec![FRAME_PATH]),
        ),
    ]
}

async fn serve_mock_app(
    a11y_addr: &Address,
    nodes: Vec<(&'static str, MockNodeSpec)>,
    metrics: Arc<AtSpiMetrics>,
) -> Connection {
    let conn = Builder::address(a11y_addr.clone())
        .expect("app builder")
        .build()
        .await
        .expect("app conn");
    let bus_name = conn.unique_name().expect("unique name").to_string();
    let server = conn.object_server();
    for (path, spec) in nodes {
        let comp = MockComponent {
            extents: spec.extents,
        };
        let acc = MockAccessible {
            bus_name: bus_name.clone(),
            spec,
            metrics: metrics.clone(),
        };
        server.at(path, acc).await.expect("serve accessible");
        server.at(path, comp).await.expect("serve component");
    }
    conn
}

pub struct CompositorHandle {
    pub last_events: Arc<Mutex<Vec<kylver_protocol::ipc::broker::live::LiveInputEvent>>>,
    thread: thread::JoinHandle<()>,
}

impl CompositorHandle {
    pub fn join(self) {
        let _ = self.thread.join();
    }
}

pub fn spawn_matching_compositor(path: PathBuf, pid: u32) -> CompositorHandle {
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
        serve_requests(&mut stream, pid, &recorded);
    });
    CompositorHandle {
        last_events,
        thread,
    }
}

fn serve_requests(
    stream: &mut UnixStream,
    pid: u32,
    recorded: &Mutex<Vec<kylver_protocol::ipc::broker::live::LiveInputEvent>>,
) {
    while let Some(req) = read_live_request(stream) {
        match req {
            LiveRequest::DesktopSnapshot { .. } => {
                write_event(stream, &LiveEvent::Snapshot(matching_snapshot(pid)));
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

fn matching_snapshot(pid: u32) -> LiveDesktopSnapshot {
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
            app_id: "org.example.AtSpiDemo".into(),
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
