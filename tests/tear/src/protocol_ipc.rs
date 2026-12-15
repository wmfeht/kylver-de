use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::thread;

use kylver_protocol::ipc::{
    BarAction, CaptureAction, CaptureAudioMode, CaptureEventPayload, CaptureOverlayMode,
    CaptureStatusSnapshot, CaptureTarget, CompositorSnapshot, ControlRequest, ControlResponse,
    DecorationCommand, IpcError, LauncherAction, MonitorCommand, OutputModeSummary, OutputSummary,
    OverviewAction, OverviewSnapshot, PanelSummary, ThemeCommand, WallpaperCommand, WindowSummary,
    WorkspaceSnapshot, bind_listener, private_fallback_runtime_dir, read_request, send_request,
    socket_path_for_display, write_response,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};
use tempfile::TempDir;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum IpcModelAction {
    BindListener,
    DropListener,
    PlantStaleFile,
    TryDoubleBind,
    RoundTripRequest(RequestKind),
    RoundTripSnapshot {
        has_overview: bool,
        recording: bool,
        window_count: usize,
    },
    RoundTripCaptureEvent(u8),
    TestStreamFrameEdge(FrameEdge),
    TestSocketPath {
        runtime_dir: Option<String>,
        display: Option<String>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RequestKind {
    Ping,
    Status,
    SwitchWorkspace(u32),
    LayoutSet,
    LayoutCommandWithNewlines,
    OverviewToggle,
    OverviewCloseCancel,
    OverviewSetFilter,
    WindowFocus,
    WindowClose,
    LauncherPin,
    BarToggle,
    ThemeRoundness,
    DecorationSet,
    WallpaperSet,
    MonitorSet,
    ShellDispatch,
    SettingsPaged,
    CaptureScreenshotRegion,
    CaptureRecordStart,
    WorkflowReload,
    Quit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FrameEdge {
    EofEmpty,
    MalformedJson,
    InvalidUtf8,
    NoTrailingNewline,
    WhitespaceOnly,
    MissingSocketConnect,
}

fn monitor_set() -> MonitorCommand {
    MonitorCommand::Set {
        name: "DP-1".to_owned(),
        width: Some(3840),
        height: Some(2160),
        refresh_mhz: Some(144_000),
        scale_120: Some(180),
        transform: Some(3),
        x: Some(-1920),
        y: Some(0),
        mirror_of: Some(String::new()),
        enabled: None,
        vrr: None,
        tearing: None,
    }
}

fn build_request(kind: RequestKind) -> ControlRequest {
    match kind {
        RequestKind::Ping => ControlRequest::Ping,
        RequestKind::Status => ControlRequest::Status,
        RequestKind::SwitchWorkspace(id) => ControlRequest::SwitchWorkspace { id },
        RequestKind::LayoutSet => ControlRequest::LayoutSet {
            id: "kylver.scroll".to_owned(),
        },
        RequestKind::LayoutCommandWithNewlines => ControlRequest::LayoutCommand {
            command: "set_column_width".to_owned(),
            args: BTreeMap::from([
                ("spec".to_owned(), json!("+10%\nline2")),
                ("nested".to_owned(), json!({"a": [1, true, null, "x\ry"]})),
            ]),
        },
        RequestKind::OverviewToggle => ControlRequest::Overview {
            action: OverviewAction::Toggle,
        },
        RequestKind::OverviewCloseCancel => ControlRequest::Overview {
            action: OverviewAction::Close { confirm: false },
        },
        RequestKind::OverviewSetFilter => ControlRequest::Overview {
            action: OverviewAction::SetFilter {
                query: "firefox \"tabs\"\n".to_owned(),
            },
        },
        RequestKind::WindowFocus => ControlRequest::WindowFocus { id: u64::MAX - 1 },
        RequestKind::WindowClose => ControlRequest::WindowClose { id: None },
        RequestKind::LauncherPin => ControlRequest::Launcher {
            action: LauncherAction::Pin,
            route: Some("apps".to_owned()),
            item_id: Some("org.mozilla.firefox".to_owned()),
        },
        RequestKind::BarToggle => ControlRequest::Bar {
            action: BarAction::Toggle,
        },
        RequestKind::ThemeRoundness => ControlRequest::Theme {
            command: ThemeCommand::Roundness { percent: 175 },
        },
        RequestKind::DecorationSet => ControlRequest::Decoration {
            command: DecorationCommand::Set {
                id: "kylver.neon".to_owned(),
            },
        },
        RequestKind::WallpaperSet => ControlRequest::Wallpaper {
            command: WallpaperCommand::Set {
                path: "/tmp/wall paper.png".to_owned(),
                fit: Some("contain".to_owned()),
            },
        },
        RequestKind::MonitorSet => ControlRequest::Monitor {
            command: monitor_set(),
        },
        RequestKind::ShellDispatch => ControlRequest::ShellDispatch {
            target: "bar:DP-1".to_owned(),
            action: "refresh".to_owned(),
            args: vec!["a".to_owned(), "b\nc".to_owned()],
        },
        RequestKind::SettingsPaged => ControlRequest::Settings {
            page: Some("appearance".to_owned()),
        },
        RequestKind::CaptureScreenshotRegion => ControlRequest::Capture {
            action: CaptureAction::Screenshot {
                target: CaptureTarget::Region {
                    x: -10,
                    y: 20,
                    width: 800,
                    height: 600,
                },
                include_cursor: true,
                copy_to_clipboard: false,
                save_path: Some("/tmp/shot.png".to_owned()),
            },
        },
        RequestKind::CaptureRecordStart => ControlRequest::Capture {
            action: CaptureAction::RecordStart {
                target: CaptureTarget::Window { id: 77 },
                include_cursor: true,
                audio: CaptureAudioMode::Both,
                fps: 60,
                save_path: None,
            },
        },
        RequestKind::WorkflowReload => ControlRequest::WorkflowReload,
        RequestKind::Quit => ControlRequest::Quit,
    }
}

const STALE_FILE: &[u8] = b"stale-socket-placeholder";

fn plant_stale_file(path: &Path) -> Result<(), Failure> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| Failure::assert("create-socket-dir", e.to_string()))?;
    }
    if path.exists() {
        fs::remove_file(path).map_err(|e| Failure::assert("clear-stale-path", e.to_string()))?;
    }
    fs::write(path, STALE_FILE).map_err(|e| Failure::assert("plant-stale-file", e.to_string()))
}

