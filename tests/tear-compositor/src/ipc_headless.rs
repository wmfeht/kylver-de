use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

use kylver_compositor::ipc::IpcServer;
use kylver_compositor::monitors::MonitorConfigStore;
use kylver_compositor::state::KylverState;
use kylver_core::{Action, Size};
use kylver_protocol::ipc::{
    ControlRequest, ControlResponse, DecorationCommand, MonitorCommand, OverviewAction,
    ThemeCommand, WallpaperCommand,
};
use serde::{Deserialize, Serialize};
use smithay::reexports::wayland_server::Display;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};
use tempfile::TempDir;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum IpcAction {
    AddWindow,
    SendRequest(IpcReqKind),
    SendRawLine {
        payload: String,
        with_newline: bool,
        chunked: bool,
    },
    PollServer,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum IpcReqKind {
    Ping,
    Status,
    SwitchWorkspace(u32),
    LayoutList,
    LayoutGet,
    LayoutCycle,
    LayoutSetInvalid,
    LayoutCmdEmpty,
    LayoutCmdValid,
    OverviewOpen,
    OverviewToggle,
    OverviewCloseConfirm,
    OverviewCloseCancel,
    OverviewFilter(String),
    WindowList,
    WindowFocusMissing,
    WindowFocusFirst,
    WindowToggleFloatFocused,
    WindowCloseFocused,
    ThemeGet,
    ThemeList,
    ThemeRoundness(u16),
    DecorationGet,
    DecorationList,
    WallpaperGet,
    WallpaperClear,
    WallpaperInvalidFit,
    MonitorList,
    MonitorGetConnected,
    MonitorGetUnknown,
    MonitorSetValid,
    MonitorSetSelfMirror,
    ShellList,
    ShellShowDisconnected,
    CaptureStatus,
}

pub struct IpcApp {
    pub _tmp: TempDir,
    pub socket_path: PathBuf,
    pub _display: Display<KylverState>,
    pub state: KylverState,
    pub server: IpcServer,
    pub err: Option<(String, String)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct IpcSnap {
    pub workspace: u32,
    pub window_count: usize,
    pub overview_active: bool,
    pub has_active_io: bool,
}

pub struct IpcHost;

impl IpcHost {
    fn roundtrip_bytes(
        app: &mut IpcApp,
        bytes: &[u8],
        shutdown_write: bool,
        chunked: bool,
    ) -> Result<ControlResponse, String> {
        let mut client =
            UnixStream::connect(&app.socket_path).map_err(|e| format!("connect failed: {e}"))?;
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .map_err(|e| format!("set_read_timeout: {e}"))?;
        client
            .set_write_timeout(Some(Duration::from_secs(2)))
            .map_err(|e| format!("set_write_timeout: {e}"))?;

        if chunked && bytes.len() > 4 {
            let mid = bytes.len() / 2;
            client
                .write_all(&bytes[..mid])
                .map_err(|e| format!("write part 1: {e}"))?;
            let _ = app.server.poll(&mut app.state);
            client
                .write_all(&bytes[mid..])
                .map_err(|e| format!("write part 2: {e}"))?;
        } else {
            client
                .write_all(bytes)
                .map_err(|e| format!("write_all: {e}"))?;
        }
        if shutdown_write {
            client
                .shutdown(std::net::Shutdown::Write)
                .map_err(|e| format!("shutdown write: {e}"))?;
        }

        // Poll server a few times to accept, read, dispatch, and flush response.
        for _ in 0..8 {
            let _ = app.server.poll(&mut app.state);
            if !app.server.has_active_io() {
                break;
            }
        }

        let mut resp_buf = String::new();
        client
            .read_to_string(&mut resp_buf)
            .map_err(|e| format!("read response: {e}"))?;
        serde_json::from_str::<ControlResponse>(resp_buf.trim())
            .map_err(|e| format!("parse ControlResponse `{resp_buf}`: {e}"))
    }
    fn open_inner() -> Result<IpcApp, Failure> {
        let tmp = tempfile::tempdir()
            .map_err(|e| Failure::assert("tempdir", format!("tempdir failed: {e}")))?;
        let socket_path = tmp.path().join("kylver-ipc.sock");
        let display: Display<KylverState> = Display::new()
            .map_err(|e| Failure::assert("display-new", format!("Display::new failed: {e}")))?;
        let mut state = KylverState::new(
            display.handle(),
            "kylver-tear-ipc".to_owned(),
            Size::new(1440, 900),
            false,
            None,
            None,
            None,
        )
        .map_err(|e| Failure::assert("state-new", format!("KylverState::new failed: {e}")))?;
        state.monitor_store = MonitorConfigStore::in_memory();
        let server = IpcServer::bind(socket_path.clone())
            .map_err(|e| Failure::assert("ipc-bind", format!("IpcServer::bind failed: {e}")))?;
        Ok(IpcApp {
            _tmp: tmp,
            socket_path,
            _display: display,
            state,
            server,
            err: None,
        })
    }

    fn act_inner(app: &mut IpcApp, action: IpcAction) -> Result<(), Failure> {
        app.err = None;
        match action {
            IpcAction::AddWindow => {
                if app.state.core.window_order().len() < 4 {
                    let id = app.state.core.allocate_window_id();
                    app.state.dispatch(Action::WindowAdded { id });
                }
            }
            IpcAction::PollServer => {
                let _ = app.server.poll(&mut app.state);
            }
            IpcAction::SendRawLine {
                payload,
                with_newline,
                chunked,
            } => {
                let mut bytes = payload.into_bytes();
                if with_newline {
                    bytes.push(b'\n');
                }
                match Self::roundtrip_bytes(app, &bytes, !with_newline, chunked) {
                    Ok(ControlResponse::Err { .. }) => {}
                    Ok(other) => {
                        app.err = Some((
                            "malformed-returns-err".to_owned(),
                            format!(
                                "expected ControlResponse::Err for invalid payload, got {other:?}"
                            ),
                        ));
                    }
                    Err(e) => {
                        app.err = Some(("raw-roundtrip".to_owned(), e));
                    }
                }
            }
            IpcAction::SendRequest(kind) => {
                let req = match kind.clone() {
                    IpcReqKind::Ping => ControlRequest::Ping,
                    IpcReqKind::Status => ControlRequest::Status,
                    IpcReqKind::SwitchWorkspace(id) => ControlRequest::SwitchWorkspace { id },
                    IpcReqKind::LayoutList => ControlRequest::LayoutList,
                    IpcReqKind::LayoutGet => ControlRequest::LayoutGet,
                    IpcReqKind::LayoutCycle => ControlRequest::LayoutCycle,
                    IpcReqKind::LayoutSetInvalid => ControlRequest::LayoutSet {
                        id: "no.such.layout".to_owned(),
                    },
                    IpcReqKind::LayoutCmdEmpty => ControlRequest::LayoutCommand {
                        command: "   ".to_owned(),
                        args: Default::default(),
                    },
                    IpcReqKind::LayoutCmdValid => ControlRequest::LayoutCommand {
                        command: "noop".to_owned(),
                        args: Default::default(),
                    },
                    IpcReqKind::OverviewOpen => ControlRequest::Overview {
                        action: OverviewAction::Open,
                    },
                    IpcReqKind::OverviewToggle => ControlRequest::Overview {
                        action: OverviewAction::Toggle,
                    },
                    IpcReqKind::OverviewCloseConfirm => ControlRequest::Overview {
                        action: OverviewAction::Close { confirm: true },
                    },
                    IpcReqKind::OverviewCloseCancel => ControlRequest::Overview {
                        action: OverviewAction::Close { confirm: false },
                    },
                    IpcReqKind::OverviewFilter(q) => ControlRequest::Overview {
                        action: OverviewAction::SetFilter { query: q },
                    },
                    IpcReqKind::WindowList => ControlRequest::WindowList,
                    IpcReqKind::WindowFocusMissing => ControlRequest::WindowFocus { id: 99_999 },
                    IpcReqKind::WindowFocusFirst => {
                        let id = app.state.core.window_order().first().map_or(1, |w| w.0);
                        ControlRequest::WindowFocus { id }
                    }
                    IpcReqKind::WindowToggleFloatFocused => {
                        ControlRequest::WindowToggleFloat { id: None }
                    }
                    IpcReqKind::WindowCloseFocused => ControlRequest::WindowClose { id: None },
                    IpcReqKind::ThemeGet => ControlRequest::Theme {
                        command: ThemeCommand::Get,
                    },
                    IpcReqKind::ThemeList => ControlRequest::Theme {
                        command: ThemeCommand::List,
                    },
                    IpcReqKind::ThemeRoundness(p) => ControlRequest::Theme {
                        command: ThemeCommand::Roundness { percent: p },
                    },
                    IpcReqKind::DecorationGet => ControlRequest::Decoration {
                        command: DecorationCommand::Get,
                    },
                    IpcReqKind::DecorationList => ControlRequest::Decoration {
                        command: DecorationCommand::List,
                    },
                    IpcReqKind::WallpaperGet => ControlRequest::Wallpaper {
                        command: WallpaperCommand::Get,
                    },
                    IpcReqKind::WallpaperClear => ControlRequest::Wallpaper {
                        command: WallpaperCommand::Clear,
                    },
                    IpcReqKind::WallpaperInvalidFit => ControlRequest::Wallpaper {
                        command: WallpaperCommand::Set {
                            path: "/tmp/nonexistent.png".to_owned(),
                            fit: Some("bogus-fit".to_owned()),
                        },
                    },
                    IpcReqKind::MonitorList => ControlRequest::Monitor {
                        command: MonitorCommand::List,
                    },
                    IpcReqKind::MonitorGetConnected => ControlRequest::Monitor {
                        command: MonitorCommand::Get {
                            name: app.state.primary_output_info().map(|o| o.name.clone()),
                        },
                    },
                    IpcReqKind::MonitorGetUnknown => ControlRequest::Monitor {
                        command: MonitorCommand::Get {
                            name: Some("HDMI-NOPE-9".to_owned()),
                        },
                    },
                    IpcReqKind::MonitorSetValid => ControlRequest::Monitor {
                        command: MonitorCommand::Set {
                            name: app
                                .state
                                .primary_output_info()
                                .map(|o| o.name.clone())
                                .unwrap_or_default(),
                            width: Some(1920),
                            height: Some(1080),
                            refresh_mhz: Some(120_000),
                            scale_120: Some(150),
                            transform: Some(0),
                            x: Some(0),
                            y: Some(0),
                            mirror_of: Some(String::new()),
                            enabled: None,
                        },
                    },
                    IpcReqKind::MonitorSetSelfMirror => {
                        let name = app
                            .state
                            .primary_output_info()
                            .map(|o| o.name.clone())
                            .unwrap_or_default();
                        ControlRequest::Monitor {
                            command: MonitorCommand::Set {
                                name: name.clone(),
                                width: None,
                                height: None,
                                refresh_mhz: None,
                                scale_120: None,
                                transform: None,
                                x: None,
                                y: None,
                                mirror_of: Some(name),
                                enabled: None,
                            },
                        }
                    }
                    IpcReqKind::ShellList => ControlRequest::ShellList,
                    IpcReqKind::ShellShowDisconnected => ControlRequest::ShellShow {
                        id: "launcher".to_owned(),
                    },
                    IpcReqKind::CaptureStatus => ControlRequest::Capture {
                        action: kylver_protocol::ipc::CaptureAction::Status,
                    },
                };

                let was_overview = app.state.core.is_overview_active();
                let had_focused = app.state.core.focused_window().is_some();
                let mut line = serde_json::to_vec(&req)
                    .map_err(|e| Failure::assert("serialize-req", format!("{e}")))?;
                line.push(b'\n');

                let resp = match Self::roundtrip_bytes(app, &line, false, false) {
                    Ok(r) => r,
                    Err(e) => {
                        app.err = Some(("ipc-roundtrip".to_owned(), e));
                        return Ok(());
                    }
                };

                // Check response invariants per request kind!
                match kind {
                    IpcReqKind::Ping => {
                        if !matches!(resp, ControlResponse::Ok { ref message, .. } if message.as_deref() == Some("pong"))
                        {
                            app.err = Some(("ping-pong".to_owned(), format!("got {resp:?}")));
                        }
                    }
                    IpcReqKind::SwitchWorkspace(id) => {
                        let expected_ws = id.max(1);
                        if !matches!(resp, ControlResponse::Ok { .. })
                            || app.state.core.active_workspace() != expected_ws
                        {
                            app.err = Some((
                                "switch-workspace".to_owned(),
                                format!(
                                    "resp={resp:?} active_ws={} expected={expected_ws}",
                                    app.state.core.active_workspace()
                                ),
                            ));
                        }
                    }
                    IpcReqKind::LayoutSetInvalid
                    | IpcReqKind::LayoutCmdEmpty
                    | IpcReqKind::WindowFocusMissing
                    | IpcReqKind::WallpaperInvalidFit
                    | IpcReqKind::MonitorGetUnknown
                    | IpcReqKind::ShellShowDisconnected => {
                        if !matches!(resp, ControlResponse::Err { .. }) {
                            app.err = Some((
                                "expected-err-response".to_owned(),
                                format!("kind={kind:?} expected Err, got {resp:?}"),
                            ));
                        }
                    }
                    IpcReqKind::OverviewFilter(_) => {
                        let is_ok = matches!(resp, ControlResponse::Ok { .. });
                        if is_ok != was_overview {
                            app.err = Some((
                                "overview-filter-requires-active".to_owned(),
                                format!("was_overview={was_overview} resp={resp:?}"),
                            ));
                        }
                    }
                    IpcReqKind::WindowToggleFloatFocused => {
                        let is_ok = matches!(resp, ControlResponse::Ok { .. });
                        if is_ok != had_focused {
                            app.err = Some((
                                "toggle-float-requires-focus".to_owned(),
                                format!("had_focused={had_focused} resp={resp:?}"),
                            ));
                        }
                    }
                    IpcReqKind::Status => {
                        if !matches!(resp, ControlResponse::Ok { data: Some(_), .. }) {
                            app.err = Some(("status-ok".to_owned(), format!("got {resp:?}")));
                        }
                    }
                    _ => {}
                }
            }
        }
        // Server should never leak active IO after synchronous roundtrips.
        if app.server.has_active_io() {
            app.err = Some((
                "no-leaked-active-io".to_owned(),
                "IpcServer still has active_io after request completion".to_owned(),
            ));
        }
        Ok(())
    }

    fn observe_inner(app: &IpcApp) -> Option<IpcSnap> {
        Some(IpcSnap {
            workspace: app.state.core.active_workspace(),
            window_count: app.state.core.window_order().len(),
            overview_active: app.state.core.is_overview_active(),
            has_active_io: app.server.has_active_io(),
        })
    }
}

impl Host for IpcHost {
    type App = crate::local_box::LocalBox<IpcApp>;
    type Action = IpcAction;
    type Reply = ();
    type Snap = IpcSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<crate::local_box::LocalBox<IpcApp>, Failure> {
        crate::local_box::LocalBox::new(Self::open_inner)
    }

    fn act(
        &self,
        app: &mut crate::local_box::LocalBox<IpcApp>,
        action: IpcAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.exec(move |inner| Self::act_inner(inner, action))
    }

    fn observe(&self, app: &crate::local_box::LocalBox<IpcApp>, _ctx: &HostCtx) -> Option<IpcSnap> {
        app.exec(|inner| Self::observe_inner(inner))
    }
}

pub struct IpcHeadlessTest;

impl Test for IpcHeadlessTest {
    type State = ();
    type Action = IpcAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "ipc-headless".to_owned(),
            description: Some(
                "Unix socket IpcServer framing + headless KylverState ControlRequest dispatch"
                    .to_owned(),
            ),
            max_steps: Some(25),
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

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<IpcAction>> {
        let mut out = Vec::new();
        out.push(Choice::exact(IpcAction::AddWindow).weight(4));
        for req in [
            IpcReqKind::Ping,
            IpcReqKind::Status,
            IpcReqKind::SwitchWorkspace(0),
            IpcReqKind::SwitchWorkspace(1),
            IpcReqKind::SwitchWorkspace(3),
            IpcReqKind::LayoutList,
            IpcReqKind::LayoutGet,
            IpcReqKind::LayoutCycle,
            IpcReqKind::LayoutSetInvalid,
            IpcReqKind::LayoutCmdEmpty,
            IpcReqKind::LayoutCmdValid,
            IpcReqKind::OverviewOpen,
            IpcReqKind::OverviewToggle,
            IpcReqKind::OverviewCloseConfirm,
            IpcReqKind::OverviewCloseCancel,
            IpcReqKind::OverviewFilter("term".to_owned()),
            IpcReqKind::OverviewFilter(String::new()),
            IpcReqKind::WindowList,
            IpcReqKind::WindowFocusMissing,
            IpcReqKind::WindowFocusFirst,
            IpcReqKind::WindowToggleFloatFocused,
            IpcReqKind::WindowCloseFocused,
            IpcReqKind::ThemeGet,
            IpcReqKind::ThemeList,
            IpcReqKind::ThemeRoundness(0),
            IpcReqKind::ThemeRoundness(150),
            IpcReqKind::ThemeRoundness(999),
            IpcReqKind::DecorationGet,
            IpcReqKind::DecorationList,
            IpcReqKind::WallpaperGet,
            IpcReqKind::WallpaperClear,
            IpcReqKind::WallpaperInvalidFit,
            IpcReqKind::MonitorList,
            IpcReqKind::MonitorGetConnected,
            IpcReqKind::MonitorGetUnknown,
            IpcReqKind::MonitorSetValid,
            IpcReqKind::ShellList,
            IpcReqKind::ShellShowDisconnected,
            IpcReqKind::CaptureStatus,
        ] {
            out.push(Choice::exact(IpcAction::SendRequest(req)));
        }
        out.push(Choice::exact(IpcAction::SendRawLine {
            payload: "{not json".to_owned(),
            with_newline: true,
            chunked: false,
        }));
        out.push(Choice::exact(IpcAction::SendRawLine {
            payload: "{\"cmd\":\"does_not_exist\"}".to_owned(),
            with_newline: false,
            chunked: true,
        }));
        out.push(Choice::exact(IpcAction::PollServer));
        out
    }

    fn act(&self, w: &mut World<'_, ()>, action: IpcAction) -> Result<(), Failure> {
        w.send("ipc", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let err = w
            .app::<crate::local_box::LocalBox<IpcApp>>("ipc")
            .exec(|app| app.err.clone());
        if let Some((name, msg)) = err {
            return Err(Failure::assert(name, msg));
        }
        Ok(())
    }
}
