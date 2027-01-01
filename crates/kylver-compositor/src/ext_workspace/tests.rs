// SPDX-License-Identifier: MIT

use std::{collections::HashMap, os::unix::net::UnixStream, sync::Arc};

use kylver_core::{Action, Size};
use kylver_protocol::ipc::OutputSummary;
use smithay::{reexports::wayland_server::Display, wayland::security_context::SecurityContext};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
    backend::ObjectId,
    delegate_dispatch, delegate_noop,
    protocol::{wl_compositor, wl_output, wl_registry, wl_surface},
};
use wayland_protocols::{
    ext::workspace::v1::client::{
        ext_workspace_group_handle_v1::{self, ExtWorkspaceGroupHandleV1, GroupCapabilities},
        ext_workspace_handle_v1::{
            self, ExtWorkspaceHandleV1, State as WorkspaceState, WorkspaceCapabilities,
        },
        ext_workspace_manager_v1::{self, ExtWorkspaceManagerV1},
    },
    xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base},
};

use crate::{
    shell_protocol::test_client::{HandleEvent, TestDispatch, XdgTestClient},
    state::{ClientState, KylverState},
};

#[derive(Debug, Default)]
struct GroupRecord {
    handle: Option<ExtWorkspaceGroupHandleV1>,
    capabilities: Option<GroupCapabilities>,
    outputs: Vec<ObjectId>,
    workspaces: Vec<ObjectId>,
    removed: bool,
    events: Vec<String>,
}

#[derive(Debug, Default)]
struct WorkspaceRecord {
    handle: Option<ExtWorkspaceHandleV1>,
    id: Option<String>,
    name: Option<String>,
    coordinates: Option<Vec<u32>>,
    state: Option<WorkspaceState>,
    capabilities: Option<WorkspaceCapabilities>,
    removed: bool,
}

#[derive(Default)]
struct WorkspaceClient {
    saw_global: bool,
    bind_outputs: bool,
    bind_manager: bool,
    manager_global: Option<(u32, u32)>,
    manager: Option<ExtWorkspaceManagerV1>,
    output_globals: Vec<(u32, u32)>,
    outputs: Vec<wl_output::WlOutput>,
    groups: HashMap<ObjectId, GroupRecord>,
    group_order: Vec<ObjectId>,
    workspaces: HashMap<ObjectId, WorkspaceRecord>,
    ws_order: Vec<ObjectId>,
    done_count: usize,
    finished: bool,
    lifecycle_log: Vec<String>,
}

impl WorkspaceClient {
    fn new(bind_outputs: bool) -> Self {
        Self {
            bind_outputs,
            bind_manager: true,
            ..Self::default()
        }
    }

    fn new_deferred_manager() -> Self {
        Self {
            bind_outputs: true,
            bind_manager: false,
            ..Self::default()
        }
    }