fn check_regular_file_refusal(path: &Path) -> Result<(), Failure> {
    use std::io::ErrorKind;

    match bind_listener(path) {
        Err(IpcError::Bind { source, .. }) if source.kind() == ErrorKind::InvalidInput => {}
        other => {
            return Err(Failure::assert(
                "bind-refuses-regular-file",
                format!("expected InvalidInput for regular file, got {other:?}"),
            ));
        }
    }
    if fs::read(path).as_deref().ok() != Some(STALE_FILE) {
        return Err(Failure::assert(
            "bind-preserves-regular-file",
            "bind_listener changed the placeholder",
        ));
    }
    // Only the fixture may remove the placeholder before the normal bind transition.
    fs::remove_file(path).map_err(|e| Failure::assert("remove-placeholder", e.to_string()))
}

pub struct IpcApp {
    pub _tmp: TempDir,
    pub sock_path: PathBuf,
    pub listener: Option<UnixListener>,
    pub requests_served: usize,
    pub err: Option<(String, String)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct IpcSnap {
    pub bound: bool,
    pub sock_exists: bool,
    pub requests_served: usize,
}

pub struct IpcHost;

impl Host for IpcHost {
    type App = IpcApp;
    type Action = IpcModelAction;
    type Reply = ();
    type Snap = IpcSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<IpcApp, Failure> {
        let tmp = tempfile::tempdir()
            .map_err(|e| Failure::assert("tempdir", format!("tempdir failed: {e}")))?;
        let sock_path = tmp.path().join("run").join("kylver-test.sock");
        Ok(IpcApp {
            _tmp: tmp,
            sock_path,
            listener: None,
            requests_served: 0,
            err: None,
        })
    }

