// SPDX-License-Identifier: MIT

use std::{collections::HashMap, os::unix::net::UnixStream, sync::Arc};

use kylver_core::{Action, Size};
use kylver_protocol::{
    ipc::OutputSummary,
    wayland::client::{
        zwlr_foreign_toplevel_handle_v1::{
            self, State as ToplevelState, ZwlrForeignToplevelHandleV1,
        },
        zwlr_foreign_toplevel_manager_v1::{self, ZwlrForeignToplevelManagerV1},
    },
};
use smithay::{reexports::wayland_server::Display, wayland::security_context::SecurityContext};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
    backend::ObjectId,
    delegate_dispatch, delegate_noop,
    protocol::{wl_compositor, wl_output, wl_registry, wl_seat, wl_surface},
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

use crate::{
    shell_protocol::test_client::{HandleEvent, TestDispatch, XdgTestClient},
    state::{ClientState, KylverState},
};

#[derive(Debug, Default)]
struct ToplevelRecord {
    handle: Option<ZwlrForeignToplevelHandleV1>,
    title: Option<String>,
    app_id: Option<String>,
    outputs: Vec<ObjectId>,
    states: Vec<ToplevelState>,
    parent_events: Vec<Option<ObjectId>>,
    last_parent: Option<ObjectId>,
    done_count: usize,
    closed: bool,
}

struct ObserverClient {
    saw_global: bool,
    bind_outputs: bool,
    manager: Option<ZwlrForeignToplevelManagerV1>,
    compositor: Option<wl_compositor::WlCompositor>,
    seat: Option<wl_seat::WlSeat>,
    output_globals: Vec<(u32, u32)>,
    outputs: Vec<wl_output::WlOutput>,
    handles: HashMap<ObjectId, ToplevelRecord>,
    order: Vec<ObjectId>,
    finished: bool,
}

impl ObserverClient {
    fn new(bind_outputs: bool) -> Self {
        Self {
            saw_global: false,
            bind_outputs,
            manager: None,
            compositor: None,
            seat: None,
            output_globals: Vec::new(),
            outputs: Vec::new(),
            handles: HashMap::new(),
            order: Vec::new(),
            finished: false,
        }
    }

    fn by_title(&self, title: &str) -> &ToplevelRecord {
        self.order
            .iter()
            .map(|id| &self.handles[id])
            .find(|rec| rec.title.as_deref() == Some(title))
            .expect("toplevel by title")
    }

    fn id_by_title(&self, title: &str) -> ObjectId {
        self.order
            .iter()
            .find(|id| self.handles[*id].title.as_deref() == Some(title))
            .cloned()
            .expect("toplevel id by title")
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for ObserverClient {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "zwlr_foreign_toplevel_manager_v1" => {
                    state.saw_global = true;
                    state.manager = Some(registry.bind(name, version.min(3), qh, ()));
                }
                "wl_compositor" => {
                    state.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "wl_seat" => {
                    state.seat = Some(registry.bind(name, version.min(9), qh, ()));
                }
                "wl_output" => {
                    state.output_globals.push((name, version));
                    if state.bind_outputs {
                        state
                            .outputs
                            .push(registry.bind(name, version.min(4), qh, ()));
                    }
                }
                _ => {}
            }
        }
    }
}

delegate_noop!(ObserverClient: ignore wl_compositor::WlCompositor);
delegate_noop!(ObserverClient: ignore wl_surface::WlSurface);
delegate_noop!(ObserverClient: ignore wl_seat::WlSeat);
delegate_noop!(ObserverClient: ignore wl_output::WlOutput);

