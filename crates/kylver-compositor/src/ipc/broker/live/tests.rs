// SPDX-License-Identifier: MIT

mod actions;
mod lifecycle;

use std::io::BufReader;
use std::num::NonZeroU64;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use kylver_core::Size;
use kylver_core::WindowId;
use kylver_protocol::automation::{read_frame, write_frame};
use kylver_protocol::ipc::broker::live::{
    LIVE_ALLOWED_CAPABILITIES, LIVE_FRAME_BYTES, LIVE_PROTOCOL_VERSION, LiveEvent, LiveRequest,
    path as live_path, send_live_request_with_fd,
};
use kylver_protocol::wayland::client::{
    kylver_shell_manager_v1::{
        KylverShellManagerV1, PanelLayer as ClientLayer, PanelRole as ClientRole,
    },
    kylver_shell_panel_v1::KylverShellPanelV1,
};
use smithay::reexports::wayland_server::Display;
use tempfile::TempDir;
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

use crate::ipc::IpcServer;
use crate::shell_protocol::test_client::{HandleEvent, TestDispatch};
use crate::state::{ClientState, KylverState};

#[derive(Default)]
struct TestApp {
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    wm_base: Option<XdgWmBase>,
    wm_dialog: Option<XdgWmDialogV1>,
    seat: Option<WlSeat>,
    keyboard: Option<WlKeyboard>,
    pointer: Option<WlPointer>,
    keys: Vec<(u32, u32)>,
    pointer_buttons: Vec<(u32, u32)>,
}

delegate_dispatch!(TestApp: [WlRegistry: ()] => TestDispatch);
delegate_dispatch!(TestApp: [XdgWmBase: ()] => TestDispatch);
delegate_dispatch!(TestApp: [XdgSurface: ()] => TestDispatch);
delegate_dispatch!(TestApp: [XdgToplevel: ()] => TestDispatch);
delegate_dispatch!(TestApp: [WlSeat: ()] => TestDispatch);
delegate_dispatch!(TestApp: [WlKeyboard: ()] => TestDispatch);
delegate_dispatch!(TestApp: [WlPointer: ()] => TestDispatch);

impl HandleEvent<WlRegistry> for TestApp {
    fn handle(
        &mut self,
        event: wl_registry::Event,
        (): &(),
        (registry, qh): (&WlRegistry, &QueueHandle<Self>),
    ) {
        let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        else {
            return;
        };
        match interface.as_str() {
            "wl_compositor" => self.compositor = Some(registry.bind(name, version.min(6), qh, ())),
            "wl_shm" => self.shm = Some(registry.bind(name, version.min(1), qh, ())),
            "xdg_wm_base" => self.wm_base = Some(registry.bind(name, version.min(6), qh, ())),
            "xdg_wm_dialog_v1" => {
                self.wm_dialog = Some(registry.bind(name, version.min(1), qh, ()));
            }
            "wl_seat" => self.seat = Some(registry.bind(name, version.min(8), qh, ())),
            _ => {}
        }
    }
}

macro_rules! delegate_simple_event {
    ($ty:ty, $pat:pat => |$target:ident| $body:expr) => {
        impl HandleEvent<$ty> for TestApp {
            fn handle(
                &mut self,
                event: <$ty as wayland_client::Proxy>::Event,
                (): &(),
                ($target, _): (&$ty, &QueueHandle<Self>),
            ) {
                if let $pat = event {
                    $body;
                }
            }
        }
    };
}

delegate_simple_event!(XdgWmBase, xdg_wm_base::Event::Ping { serial } => |wm| wm.pong(serial));
delegate_simple_event!(XdgSurface, xdg_surface::Event::Configure { serial } => |surf| surf.ack_configure(serial));

impl HandleEvent<XdgToplevel> for TestApp {
    fn handle(
        &mut self,
        _event: xdg_toplevel::Event,
        (): &(),
        _: (&XdgToplevel, &QueueHandle<Self>),
    ) {
    }
}