    fn act(&self, app: &mut IpcApp, action: IpcModelAction, _ctx: &HostCtx) -> Result<(), Failure> {
        app.err = None;
        match action {
            IpcModelAction::BindListener => {
                if app.listener.is_some() {
                    return Ok(());
                }
                if app.sock_path.is_file() {
                    check_regular_file_refusal(&app.sock_path)?;
                }
                match bind_listener(&app.sock_path) {
                    Ok(l) => app.listener = Some(l),
                    Err(e) => {
                        app.err = Some((
                            "bind-listener".to_owned(),
                            format!("bind_listener failed when unbound: {e}"),
                        ));
                    }
                }
            }

            IpcModelAction::DropListener => {
                app.listener = None;
            }

            IpcModelAction::PlantStaleFile => {
                if app.listener.is_some() {
                    return Ok(());
                }
                plant_stale_file(&app.sock_path)?;
            }

            IpcModelAction::TryDoubleBind => {
                let Some(listener) = app.listener.as_ref() else {
                    return Ok(());
                };
                match bind_listener(&app.sock_path) {
                    Ok(_) => {
                        app.err = Some((
                            "bind-refuses-active-clobber".to_owned(),
                            "bind_listener clobbered an active UnixListener!".to_owned(),
                        ));
                    }
                    Err(IpcError::Bind { source, .. })
                        if source.kind() == std::io::ErrorKind::AddrInUse =>
                    {
                        // bind_listener probes liveness via UnixStream::connect, which queues
                        // an immediately-closed probe connection on the active listener backlog.
                        let _ = listener.set_nonblocking(true);
                        let _ = listener.accept();
                        let _ = listener.set_nonblocking(false);
                    }
                    Err(other) => {
                        app.err = Some((
                            "bind-active-error-kind".to_owned(),
                            format!("expected AddrInUse on active socket, got {other}"),
                        ));
                    }
                }
            }

            IpcModelAction::RoundTripRequest(kind) => {
                let req = build_request(kind);
                // 1. Pure JSON single-line framing invariant (must contain no literal '\n')
                let encoded = match serde_json::to_string(&req) {
                    Ok(s) => s,
                    Err(e) => {
                        app.err = Some(("req-serialize".to_owned(), format!("{e}")));
                        return Ok(());
                    }
                };
                if encoded.contains('\n') || encoded.contains('\r') {
                    app.err = Some((
                        "req-json-single-line".to_owned(),
                        format!("encoded ControlRequest contains raw newline: {encoded:?}"),
                    ));
                    return Ok(());
                }
                let decoded: ControlRequest = match serde_json::from_str(&encoded) {
                    Ok(v) => v,
                    Err(e) => {
                        app.err = Some(("req-deserialize".to_owned(), format!("{e}")));
                        return Ok(());
                    }
                };
                if decoded != req {
                    app.err = Some((
                        "req-json-roundtrip".to_owned(),
                        format!("roundtrip mismatch:\n orig={req:?}\n dec={decoded:?}"),
                    ));
                    return Ok(());
                }

                // 2. Real Unix socket roundtrip if listener is active; otherwise Connect error.
                if let Some(listener) = app.listener.as_ref() {
                    let listener_clone = match listener.try_clone() {
                        Ok(l) => l,
                        Err(e) => {
                            app.err = Some(("listener-clone".to_owned(), format!("{e}")));
                            return Ok(());
                        }
                    };
                    let expected_req = req.clone();
                    let expected_resp = ControlResponse::ok_data(
                        "echo",
                        json!({"kind": format!("{kind:?}"), "seq": app.requests_served}),
                    );
                    let resp_to_send = expected_resp.clone();
                    let server = thread::spawn(move || -> Result<(), String> {
                        let (mut stream, _) = listener_clone
                            .accept()
                            .map_err(|e| format!("accept: {e}"))?;
                        let got =
                            read_request(&stream).map_err(|e| format!("read_request: {e}"))?;
                        if got != expected_req {
                            return Err(format!("server got {got:?} != {expected_req:?}"));
                        }
                        write_response(&mut stream, &resp_to_send)
                            .map_err(|e| format!("write_response: {e}"))?;
                        Ok(())
                    });
                    match send_request(&app.sock_path, &req) {
                        Ok(resp) => {
                            if resp != expected_resp {
                                app.err = Some((
                                    "ipc-socket-resp-match".to_owned(),
                                    format!("got {resp:?} != expected {expected_resp:?}"),
                                ));
                            } else {
                                app.requests_served += 1;
                            }
                        }
                        Err(e) => {
                            app.err = Some((
                                "ipc-socket-send".to_owned(),
                                format!("send_request failed on active listener: {e}"),
                            ));
                        }
                    }
                    match server.join() {
                        Ok(Ok(())) => {}
                        Ok(Err(e)) => {
                            app.err = Some(("ipc-server-check".to_owned(), e));
                        }
                        Err(_) => {
                            app.err = Some((
                                "ipc-server-panic".to_owned(),
                                "server thread panicked".to_owned(),
                            ));
                        }
                    }
                } else {
                    match send_request(&app.sock_path, &req) {
                        Err(IpcError::Connect { .. }) => {}
                        other => {
                            app.err = Some((
                                "ipc-unbound-connect-err".to_owned(),
                                format!("expected Connect error when unbound, got {other:?}"),
                            ));
                        }
                    }
                }
            }

            IpcModelAction::RoundTripSnapshot {
                has_overview,
                recording,
                window_count,
            } => {
                let windows: Vec<WindowSummary> = (1..=window_count as u64)
                    .map(|id| WindowSummary {
                        id,
                        app_id: format!("app.{id}"),
                        title: format!("Title {id}\nline"),
                        workspace_id: 1,
                        focused: id == 1,
                        floating: id % 2 == 0,
                        fullscreen: false,
                        geometry: [-10, 30, 800, 600],
                        ..WindowSummary::default()
                    })
                    .collect();
                let snap = CompositorSnapshot {
                    wayland_display: "wayland-1".to_owned(),
                    xwayland_display: Some(":0".to_owned()),
                    active_workspace: 1,
                    active_layout: "kylver.scroll".to_owned(),
                    available_layouts: vec![
                        "kylver.master".to_owned(),
                        "kylver.dwindle".to_owned(),
                        "kylver.scroll".to_owned(),
                        "kylver.floating".to_owned(),
                    ],
                    focused_window_id: windows.first().map(|w| w.id),
                    shell_connected: true,
                    theme_name: "kylver-dark".to_owned(),
                    roundness_percent: 120,
                    workspaces: vec![WorkspaceSnapshot {
                        id: 1,
                        name: "1".to_owned(),
                        layout_id: "kylver.scroll".to_owned(),
                        window_count,
                        active: true,
                        urgent: false,
                    }],
                    windows,
                    outputs: vec![OutputSummary {
                        name: "DP-1".to_owned(),
                        width: 2560,
                        height: 1440,
                        refresh_mhz: 144_000,
                        scale_120: 150,
                        focused: true,
                        available_modes: vec![OutputModeSummary {
                            width: 2560,
                            height: 1440,
                            refresh_mhz: 144_000,
                        }],
                        ..OutputSummary::default()
                    }],
                    panels: vec![PanelSummary {
                        panel_id: "bar:DP-1".to_owned(),
                        role: "bar".to_owned(),
                        layer: "bar".to_owned(),
                        output_name: Some("DP-1".to_owned()),
                        visible: true,
                        width: 2560,
                        height: 30,
                    }],
                    capture: CaptureStatusSnapshot {
                        recording,
                        target: recording.then_some(CaptureTarget::FullScreen),
                        region: recording.then_some([0, 0, 2560, 1440]),
                        audio: if recording {
                            CaptureAudioMode::System
                        } else {
                            CaptureAudioMode::None
                        },
                        fps: if recording { 60 } else { 0 },
                        include_cursor: recording,
                        output_path: recording.then(|| "/tmp/rec.mp4".to_owned()),
                        encoder: recording.then(|| "libx264".to_owned()),
                        started_at_unix_ms: recording.then_some(1_700_000_000_000),
                        elapsed_ms: if recording { 1234 } else { 0 },
                        frames_written: if recording { 74 } else { 0 },
                        last_screenshot_path: Some("/tmp/s.png".to_owned()),
                        last_recording_path: None,
                    },
                    overview: has_overview.then(|| OverviewSnapshot {
                        active: true,
                        workspace: 1,
                        selected_window_id: (window_count > 0).then_some(1),
                        window_ids: (1..=window_count as u64).collect(),
                        filter_query: if window_count > 1 {
                            "app".to_owned()
                        } else {
                            String::new()
                        },
                        total_window_count: window_count,
                        ..OverviewSnapshot::default()
                    }),
                    compositor_fps: 144,
                    compositor_cpu_tenths: 25,
                    ..CompositorSnapshot::default()
                };
                let s = match serde_json::to_string(&snap) {
                    Ok(s) => s,
                    Err(e) => {
                        app.err = Some(("snap-serialize".to_owned(), format!("{e}")));
                        return Ok(());
                    }
                };
                if !has_overview && s.contains("\"overview\"") {
                    app.err = Some((
                        "snap-omit-none-overview".to_owned(),
                        "overview: None was not omitted from JSON".to_owned(),
                    ));
                    return Ok(());
                }
                match serde_json::from_str::<CompositorSnapshot>(&s) {
                    Ok(parsed) => {
                        if parsed != snap {
                            app.err = Some((
                                "snap-roundtrip".to_owned(),
                                format!("CompositorSnapshot roundtrip mismatch"),
                            ));
                        }
                    }
                    Err(e) => {
                        app.err = Some(("snap-deserialize".to_owned(), format!("{e}")));
                    }
                }
            }

            IpcModelAction::RoundTripCaptureEvent(variant) => {
                let ev = match variant % 4 {
                    0 => CaptureEventPayload::ScreenshotSaved {
                        path: "/tmp/a.png".to_owned(),
                        width: 1920,
                        height: 1080,
                        copied_to_clipboard: true,
                    },
                    1 => CaptureEventPayload::RecordingStarted {
                        path: "/tmp/b.mp4".to_owned(),
                        region: [0, 0, 1920, 1080],
                        fps: 60,
                        audio: CaptureAudioMode::Mic,
                        encoder: "h264_vaapi".to_owned(),
                    },
                    2 => CaptureEventPayload::RecordingStopped {
                        path: "/tmp/b.mp4".to_owned(),
                        duration_ms: 5000,
                        frames: 300,
                        width: 1920,
                        height: 1080,
                    },
                    _ => CaptureEventPayload::Error {
                        message: "encoder unavailable".to_owned(),
                    },
                };
                let encoded = serde_json::to_string(&ev)
                    .map_err(|e| Failure::assert("capture-ev-ser", format!("{e}")))?;
                let decoded: CaptureEventPayload = serde_json::from_str(&encoded)
                    .map_err(|e| Failure::assert("capture-ev-de", format!("{e}")))?;
                if decoded != ev {
                    app.err = Some((
                        "capture-ev-roundtrip".to_owned(),
                        format!("{decoded:?} != {ev:?}"),
                    ));
                }
                // Check enum wire strings
                for mode in [CaptureOverlayMode::Screenshot, CaptureOverlayMode::Video] {
                    let j = serde_json::to_string(&mode).unwrap();
                    if j != format!("\"{}\"", mode.as_str()) {
                        app.err = Some((
                            "capture-overlay-mode-str".to_owned(),
                            format!("{j} != {:?}", mode.as_str()),
                        ));
                    }
                }
            }

            IpcModelAction::TestStreamFrameEdge(edge) => match edge {
                FrameEdge::EofEmpty => {
                    let (client, server) = UnixStream::pair()
                        .map_err(|e| Failure::assert("unix-pair", format!("{e}")))?;
                    drop(client);
                    if !matches!(read_request(&server), Err(IpcError::InvalidFrame { .. })) {
                        app.err = Some((
                            "frame-eof-invalid".to_owned(),
                            "empty EOF stream did not return InvalidFrame".to_owned(),
                        ));
                    }
                }
                FrameEdge::MalformedJson => {
                    let (mut client, server) = UnixStream::pair()
                        .map_err(|e| Failure::assert("unix-pair", format!("{e}")))?;
                    let _ = client.write_all(b"{not-json\n");
                    drop(client);
                    if !matches!(read_request(&server), Err(IpcError::Json(_))) {
                        app.err = Some((
                            "frame-malformed-json".to_owned(),
                            "malformed JSON did not return IpcError::Json".to_owned(),
                        ));
                    }
                }
                FrameEdge::InvalidUtf8 => {
                    let (mut client, server) = UnixStream::pair()
                        .map_err(|e| Failure::assert("unix-pair", format!("{e}")))?;
                    let _ = client.write_all(&[0xff, 0xfe, b'\n']);
                    drop(client);
                    if !matches!(read_request(&server), Err(IpcError::Io(_))) {
                        app.err = Some((
                            "frame-invalid-utf8".to_owned(),
                            "invalid UTF-8 did not return IpcError::Io".to_owned(),
                        ));
                    }
                }
                FrameEdge::NoTrailingNewline => {
                    let (mut client, server) = UnixStream::pair()
                        .map_err(|e| Failure::assert("unix-pair", format!("{e}")))?;
                    let _ = client.write_all(br#"{"cmd":"ping"}"#);
                    drop(client);
                    if !matches!(read_request(&server), Ok(ControlRequest::Ping)) {
                        app.err = Some((
                            "frame-no-newline-eof".to_owned(),
                            "valid JSON without trailing newline failed to decode".to_owned(),
                        ));
                    }
                }
                FrameEdge::WhitespaceOnly => {
                    let (mut client, server) = UnixStream::pair()
                        .map_err(|e| Failure::assert("unix-pair", format!("{e}")))?;
                    let _ = client.write_all(b"   \t \n");
                    drop(client);
                    if !matches!(read_request(&server), Err(IpcError::Json(_))) {
                        app.err = Some((
                            "frame-whitespace-only".to_owned(),
                            "whitespace-only frame did not return Json error".to_owned(),
                        ));
                    }
                }
                FrameEdge::MissingSocketConnect => {
                    let missing = app._tmp.path().join("definitely-missing.sock");
                    if !matches!(
                        send_request(&missing, &ControlRequest::Ping),
                        Err(IpcError::Connect { .. })
                    ) {
                        app.err = Some((
                            "connect-missing-sock".to_owned(),
                            "missing socket did not return IpcError::Connect".to_owned(),
                        ));
                    }
                }
            },

            IpcModelAction::TestSocketPath {
                runtime_dir,
                display,
            } => {
                let dir_ref = runtime_dir.as_deref().map(Path::new);
                let out = socket_path_for_display(dir_ref, display.as_deref());
                let expected_base = runtime_dir
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .map_or_else(private_fallback_runtime_dir, PathBuf::from);
                if out.parent() != Some(expected_base.as_path()) {
                    app.err = Some((
                        "socket-path-stays-in-runtime-dir".to_owned(),
                        format!(
                            "socket_path_for_display({runtime_dir:?}, {display:?}) = {out:?} escaped base {expected_base:?}"
                        ),
                    ));
                    return Ok(());
                }
                let fname = out.file_name().and_then(|f| f.to_str()).unwrap_or_default();
                if !fname.starts_with("kylver") || !fname.ends_with(".sock") {
                    app.err = Some((
                        "socket-path-filename-format".to_owned(),
                        format!("unexpected socket filename: {fname:?}"),
                    ));
                }
            }
        }
        Ok(())
    }

    fn observe(&self, app: &IpcApp, _ctx: &HostCtx) -> Option<IpcSnap> {
        Some(IpcSnap {
            bound: app.listener.is_some(),
            sock_exists: app.sock_path.exists(),
            requests_served: app.requests_served,
        })
    }
}

pub struct ProtocolIpcTest;

impl Test for ProtocolIpcTest {
    type State = ();
    type Action = IpcModelAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "protocol_ipc".to_owned(),
            description: Some("kylver-protocol::ipc JSON framing, ControlRequest/Response/Snapshot roundtrips, UnixListener lifecycle, and socket path safety".to_owned()),
            max_steps: Some(20),
            bug: None,
            services: None,
            hosts: vec!["ipc".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("ipc", IpcHost)
    }