impl Dispatch<ZwlrForeignToplevelManagerV1, ()> for ObserverClient {
    fn event(
        state: &mut Self,
        _: &ZwlrForeignToplevelManagerV1,
        event: zwlr_foreign_toplevel_manager_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_foreign_toplevel_manager_v1::Event::Toplevel { toplevel } => {
                let id = toplevel.id();
                state.order.push(id.clone());
                state.handles.insert(
                    id,
                    ToplevelRecord {
                        handle: Some(toplevel),
                        ..ToplevelRecord::default()
                    },
                );
            }
            zwlr_foreign_toplevel_manager_v1::Event::Finished => {
                state.finished = true;
            }
            _ => {}
        }
    }

    wayland_client::event_created_child!(
        ObserverClient,
        ZwlrForeignToplevelManagerV1,
        [
            zwlr_foreign_toplevel_manager_v1::EVT_TOPLEVEL_OPCODE => (
                ZwlrForeignToplevelHandleV1,
                ()
            ),
        ]
    );
}

fn decode_states(bytes: &[u8]) -> Vec<ToplevelState> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .copied()
        .filter_map(|chunk| ToplevelState::try_from(u32::from_ne_bytes(chunk)).ok())
        .collect()
}

impl Dispatch<ZwlrForeignToplevelHandleV1, ()> for ObserverClient {
    fn event(
        state: &mut Self,
        handle: &ZwlrForeignToplevelHandleV1,
        event: zwlr_foreign_toplevel_handle_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(rec) = state.handles.get_mut(&handle.id()) else {
            return;
        };
        match event {
            zwlr_foreign_toplevel_handle_v1::Event::Title { title } => {
                rec.title = Some(title);
            }
            zwlr_foreign_toplevel_handle_v1::Event::AppId { app_id } => {
                rec.app_id = Some(app_id);
            }
            zwlr_foreign_toplevel_handle_v1::Event::OutputEnter { output } => {
                let oid = output.id();
                if !rec.outputs.contains(&oid) {
                    rec.outputs.push(oid);
                }
            }
            zwlr_foreign_toplevel_handle_v1::Event::OutputLeave { output } => {
                let oid = output.id();
                rec.outputs.retain(|id| id != &oid);
            }
            zwlr_foreign_toplevel_handle_v1::Event::State { state: raw } => {
                rec.states = decode_states(&raw);
            }
            zwlr_foreign_toplevel_handle_v1::Event::Parent { parent } => {
                let pid = parent.map(|p| p.id());
                rec.last_parent.clone_from(&pid);
                rec.parent_events.push(pid);
            }
            zwlr_foreign_toplevel_handle_v1::Event::Done => {
                rec.done_count += 1;
            }
            zwlr_foreign_toplevel_handle_v1::Event::Closed => {
                rec.closed = true;
            }
            _ => {}
        }
    }
}

#[derive(Default)]
struct AppClient {
    compositor: Option<wl_compositor::WlCompositor>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    closed_count: usize,
}

impl XdgTestClient for AppClient {}

delegate_dispatch!(AppClient: [xdg_wm_base::XdgWmBase: ()] => TestDispatch);
delegate_dispatch!(AppClient: [xdg_surface::XdgSurface: ()] => TestDispatch);
delegate_dispatch!(AppClient: [wl_registry::WlRegistry: ()] => TestDispatch);
delegate_noop!(AppClient: ignore wl_compositor::WlCompositor);
delegate_noop!(AppClient: ignore wl_surface::WlSurface);

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for AppClient {
    fn event(
        state: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, xdg_toplevel::Event::Close) {
            state.closed_count += 1;
        }
    }
}

impl HandleEvent<wl_registry::WlRegistry> for AppClient {
    fn handle(
        &mut self,
        event: wl_registry::Event,
        (): &(),
        (registry, qh): (&wl_registry::WlRegistry, &QueueHandle<Self>),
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
                "xdg_wm_base" => {
                    self.wm_base = Some(registry.bind(name, version.min(6), qh, ()));
                }
                _ => {}
            }
        }
    }
}

struct Endpoint<T> {
    conn: Connection,
    queue: EventQueue<T>,
    state: T,
}

impl<T: 'static> Endpoint<T> {
    fn new(conn: Connection, state: T) -> Self {
        let queue = conn.new_event_queue::<T>();
        Self { conn, queue, state }
    }

    fn flush(&self) {
        let _ = self.conn.flush();
    }

    fn read_and_dispatch(&mut self) {
        if let Some(g) = self.queue.prepare_read() {
            let _ = g.read();
        }
        self.queue
            .dispatch_pending(&mut self.state)
            .expect("dispatch client");
    }
}