    fn ws_by_name(&self, group_id: &ObjectId, name: &str) -> &WorkspaceRecord {
        let group = &self.groups[group_id];
        group
            .workspaces
            .iter()
            .map(|id| &self.workspaces[id])
            .find(|ws| ws.name.as_deref() == Some(name) && !ws.removed)
            .expect("workspace by name")
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for WorkspaceClient {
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
                "ext_workspace_manager_v1" => {
                    state.saw_global = true;
                    state.manager_global = Some((name, version));
                    if state.bind_manager {
                        state.manager = Some(registry.bind(name, version.min(1), qh, ()));
                    }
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

delegate_noop!(WorkspaceClient: ignore wl_output::WlOutput);

impl Dispatch<ExtWorkspaceManagerV1, ()> for WorkspaceClient {
    fn event(
        state: &mut Self,
        _: &ExtWorkspaceManagerV1,
        event: ext_workspace_manager_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_workspace_manager_v1::Event::WorkspaceGroup { workspace_group } => {
                let id = workspace_group.id();
                state.group_order.push(id.clone());
                state.groups.insert(
                    id,
                    GroupRecord {
                        handle: Some(workspace_group),
                        ..GroupRecord::default()
                    },
                );
            }
            ext_workspace_manager_v1::Event::Workspace { workspace } => {
                let id = workspace.id();
                state.ws_order.push(id.clone());
                state.workspaces.insert(
                    id,
                    WorkspaceRecord {
                        handle: Some(workspace),
                        ..WorkspaceRecord::default()
                    },
                );
            }
            ext_workspace_manager_v1::Event::Done => {
                state.done_count += 1;
            }
            ext_workspace_manager_v1::Event::Finished => {
                state.finished = true;
            }
            _ => {}
        }
    }

    wayland_client::event_created_child!(
        WorkspaceClient,
        ExtWorkspaceManagerV1,
        [
            ext_workspace_manager_v1::EVT_WORKSPACE_GROUP_OPCODE => (ExtWorkspaceGroupHandleV1, ()),
            ext_workspace_manager_v1::EVT_WORKSPACE_OPCODE => (ExtWorkspaceHandleV1, ()),
        ]
    );
}

impl Dispatch<ExtWorkspaceGroupHandleV1, ()> for WorkspaceClient {
    fn event(
        state: &mut Self,
        group: &ExtWorkspaceGroupHandleV1,
        event: ext_workspace_group_handle_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(rec) = state.groups.get_mut(&group.id()) else {
            return;
        };
        match event {
            ext_workspace_group_handle_v1::Event::Capabilities { capabilities } => {
                rec.capabilities = capabilities.into_result().ok();
            }
            ext_workspace_group_handle_v1::Event::OutputEnter { output } => {
                let oid = output.id();
                if !rec.outputs.contains(&oid) {
                    rec.outputs.push(oid);
                }
            }
            ext_workspace_group_handle_v1::Event::OutputLeave { output } => {
                let oid = output.id();
                rec.outputs.retain(|id| id != &oid);
                rec.events.push("output_leave".to_owned());
            }
            ext_workspace_group_handle_v1::Event::WorkspaceEnter { workspace } => {
                let wid = workspace.id();
                if !rec.workspaces.contains(&wid) {
                    rec.workspaces.push(wid);
                }
            }
            ext_workspace_group_handle_v1::Event::WorkspaceLeave { workspace } => {
                let wid = workspace.id();
                rec.workspaces.retain(|id| id != &wid);
                state.lifecycle_log.push("workspace_leave".to_owned());
            }
            ext_workspace_group_handle_v1::Event::Removed => {
                rec.removed = true;
                state.lifecycle_log.push("group_removed".to_owned());
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtWorkspaceHandleV1, ()> for WorkspaceClient {
    fn event(
        state: &mut Self,
        ws: &ExtWorkspaceHandleV1,
        event: ext_workspace_handle_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(rec) = state.workspaces.get_mut(&ws.id()) else {
            return;
        };
        match event {
            ext_workspace_handle_v1::Event::Id { id } => rec.id = Some(id),
            ext_workspace_handle_v1::Event::Name { name } => rec.name = Some(name),
            ext_workspace_handle_v1::Event::Coordinates { coordinates } => {
                let coords = coordinates
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .copied()
                    .map(u32::from_ne_bytes)
                    .collect();
                rec.coordinates = Some(coords);
            }
            ext_workspace_handle_v1::Event::State { state: ws_state } => {
                rec.state = ws_state.into_result().ok();
            }
            ext_workspace_handle_v1::Event::Capabilities { capabilities } => {
                rec.capabilities = capabilities.into_result().ok();
            }
            ext_workspace_handle_v1::Event::Removed => {
                rec.removed = true;
                state.lifecycle_log.push("ws_removed".to_owned());
            }
            _ => {}
        }
    }
}

#[derive(Default)]
struct AppClient {
    compositor: Option<wl_compositor::WlCompositor>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
}

impl XdgTestClient for AppClient {}

delegate_dispatch!(AppClient: [xdg_wm_base::XdgWmBase: ()] => TestDispatch);
delegate_dispatch!(AppClient: [xdg_surface::XdgSurface: ()] => TestDispatch);
delegate_dispatch!(AppClient: [wl_registry::WlRegistry: ()] => TestDispatch);
delegate_noop!(AppClient: ignore wl_compositor::WlCompositor);
delegate_noop!(AppClient: ignore wl_surface::WlSurface);
delegate_noop!(AppClient: ignore xdg_toplevel::XdgToplevel);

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

#[test]
fn sandbox_gating_initial_snapshot_and_late_wl_output_bind() {
    let (mut display, mut state) = new_state("kylver-ext-ws-init");
    let (obs_srv, mut obs, obs_reg) = connect_client(
        &display,
        ClientState::default(),
        WorkspaceClient::new_deferred_manager(),
    );
    let (_sbx_srv, mut sbx, _sbx_reg) = connect_client(
        &display,
        ClientState::sandboxed(SecurityContext {
            sandbox_engine: Some("flatpak".to_owned()),
            app_id: Some("org.example.Sandboxed".to_owned()),
            instance_id: Some("inst-1".to_owned()),
            creator_client_id: obs_srv.id(),
        }),
        WorkspaceClient::new(true),
    );
    pump_two(&mut display, &mut state, &mut obs, &mut sbx);

    assert!(obs.state.saw_global);
    assert!(!sbx.state.saw_global && sbx.state.manager.is_none());

    let (mgr_name, mgr_ver) = obs.state.manager_global.expect("manager global");
    obs.state.manager = Some(obs_reg.bind(mgr_name, mgr_ver.min(1), &obs.queue.handle(), ()));
    pump_two(&mut display, &mut state, &mut obs, &mut sbx);
    assert_eq!(obs.state.done_count, 1);
    assert_eq!(obs.state.group_order.len(), 1);

    let g_id = obs.state.group_order[0].clone();
    let group = &obs.state.groups[&g_id];
    assert_eq!(group.capabilities, Some(GroupCapabilities::empty()));
    assert_eq!(group.outputs.len(), 1);
    assert_eq!(group.outputs[0], obs.state.outputs[0].id());
    assert_eq!(group.workspaces.len(), 5);

    let mut seen_ids = std::collections::HashSet::new();
    for idx in 1..=5_u32 {
        let ws = obs.state.ws_by_name(&g_id, &idx.to_string());
        let id = ws.id.as_deref().expect("workspace id");
        assert!(!id.is_empty());
        assert!(seen_ids.insert(id.to_owned()));
        assert_eq!(ws.coordinates.as_deref(), Some(&[idx - 1][..]));
        assert_eq!(ws.capabilities, Some(WorkspaceCapabilities::Activate));
        let expected_state = if idx == 1 {
            WorkspaceState::Active
        } else {
            WorkspaceState::empty()
        };
        assert_eq!(ws.state, Some(expected_state));
    }

    let (_late_srv, mut late, late_reg) = connect_client(
        &display,
        ClientState::default(),
        WorkspaceClient::new(false),
    );
    pump_one(&mut display, &mut state, &mut late);
    let late_gid = late.state.group_order[0].clone();
    assert!(late.state.groups[&late_gid].outputs.is_empty());
    let done_before = late.state.done_count;
    let (out_name, out_ver) = late.state.output_globals[0];
    let late_out = late_reg.bind::<wl_output::WlOutput, _, _>(
        out_name,
        out_ver.min(4),
        &late.queue.handle(),
        (),
    );
    late.state.outputs.push(late_out.clone());
    pump_one(&mut display, &mut state, &mut late);
    assert_eq!(late.state.groups[&late_gid].outputs, vec![late_out.id()]);
    assert!(late.state.done_count > done_before);
}

#[test]
fn atomic_commit_queues_requests_and_stop_discards_pending() {
    let (mut display, mut state) = new_state("kylver-ext-ws-commit");
    let (_obs_srv, mut obs, _obs_reg) =
        connect_client(&display, ClientState::default(), WorkspaceClient::new(true));
    let (_other_srv, mut other, _other_reg) =
        connect_client(&display, ClientState::default(), WorkspaceClient::new(true));
    pump_two(&mut display, &mut state, &mut obs, &mut other);

    let g_id = obs.state.group_order[0].clone();
    let other_gid = other.state.group_order[0].clone();
    let mgr = obs.state.manager.clone().expect("manager");
    let group_handle = obs.state.groups[&g_id].handle.clone().expect("group");
    let other_group_handle = other.state.groups[&other_gid]
        .handle
        .clone()
        .expect("other group");
    let ws1 = obs
        .state
        .ws_by_name(&g_id, "1")
        .handle
        .clone()
        .expect("ws1");
    let ws2 = obs
        .state
        .ws_by_name(&g_id, "2")
        .handle
        .clone()
        .expect("ws2");
    let ws3 = obs
        .state
        .ws_by_name(&g_id, "3")
        .handle
        .clone()
        .expect("ws3");
    let ws4 = obs
        .state
        .ws_by_name(&g_id, "4")
        .handle
        .clone()
        .expect("ws4");
    let ws5 = obs
        .state
        .ws_by_name(&g_id, "5")
        .handle
        .clone()
        .expect("ws5");

    let done_before = obs.state.done_count;
    ws2.activate();
    ws3.activate();
    pump_one(&mut display, &mut state, &mut obs);
    assert_eq!(state.core.active_workspace(), 1);
    assert_eq!(obs.state.done_count, done_before);

    mgr.commit();
    pump_two(&mut display, &mut state, &mut obs, &mut other);
    assert_eq!(state.core.active_workspace(), 3);
    assert_eq!(obs.state.done_count, done_before + 1);
    assert_eq!(
        obs.state.ws_by_name(&g_id, "1").state,
        Some(WorkspaceState::empty())
    );
    assert_eq!(
        obs.state.ws_by_name(&g_id, "3").state,
        Some(WorkspaceState::Active)
    );

    // Unsupported requests and cross-manager assign are queued safely and ignored on commit.
    ws1.deactivate();
    ws2.assign(&group_handle);
    ws2.assign(&other_group_handle);
    group_handle.create_workspace("dev".to_owned());
    ws5.remove();
    mgr.commit();
    pump_one(&mut display, &mut state, &mut obs);
    assert_eq!(state.core.active_workspace(), 3);
    assert_eq!(state.core.workspace_count(), 5);

    // Lockscreen blocks activation requests cleanly.
    state.dispatch(Action::LockSession);
    ws2.activate();
    mgr.commit();
    pump_one(&mut display, &mut state, &mut obs);
    assert_eq!(state.core.active_workspace(), 3);
    state.dispatch(Action::SessionUnlocked);
    pump_one(&mut display, &mut state, &mut obs);

    // Stop discards queued uncommitted requests and emits finished.
    ws4.activate();
    mgr.stop();
    pump_one(&mut display, &mut state, &mut obs);
    assert!(obs.state.finished);
    assert_eq!(state.core.active_workspace(), 3);
    assert_eq!(state.ext_workspace.bound_manager_count(), 1);

    // Requests sent on old handles after manager stop are ignored safely.
    ws4.activate();
    pump_one(&mut display, &mut state, &mut obs);
    assert_eq!(state.core.active_workspace(), 3);

    // Disconnect cleans up the remaining manager.
    drop(other);
    pump_one(&mut display, &mut state, &mut obs);
    assert_eq!(state.ext_workspace.bound_manager_count(), 0);
}

#[test]
fn dynamic_sync_for_urgency_workspace_count_and_outputs() {
    let (mut display, mut state) = new_state("kylver-ext-ws-sync");
    let (_app_srv, mut app, _app_reg) =
        connect_client(&display, ClientState::default(), AppClient::default());
    let (_obs_srv, mut obs, _obs_reg) =
        connect_client(&display, ClientState::default(), WorkspaceClient::new(true));
    pump_two(&mut display, &mut state, &mut app, &mut obs);

    let g1_id = obs.state.group_order[0].clone();
    let app_qh = app.queue.handle();
    let compositor = app.state.compositor.clone().expect("wl_compositor");
    let wm_base = app.state.wm_base.clone().expect("xdg_wm_base");
    let surface = compositor.create_surface(&app_qh, ());
    let xdg_surface = wm_base.get_xdg_surface(&surface, &app_qh, ());
    let toplevel = xdg_surface.get_toplevel(&app_qh, ());
    surface.commit();
    pump_two(&mut display, &mut state, &mut app, &mut obs);

    let win_id = *state.windows.keys().next().expect("window");
    state.dispatch(Action::SwitchWorkspace(2));
    state.dispatch(Action::SetUrgent {
        id: win_id,
        urgent: true,
    });
    pump_one(&mut display, &mut state, &mut obs);
    assert_eq!(
        obs.state.ws_by_name(&g1_id, "2").state,
        Some(WorkspaceState::Active)
    );
    assert_eq!(
        obs.state.ws_by_name(&g1_id, "1").state,
        Some(WorkspaceState::Urgent)
    );
    state.dispatch(Action::SwitchWorkspace(1));
    state.dispatch(Action::FocusWindow { id: win_id });
    pump_one(&mut display, &mut state, &mut obs);
    assert_eq!(
        obs.state.ws_by_name(&g1_id, "1").state,
        Some(WorkspaceState::Active)
    );
    state.dispatch(Action::SwitchWorkspace(2));
    pump_one(&mut display, &mut state, &mut obs);
    assert_eq!(
        obs.state.ws_by_name(&g1_id, "1").state,
        Some(WorkspaceState::empty())
    );

    // Raise and lower workspace_count -> new workspace added, then workspace_leave before removed.
    state.dispatch(Action::SetWorkspaceCount(6));
    pump_one(&mut display, &mut state, &mut obs);
    let ws6 = obs.state.ws_by_name(&g1_id, "6");
    let ws6_handle = ws6.handle.clone().expect("ws6");
    assert_eq!(ws6.coordinates.as_deref(), Some(&[5][..]));

    obs.state.lifecycle_log.clear();
    state.dispatch(Action::SetWorkspaceCount(5));
    pump_one(&mut display, &mut state, &mut obs);
    assert_eq!(
        obs.state.lifecycle_log,
        vec!["workspace_leave", "ws_removed"]
    );
    ws6_handle.activate();
    obs.state.manager.as_ref().expect("manager").commit();
    pump_one(&mut display, &mut state, &mut obs);
    assert_eq!(state.core.active_workspace(), 2);

    // Mirrored output must not produce a workspace group; independent output produces a second group.
    let _mirrored_id = state.add_output(OutputSummary {
        name: "MIR-1".to_owned(),
        width: 1280,
        height: 720,
        refresh_mhz: 60_000,
        scale_120: 120,
        enabled: true,
        mirror_of: Some("kylver-0".to_owned()),
        ..OutputSummary::default()
    });
    pump_one(&mut display, &mut state, &mut obs);
    assert_eq!(obs.state.group_order.len(), 1);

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
    pump_one(&mut display, &mut state, &mut obs);
    assert_eq!(obs.state.group_order.len(), 2);
    let g2_id = obs.state.group_order[1].clone();
    assert_eq!(obs.state.groups[&g2_id].workspaces.len(), 5);

    // Removing the second output emits workspace_leave + ws_removed for all workspaces before group_removed.
    obs.state.lifecycle_log.clear();
    state.remove_output(out2_id);
    pump_one(&mut display, &mut state, &mut obs);
    assert!(obs.state.groups[&g2_id].removed);
    assert_eq!(
        obs.state.lifecycle_log.last().map(String::as_str),
        Some("group_removed")
    );
    let leave_count = obs
        .state
        .lifecycle_log
        .iter()
        .filter(|e| e.as_str() == "workspace_leave")
        .count();
    let ws_removed_count = obs
        .state
        .lifecycle_log
        .iter()
        .filter(|e| e.as_str() == "ws_removed")
        .count();
    assert_eq!(leave_count, 5);
    assert_eq!(ws_removed_count, 5);
    let group_removed_pos = obs
        .state
        .lifecycle_log
        .iter()
        .position(|e| e.as_str() == "group_removed")
        .expect("group_removed");
    assert!(
        obs.state.lifecycle_log[..group_removed_pos]
            .iter()
            .filter(|e| e.as_str() == "workspace_leave")
            .count()
            == 5
    );

    // Destroying the remaining group handle and lowering workspace count still notifies live workspaces.
    let g1_handle = obs.state.groups[&g1_id].handle.clone().expect("g1");
    state.dispatch(Action::SetWorkspaceCount(6));
    pump_one(&mut display, &mut state, &mut obs);
    let ws6_again = obs
        .state
        .ws_by_name(&g1_id, "6")
        .handle
        .clone()
        .expect("ws6");
    let ws6_again_id = ws6_again.id();
    g1_handle.destroy();
    pump_one(&mut display, &mut state, &mut obs);
    state.dispatch(Action::SetWorkspaceCount(5));
    pump_one(&mut display, &mut state, &mut obs);
    assert!(obs.state.workspaces[&ws6_again_id].removed);

    toplevel.destroy();
    xdg_surface.destroy();
    surface.destroy();
    pump_two(&mut display, &mut state, &mut app, &mut obs);
}

#[test]
fn destroyed_group_still_updates_live_workspace_state() {
    let (mut display, mut state) = new_state("kylver-ext-ws-destroyed-group");
    let (_obs_srv, mut obs, _obs_reg) =
        connect_client(&display, ClientState::default(), WorkspaceClient::new(true));
    pump_one(&mut display, &mut state, &mut obs);

    let g1_id = obs.state.group_order[0].clone();
    let g1_handle = obs.state.groups[&g1_id].handle.clone().expect("g1");
    let ws1_id = obs
        .state
        .ws_by_name(&g1_id, "1")
        .handle
        .as_ref()
        .expect("ws1")
        .id();
    let ws2_id = obs
        .state
        .ws_by_name(&g1_id, "2")
        .handle
        .as_ref()
        .expect("ws2")
        .id();

    g1_handle.destroy();
    pump_one(&mut display, &mut state, &mut obs);

    let done_before = obs.state.done_count;
    state.dispatch(Action::SwitchWorkspace(2));
    pump_one(&mut display, &mut state, &mut obs);

    assert_eq!(obs.state.done_count, done_before + 1);
    assert_eq!(
        obs.state.workspaces[&ws1_id].state,
        Some(WorkspaceState::empty())
    );
    assert_eq!(
        obs.state.workspaces[&ws2_id].state,
        Some(WorkspaceState::Active)
    );
}

#[test]
fn unsupported_requests_do_not_starve_activate() {
    let (mut display, mut state) = new_state("kylver-ext-ws-no-starve");
    let (_obs_srv, mut obs, _obs_reg) =
        connect_client(&display, ClientState::default(), WorkspaceClient::new(true));
    pump_one(&mut display, &mut state, &mut obs);

    let g_id = obs.state.group_order[0].clone();
    let mgr = obs.state.manager.clone().expect("manager");
    let group_handle = obs.state.groups[&g_id].handle.clone().expect("group");
    let ws1 = obs
        .state
        .ws_by_name(&g_id, "1")
        .handle
        .clone()
        .expect("ws1");
    let ws4 = obs
        .state
        .ws_by_name(&g_id, "4")
        .handle
        .clone()
        .expect("ws4");

    for _ in 0..1200 {
        ws1.deactivate();
        ws1.assign(&group_handle);
        group_handle.create_workspace("ignored".to_owned());
        ws1.remove();
    }
    ws4.activate();
    mgr.commit();
    pump_one(&mut display, &mut state, &mut obs);
    assert_eq!(state.core.active_workspace(), 4);
}
