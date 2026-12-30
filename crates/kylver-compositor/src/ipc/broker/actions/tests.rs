// SPDX-License-Identifier: MIT

mod desktop;
mod input;

use std::num::NonZeroU64;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use kylver_core::{Action, OutputId, Size, WindowId};
use kylver_protocol::automation::ErrorCode;
use kylver_protocol::ipc::{ControlRequest, OutputSummary};
use kylver_protocol::wayland::client::{
    kylver_shell_manager_v1::{
        self, KylverShellManagerV1, PanelLayer as ClientLayer, PanelRole as ClientRole,
    },
    kylver_shell_panel_v1::KylverShellPanelV1,
};
use smithay::reexports::wayland_server::{Display, Resource, protocol::wl_surface::WlSurface};
use wayland_client::protocol::{
    wl_buffer::WlBuffer,
    wl_compositor::WlCompositor,
    wl_keyboard::{self, WlKeyboard},
    wl_pointer::{self, WlPointer},
    wl_registry::{self, WlRegistry},
    wl_seat::{self, WlSeat},
    wl_shm::WlShm,
    wl_shm_pool::WlShmPool,
    wl_surface::WlSurface as ClientSurface,
};
use wayland_client::{
    Connection, EventQueue, QueueHandle, WEnum, delegate_dispatch, delegate_noop,
};
use wayland_protocols::xdg::dialog::v1::client::{
    xdg_dialog_v1::XdgDialogV1, xdg_wm_dialog_v1::XdgWmDialogV1,
};
use wayland_protocols::xdg::shell::client::{
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::{self, XdgToplevel},
    xdg_wm_base::{self, XdgWmBase},
};

use super::*;
use crate::shell_protocol::test_client::{HandleEvent, TestDispatch};
use crate::state::{ClientState, KylverState};

#[derive(Default)]
struct AppClient {
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    wm_base: Option<XdgWmBase>,
    wm_dialog: Option<XdgWmDialogV1>,
    seat: Option<WlSeat>,
    keyboard: Option<WlKeyboard>,
    pointer: Option<WlPointer>,
    keys: Vec<(u32, u32)>,
    modifiers: Vec<(u32, u32, u32, u32)>,
    pointer_motions: Vec<(f64, f64)>,
    pointer_buttons: Vec<(u32, u32)>,
    pointer_axes: Vec<(u32, f64)>,
    close_requests: usize,
}

delegate_dispatch!(AppClient: [WlRegistry: ()] => TestDispatch);
delegate_dispatch!(AppClient: [XdgWmBase: ()] => TestDispatch);
delegate_dispatch!(AppClient: [XdgSurface: ()] => TestDispatch);
delegate_dispatch!(AppClient: [XdgToplevel: ()] => TestDispatch);
delegate_dispatch!(AppClient: [WlSeat: ()] => TestDispatch);
delegate_dispatch!(AppClient: [WlKeyboard: ()] => TestDispatch);
delegate_dispatch!(AppClient: [WlPointer: ()] => TestDispatch);

impl HandleEvent<WlRegistry> for AppClient {
    fn handle(
        &mut self,
        event: wl_registry::Event,
        (): &(),
        (registry, qh): (&WlRegistry, &QueueHandle<Self>),
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => {
                    self.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "wl_shm" => self.shm = Some(registry.bind(name, version.min(1), qh, ())),
                "xdg_wm_base" => {
                    self.wm_base = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "xdg_wm_dialog_v1" => {
                    self.wm_dialog = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wl_seat" => self.seat = Some(registry.bind(name, version.min(8), qh, ())),
                _ => {}
            }
        }
    }
}

impl HandleEvent<XdgWmBase> for AppClient {
    fn handle(
        &mut self,
        event: xdg_wm_base::Event,
        (): &(),
        (wm, _): (&XdgWmBase, &QueueHandle<Self>),
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm.pong(serial);
        }
    }
}

impl HandleEvent<XdgSurface> for AppClient {
    fn handle(
        &mut self,
        event: xdg_surface::Event,
        (): &(),
        (surface, _): (&XdgSurface, &QueueHandle<Self>),
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            surface.ack_configure(serial);
        }
    }
}

impl HandleEvent<XdgToplevel> for AppClient {
    fn handle(
        &mut self,
        event: xdg_toplevel::Event,
        (): &(),
        _: (&XdgToplevel, &QueueHandle<Self>),
    ) {
        if matches!(event, xdg_toplevel::Event::Close) {
            self.close_requests += 1;
        }
    }
}

