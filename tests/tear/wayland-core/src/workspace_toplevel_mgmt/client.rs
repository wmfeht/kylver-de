// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, HashMap, HashSet};
use std::os::fd::AsFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;

use kylver_compositor::security_context::SecurityContextHost;
use kylver_compositor::state::{ClientState, KylverState};
use kylver_protocol::wayland::client::{
    zwlr_foreign_toplevel_handle_v1::{self, State as ToplevelState, ZwlrForeignToplevelHandleV1},
    zwlr_foreign_toplevel_manager_v1::{self, ZwlrForeignToplevelManagerV1},
};
use smithay::reexports::wayland_server::{Client, Display};
use tear_host::Failure;
use wayland_client::backend::ObjectId;
use wayland_client::protocol::{
    wl_compositor::WlCompositor,
    wl_output::{self, WlOutput},
    wl_registry::{self, WlRegistry},
    wl_seat::WlSeat,
    wl_surface::WlSurface,
};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop};
use wayland_protocols::ext::session_lock::v1::client::{
    ext_session_lock_manager_v1::ExtSessionLockManagerV1,
    ext_session_lock_v1::{self, ExtSessionLockV1},
};
use wayland_protocols::ext::workspace::v1::client::{
    ext_workspace_group_handle_v1::{self, ExtWorkspaceGroupHandleV1, GroupCapabilities},
    ext_workspace_handle_v1::{
        self, ExtWorkspaceHandleV1, State as WorkspaceState, WorkspaceCapabilities,
    },
    ext_workspace_manager_v1::{self, ExtWorkspaceManagerV1},
};
use wayland_protocols::wp::security_context::v1::client::{
    wp_security_context_manager_v1::WpSecurityContextManagerV1,
    wp_security_context_v1::WpSecurityContextV1,
};
use wayland_protocols::xdg::dialog::v1::client::{
    xdg_dialog_v1::XdgDialogV1, xdg_wm_dialog_v1::XdgWmDialogV1,
};
use wayland_protocols::xdg::shell::client::{
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::{self, XdgToplevel},
    xdg_wm_base::XdgWmBase,
};