    fn state(&self) -> () {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<IpcModelAction>> {
        let mut out = vec![
            Choice::exact(IpcModelAction::BindListener).weight(3),
            Choice::exact(IpcModelAction::DropListener).weight(2),
            Choice::exact(IpcModelAction::PlantStaleFile),
            Choice::exact(IpcModelAction::TryDoubleBind),
        ];

        for kind in [
            RequestKind::Ping,
            RequestKind::Status,
            RequestKind::SwitchWorkspace(1),
            RequestKind::SwitchWorkspace(0),
            RequestKind::LayoutSet,
            RequestKind::LayoutCommandWithNewlines,
            RequestKind::OverviewToggle,
            RequestKind::OverviewCloseCancel,
            RequestKind::OverviewSetFilter,
            RequestKind::WindowFocus,
            RequestKind::WindowClose,
            RequestKind::LauncherPin,
            RequestKind::BarToggle,
            RequestKind::ThemeRoundness,
            RequestKind::DecorationSet,
            RequestKind::WallpaperSet,
            RequestKind::MonitorSet,
            RequestKind::ShellDispatch,
            RequestKind::SettingsPaged,
            RequestKind::CaptureScreenshotRegion,
            RequestKind::CaptureRecordStart,
            RequestKind::WorkflowReload,
            RequestKind::Quit,
        ] {
            out.push(Choice::exact(IpcModelAction::RoundTripRequest(kind)));
        }

        for (ov, rec, wc) in [(false, false, 0), (true, false, 1), (true, true, 3)] {
            out.push(Choice::exact(IpcModelAction::RoundTripSnapshot {
                has_overview: ov,
                recording: rec,
                window_count: wc,
            }));
        }

        for v in 0..4 {
            out.push(Choice::exact(IpcModelAction::RoundTripCaptureEvent(v)));
        }

        for edge in [
            FrameEdge::EofEmpty,
            FrameEdge::MalformedJson,
            FrameEdge::InvalidUtf8,
            FrameEdge::NoTrailingNewline,
            FrameEdge::WhitespaceOnly,
            FrameEdge::MissingSocketConnect,
        ] {
            out.push(Choice::exact(IpcModelAction::TestStreamFrameEdge(edge)));
        }

        for (dir, disp) in [
            (Some("/run/user/1000"), Some("wayland-1")),
            (Some("/run/user/1000"), Some("../../escape")),
            (Some("/run/user/1000"), Some("nested/wayland-2")),
            (Some("/run/user/1000"), Some("")),
            (Some(""), Some("wayland-0")),
            (None, None),
            (Some("/run/user/1000"), Some("..")),
        ] {
            out.push(Choice::exact(IpcModelAction::TestSocketPath {
                runtime_dir: dir.map(str::to_owned),
                display: disp.map(str::to_owned),
            }));
        }

        out
    }

    fn act(&self, w: &mut World<'_, ()>, action: IpcModelAction) -> Result<(), Failure> {
        w.send("ipc", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let app = w.app::<IpcApp>("ipc");
        if let Some((ref name, ref msg)) = app.err {
            return Err(Failure::assert(name.clone(), msg.clone()));
        }
        if app.listener.is_some() && !app.sock_path.exists() {
            return Err(Failure::assert(
                "active-listener-socket-exists",
                "bound UnixListener socket path disappeared",
            ));
        }
        Ok(())
    }
}