impl HandleEvent<WlSeat> for AppClient {
    fn handle(
        &mut self,
        event: wl_seat::Event,
        (): &(),
        (seat, qh): (&WlSeat, &QueueHandle<Self>),
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        {
            if caps.contains(wl_seat::Capability::Keyboard) && self.keyboard.is_none() {
                self.keyboard = Some(seat.get_keyboard(qh, ()));
            }
            if caps.contains(wl_seat::Capability::Pointer) && self.pointer.is_none() {
                self.pointer = Some(seat.get_pointer(qh, ()));
            }
        }
    }
}

impl HandleEvent<WlKeyboard> for AppClient {
    fn handle(&mut self, event: wl_keyboard::Event, (): &(), _: (&WlKeyboard, &QueueHandle<Self>)) {
        match event {
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(key_state),
                ..
            } => self.keys.push((key, u32::from(key_state))),
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => self
                .modifiers
                .push((mods_depressed, mods_latched, mods_locked, group)),
            _ => {}
        }
    }
}

impl HandleEvent<WlPointer> for AppClient {
    fn handle(&mut self, event: wl_pointer::Event, (): &(), _: (&WlPointer, &QueueHandle<Self>)) {
        match event {
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => self.pointer_motions.push((surface_x, surface_y)),
            wl_pointer::Event::Button {
                button,
                state: WEnum::Value(btn_state),
                ..
            } => self.pointer_buttons.push((button, u32::from(btn_state))),
            wl_pointer::Event::Axis {
                axis: WEnum::Value(axis),
                value,
                ..
            } => self.pointer_axes.push((u32::from(axis), value)),
            _ => {}
        }
    }
}

delegate_noop!(AppClient: ignore WlCompositor);
delegate_noop!(AppClient: ignore WlShm);
delegate_noop!(AppClient: ignore WlShmPool);
delegate_noop!(AppClient: ignore WlBuffer);
delegate_noop!(AppClient: ignore ClientSurface);
delegate_noop!(AppClient: ignore XdgWmDialogV1);
delegate_noop!(AppClient: ignore XdgDialogV1);

#[derive(Default)]
struct ShellClient {
    compositor: Option<WlCompositor>,
    manager: Option<KylverShellManagerV1>,
    launcher_commands: Vec<(String, String)>,
}

delegate_dispatch!(ShellClient: [WlRegistry: ()] => TestDispatch);
delegate_dispatch!(ShellClient: [KylverShellManagerV1: ()] => TestDispatch);