use kylver_tear_support::wayland::{
    insert_pair_client, pong_wm_base, pump_client_once, pump_server_only,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WsLifecycleEvent {
    GroupCreated(ObjectId),
    WorkspaceCreated(ObjectId),
    GroupOutputEnter { group: ObjectId, output: ObjectId },
    GroupOutputLeave { group: ObjectId, output: ObjectId },
    WorkspaceEnter { group: ObjectId, ws: ObjectId },
    WorkspaceLeave { group: ObjectId, ws: ObjectId },
    WorkspaceRemoved(ObjectId),
    GroupRemoved(ObjectId),
    Done,
    Finished,
}

#[derive(Debug, Default)]
pub struct WsGroupRecord {
    pub handle: Option<ExtWorkspaceGroupHandleV1>,
    pub capabilities: Option<GroupCapabilities>,
    pub outputs: Vec<ObjectId>,
    pub workspaces: Vec<ObjectId>,
    pub removed: bool,
    pub destroyed_by_client: bool,
    pub events_after_removed: bool,
}

#[derive(Debug, Default)]
pub struct WsHandleRecord {
    pub handle: Option<ExtWorkspaceHandleV1>,
    pub id: Option<String>,
    pub id_count: usize,
    pub id_changed: bool,
    pub name: Option<String>,
    pub coordinates: Option<Vec<u32>>,
    pub state: Option<WorkspaceState>,
    pub capabilities: Option<WorkspaceCapabilities>,
    pub removed: bool,
    pub destroyed_by_client: bool,
    pub events_after_removed: bool,
}

#[derive(Debug, Default)]
pub struct WsManagerRecord {
    pub handle: Option<ExtWorkspaceManagerV1>,
    pub groups: HashMap<ObjectId, WsGroupRecord>,
    pub group_order: Vec<ObjectId>,
    pub workspaces: HashMap<ObjectId, WsHandleRecord>,
    pub ws_order: Vec<ObjectId>,
    pub ws_to_group: HashMap<ObjectId, ObjectId>,
    pub done_count: usize,
    pub finished: bool,
    pub events_after_finished: bool,
    pub event_log: Vec<WsLifecycleEvent>,
    pub violation: Option<String>,
}

impl WsManagerRecord {
    pub fn reset_event_log(&mut self) {
        self.event_log.clear();
    }

    pub fn live_groups(&self) -> Vec<(&ObjectId, &WsGroupRecord)> {
        self.group_order
            .iter()
            .filter_map(|id| {
                let rec = self.groups.get(id)?;
                (!rec.removed).then_some((id, rec))
            })
            .collect()
    }

    pub fn live_workspaces_in_group(
        &self,
        group_id: &ObjectId,
    ) -> Vec<(&ObjectId, &WsHandleRecord)> {
        let Some(group) = self.groups.get(group_id) else {
            return Vec::new();
        };
        group
            .workspaces
            .iter()
            .filter_map(|wid| {
                let rec = self.workspaces.get(wid)?;
                (!rec.removed).then_some((wid, rec))
            })
            .collect()
    }

    pub fn ws_by_name(
        &self,
        group_id: &ObjectId,
        name: &str,
    ) -> Option<(&ObjectId, &WsHandleRecord)> {
        self.live_workspaces_in_group(group_id)
            .into_iter()
            .find(|(_, ws)| ws.name.as_deref() == Some(name))
    }

    pub fn note_violation(&mut self, msg: impl Into<String>) {
        if self.violation.is_none() {
            self.violation = Some(msg.into());
        }
    }
}

#[derive(Debug, Default)]
pub struct FtHandleRecord {
    pub handle: Option<ZwlrForeignToplevelHandleV1>,
    pub title: Option<String>,
    pub app_id: Option<String>,
    pub outputs: Vec<ObjectId>,
    pub states: Vec<ToplevelState>,
    pub state_event_count: usize,
    pub parent: Option<ObjectId>,
    pub parent_events: Vec<Option<ObjectId>>,
    pub done_count: usize,
    pub closed: bool,
    pub destroyed_by_client: bool,
    pub events_after_closed: bool,
}

#[derive(Debug, Default)]
pub struct FtManagerRecord {
    pub version: u32,
    pub handle: Option<ZwlrForeignToplevelManagerV1>,
    pub handles: HashMap<ObjectId, FtHandleRecord>,
    pub order: Vec<ObjectId>,
    pub finished: bool,
    pub events_after_finished: bool,
    pub parent_creation_violation: Option<String>,
}

impl FtManagerRecord {
    pub fn reset_counters(&mut self) {
        for rec in self.handles.values_mut() {
            rec.state_event_count = 0;
        }
    }

    pub fn id_by_title(&self, title: &str) -> Option<ObjectId> {
        self.order
            .iter()
            .find(|id| {
                self.handles
                    .get(*id)
                    .is_some_and(|r| !r.closed && r.title.as_deref() == Some(title))
            })
            .cloned()
    }

    pub fn by_title(&self, title: &str) -> Option<&FtHandleRecord> {
        self.id_by_title(title).and_then(|id| self.handles.get(&id))
    }
}

#[derive(Clone, Debug)]
pub struct OutputGlobalInfo {
    pub global_name: u32,
    pub version: u32,
    pub bound: Option<WlOutput>,
    pub name: Option<String>,
}

#[derive(Default)]
pub struct ObserverData {
    pub compositor: Option<WlCompositor>,
    pub seat_globals: Vec<(u32, u32)>,
    pub seats: Vec<WlSeat>,
    pub ext_ws_global: Option<(u32, u32)>,
    pub wlr_ft_global: Option<(u32, u32)>,
    pub auto_bind_outputs: bool,
    pub auto_bind_ws: bool,
    pub auto_bind_ft_version: Option<u32>,
    pub output_globals: BTreeMap<u32, OutputGlobalInfo>,
    pub ws_managers: HashMap<u8, WsManagerRecord>,
    pub ft: FtManagerRecord,
    pub destroyed_parent_ft_ids: HashSet<ObjectId>,
    pub released_output_ids: HashSet<ObjectId>,
    pub ws_manager_tag_seq: u8,
}

impl ObserverData {
    pub fn new(
        auto_bind_outputs: bool,
        auto_bind_ws: bool,
        auto_bind_ft_version: Option<u32>,
    ) -> Self {
        Self {
            auto_bind_outputs,
            auto_bind_ws,
            auto_bind_ft_version,
            ..Self::default()
        }
    }

    pub fn primary_ws(&self) -> Option<&WsManagerRecord> {
        self.ws_managers.get(&0)
    }

    pub fn primary_ws_mut(&mut self) -> Option<&mut WsManagerRecord> {
        self.ws_managers.get_mut(&0)
    }

    pub fn bound_output_by_name(&self, name: &str) -> Option<WlOutput> {
        self.output_globals
            .values()
            .find(|info| info.name.as_deref() == Some(name))
            .and_then(|info| info.bound.clone())
    }
}

fn on_obs_registry(
    state: &mut ObserverData,
    event: wl_registry::Event,
    reg: &WlRegistry,
    qh: &QueueHandle<ObserverData>,
) {
    match event {
        wl_registry::Event::Global {
            name,
            interface,
            version,
        } => match interface.as_str() {
            "wl_compositor" => {
                state.compositor = Some(reg.bind(name, version.min(6), qh, ()));
            }
            "wl_seat" => {
                state.seat_globals.push((name, version));
                state.seats.push(reg.bind(name, version.min(9), qh, ()));
            }
            "wl_output" => {
                let bound = state
                    .auto_bind_outputs
                    .then(|| reg.bind::<WlOutput, _, _>(name, version.min(4), qh, name));
                state.output_globals.insert(
                    name,
                    OutputGlobalInfo {
                        global_name: name,
                        version,
                        bound,
                        name: None,
                    },
                );
            }
            "ext_workspace_manager_v1" => {
                state.ext_ws_global = Some((name, version));
                if state.auto_bind_ws {
                    let mgr = reg.bind::<ExtWorkspaceManagerV1, _, _>(name, version.min(1), qh, 0);
                    state.ws_managers.insert(
                        0,
                        WsManagerRecord {
                            handle: Some(mgr),
                            ..WsManagerRecord::default()
                        },
                    );
                }
            }
            "zwlr_foreign_toplevel_manager_v1" => {
                state.wlr_ft_global = Some((name, version));
                if let Some(req_ver) = state.auto_bind_ft_version {
                    let bound_ver = version.min(req_ver).max(1);
                    let mgr =
                        reg.bind::<ZwlrForeignToplevelManagerV1, _, _>(name, bound_ver, qh, ());
                    state.ft = FtManagerRecord {
                        version: bound_ver,
                        handle: Some(mgr),
                        ..FtManagerRecord::default()
                    };
                }
            }
            _ => {}
        },
        wl_registry::Event::GlobalRemove { name } => {
            state.output_globals.remove(&name);
        }
        _ => {}
    }
}

impl Dispatch<WlOutput, u32> for ObserverData {
    fn event(
        state: &mut Self,
        _proxy: &WlOutput,
        event: wl_output::Event,
        global_name: &u32,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = event
            && let Some(info) = state.output_globals.get_mut(global_name)
        {
            info.name = Some(name);
        }
    }
}

impl Dispatch<ExtWorkspaceManagerV1, u8> for ObserverData {
    fn event(
        state: &mut Self,
        _proxy: &ExtWorkspaceManagerV1,
        event: ext_workspace_manager_v1::Event,
        tag: &u8,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        let Some(mgr) = state.ws_managers.get_mut(tag) else {
            return;
        };
        if mgr.finished {
            mgr.events_after_finished = true;
            mgr.note_violation(format!("ext_workspace event after finished: {event:?}"));
            return;
        }
        match event {
            ext_workspace_manager_v1::Event::WorkspaceGroup { workspace_group } => {
                let id = workspace_group.id();
                mgr.event_log
                    .push(WsLifecycleEvent::GroupCreated(id.clone()));
                mgr.group_order.push(id.clone());
                mgr.groups.insert(
                    id,
                    WsGroupRecord {
                        handle: Some(workspace_group),
                        ..WsGroupRecord::default()
                    },
                );
            }
            ext_workspace_manager_v1::Event::Workspace { workspace } => {
                let id = workspace.id();
                mgr.event_log
                    .push(WsLifecycleEvent::WorkspaceCreated(id.clone()));
                mgr.ws_order.push(id.clone());
                mgr.workspaces.insert(
                    id,
                    WsHandleRecord {
                        handle: Some(workspace),
                        ..WsHandleRecord::default()
                    },
                );
            }
            ext_workspace_manager_v1::Event::Done => {
                mgr.done_count += 1;
                mgr.event_log.push(WsLifecycleEvent::Done);
            }
            ext_workspace_manager_v1::Event::Finished => {
                mgr.finished = true;
                mgr.event_log.push(WsLifecycleEvent::Finished);
            }
            _ => {}
        }
    }

    wayland_client::event_created_child!(
        ObserverData,
        ExtWorkspaceManagerV1,
        [
            ext_workspace_manager_v1::EVT_WORKSPACE_GROUP_OPCODE => (ExtWorkspaceGroupHandleV1, 0_u8),
            ext_workspace_manager_v1::EVT_WORKSPACE_OPCODE => (ExtWorkspaceHandleV1, 0_u8),
        ]
    );
}

fn find_ws_manager_for_group<'a>(
    state: &'a mut ObserverData,
    group_id: &ObjectId,
) -> Option<&'a mut WsManagerRecord> {
    state
        .ws_managers
        .values_mut()
        .find(|m| m.groups.contains_key(group_id))
}