fn new_state(name: &str) -> (Display<KylverState>, KylverState) {
    let display: Display<KylverState> = Display::new().expect("create Wayland display");
    let state = KylverState::new(
        display.handle(),
        name.to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");
    (display, state)
}

fn connect_client<T: Dispatch<wl_registry::WlRegistry, ()> + 'static>(
    display: &Display<KylverState>,
    client_state: ClientState,
    app_state: T,
) -> (
    smithay::reexports::wayland_server::Client,
    Endpoint<T>,
    wl_registry::WlRegistry,
) {
    let (srv, cli) = UnixStream::pair().expect("socket pair");
    let server_client = display
        .handle()
        .insert_client(srv, Arc::new(client_state))
        .expect("insert client");
    let ep = Endpoint::new(Connection::from_socket(cli).expect("connect"), app_state);
    let reg = ep.conn.display().get_registry(&ep.queue.handle(), ());
    (server_client, ep, reg)
}

fn pump_two<A: 'static, B: 'static>(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    a: &mut Endpoint<A>,
    b: &mut Endpoint<B>,
) {
    for _ in 0..6 {
        a.flush();
        b.flush();
        display.dispatch_clients(state).expect("dispatch server");
        display.flush_clients().expect("flush server");
        a.read_and_dispatch();
        b.read_and_dispatch();
    }
}

fn pump_three<A: 'static, B: 'static, C: 'static>(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    a: &mut Endpoint<A>,
    b: &mut Endpoint<B>,
    c: &mut Endpoint<C>,
) {
    for _ in 0..6 {
        a.flush();
        b.flush();
        c.flush();
        display.dispatch_clients(state).expect("dispatch server");
        display.flush_clients().expect("flush server");
        a.read_and_dispatch();
        b.read_and_dispatch();
        c.read_and_dispatch();
    }
}