impl HandleEvent<WlSeat> for TestApp {
    fn handle(
        &mut self,
        event: wl_seat::Event,
        (): &(),
        (seat, qh): (&WlSeat, &QueueHandle<Self>),
    ) {
        let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        else {
            return;
        };
        if caps.contains(wl_seat::Capability::Keyboard) && self.keyboard.is_none() {
            self.keyboard = Some(seat.get_keyboard(qh, ()));
        }
        if caps.contains(wl_seat::Capability::Pointer) && self.pointer.is_none() {
            self.pointer = Some(seat.get_pointer(qh, ()));
        }
    }
}

fn record_ev(list: &mut Vec<(u32, u32)>, code: u32, state: WEnum<impl Into<u32>>) {
    if let WEnum::Value(value) = state {
        list.push((code, value.into()));
    }
}

macro_rules! delegate_input_event {
    ($ty:ty, $field:ident, $pat:pat => ($code:expr, $state:expr)) => {
        impl HandleEvent<$ty> for TestApp {
            fn handle(
                &mut self,
                event: <$ty as wayland_client::Proxy>::Event,
                (): &(),
                _: (&$ty, &QueueHandle<Self>),
            ) {
                if let $pat = event {
                    record_ev(&mut self.$field, $code, $state);
                }
            }
        }
    };
}

delegate_input_event!(WlKeyboard, keys, wl_keyboard::Event::Key { key, state, .. } => (key, state));
delegate_input_event!(WlPointer, pointer_buttons, wl_pointer::Event::Button { button, state, .. } => (button, state));

delegate_noop!(TestApp: ignore WlCompositor);
delegate_noop!(TestApp: ignore WlShm);
delegate_noop!(TestApp: ignore WlShmPool);
delegate_noop!(TestApp: ignore WlBuffer);
delegate_noop!(TestApp: ignore ClientSurface);
delegate_noop!(TestApp: ignore XdgWmDialogV1);
delegate_noop!(TestApp: ignore XdgDialogV1);

#[derive(Default)]
struct TestShell {
    compositor: Option<WlCompositor>,
    manager: Option<KylverShellManagerV1>,
}

delegate_dispatch!(TestShell: [WlRegistry: ()] => TestDispatch);

impl HandleEvent<WlRegistry> for TestShell {
    fn handle(
        &mut self,
        event: wl_registry::Event,
        (): &(),
        (registry, qh): (&WlRegistry, &QueueHandle<Self>),
    ) {
        let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        else {
            return;
        };
        match interface.as_str() {
            "wl_compositor" => self.compositor = Some(registry.bind(name, version.min(6), qh, ())),
            "kylver_shell_manager_v1" => {
                self.manager = Some(registry.bind(name, version.min(14), qh, ()));
            }
            _ => {}
        }
    }
}

delegate_noop!(TestShell: ignore WlCompositor);
delegate_noop!(TestShell: ignore ClientSurface);
delegate_noop!(TestShell: ignore KylverShellManagerV1);
delegate_noop!(TestShell: ignore KylverShellPanelV1);

struct MappedWindow {
    id: WindowId,
    _surface: ClientSurface,
    _xdg_surface: XdgSurface,
    toplevel: XdgToplevel,
    _buffer: WlBuffer,
    _pool: WlShmPool,
    _file: std::fs::File,
}

struct LiveHarness {
    _dir: TempDir,
    display: Display<KylverState>,
    state: KylverState,
    server: IpcServer,
    app_conn: Connection,
    app_eq: EventQueue<TestApp>,
    app: TestApp,
    shell: Option<(Connection, EventQueue<TestShell>, TestShell)>,
}

fn pump_queue<T>(conn: &Connection, eq: &mut EventQueue<T>, target: &mut T) {
    let _ = eq.dispatch_pending(target);
    if let Some(guard) = conn.prepare_read() {
        let _ = guard.read();
    }
    let _ = eq.dispatch_pending(target);
}