impl HandleEvent<WlRegistry> for ShellClient {
    fn handle(
        &mut self,
        event: wl_registry::Event,
        (): &(),
        (registry, qh): (&WlRegistry, &QueueHandle<Self>),
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => {
                    self.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "kylver_shell_manager_v1" => {
                    self.manager = Some(registry.bind(name, version.min(14), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl HandleEvent<KylverShellManagerV1> for ShellClient {
    fn handle(
        &mut self,
        event: kylver_shell_manager_v1::Event,
        (): &(),
        _: (&KylverShellManagerV1, &QueueHandle<Self>),
    ) {
        if let kylver_shell_manager_v1::Event::LauncherCommand { action, route } = event {
            self.launcher_commands.push((action, route));
        }
    }
}

delegate_noop!(ShellClient: ignore WlCompositor);
delegate_noop!(ShellClient: ignore ClientSurface);
delegate_noop!(ShellClient: ignore KylverShellPanelV1);

struct WindowHandle {
    id: WindowId,
    server_surface: WlSurface,
    _client_surface: ClientSurface,
    _xdg_surface: XdgSurface,
    toplevel: XdgToplevel,
    _buffer: WlBuffer,
    _pool: WlShmPool,
    _file: std::fs::File,
}

struct Fixture {
    display: Display<KylverState>,
    state: KylverState,
    app_conn: Connection,
    app_eq: EventQueue<AppClient>,
    app: AppClient,
    shell: Option<(Connection, EventQueue<ShellClient>, ShellClient)>,
    channels: ActionChannel,
}

struct PanelSpec<'a> {
    key: &'a str,
    role: ClientRole,
    layer: ClientLayer,
    protected: bool,
    rect: (i32, i32, u32, u32),
}

struct TargetGrantMeta {
    kind: TargetWindowKind,
    surface_id: smithay::reexports::wayland_server::backend::ObjectId,
    output_id: OutputId,
    output_epoch: u64,
    structural_revision: u64,
    content_seq: u64,
}

fn pump_client_queue<T>(conn: &Connection, eq: &mut EventQueue<T>, state: &mut T) {
    for _ in 0..16 {
        let _ = eq.dispatch_pending(state);
        let read_more = conn
            .prepare_read()
            .is_some_and(|guard| matches!(guard.read(), Ok(n) if n > 0));
        let _ = eq.dispatch_pending(state);
        if !read_more {
            break;
        }
    }
}

impl Fixture {
    fn new(name: &str) -> Self {
        let display: Display<KylverState> = Display::new().expect("display");
        let layouts_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
        let mut state = KylverState::new(
            display.handle(),
            name.to_owned(),
            Size::new(1280, 720),
            false,
            Some(&layouts_dir),
            None,
            None,
        )
        .expect("state");
        state.headless_mode = true;
        let (srv, cli) = UnixStream::pair().expect("pair");
        display
            .handle()
            .insert_client(srv, Arc::new(ClientState::default()))
            .expect("insert app client");
        let app_conn = Connection::from_socket(cli).expect("conn");
        let app_eq = app_conn.new_event_queue::<AppClient>();
        let qh = app_eq.handle();
        let _reg = app_conn.display().get_registry(&qh, ());
        let mut fixture = Self {
            display,
            state,
            app_conn,
            app_eq,
            app: AppClient::default(),
            shell: None,
            channels: ActionChannel::default(),
        };
        fixture.pump(4);
        fixture
    }

    fn connect_shell(&mut self) {
        let (srv, cli) = UnixStream::pair().expect("shell pair");
        self.display
            .handle()
            .insert_client(srv, Arc::new(ClientState::trusted_shell()))
            .expect("insert shell client");
        let conn = Connection::from_socket(cli).expect("shell conn");
        let eq = conn.new_event_queue::<ShellClient>();
        let qh = eq.handle();
        let _reg = conn.display().get_registry(&qh, ());
        self.shell = Some((conn, eq, ShellClient::default()));
        self.pump(4);
    }

    fn mount_panel(&mut self, spec: PanelSpec<'_>) -> KylverShellPanelV1 {
        if self.shell.is_none() {
            self.connect_shell();
        }
        let (_, eq, client) = self.shell.as_ref().expect("shell");
        let qh = eq.handle();
        let surf = client
            .compositor
            .as_ref()
            .expect("comp")
            .create_surface(&qh, ());
        let panel = client.manager.as_ref().expect("manager").create_panel(
            &surf,
            None,
            spec.role,
            spec.layer,
            spec.key.to_owned(),
            &qh,
            (),
        );
        panel.set_geometry(spec.rect.0, spec.rect.1, spec.rect.2, spec.rect.3);
        if spec.protected {
            panel.set_protected(1);
        }
        panel.set_visible(1);
        self.pump(4);
        panel
    }

    fn pump(&mut self, rounds: usize) {
        for _ in 0..rounds {
            let _ = self.app_conn.flush();
            if let Some((conn, _, _)) = &self.shell {
                let _ = conn.flush();
            }
            self.display
                .dispatch_clients(&mut self.state)
                .expect("dispatch");
            self.display.flush_clients().expect("flush");
            pump_client_queue(&self.app_conn, &mut self.app_eq, &mut self.app);
            if let Some((conn, eq, client)) = &mut self.shell {
                pump_client_queue(conn, eq, client);
            }
        }
    }

    fn map_window(&mut self, app_id: &str, width: i32, height: i32) -> WindowHandle {
        let qh = self.app_eq.handle();
        let comp = self.app.compositor.as_ref().expect("compositor").clone();
        let wm = self.app.wm_base.as_ref().expect("wm_base").clone();
        let shm = self.app.shm.as_ref().expect("shm").clone();
        let client_surface = comp.create_surface(&qh, ());
        let xdg_surface = wm.get_xdg_surface(&client_surface, &qh, ());
        let toplevel = xdg_surface.get_toplevel(&qh, ());
        toplevel.set_app_id(app_id.to_owned());
        toplevel.set_title(format!("title-{app_id}"));
        client_surface.commit();
        self.pump(4);

        let size = (width * height * 4) as usize;
        let file = tempfile::tempfile().expect("shm file");
        file.set_len(size as u64).expect("set len");
        let pool = shm.create_pool(file.as_fd(), size as i32, &qh, ());
        let buffer = pool.create_buffer(
            0,
            width,
            height,
            width * 4,
            wayland_client::protocol::wl_shm::Format::Argb8888,
            &qh,
            (),
        );
        client_surface.attach(Some(&buffer), 0, 0);
        client_surface.damage_buffer(0, 0, width, height);
        client_surface.commit();
        self.pump(6);

        let id = self
            .state
            .find_window_by_app_id(app_id)
            .expect("mapped window");
        let server_surface = self.state.windows[&id].wl_surface().expect("wl_surface");
        self.settle();
        WindowHandle {
            id,
            server_surface,
            _client_surface: client_surface,
            _xdg_surface: xdg_surface,
            toplevel,
            _buffer: buffer,
            _pool: pool,
            _file: file,
        }
    }

    fn map_modal(&mut self, app_id: &str, parent: &WindowHandle) -> (WindowHandle, XdgDialogV1) {
        let win = self.map_window(app_id, 300, 200);
        win.toplevel.set_parent(Some(&parent.toplevel));
        let wm_dialog = self.app.wm_dialog.as_ref().expect("xdg_wm_dialog_v1");
        let dialog = wm_dialog.get_xdg_dialog(&win.toplevel, &self.app_eq.handle(), ());
        dialog.set_modal();
        self.pump(6);
        self.settle();
        (win, dialog)
    }

    fn settle(&mut self) {
        let now = self.state.last_tick;
        for frame in 1..=60 {
            self.state
                .tick_animations_at(now + Duration::from_millis(16 * frame));
        }
    }

    fn add_second_output(&mut self, name: &str) -> OutputId {
        let id = self.state.add_output(OutputSummary {
            name: name.to_owned(),
            width: 1280,
            height: 720,
            refresh_mhz: 60_000,
            scale_120: 120,
            x: 1280,
            y: 0,
            ..OutputSummary::default()
        });
        self.state.bump_structure();
        id
    }

    fn primary_output(&self) -> OutputId {
        self.state.core.focused_output()
    }

    fn target_grant_meta(&self, window: WindowId) -> TargetGrantMeta {
        let (kind, surface_id, content_seq) =
            capture_target_kind(&self.state, window).expect("target");
        TargetGrantMeta {
            kind,
            surface_id,
            output_id: self.state.core.output_for_window(window).expect("output"),
            output_epoch: u64::from(self.state.output_management.serial()),
            structural_revision: self.state.structural_revision,
            content_seq,
        }
    }

    fn grant_window(&mut self, window: WindowId) {
        let meta = self.target_grant_meta(window);
        self.channels.grant_window_manage(WindowManageGrant {
            grant: NonZeroU64::MIN,
            window,
            surface_id: meta.surface_id,
            structural_revision: meta.structural_revision,
            output_id: meta.output_id,
            output_epoch: meta.output_epoch,
            expected_focus: self.state.core.focused_window(),
            kind: meta.kind,
            deadline: Instant::now() + Duration::from_secs(10),
        });
    }

    fn grant_desktop(&mut self, allowed_outputs: Vec<OutputId>) {
        self.channels.grant_desktop_manage(DesktopManageGrant {
            grant: NonZeroU64::new(2).expect("nonzero"),
            structural_revision: self.state.structural_revision,
            output_epoch: u64::from(self.state.output_management.serial()),
            allowed_outputs,
            deadline: Instant::now() + Duration::from_secs(10),
        });
    }

    fn grant_input(&mut self, window: WindowId, pin_frame: bool) {
        let meta = self.target_grant_meta(window);
        self.channels.grant_input_perform(InputPerformGrant {
            grant: NonZeroU64::new(3).expect("nonzero"),
            window,
            surface_id: meta.surface_id,
            kind: meta.kind,
            structural_revision: meta.structural_revision,
            output_id: meta.output_id,
            output_epoch: meta.output_epoch,
            expected_content_seq: pin_frame.then_some(meta.content_seq),
            deadline: Instant::now() + Duration::from_secs(10),
        });
    }
}

use std::os::fd::AsFd;

#[test]
fn default_channel_is_zero_grant_and_never_on_control_socket() {
    let mut f = Fixture::new("broker-actions-zero-grant");
    let win = f.map_window("zero.app", 640, 480);
    assert!(!f.channels.has_grants());
    assert!(!f.channels.needs_poll());
    assert!(!f.channels.active());

    assert_eq!(
        f.channels
            .handle_window_manage(
                &mut f.state,
                WindowManageRequest::Focus {
                    window: Some(win.id)
                }
            )
            .expect_err("denied")
            .code,
        ErrorCode::Denied
    );
    assert_eq!(
        f.channels
            .handle_desktop_manage(&mut f.state, DesktopManageRequest::OverviewOpen)
            .expect_err("denied")
            .code,
        ErrorCode::Denied
    );
    assert_eq!(
        f.channels
            .handle_input_perform(
                &mut f.state,
                InputPerformRequest {
                    route: None,
                    events: vec![kylver_protocol::automation::command::Event::Text {
                        text: "a".into()
                    }],
                },
                || true,
            )
            .expect_err("denied")
            .code,
        ErrorCode::Denied
    );

    // Ordinary control socket JSON must never accept broker-action operations.
    for raw in [
        r#"{"op":"window.manage","action":"focus","window":1}"#,
        r#"{"op":"desktop.manage","action":"overview.open"}"#,
        r#"{"op":"input.perform","events":[{"text":"a"}]}"#,
    ] {
        assert!(serde_json::from_str::<ControlRequest>(raw).is_err());
    }
}

fn run_wm(f: &mut Fixture, win: WindowId, req: WindowManageRequest) -> ActionReply {
    f.grant_window(win);
    f.channels
        .handle_window_manage(&mut f.state, req)
        .expect("window manage")
}

#[test]
fn window_manage_executes_focus_float_workspace_and_output() {
    let mut f = Fixture::new("broker-actions-wm-layout");
    let first = f.map_window("wm.first", 640, 480);
    let primary = f.primary_output();
    let secondary = f.add_second_output("DP-2");
    let _ = f.state.focus_window(first.id);
    f.settle();

    let focused = run_wm(
        &mut f,
        first.id,
        WindowManageRequest::Focus {
            window: Some(first.id),
        },
    );
    assert_eq!(focused.window_id, Some(first.id.0));
    let toggled = run_wm(
        &mut f,
        first.id,
        WindowManageRequest::ToggleFloat {
            window: Some(first.id),
        },
    );
    assert_eq!(toggled.floating, Some(true));
    let moved_ws = run_wm(
        &mut f,
        first.id,
        WindowManageRequest::MoveWorkspace {
            window: Some(first.id),
            workspace: Some(3),
        },
    );
    assert_eq!(moved_ws.workspace, Some(3));
    let moved_out = run_wm(
        &mut f,
        first.id,
        WindowManageRequest::MoveOutput {
            window: Some(first.id),
            output: Some(secondary),
        },
    );
    assert_eq!(moved_out.output_id, Some(u64::from(secondary.0)));
    assert_ne!(primary, secondary);
}

#[test]
fn window_manage_executes_stash_unstash_and_close() {
    let mut f = Fixture::new("broker-actions-wm-life");
    let first = f.map_window("wm.stash", 640, 480);
    let second = f.map_window("wm.close", 640, 480);
    let _ = f.state.focus_window(first.id);
    f.settle();

    let stashed = run_wm(
        &mut f,
        first.id,
        WindowManageRequest::Stash {
            window: Some(first.id),
        },
    );
    assert_eq!(stashed.stashed, Some(true));
    let unstashed = run_wm(
        &mut f,
        first.id,
        WindowManageRequest::Unstash {
            window: Some(first.id),
            workspace: Some(2),
        },
    );
    assert_eq!(unstashed.stashed, Some(false));
    assert_eq!(unstashed.workspace, Some(2));
    let closed = run_wm(
        &mut f,
        second.id,
        WindowManageRequest::Close {
            window: Some(second.id),
        },
    );
    assert!(closed.close_requested);
    f.pump(4);
    assert_eq!(f.app.close_requests, 1);
}

#[test]
fn window_manage_rejects_omitted_ids_wrong_target_and_invalid_outputs() {
    let mut f = Fixture::new("broker-actions-wm-invalid");
    let first = f.map_window("wm.inv1", 640, 480);
    let second = f.map_window("wm.inv2", 640, 480);
    f.grant_window(first.id);

    let cases = [
        (
            WindowManageRequest::Focus { window: None },
            ErrorCode::InvalidArgument,
        ),
        (
            WindowManageRequest::Focus {
                window: Some(second.id),
            },
            ErrorCode::Denied,
        ),
        (
            WindowManageRequest::MoveWorkspace {
                window: Some(first.id),
                workspace: None,
            },
            ErrorCode::InvalidArgument,
        ),
        (
            WindowManageRequest::MoveWorkspace {
                window: Some(first.id),
                workspace: Some(0),
            },
            ErrorCode::InvalidArgument,
        ),
        (
            WindowManageRequest::MoveOutput {
                window: Some(first.id),
                output: None,
            },
            ErrorCode::InvalidArgument,
        ),
        (
            WindowManageRequest::MoveOutput {
                window: Some(first.id),
                output: Some(OutputId(999)),
            },
            ErrorCode::NotFound,
        ),
    ];
    for (req, expected) in cases {
        assert_eq!(
            f.channels
                .handle_window_manage(&mut f.state, req)
                .expect_err("must reject")
                .code,
            expected
        );
    }
}

#[test]
fn window_manage_enforces_grant_separation() {
    let mut f = Fixture::new("broker-actions-wm-sep");
    let parent = f.map_window("wm.sep", 640, 480);
    let _ = f.state.focus_window(parent.id);
    f.grant_window(parent.id);

    assert_eq!(
        f.channels
            .handle_desktop_manage(&mut f.state, DesktopManageRequest::OverviewOpen)
            .expect_err("wrong grant")
            .code,
        ErrorCode::Denied
    );
    let req = InputPerformRequest {
        route: None,
        events: vec![kylver_protocol::automation::command::Event::Text { text: "x".into() }],
    };
    assert_eq!(
        f.channels
            .handle_input_perform(&mut f.state, req, || true)
            .expect_err("wrong grant")
            .code,
        ErrorCode::Denied
    );
}

#[test]
fn window_manage_rejects_replaced_stale_and_focus_changed() {
    let mut f = Fixture::new("broker-actions-wm-stale");
    let parent = f.map_window("wm.parent", 640, 480);
    let other = f.map_window("wm.other", 640, 480);
    let _ = f.state.focus_window(parent.id);
    let toggle = || WindowManageRequest::ToggleFloat {
        window: Some(parent.id),
    };

    f.grant_window(parent.id);
    let mut replaced = f.channels.window_manage.clone().expect("grant");
    replaced.surface_id = other.server_surface.id();
    f.channels.grant_window_manage(replaced);
    assert_eq!(
        f.channels
            .handle_window_manage(&mut f.state, toggle())
            .expect_err("replaced")
            .code,
        ErrorCode::StaleTarget
    );

    f.grant_window(parent.id);
    f.state.bump_structure();
    assert_eq!(
        f.channels
            .handle_window_manage(&mut f.state, toggle())
            .expect_err("stale")
            .code,
        ErrorCode::StaleTarget
    );

    f.grant_window(parent.id);
    let mut focus_grant = f.channels.window_manage.clone().expect("grant");
    focus_grant.expected_focus = Some(other.id);
    f.channels.grant_window_manage(focus_grant);
    assert_eq!(
        f.channels
            .handle_window_manage(&mut f.state, toggle())
            .expect_err("focus")
            .code,
        ErrorCode::StaleTarget
    );
}

#[test]
fn window_manage_rejects_modal_protected_and_lock() {
    let mut f = Fixture::new("broker-actions-wm-guards");
    let parent = f.map_window("wm.parent", 640, 480);
    let _ = f.state.focus_window(parent.id);
    let (_modal, _dialog) = f.map_modal("wm.modal", &parent);
    let _ = f.state.focus_window(parent.id);
    f.grant_window(parent.id);
    assert_eq!(
        f.channels
            .handle_window_manage(
                &mut f.state,
                WindowManageRequest::ToggleFloat {
                    window: Some(parent.id),
                },
            )
            .expect_err("modal blocked")
            .code,
        ErrorCode::Blocked
    );

    let panel = f.mount_panel(PanelSpec {
        key: "secret-prompt",
        role: ClientRole::Modal,
        layer: ClientLayer::Overlay,
        protected: true,
        rect: (0, 0, 400, 300),
    });
    f.grant_window(parent.id);
    assert_eq!(
        f.channels
            .handle_window_manage(
                &mut f.state,
                WindowManageRequest::Focus {
                    window: Some(parent.id),
                },
            )
            .expect_err("protected panel")
            .code,
        ErrorCode::ProtectedSurface
    );
    panel.set_visible(0);
    f.pump(4);

    f.state.dispatch(Action::LockSession);
    f.grant_window(parent.id);
    assert_eq!(
        f.channels
            .handle_window_manage(
                &mut f.state,
                WindowManageRequest::Focus {
                    window: Some(parent.id),
                },
            )
            .expect_err("locked")
            .code,
        ErrorCode::SessionLocked
    );
}