fn map_window(
    app: &Endpoint<AppClient>,
    title: &str,
    app_id: &str,
    parent: Option<&xdg_toplevel::XdgToplevel>,
) -> (
    wl_surface::WlSurface,
    xdg_surface::XdgSurface,
    xdg_toplevel::XdgToplevel,
) {
    let qh = app.queue.handle();
    let compositor = app.state.compositor.clone().expect("wl_compositor");
    let wm_base = app.state.wm_base.clone().expect("xdg_wm_base");
    let surface = compositor.create_surface(&qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg_surface.get_toplevel(&qh, ());
    toplevel.set_title(title.to_owned());
    toplevel.set_app_id(app_id.to_owned());
    if let Some(p) = parent {
        toplevel.set_parent(Some(p));
    }
    surface.commit();
    (surface, xdg_surface, toplevel)
}

#[test]
fn sandbox_gating_metadata_parent_and_late_output_bind() {
    let (mut display, mut state) = new_state("kylver-wlr-ft-sync");
    let (app_srv, mut app, _app_reg) =
        connect_client(&display, ClientState::default(), AppClient::default());
    let (_obs_srv, mut obs, _obs_reg) =
        connect_client(&display, ClientState::default(), ObserverClient::new(true));
    let (_sbx_srv, mut sbx, _sbx_reg) = connect_client(
        &display,
        ClientState::sandboxed(SecurityContext {
            sandbox_engine: Some("flatpak".to_owned()),
            app_id: Some("org.example.Sandboxed".to_owned()),
            instance_id: Some("inst-2".to_owned()),
            creator_client_id: app_srv.id(),
        }),
        ObserverClient::new(true),
    );
    pump_three(&mut display, &mut state, &mut app, &mut obs, &mut sbx);

    assert!(obs.state.saw_global && obs.state.manager.is_some());
    assert!(!sbx.state.saw_global && sbx.state.manager.is_none());

    let (surf_a, xdg_a, tl_a) = map_window(&app, "Editor", "org.kylver.Editor", None);
    pump_three(&mut display, &mut state, &mut app, &mut obs, &mut sbx);
    let (surf_b, xdg_b, tl_b) = map_window(&app, "Dialog", "org.kylver.Dialog", Some(&tl_a));
    pump_three(&mut display, &mut state, &mut app, &mut obs, &mut sbx);

    let a_id = obs.state.id_by_title("Editor");
    let a = obs.state.by_title("Editor");
    let b = obs.state.by_title("Dialog");
    assert_eq!(a.app_id.as_deref(), Some("org.kylver.Editor"));
    assert_eq!(a.outputs, vec![obs.state.outputs[0].id()]);
    assert!(a.done_count >= 1);
    assert_eq!(b.last_parent.as_ref(), Some(&a_id));
    assert!(b.states.contains(&ToplevelState::Activated));

    // Late observer sees both windows with valid parent handle and gets output_enter on late bind.
    let (_late_srv, mut late, late_reg) =
        connect_client(&display, ClientState::default(), ObserverClient::new(false));
    pump_two(&mut display, &mut state, &mut app, &mut late);
    let late_a_id = late.state.id_by_title("Editor");
    assert_eq!(
        late.state.by_title("Dialog").last_parent.as_ref(),
        Some(&late_a_id)
    );
    assert!(late.state.by_title("Editor").outputs.is_empty());
    let (out_name, out_ver) = late.state.output_globals[0];
    let late_out = late_reg.bind::<wl_output::WlOutput, _, _>(
        out_name,
        out_ver.min(4),
        &late.queue.handle(),
        (),
    );
    late.state.outputs.push(late_out.clone());
    pump_two(&mut display, &mut state, &mut app, &mut late);
    assert_eq!(late.state.by_title("Editor").outputs, vec![late_out.id()]);

    // Updating title and unsetting parent emits delta events + done.
    tl_a.set_title("Editor *".to_owned());
    surf_a.commit();
    tl_b.set_parent(None);
    surf_b.commit();
    pump_three(&mut display, &mut state, &mut app, &mut obs, &mut sbx);
    assert_eq!(
        obs.state.by_title("Editor *").app_id.as_deref(),
        Some("org.kylver.Editor")
    );
    assert_eq!(obs.state.by_title("Dialog").last_parent, None);

    // Destroying parent handle on client side must not emit parent(None) on child.
    let child_parent_events_before = obs.state.by_title("Dialog").parent_events.len();
    tl_b.set_parent(Some(&tl_a));
    surf_b.commit();
    pump_three(&mut display, &mut state, &mut app, &mut obs, &mut sbx);
    let after_reparent = obs.state.by_title("Dialog").parent_events.len();
    assert!(after_reparent > child_parent_events_before);
    obs.state
        .by_title("Editor *")
        .handle
        .clone()
        .expect("a handle")
        .destroy();
    pump_three(&mut display, &mut state, &mut app, &mut obs, &mut sbx);
    assert_eq!(
        obs.state.by_title("Dialog").parent_events.len(),
        after_reparent
    );

    // Destroying the toplevel emits closed.
    tl_b.destroy();
    xdg_b.destroy();
    surf_b.destroy();
    tl_a.destroy();
    xdg_a.destroy();
    surf_a.destroy();
    pump_three(&mut display, &mut state, &mut app, &mut obs, &mut sbx);
    assert!(obs.state.by_title("Dialog").closed);
}

#[test]
fn control_requests_maximize_minimize_fullscreen_activate_close_and_rect() {
    let (mut display, mut state) = new_state("kylver-wlr-ft-ctrl");
    let (_app_srv, mut app, _app_reg) =
        connect_client(&display, ClientState::default(), AppClient::default());
    let (_obs_srv, mut obs, _obs_reg) =
        connect_client(&display, ClientState::default(), ObserverClient::new(true));
    pump_two(&mut display, &mut state, &mut app, &mut obs);

    let (surf_a, _xdg_a, _tl_a) = map_window(&app, "Alpha", "org.kylver.Alpha", None);
    pump_two(&mut display, &mut state, &mut app, &mut obs);
    let win_a = *state.windows.keys().next().expect("alpha window");

    let h_a = obs
        .state
        .by_title("Alpha")
        .handle
        .clone()
        .expect("alpha handle");
    let seat = obs.state.seat.clone().expect("wl_seat");

    // Maximize / unmaximize.
    h_a.set_maximized();
    pump_two(&mut display, &mut state, &mut app, &mut obs);
    assert!(state.core.window(win_a).expect("win_a").maximized);
    assert!(
        obs.state
            .by_title("Alpha")
            .states
            .contains(&ToplevelState::Maximized)
    );
    h_a.unset_maximized();
    pump_two(&mut display, &mut state, &mut app, &mut obs);
    assert!(!state.core.window(win_a).expect("win_a").maximized);
    assert!(
        !obs.state
            .by_title("Alpha")
            .states
            .contains(&ToplevelState::Maximized)
    );

    h_a.set_minimized();
    pump_two(&mut display, &mut state, &mut app, &mut obs);
    let minimized = state.core.window(win_a).expect("win_a");
    assert!(minimized.minimized && !minimized.stashed);
    assert!(
        obs.state
            .by_title("Alpha")
            .states
            .contains(&ToplevelState::Minimized)
    );
    h_a.unset_minimized();
    pump_two(&mut display, &mut state, &mut app, &mut obs);
    assert!(!state.core.window(win_a).expect("win_a").is_hidden());
    assert!(
        !obs.state
            .by_title("Alpha")
            .states
            .contains(&ToplevelState::Minimized)
    );

    // Fullscreen on second output, ignore removed output, then unset fullscreen.
    let out2_id = state.add_output(OutputSummary {
        name: "DP-2".to_owned(),
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
        scale_120: 120,
        x: 1280,
        y: 0,
        enabled: true,
        ..OutputSummary::default()
    });
    pump_two(&mut display, &mut state, &mut app, &mut obs);
    assert_eq!(obs.state.outputs.len(), 2);
    let out2_wl = obs.state.outputs[1].clone();
    h_a.set_fullscreen(Some(&out2_wl));
    pump_two(&mut display, &mut state, &mut app, &mut obs);
    assert_eq!(state.core.output_for_window(win_a), Some(out2_id));
    assert_eq!(state.core.focused_output(), out2_id);
    assert_eq!(state.core.focused_window(), Some(win_a));
    assert!(state.core.window(win_a).expect("win_a").fullscreen);
    assert!(
        obs.state
            .by_title("Alpha")
            .states
            .contains(&ToplevelState::Fullscreen)
    );
    assert_eq!(obs.state.by_title("Alpha").outputs, vec![out2_wl.id()]);

    let out1_wl = obs.state.outputs[0].clone();
    h_a.unset_fullscreen();
    pump_two(&mut display, &mut state, &mut app, &mut obs);
    assert!(!state.core.window(win_a).expect("win_a").fullscreen);

    state.remove_output(out2_id);
    pump_two(&mut display, &mut state, &mut app, &mut obs);
    h_a.set_fullscreen(Some(&out2_wl));
    pump_two(&mut display, &mut state, &mut app, &mut obs);
    assert!(!state.core.window(win_a).expect("win_a").fullscreen);

    // Move window to workspace 2, open overview, stash it, and activate -> closes overview, unstashes, focuses.
    state.dispatch(Action::SwitchWorkspace(2));
    state.dispatch(Action::OpenOverview);
    state.dispatch(Action::StashWindow(win_a));
    pump_two(&mut display, &mut state, &mut app, &mut obs);
    assert!(state.core.is_overview_active());
    h_a.activate(&seat);
    pump_two(&mut display, &mut state, &mut app, &mut obs);
    assert!(!state.core.is_overview_active());
    assert!(!state.core.window(win_a).expect("win_a").stashed);
    assert_eq!(state.core.focused_window(), Some(win_a));
    assert!(
        obs.state
            .by_title("Alpha")
            .states
            .contains(&ToplevelState::Activated)
    );
    assert_eq!(obs.state.by_title("Alpha").outputs, vec![out1_wl.id()]);

    // Close sends xdg_toplevel.close.
    h_a.close();
    pump_two(&mut display, &mut state, &mut app, &mut obs);
    assert_eq!(app.state.closed_count, 1);

    // Valid set_rectangle stores then clears when width=height=0.
    let obs_surf = obs
        .state
        .compositor
        .clone()
        .expect("obs compositor")
        .create_surface(&obs.queue.handle(), ());
    h_a.set_rectangle(&obs_surf, 10, 20, 120, 40);
    pump_two(&mut display, &mut state, &mut app, &mut obs);
    assert!(state.wlr_foreign_toplevel.stored_rect(win_a).is_some());
    h_a.set_rectangle(&obs_surf, 0, 0, 0, 0);
    pump_two(&mut display, &mut state, &mut app, &mut obs);
    assert!(state.wlr_foreign_toplevel.stored_rect(win_a).is_none());
    let _ = surf_a;
}

#[test]
fn set_rectangle_negative_dimension_posts_invalid_rectangle_error() {
    let (mut display, mut state) = new_state("kylver-wlr-ft-err");
    let (_app_srv, mut app, _app_reg) =
        connect_client(&display, ClientState::default(), AppClient::default());
    let (_obs_srv, mut obs, _obs_reg) =
        connect_client(&display, ClientState::default(), ObserverClient::new(true));
    pump_two(&mut display, &mut state, &mut app, &mut obs);

    let (_surf_a, _xdg_a, _tl_a) = map_window(&app, "ErrWin", "org.kylver.Err", None);
    pump_two(&mut display, &mut state, &mut app, &mut obs);

    let h_a = obs.state.by_title("ErrWin").handle.clone().expect("handle");
    let obs_surf = obs
        .state
        .compositor
        .clone()
        .expect("obs compositor")
        .create_surface(&obs.queue.handle(), ());
    h_a.set_rectangle(&obs_surf, 0, 0, -5, 10);
    obs.flush();
    display.dispatch_clients(&mut state).expect("dispatch");
    display.flush_clients().expect("flush");
    if let Some(g) = obs.queue.prepare_read() {
        let _ = g.read();
    }
    let proto_err = obs.conn.protocol_error().expect("expected protocol error");
    assert_eq!(
        proto_err.code,
        zwlr_foreign_toplevel_handle_v1::Error::InvalidRectangle as u32
    );
}

#[test]
fn lockscreen_closed_handle_stop_and_disconnect_safety() {
    let (mut display, mut state) = new_state("kylver-wlr-ft-safety");
    let (_app_srv, mut app, _app_reg) =
        connect_client(&display, ClientState::default(), AppClient::default());
    let (_obs_srv, mut obs, _obs_reg) =
        connect_client(&display, ClientState::default(), ObserverClient::new(true));
    pump_two(&mut display, &mut state, &mut app, &mut obs);

    let (surf_a, xdg_a, tl_a) = map_window(&app, "Guard", "org.kylver.Guard", None);
    pump_two(&mut display, &mut state, &mut app, &mut obs);
    let win_a = *state.windows.keys().next().expect("win_a");
    let h_a = obs.state.by_title("Guard").handle.clone().expect("handle");
    let seat = obs.state.seat.clone().expect("seat");

    // Lockscreen clears Activated and blocks mutating control requests.
    state.dispatch(Action::LockSession);
    pump_two(&mut display, &mut state, &mut app, &mut obs);
    assert!(
        !obs.state
            .by_title("Guard")
            .states
            .contains(&ToplevelState::Activated)
    );

    h_a.set_maximized();
    h_a.set_minimized();
    h_a.set_fullscreen(None);
    h_a.activate(&seat);
    h_a.close();
    pump_two(&mut display, &mut state, &mut app, &mut obs);
    let locked_win = state.core.window(win_a).expect("win_a");
    assert!(!locked_win.maximized);
    assert!(!locked_win.is_hidden());
    assert!(!locked_win.fullscreen);
    assert_eq!(state.core.focused_window(), None);
    assert_eq!(app.state.closed_count, 0);

    state.dispatch(Action::SessionUnlocked);
    pump_two(&mut display, &mut state, &mut app, &mut obs);
    assert!(
        obs.state
            .by_title("Guard")
            .states
            .contains(&ToplevelState::Activated)
    );

    // Closed handles ignore all requests (including negative set_rectangle).
    tl_a.destroy();
    xdg_a.destroy();
    surf_a.destroy();
    pump_two(&mut display, &mut state, &mut app, &mut obs);
    assert!(obs.state.by_title("Guard").closed);
    let obs_surf = obs
        .state
        .compositor
        .clone()
        .expect("obs compositor")
        .create_surface(&obs.queue.handle(), ());
    h_a.activate(&seat);
    h_a.close();
    h_a.set_maximized();
    h_a.set_rectangle(&obs_surf, 0, 0, -1, -1);
    pump_two(&mut display, &mut state, &mut app, &mut obs);
    assert!(obs.conn.protocol_error().is_none());

    // Stop emits finished and removes the manager cleanly.
    obs.state.manager.as_ref().expect("manager").stop();
    pump_two(&mut display, &mut state, &mut app, &mut obs);
    assert!(obs.state.finished);
    assert_eq!(state.wlr_foreign_toplevel.bound_manager_count(), 0);

    // Second client disconnect cleans up cleanly.
    let (_obs2_srv, mut obs2, _obs2_reg) =
        connect_client(&display, ClientState::default(), ObserverClient::new(true));
    pump_two(&mut display, &mut state, &mut app, &mut obs2);
    assert_eq!(state.wlr_foreign_toplevel.bound_manager_count(), 1);
    drop(obs2);
    pump_one(&mut display, &mut state, &mut app);
    assert_eq!(state.wlr_foreign_toplevel.bound_manager_count(), 0);
}

#[test]
fn unchanged_metadata_commit_does_not_emit_done_and_limbo_blocks_restore() {
    let (mut display, mut state) = new_state("kylver-wlr-ft-noop-limbo");
    let (_app_srv, mut app, _app_reg) =
        connect_client(&display, ClientState::default(), AppClient::default());
    let (_obs_srv, mut obs, _obs_reg) =
        connect_client(&display, ClientState::default(), ObserverClient::new(true));
    pump_two(&mut display, &mut state, &mut app, &mut obs);

    let (surf_a, _xdg_a, _tl_a) = map_window(&app, "Steady", "org.kylver.Steady", None);
    pump_two(&mut display, &mut state, &mut app, &mut obs);
    let win_a = *state.windows.keys().next().expect("steady window");
    let done_before = obs.state.by_title("Steady").done_count;

    surf_a.commit();
    pump_two(&mut display, &mut state, &mut app, &mut obs);
    assert!(!state.sync_window_metadata(win_a));
    pump_two(&mut display, &mut state, &mut app, &mut obs);
    assert_eq!(obs.state.by_title("Steady").done_count, done_before);

    let only_out = state.core.focused_output();
    let h_a = obs
        .state
        .by_title("Steady")
        .handle
        .clone()
        .expect("steady handle");
    h_a.set_minimized();
    pump_two(&mut display, &mut state, &mut app, &mut obs);
    assert!(state.core.window(win_a).expect("minimized").minimized);

    state.remove_output(only_out);
    pump_two(&mut display, &mut state, &mut app, &mut obs);
    h_a.unset_minimized();
    pump_two(&mut display, &mut state, &mut app, &mut obs);
    assert!(
        state
            .core
            .window(win_a)
            .expect("remains minimized")
            .minimized,
        "must not restore into stale focused_output when no independent output exists"
    );
}

fn pump_one<A: 'static>(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    a: &mut Endpoint<A>,
) {
    for _ in 0..6 {
        a.flush();
        display.dispatch_clients(state).expect("dispatch server");
        display.flush_clients().expect("flush server");
        a.read_and_dispatch();
    }
}