fn attach_shm_buffer(
    app: &TestApp,
    qh: &QueueHandle<TestApp>,
    surface: &ClientSurface,
    (width, height): (i32, i32),
) -> (WlBuffer, WlShmPool, std::fs::File) {
    let shm = app.shm.as_ref().expect("shm");
    let size = (width * height * 4) as usize;
    let file = tempfile::tempfile().expect("shm file");
    file.set_len(size as u64).expect("set_len");
    let pool = shm.create_pool(file.as_fd(), size as i32, qh, ());
    let buffer = pool.create_buffer(
        0,
        width,
        height,
        width * 4,
        wayland_client::protocol::wl_shm::Format::Argb8888,
        qh,
        (),
    );
    surface.attach(Some(&buffer), 0, 0);
    surface.damage_buffer(0, 0, width, height);
    surface.commit();
    (buffer, pool, file)
}

impl LiveHarness {
    fn new(name: &str) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let exe = std::env::current_exe().expect("current_exe");
        let display: Display<KylverState> = Display::new().expect("display");
        let layouts_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
        let state = KylverState::new(
            display.handle(),
            name.to_owned(),
            Size::new(1280, 720),
            false,
            Some(&layouts_dir),
            None,
            None,
        )
        .expect("state");
        let server =
            IpcServer::bind_with_broker(dir.path().join("control"), Some(&exe)).expect("bind");
        let (srv, cli) = UnixStream::pair().expect("app pair");
        display
            .handle()
            .insert_client(srv, Arc::new(ClientState::default()))
            .expect("insert app");
        let app_conn = Connection::from_socket(cli).expect("conn");
        let app_eq = app_conn.new_event_queue::<TestApp>();
        let _reg = app_conn.display().get_registry(&app_eq.handle(), ());
        let mut harness = Self {
            _dir: dir,
            display,
            state,
            server,
            app_conn,
            app_eq,
            app: TestApp::default(),
            shell: None,
        };
        harness.pump(4);
        harness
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
            pump_queue(&self.app_conn, &mut self.app_eq, &mut self.app);
            if let Some((conn, eq, shell)) = &mut self.shell {
                pump_queue(conn, eq, shell);
            }
        }
    }

    fn map_window(&mut self, app_id: &str, width: i32, height: i32) -> MappedWindow {
        let qh = self.app_eq.handle();
        let comp = self.app.compositor.as_ref().expect("compositor").clone();
        let wm = self.app.wm_base.as_ref().expect("wm_base").clone();
        let surface = comp.create_surface(&qh, ());
        let xdg_surface = wm.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg_surface.get_toplevel(&qh, ());
        toplevel.set_app_id(app_id.to_owned());
        toplevel.set_title(format!("title-{app_id}"));
        surface.commit();
        self.pump(4);
        let (buffer, pool, file) = attach_shm_buffer(&self.app, &qh, &surface, (width, height));
        self.pump(6);
        let id = self
            .state
            .core
            .window_order()
            .iter()
            .rev()
            .copied()
            .find(|wid| {
                self.state
                    .windows
                    .get(wid)
                    .map(crate::state::managed_window_metadata)
                    .is_some_and(|(a, _)| a == app_id)
            })
            .expect("mapped window id");
        self.state.focus_window(id);
        self.pump(4);
        self.settle();
        MappedWindow {
            id,
            _surface: surface,
            _xdg_surface: xdg_surface,
            toplevel,
            _buffer: buffer,
            _pool: pool,
            _file: file,
        }
    }

    fn mount_protected_panel(&mut self) -> KylverShellPanelV1 {
        if self.shell.is_none() {
            let (srv, cli) = UnixStream::pair().expect("shell pair");
            self.display
                .handle()
                .insert_client(srv, Arc::new(ClientState::trusted_shell()))
                .expect("insert shell");
            let conn = Connection::from_socket(cli).expect("shell conn");
            let eq = conn.new_event_queue::<TestShell>();
            let _reg = conn.display().get_registry(&eq.handle(), ());
            self.shell = Some((conn, eq, TestShell::default()));
            self.pump(4);
        }
        let (_, eq, shell) = self.shell.as_ref().expect("shell");
        let qh = eq.handle();
        let surf = shell
            .compositor
            .as_ref()
            .expect("comp")
            .create_surface(&qh, ());
        let panel = shell.manager.as_ref().expect("mgr").create_panel(
            &surf,
            None,
            ClientRole::Modal,
            ClientLayer::Overlay,
            "consent".to_owned(),
            &qh,
            (),
        );
        panel.set_geometry(0, 0, 320, 200);
        panel.set_protected(1);
        panel.set_visible(1);
        self.pump(4);
        panel
    }

    fn attach_modal(
        &mut self,
        parent: &MappedWindow,
    ) -> (ClientSurface, XdgSurface, XdgToplevel, XdgDialogV1) {
        let qh = self.app_eq.handle();
        let comp = self.app.compositor.as_ref().expect("compositor").clone();
        let wm = self.app.wm_base.as_ref().expect("wm_base").clone();
        let wm_dialog = self.app.wm_dialog.as_ref().expect("wm_dialog").clone();
        let surface = comp.create_surface(&qh, ());
        let xdg_surface = wm.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg_surface.get_toplevel(&qh, ());
        toplevel.set_parent(Some(&parent.toplevel));
        let dialog = wm_dialog.get_xdg_dialog(&toplevel, &qh, ());
        dialog.set_modal();
        surface.commit();
        self.pump(4);
        let _buf = attach_shm_buffer(&self.app, &qh, &surface, (200, 120));
        self.pump(6);
        (surface, xdg_surface, toplevel, dialog)
    }

    fn settle(&mut self) {
        let now = self.state.last_tick;
        for frame in 1..=60 {
            self.state
                .tick_animations_at(now + Duration::from_millis(16 * frame));
        }
    }

    fn connect_live(&self) -> UnixStream {
        let peer = UnixStream::connect(live_path(self.server.socket_path())).expect("connect live");
        peer.set_read_timeout(Some(Duration::from_secs(2)))
            .expect("timeout");
        peer
    }

    fn activate(&mut self, grant: u64, caps: &[&str], duration_s: u64) -> (UnixStream, UnixStream) {
        let peer = self.connect_live();
        let (client_a, client_b) = UnixStream::pair().expect("client pair");
        let req = LiveRequest::ActivateSession {
            version: LIVE_PROTOCOL_VERSION,
            session_id: format!("sess-{grant}"),
            grant: grant_id(grant),
            capabilities: caps.iter().map(|s| (*s).to_owned()).collect(),
            duration_s,
        };
        send_live_request_with_fd(&peer, &req, client_b.as_fd()).expect("activate");
        self.server.poll(&mut self.state);
        assert!(self.state.broker_activity);
        assert!(self.server.broker_for_test().shows_badge());
        let epoch = self.state.broker_badge_epoch().expect("badge epoch");
        self.state.record_broker_badge_frames(|_| Some(epoch));
        self.server.poll(&mut self.state);
        let expected_outputs =
            u32::try_from(super::snapshot::enabled_independent_output_ids(&self.state).len())
                .expect("output count");
        assert_eq!(
            recv_event(&peer),
            LiveEvent::Presented {
                activity: grant_id(grant),
                output_count: expected_outputs,
            }
        );
        (peer, client_a)
    }
}

fn send_req(peer: &UnixStream, req: &LiveRequest) {
    let mut writer = peer;
    write_frame(&mut writer, req, LIVE_FRAME_BYTES).expect("send req");
}

fn recv_event(peer: &UnixStream) -> LiveEvent {
    let mut reader = BufReader::new(peer);
    read_frame::<LiveEvent>(&mut reader, LIVE_FRAME_BYTES)
        .expect("read frame")
        .expect("event present")
}

fn all_caps() -> Vec<&'static str> {
    LIVE_ALLOWED_CAPABILITIES.to_vec()
}

fn grant_id(v: u64) -> NonZeroU64 {
    NonZeroU64::new(v).expect("nonzero")
}