fn find_ws_manager_for_handle<'a>(
    state: &'a mut ObserverData,
    ws_id: &ObjectId,
) -> Option<&'a mut WsManagerRecord> {
    state
        .ws_managers
        .values_mut()
        .find(|m| m.workspaces.contains_key(ws_id))
}

impl Dispatch<ExtWorkspaceGroupHandleV1, u8> for ObserverData {
    fn event(
        state: &mut Self,
        group: &ExtWorkspaceGroupHandleV1,
        event: ext_workspace_group_handle_v1::Event,
        _tag: &u8,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        let gid = group.id();
        let Some(mgr) = find_ws_manager_for_group(state, &gid) else {
            return;
        };
        if mgr.finished {
            mgr.events_after_finished = true;
            mgr.note_violation(format!("group event after manager finished: {event:?}"));
        }
        let Some(rec) = mgr.groups.get_mut(&gid) else {
            return;
        };
        if rec.removed {
            rec.events_after_removed = true;
            mgr.note_violation(format!("group event after removed: {event:?}"));
            return;
        }
        let mut violation: Option<String> = None;
        match event {
            ext_workspace_group_handle_v1::Event::Capabilities { capabilities } => {
                rec.capabilities = capabilities.into_result().ok();
            }
            ext_workspace_group_handle_v1::Event::OutputEnter { output } => {
                let oid = output.id();
                if !rec.outputs.contains(&oid) {
                    rec.outputs.push(oid.clone());
                }
                mgr.event_log.push(WsLifecycleEvent::GroupOutputEnter {
                    group: gid,
                    output: oid,
                });
            }
            ext_workspace_group_handle_v1::Event::OutputLeave { output } => {
                let oid = output.id();
                if !rec.outputs.contains(&oid) {
                    violation = Some("group output_leave without matching output_enter".to_owned());
                }
                rec.outputs.retain(|id| id != &oid);
                mgr.event_log.push(WsLifecycleEvent::GroupOutputLeave {
                    group: gid,
                    output: oid,
                });
            }
            ext_workspace_group_handle_v1::Event::WorkspaceEnter { workspace } => {
                let wid = workspace.id();
                if let Some(prev) = mgr.ws_to_group.get(&wid)
                    && prev != &gid
                {
                    violation = Some("workspace entered second group without leave".to_owned());
                }
                if !rec.workspaces.contains(&wid) {
                    rec.workspaces.push(wid.clone());
                }
                mgr.ws_to_group.insert(wid.clone(), gid.clone());
                mgr.event_log.push(WsLifecycleEvent::WorkspaceEnter {
                    group: gid,
                    ws: wid,
                });
            }
            ext_workspace_group_handle_v1::Event::WorkspaceLeave { workspace } => {
                let wid = workspace.id();
                if !rec.workspaces.contains(&wid) {
                    violation = Some("workspace_leave without matching workspace_enter".to_owned());
                }
                rec.workspaces.retain(|id| id != &wid);
                if mgr.ws_to_group.get(&wid) == Some(&gid) {
                    mgr.ws_to_group.remove(&wid);
                }
                mgr.event_log.push(WsLifecycleEvent::WorkspaceLeave {
                    group: gid,
                    ws: wid,
                });
            }
            ext_workspace_group_handle_v1::Event::Removed => {
                if !rec.workspaces.is_empty() {
                    violation = Some(format!(
                        "group removed while {} workspace(s) still attached",
                        rec.workspaces.len()
                    ));
                }
                rec.removed = true;
                mgr.event_log.push(WsLifecycleEvent::GroupRemoved(gid));
            }
            _ => {}
        }
        if let Some(msg) = violation {
            mgr.note_violation(msg);
        }
    }
}

impl Dispatch<ExtWorkspaceHandleV1, u8> for ObserverData {
    fn event(
        state: &mut Self,
        ws: &ExtWorkspaceHandleV1,
        event: ext_workspace_handle_v1::Event,
        _tag: &u8,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        let wid = ws.id();
        let Some(mgr) = find_ws_manager_for_handle(state, &wid) else {
            return;
        };
        if mgr.finished {
            mgr.events_after_finished = true;
            mgr.note_violation(format!("workspace event after manager finished: {event:?}"));
        }
        let parent_group_destroyed = mgr
            .ws_to_group
            .get(&wid)
            .and_then(|gid| mgr.groups.get(gid))
            .is_some_and(|g| g.destroyed_by_client);
        let attached_to_live_group = mgr.ws_to_group.contains_key(&wid);
        let Some(rec) = mgr.workspaces.get_mut(&wid) else {
            return;
        };
        if rec.removed {
            rec.events_after_removed = true;
            mgr.note_violation(format!("workspace event after removed: {event:?}"));
            return;
        }
        match event {
            ext_workspace_handle_v1::Event::Id { id } => {
                rec.id_count += 1;
                if let Some(ref prev) = rec.id
                    && prev != &id
                {
                    rec.id_changed = true;
                }
                rec.id = Some(id);
            }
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
                mgr.ws_to_group.remove(&wid);
                rec.removed = true;
                mgr.event_log.push(WsLifecycleEvent::WorkspaceRemoved(wid));
                if attached_to_live_group && !parent_group_destroyed {
                    mgr.note_violation("workspace removed while still assigned to live group");
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrForeignToplevelManagerV1, ()> for ObserverData {
    fn event(
        state: &mut Self,
        _proxy: &ZwlrForeignToplevelManagerV1,
        event: zwlr_foreign_toplevel_manager_v1::Event,
        (): &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if state.ft.finished {
            state.ft.events_after_finished = true;
            return;
        }
        match event {
            zwlr_foreign_toplevel_manager_v1::Event::Toplevel { toplevel } => {
                let id = toplevel.id();
                state.ft.order.push(id.clone());
                state.ft.handles.insert(
                    id,
                    FtHandleRecord {
                        handle: Some(toplevel),
                        ..FtHandleRecord::default()
                    },
                );
            }
            zwlr_foreign_toplevel_manager_v1::Event::Finished => {
                state.ft.finished = true;
            }
            _ => {}
        }
    }

    wayland_client::event_created_child!(
        ObserverData,
        ZwlrForeignToplevelManagerV1,
        [
            zwlr_foreign_toplevel_manager_v1::EVT_TOPLEVEL_OPCODE => (
                ZwlrForeignToplevelHandleV1,
                ()
            ),
        ]
    );
}

fn decode_ft_states(bytes: &[u8]) -> Vec<ToplevelState> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .copied()
        .filter_map(|c| ToplevelState::try_from(u32::from_ne_bytes(c)).ok())
        .collect()
}

impl Dispatch<ZwlrForeignToplevelHandleV1, ()> for ObserverData {
    fn event(
        state: &mut Self,
        handle: &ZwlrForeignToplevelHandleV1,
        event: zwlr_foreign_toplevel_handle_v1::Event,
        (): &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        let hid = handle.id();
        if state.ft.finished {
            state.ft.events_after_finished = true;
        }
        let parent_exists_check = if let zwlr_foreign_toplevel_handle_v1::Event::Parent {
            parent: Some(ref p),
        } = event
        {
            !state.ft.handles.contains_key(&p.id())
        } else {
            false
        };
        if parent_exists_check {
            state.ft.parent_creation_violation =
                Some("parent event referenced unknown handle".to_owned());
        }
        let Some(rec) = state.ft.handles.get_mut(&hid) else {
            return;
        };
        if rec.closed {
            rec.events_after_closed = true;
            return;
        }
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
                rec.states = decode_ft_states(&raw);
                rec.state_event_count += 1;
            }
            zwlr_foreign_toplevel_handle_v1::Event::Parent { parent } => {
                let pid = parent.map(|p| p.id());
                rec.parent.clone_from(&pid);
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

kylver_tear_support::wl_dispatch!(ObserverData, WlRegistry, () => on_obs_registry(proxy, queue));
delegate_noop!(ObserverData: ignore WlCompositor);
delegate_noop!(ObserverData: ignore WlSurface);
delegate_noop!(ObserverData: ignore WlSeat);

pub struct ConnectedObserver {
    pub _server_client: Option<Client>,
    pub conn: Connection,
    pub queue: EventQueue<ObserverData>,
    pub qh: QueueHandle<ObserverData>,
    pub registry: WlRegistry,
    pub data: ObserverData,
}

impl ConnectedObserver {
    pub fn connect_pair(
        display: &mut Display<KylverState>,
        auto_bind_outputs: bool,
        auto_bind_ws: bool,
        auto_bind_ft_version: Option<u32>,
    ) -> Result<Self, Failure> {
        let (server_client, conn) = insert_pair_client(display, ClientState::default())?;
        let queue = conn.new_event_queue::<ObserverData>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        Ok(Self {
            _server_client: Some(server_client),
            conn,
            queue,
            qh,
            registry,
            data: ObserverData::new(auto_bind_outputs, auto_bind_ws, auto_bind_ft_version),
        })
    }

    pub fn connect_stream(
        stream: UnixStream,
        auto_bind_outputs: bool,
        auto_bind_ws: bool,
        auto_bind_ft_version: Option<u32>,
    ) -> Result<Self, Failure> {
        let conn = Connection::from_socket(stream)
            .map_err(|e| Failure::assert("obs-conn", format!("Connection::from_socket: {e}")))?;
        let queue = conn.new_event_queue::<ObserverData>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        Ok(Self {
            _server_client: None,
            conn,
            queue,
            qh,
            registry,
            data: ObserverData::new(auto_bind_outputs, auto_bind_ws, auto_bind_ft_version),
        })
    }

    pub fn bind_extra_ws_manager(&mut self) -> Result<u8, Failure> {
        let (name, ver) = self
            .data
            .ext_ws_global
            .ok_or_else(|| Failure::assert("ext-ws-missing", "missing ext_workspace_manager_v1"))?;
        self.data.ws_manager_tag_seq = self.data.ws_manager_tag_seq.wrapping_add(1).max(1);
        let tag = self.data.ws_manager_tag_seq;
        let mgr =
            self.registry
                .bind::<ExtWorkspaceManagerV1, _, _>(name, ver.min(1), &self.qh, tag);
        self.data.ws_managers.insert(
            tag,
            WsManagerRecord {
                handle: Some(mgr),
                ..WsManagerRecord::default()
            },
        );
        Ok(tag)
    }

    pub fn rebind_primary_ws_manager(&mut self) -> Result<(), Failure> {
        let (name, ver) = self
            .data
            .ext_ws_global
            .ok_or_else(|| Failure::assert("ext-ws-missing", "missing ext_workspace_manager_v1"))?;
        let mgr = self
            .registry
            .bind::<ExtWorkspaceManagerV1, _, _>(name, ver.min(1), &self.qh, 0);
        self.data.ws_managers.insert(
            0,
            WsManagerRecord {
                handle: Some(mgr),
                ..WsManagerRecord::default()
            },
        );
        Ok(())
    }

    pub fn rebind_ft_manager(&mut self, req_ver: u32) -> Result<(), Failure> {
        let (name, ver) = self.data.wlr_ft_global.ok_or_else(|| {
            Failure::assert("wlr-ft-missing", "missing zwlr_foreign_toplevel_manager_v1")
        })?;
        let bound_ver = ver.min(req_ver).max(1);
        let mgr =
            self.registry
                .bind::<ZwlrForeignToplevelManagerV1, _, _>(name, bound_ver, &self.qh, ());
        self.data.ft = FtManagerRecord {
            version: bound_ver,
            handle: Some(mgr),
            ..FtManagerRecord::default()
        };
        self.data.destroyed_parent_ft_ids.clear();
        Ok(())
    }

    pub fn bind_unbound_outputs(&mut self) -> Vec<WlOutput> {
        let mut newly_bound = Vec::new();
        for info in self.data.output_globals.values_mut() {
            if info.bound.is_none() {
                let out = self.registry.bind::<WlOutput, _, _>(
                    info.global_name,
                    info.version.min(4),
                    &self.qh,
                    info.global_name,
                );
                info.bound = Some(out.clone());
                newly_bound.push(out);
            }
        }
        newly_bound
    }

    pub fn release_all_outputs(&mut self) {
        for info in self.data.output_globals.values_mut() {
            if let Some(out) = info.bound.take() {
                self.data.released_output_ids.insert(out.id());
                out.release();
            }
        }
    }

    pub fn release_resources(mut self) {
        self.release_all_outputs();
        for seat in self.data.seats.drain(..) {
            seat.release();
        }
        for mgr in self.data.ws_managers.values_mut() {
            for g in mgr.groups.values_mut() {
                if let Some(h) = g.handle.take() {
                    h.destroy();
                }
            }
            for w in mgr.workspaces.values_mut() {
                if let Some(h) = w.handle.take() {
                    h.destroy();
                }
            }
            if let Some(h) = mgr.handle.take() {
                h.stop();
            }
        }
        for hrec in self.data.ft.handles.values_mut() {
            if let Some(h) = hrec.handle.take() {
                h.destroy();
            }
        }
        if let Some(h) = self.data.ft.handle.take() {
            h.stop();
        }
        let _ = self.conn.flush();
    }
}

#[derive(Default)]
pub struct AppData {
    pub compositor: Option<WlCompositor>,
    pub wm_base: Option<XdgWmBase>,
    pub wm_dialog: Option<XdgWmDialogV1>,
    pub sec_ctx_mgr: Option<WpSecurityContextManagerV1>,
    pub close_counts: HashMap<ObjectId, usize>,
    pub total_close_count: usize,
}

fn on_app_registry(
    state: &mut AppData,
    event: wl_registry::Event,
    reg: &WlRegistry,
    qh: &QueueHandle<AppData>,
) {
    if let wl_registry::Event::Global {
        name,
        interface,
        version,
    } = event
    {
        match interface.as_str() {
            "wl_compositor" => state.compositor = Some(reg.bind(name, version.min(6), qh, ())),
            "xdg_wm_base" => state.wm_base = Some(reg.bind(name, version.min(6), qh, ())),
            "xdg_wm_dialog_v1" => state.wm_dialog = Some(reg.bind(name, version.min(1), qh, ())),
            "wp_security_context_manager_v1" => {
                state.sec_ctx_mgr = Some(reg.bind(name, version.min(1), qh, ()));
            }
            _ => {}
        }
    }
}

fn on_app_xdg_surface(_state: &mut AppData, event: xdg_surface::Event, proxy: &XdgSurface) {
    if let xdg_surface::Event::Configure { serial } = event {
        proxy.ack_configure(serial);
    }
}

fn on_app_toplevel(state: &mut AppData, event: xdg_toplevel::Event, proxy: &XdgToplevel) {
    if matches!(event, xdg_toplevel::Event::Close) {
        *state.close_counts.entry(proxy.id()).or_insert(0) += 1;
        state.total_close_count += 1;
    }
}

kylver_tear_support::wl_dispatch!(AppData, WlRegistry, () => on_app_registry(proxy, queue));
kylver_tear_support::wl_dispatch!(AppData, XdgWmBase, () => pong_wm_base(proxy));
kylver_tear_support::wl_dispatch!(AppData, XdgSurface, () => on_app_xdg_surface(proxy));
kylver_tear_support::wl_dispatch!(AppData, XdgToplevel, () => on_app_toplevel(proxy));
delegate_noop!(AppData: ignore WlCompositor);
delegate_noop!(AppData: ignore WlSurface);
delegate_noop!(AppData: ignore XdgWmDialogV1);
delegate_noop!(AppData: ignore XdgDialogV1);
delegate_noop!(AppData: ignore WpSecurityContextManagerV1);
delegate_noop!(AppData: ignore WpSecurityContextV1);

pub struct AppWindowHandle {
    pub surface: WlSurface,
    pub xdg_surface: XdgSurface,
    pub toplevel: XdgToplevel,
    pub dialog: Option<XdgDialogV1>,
}

impl AppWindowHandle {
    pub fn destroy(self) {
        if let Some(d) = self.dialog {
            d.destroy();
        }
        self.toplevel.destroy();
        self.xdg_surface.destroy();
        self.surface.destroy();
    }
}

pub struct ConnectedApp {
    pub _server_client: Client,
    pub conn: Connection,
    pub queue: EventQueue<AppData>,
    pub qh: QueueHandle<AppData>,
    pub _registry: WlRegistry,
    pub data: AppData,
}

impl ConnectedApp {
    pub fn connect(display: &mut Display<KylverState>) -> Result<Self, Failure> {
        let (server_client, conn) = insert_pair_client(display, ClientState::default())?;
        let queue = conn.new_event_queue::<AppData>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        Ok(Self {
            _server_client: server_client,
            conn,
            queue,
            qh,
            _registry: registry,
            data: AppData::default(),
        })
    }

    pub fn create_window(
        &self,
        title: &str,
        app_id: &str,
        parent: Option<&XdgToplevel>,
        commit_now: bool,
    ) -> Result<AppWindowHandle, Failure> {
        let compositor = self
            .data
            .compositor
            .as_ref()
            .ok_or_else(|| Failure::assert("app-compositor", "missing wl_compositor"))?;
        let wm_base = self
            .data
            .wm_base
            .as_ref()
            .ok_or_else(|| Failure::assert("app-wm-base", "missing xdg_wm_base"))?;
        let surface = compositor.create_surface(&self.qh, ());
        let xdg_surface = wm_base.get_xdg_surface(&surface, &self.qh, ());
        let toplevel = xdg_surface.get_toplevel(&self.qh, ());
        toplevel.set_title(title.to_owned());
        toplevel.set_app_id(app_id.to_owned());
        if let Some(p) = parent {
            toplevel.set_parent(Some(p));
        }
        if commit_now {
            surface.commit();
        }
        Ok(AppWindowHandle {
            surface,
            xdg_surface,
            toplevel,
            dialog: None,
        })
    }

    pub fn create_sandboxed_stream(
        &mut self,
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        sec_host: &mut SecurityContextHost,
        sock_path: PathBuf,
        app_id: &str,
        instance_id: &str,
    ) -> Result<(UnixStream, UnixStream), Failure> {
        let sec_mgr = self.data.sec_ctx_mgr.clone().ok_or_else(|| {
            Failure::assert("sec-ctx-mgr", "missing wp_security_context_manager_v1")
        })?;
        let listener = UnixListener::bind(&sock_path)
            .map_err(|e| Failure::assert("sec-bind", format!("bind {sock_path:?}: {e}")))?;
        let (close_read, close_write) =
            UnixStream::pair().map_err(|e| Failure::assert("sec-pair", format!("{e}")))?;
        let ctx = sec_mgr.create_listener(listener.as_fd(), close_read.as_fd(), &self.qh, ());
        ctx.set_sandbox_engine("flatpak".to_owned());
        ctx.set_app_id(app_id.to_owned());
        ctx.set_instance_id(instance_id.to_owned());
        ctx.commit();
        ctx.destroy();
        drop(listener);
        drop(close_read);

        let dh = display.handle();
        for _ in 0..6 {
            let _ = self.conn.flush();
            sec_host.poll(state, &dh);
            pump_server_only(display, state);
            let _ = pump_client_once(&self.conn, &mut self.queue, &mut self.data);
            sec_host.poll(state, &dh);
        }
        let stream = UnixStream::connect(&sock_path)
            .map_err(|e| Failure::assert("sec-connect", format!("connect {sock_path:?}: {e}")))?;
        Ok((stream, close_write))
    }
}

#[derive(Default)]
pub struct LockerData {
    pub lock_mgr: Option<ExtSessionLockManagerV1>,
    pub locked: bool,
    pub finished: bool,
}

fn on_locker_registry(
    state: &mut LockerData,
    event: wl_registry::Event,
    reg: &WlRegistry,
    qh: &QueueHandle<LockerData>,
) {
    if let wl_registry::Event::Global {
        name,
        interface,
        version,
    } = event
        && interface == "ext_session_lock_manager_v1"
    {
        state.lock_mgr = Some(reg.bind(name, version.min(1), qh, ()));
    }
}

fn on_session_lock(state: &mut LockerData, event: ext_session_lock_v1::Event) {
    match event {
        ext_session_lock_v1::Event::Locked => state.locked = true,
        ext_session_lock_v1::Event::Finished => {
            state.finished = true;
            state.locked = false;
        }
        _ => {}
    }
}

kylver_tear_support::wl_dispatch!(LockerData, WlRegistry, () => on_locker_registry(proxy, queue));
kylver_tear_support::wl_dispatch!(LockerData, ExtSessionLockV1, () => on_session_lock);
delegate_noop!(LockerData: ignore ExtSessionLockManagerV1);

pub struct ConnectedLocker {
    pub _server_client: Client,
    pub conn: Connection,
    pub queue: EventQueue<LockerData>,
    pub qh: QueueHandle<LockerData>,
    pub _registry: WlRegistry,
    pub data: LockerData,
    pub active_lock: Option<ExtSessionLockV1>,
}

impl ConnectedLocker {
    pub fn connect(display: &mut Display<KylverState>) -> Result<Self, Failure> {
        let (server_client, conn) = insert_pair_client(display, ClientState::default())?;
        let queue = conn.new_event_queue::<LockerData>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        Ok(Self {
            _server_client: server_client,
            conn,
            queue,
            qh,
            _registry: registry,
            data: LockerData::default(),
            active_lock: None,
        })
    }

    pub fn lock(&mut self) -> Result<(), Failure> {
        let mgr =
            self.data.lock_mgr.as_ref().ok_or_else(|| {
                Failure::assert("lock-mgr", "missing ext_session_lock_manager_v1")
            })?;
        self.data.locked = false;
        self.data.finished = false;
        self.active_lock = Some(mgr.lock(&self.qh, ()));
        Ok(())
    }

    pub fn unlock(&mut self) {
        if let Some(lock) = self.active_lock.take() {
            lock.unlock_and_destroy();
        }
        self.data.locked = false;
    }
}
