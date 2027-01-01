// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, HashMap};

use kylver_core::{Action, OutputCoreState, OutputId};
use smithay::{
    output::{Output, WeakOutput},
    reexports::{
        wayland_protocols::ext::workspace::v1::server::{
            ext_workspace_group_handle_v1::{self, ExtWorkspaceGroupHandleV1, GroupCapabilities},
            ext_workspace_handle_v1::{
                self, ExtWorkspaceHandleV1, State as WorkspaceState, WorkspaceCapabilities,
            },
            ext_workspace_manager_v1::{self, ExtWorkspaceManagerV1},
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak,
            backend::{ClientId, ObjectId},
            protocol::wl_output::WlOutput,
        },
    },
};
use tracing::debug;

use crate::state::KylverState;

const MAX_PENDING_WORKSPACE_OPS: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WorkspaceManagerId(u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExtWorkspaceGroupData {
    manager_id: WorkspaceManagerId,
    output_id: OutputId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExtWorkspaceHandleData {
    manager_id: WorkspaceManagerId,
    output_id: OutputId,
    workspace: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct WorkspaceSnapshot {
    id: String,
    name: String,
    coordinates: Vec<u8>,
    state: WorkspaceState,
    capabilities: WorkspaceCapabilities,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct GroupSnapshot {
    output_id: OutputId,
    output: Output,
    capabilities: GroupCapabilities,
    workspaces: BTreeMap<u32, WorkspaceSnapshot>,
}

struct BoundWorkspace {
    resource: Option<ExtWorkspaceHandleV1>,
    last_sent: WorkspaceSnapshot,
}

struct BoundGroup {
    resource: Option<ExtWorkspaceGroupHandleV1>,
    output: WeakOutput,
    entered_outputs: Vec<Weak<WlOutput>>,
    last_caps: GroupCapabilities,
    workspaces: BTreeMap<u32, BoundWorkspace>,
}

#[derive(Clone, Debug)]
enum PendingOp {
    Activate(ObjectId),
    Deactivate(ObjectId),
    Assign {
        workspace: ObjectId,
        group: ObjectId,
    },
    CreateWorkspace {
        group: ObjectId,
    },
    Remove(ObjectId),
}

struct BoundManager {
    resource: ExtWorkspaceManagerV1,
    groups: BTreeMap<OutputId, BoundGroup>,
    pending_ops: Vec<PendingOp>,
    pending_overflow: bool,
}

pub struct ExtWorkspaceState {
    next_manager_id: u64,
    suppress_sync: bool,
    managers: HashMap<WorkspaceManagerId, BoundManager>,
}

impl Default for ExtWorkspaceState {
    fn default() -> Self {
        Self::new()
    }
}

impl ExtWorkspaceState {
    #[must_use]
    pub fn new() -> Self {
        Self {
            next_manager_id: 1,
            suppress_sync: false,
            managers: HashMap::new(),
        }
    }

    fn allocate_manager_id(&mut self) -> WorkspaceManagerId {
        let id = WorkspaceManagerId(self.next_manager_id);
        self.next_manager_id = self.next_manager_id.wrapping_add(1).max(1);
        id
    }

    #[must_use]
    pub fn bound_manager_count(&self) -> usize {
        self.managers.len()
    }
}

pub fn register_ext_workspace_global(display_handle: &DisplayHandle) {
    let _ = display_handle.create_global::<KylverState, ExtWorkspaceManagerV1, ()>(
        ExtWorkspaceManagerV1::interface().version,
        (),
    );
}

pub(crate) fn sync_wl_output_membership(
    entered: &mut Vec<Weak<WlOutput>>,
    desired: &[WlOutput],
    mut on_enter: impl FnMut(&WlOutput),
    mut on_leave: impl FnMut(&WlOutput),
) -> bool {
    let mut changed = false;
    for weak in entered.iter() {
        if let Ok(existing) = weak.upgrade()
            && existing.is_alive()
            && !desired.iter().any(|cur| cur.id() == existing.id())
        {
            on_leave(&existing);
            changed = true;
        }
    }
    for cur in desired {
        if !cur.is_alive() {
            continue;
        }
        let already_entered = entered
            .iter()
            .filter_map(|weak| weak.upgrade().ok())
            .any(|existing| existing.id() == cur.id());
        if !already_entered {
            on_enter(cur);
            changed = true;
        }
    }
    entered.clear();
    entered.extend(
        desired
            .iter()
            .filter(|out| out.is_alive())
            .map(Resource::downgrade),
    );
    changed
}

fn emit_output_leaves(entered: &mut Vec<Weak<WlOutput>>, mut on_leave: impl FnMut(&WlOutput)) {
    for weak in entered.drain(..) {
        if let Ok(wl_out) = weak.upgrade()
            && wl_out.is_alive()
        {
            on_leave(&wl_out);
        }
    }
}

fn snapshot_groups(state: &KylverState) -> BTreeMap<OutputId, GroupSnapshot> {
    let mut groups = BTreeMap::new();
    for managed in state.outputs.iter().filter(|out| out.is_independent()) {
        if managed.global.is_none() {
            continue;
        }
        let active_ws = state.core.active_workspace_on(managed.id);
        let summaries = state
            .core
            .configured_workspace_summaries_for_output(managed.id);
        let mut workspaces = BTreeMap::new();
        for summary in summaries {
            let mut ws_state = WorkspaceState::empty();
            if summary.active || summary.id == active_ws {
                ws_state |= WorkspaceState::Active;
            }
            if state.core.workspace_has_urgent_on(managed.id, summary.id) {
                ws_state |= WorkspaceState::Urgent;
            }
            let coord = summary.id.saturating_sub(1);
            workspaces.insert(
                summary.id,
                WorkspaceSnapshot {
                    id: format!("output-{}:ws-{}", managed.id.0, summary.id),
                    name: summary.id.to_string(),
                    coordinates: coord.to_ne_bytes().to_vec(),
                    state: ws_state,
                    capabilities: WorkspaceCapabilities::Activate,
                },
            );
        }
        groups.insert(
            managed.id,
            GroupSnapshot {
                output_id: managed.id,
                output: managed.wl_output.clone(),
                // Kylver manages contiguous configured workspace slots (1..=workspace_count)
                // rather than arbitrary dynamically named per-group workspaces.
                capabilities: GroupCapabilities::empty(),
                workspaces,
            },
        );
    }
    groups
}

struct ManagerEmitter<'a> {
    manager_id: WorkspaceManagerId,
    manager: &'a ExtWorkspaceManagerV1,
    display: &'a DisplayHandle,
    client: &'a Client,
}

impl ManagerEmitter<'_> {
    fn create_workspace(
        &self,
        group: &ExtWorkspaceGroupHandleV1,
        output_id: OutputId,
        index: u32,
        snap: &WorkspaceSnapshot,
    ) -> Option<BoundWorkspace> {
        let data = ExtWorkspaceHandleData {
            manager_id: self.manager_id,
            output_id,
            workspace: index,
        };
        let ws = self
            .client
            .create_resource::<ExtWorkspaceHandleV1, ExtWorkspaceHandleData, KylverState>(
                self.display,
                self.manager.version(),
                data,
            )
            .ok()?;
        self.manager.workspace(&ws);
        ws.id(snap.id.clone());
        ws.name(snap.name.clone());
        ws.coordinates(snap.coordinates.clone());
        ws.state(snap.state);
        ws.capabilities(snap.capabilities);
        group.workspace_enter(&ws);
        Some(BoundWorkspace {
            resource: Some(ws),
            last_sent: snap.clone(),
        })
    }

    fn create_group(&self, snap: &GroupSnapshot) -> Option<BoundGroup> {
        let data = ExtWorkspaceGroupData {
            manager_id: self.manager_id,
            output_id: snap.output_id,
        };
        let group = self
            .client
            .create_resource::<ExtWorkspaceGroupHandleV1, ExtWorkspaceGroupData, KylverState>(
                self.display,
                self.manager.version(),
                data,
            )
            .ok()?;
        self.manager.workspace_group(&group);
        group.capabilities(snap.capabilities);

        let desired_outputs: Vec<WlOutput> = snap.output.client_outputs(self.client).collect();
        let mut entered_outputs = Vec::new();
        let _ = sync_wl_output_membership(
            &mut entered_outputs,
            &desired_outputs,
            |out| group.output_enter(out),
            |out| group.output_leave(out),
        );

        let mut workspaces = BTreeMap::new();
        for (&index, ws_snap) in &snap.workspaces {
            if let Some(bound_ws) = self.create_workspace(&group, snap.output_id, index, ws_snap) {
                workspaces.insert(index, bound_ws);
            }
        }
        Some(BoundGroup {
            resource: Some(group),
            output: snap.output.downgrade(),
            entered_outputs,
            last_caps: snap.capabilities,
            workspaces,
        })
    }

    fn sync_group(&self, bound: &mut BoundGroup, snap: &GroupSnapshot) -> bool {
        let mut changed = false;
        let removed_ws: Vec<u32> = bound
            .workspaces
            .keys()
            .copied()
            .filter(|idx| !snap.workspaces.contains_key(idx))
            .collect();
        let Some(group_res) = bound.resource.clone() else {
            for idx in removed_ws {
                if let Some(mut ws) = bound.workspaces.remove(&idx)
                    && let Some(ws_res) = ws.resource.take()
                {
                    ws_res.removed();
                    changed = true;
                }
            }
            for (&idx, ws_snap) in &snap.workspaces {
                if let Some(ws) = bound.workspaces.get_mut(&idx)
                    && update_workspace(ws, ws_snap)
                {
                    changed = true;
                }
            }
            return changed;
        };
        if bound.last_caps != snap.capabilities {
            group_res.capabilities(snap.capabilities);
            bound.last_caps = snap.capabilities;
            changed = true;
        }
        let desired_outputs: Vec<WlOutput> = snap.output.client_outputs(self.client).collect();
        if sync_wl_output_membership(
            &mut bound.entered_outputs,
            &desired_outputs,
            |out| group_res.output_enter(out),
            |out| group_res.output_leave(out),
        ) {
            changed = true;
        }
        bound.output = snap.output.downgrade();

        for idx in removed_ws {
            if let Some(mut ws) = bound.workspaces.remove(&idx) {
                if let Some(ws_res) = ws.resource.take() {
                    group_res.workspace_leave(&ws_res);
                    ws_res.removed();
                }
                changed = true;
            }
        }

        for (&idx, ws_snap) in &snap.workspaces {
            if let Some(ws) = bound.workspaces.get_mut(&idx) {
                if update_workspace(ws, ws_snap) {
                    changed = true;
                }
            } else if let Some(new_ws) =
                self.create_workspace(&group_res, snap.output_id, idx, ws_snap)
            {
                bound.workspaces.insert(idx, new_ws);
                changed = true;
            }
        }
        changed
    }

    fn sync_all(
        &self,
        groups: &mut BTreeMap<OutputId, BoundGroup>,
        snapshot: &BTreeMap<OutputId, GroupSnapshot>,
    ) -> bool {
        let mut changed = false;
        let removed_ids: Vec<OutputId> = groups
            .keys()
            .copied()
            .filter(|id| !snapshot.contains_key(id))
            .collect();
        for out_id in removed_ids {
            if let Some(mut group) = groups.remove(&out_id)
                && remove_group(&mut group)
            {
                changed = true;
            }
        }
        for (&out_id, snap) in snapshot {
            if let Some(group) = groups.get_mut(&out_id) {
                if self.sync_group(group, snap) {
                    changed = true;
                }
            } else if let Some(group) = self.create_group(snap) {
                groups.insert(out_id, group);
                changed = true;
            }
        }
        changed
    }
}

fn remove_group(group: &mut BoundGroup) -> bool {
    let mut changed = false;
    let group_res = group.resource.take();
    for (_, mut ws) in std::mem::take(&mut group.workspaces) {
        if let Some(ws_res) = ws.resource.take() {
            if let Some(ref g) = group_res {
                g.workspace_leave(&ws_res);
            }
            ws_res.removed();
            changed = true;
        }
    }
    if let Some(group_res) = group_res {
        emit_output_leaves(&mut group.entered_outputs, |wl_out| {
            group_res.output_leave(wl_out);
        });
        group_res.removed();
        changed = true;
    } else {
        group.entered_outputs.clear();
    }
    changed
}

fn update_workspace(ws: &mut BoundWorkspace, snap: &WorkspaceSnapshot) -> bool {
    let Some(ws_res) = ws.resource.as_ref() else {
        ws.last_sent = snap.clone();
        return false;
    };
    let mut changed = false;
    if ws.last_sent.name != snap.name {
        ws_res.name(snap.name.clone());
        ws.last_sent.name.clone_from(&snap.name);
        changed = true;
    }
    if ws.last_sent.coordinates != snap.coordinates {
        ws_res.coordinates(snap.coordinates.clone());
        ws.last_sent.coordinates.clone_from(&snap.coordinates);
        changed = true;
    }
    if ws.last_sent.state != snap.state {
        ws_res.state(snap.state);
        ws.last_sent.state = snap.state;
        changed = true;
    }
    if ws.last_sent.capabilities != snap.capabilities {
        ws_res.capabilities(snap.capabilities);
        ws.last_sent.capabilities = snap.capabilities;
        changed = true;
    }
    changed
}

pub fn sync_ext_workspaces(state: &mut KylverState) {
    if state.ext_workspace.suppress_sync || state.ext_workspace.managers.is_empty() {
        return;
    }
    let snapshot = snapshot_groups(state);
    let display = state.display_handle.clone();
    let mut disconnected = Vec::new();
    for (&manager_id, bound) in &mut state.ext_workspace.managers {
        let Some(client) = bound.resource.client() else {
            disconnected.push(manager_id);
            continue;
        };
        let emitter = ManagerEmitter {
            manager_id,
            manager: &bound.resource,
            display: &display,
            client: &client,
        };
        if emitter.sync_all(&mut bound.groups, &snapshot) {
            bound.resource.done();
        }
    }
    for manager_id in disconnected {
        state.ext_workspace.managers.remove(&manager_id);
    }
}

pub fn on_wl_output_bound(state: &mut KylverState, output: &Output, wl_output: &WlOutput) {
    if state.ext_workspace.suppress_sync || state.ext_workspace.managers.is_empty() {
        return;
    }
    let Some(output_id) = state.outputs.output_by_wl_output(output).map(|m| m.id) else {
        return;
    };
    let Some(client_id) = wl_output.client().map(|c| c.id()) else {
        return;
    };
    for bound in state.ext_workspace.managers.values_mut() {
        if bound.resource.client().map(|c| c.id()).as_ref() != Some(&client_id) {
            continue;
        }
        let Some(group) = bound.groups.get_mut(&output_id) else {
            continue;
        };
        let Some(group_res) = group.resource.as_ref() else {
            continue;
        };
        let already = group
            .entered_outputs
            .iter()
            .filter_map(|w| w.upgrade().ok())
            .any(|o| o.id() == wl_output.id());
        if !already && wl_output.is_alive() {
            group_res.output_enter(wl_output);
            group.entered_outputs.push(wl_output.downgrade());
            bound.resource.done();
        }
    }
}

fn queue_op(state: &mut KylverState, manager_id: WorkspaceManagerId, op: PendingOp) {
    let Some(bound) = state.ext_workspace.managers.get_mut(&manager_id) else {
        return;
    };
    if bound.pending_ops.len() >= MAX_PENDING_WORKSPACE_OPS {
        if !bound.pending_overflow {
            bound.pending_overflow = true;
            debug!(
                ?manager_id,
                "dropping ext_workspace_manager_v1 ops past queue cap"
            );
        }
        return;
    }
    bound.pending_ops.push(op);
}

fn ws_object_id(resource: &ExtWorkspaceHandleV1) -> ObjectId {
    Resource::id(resource)
}

fn resolve_live_workspace(
    bound: &BoundManager,
    workspace_obj: &ObjectId,
) -> Option<(OutputId, u32)> {
    for (&output_id, group) in &bound.groups {
        for (&index, ws) in &group.workspaces {
            if ws
                .resource
                .as_ref()
                .is_some_and(|r| ws_object_id(r) == *workspace_obj)
            {
                return Some((output_id, index));
            }
        }
    }
    None
}

fn resolve_live_group(bound: &BoundManager, group_obj: &ObjectId) -> Option<OutputId> {
    bound.groups.iter().find_map(|(&output_id, group)| {
        group
            .resource
            .as_ref()
            .is_some_and(|r| r.id() == *group_obj)
            .then_some(output_id)
    })
}

fn commit_pending_ops(state: &mut KylverState, manager_id: WorkspaceManagerId) {
    let Some(ops) = state
        .ext_workspace
        .managers
        .get_mut(&manager_id)
        .map(|bound| {
            bound.pending_overflow = false;
            std::mem::take(&mut bound.pending_ops)
        })
    else {
        return;
    };
    if ops.is_empty() {
        return;
    }
    let prev_suppress = state.ext_workspace.suppress_sync;
    state.ext_workspace.suppress_sync = true;
    for op in ops {
        execute_pending_op(state, manager_id, op);
    }
    state.ext_workspace.suppress_sync = prev_suppress;
    sync_ext_workspaces(state);
}

fn execute_pending_op(state: &mut KylverState, manager_id: WorkspaceManagerId, op: PendingOp) {
    if state.core.is_locked() {
        return;
    }
    match op {
        PendingOp::Activate(workspace_obj) => {
            let target = state
                .ext_workspace
                .managers
                .get(&manager_id)
                .and_then(|bound| resolve_live_workspace(bound, &workspace_obj));
            let Some((output_id, workspace)) = target else {
                return;
            };
            let output_live = state
                .core
                .output(output_id)
                .is_some_and(OutputCoreState::is_independent);
            if output_live
                && workspace >= 1
                && workspace <= state.core.max_workspace_id_on(output_id)
            {
                state.dispatch(Action::SwitchWorkspaceOnOutput {
                    output: output_id,
                    workspace,
                });
            }
        }
        PendingOp::Deactivate(workspace_obj) => {
            let _ = state
                .ext_workspace
                .managers
                .get(&manager_id)
                .and_then(|bound| resolve_live_workspace(bound, &workspace_obj));
        }
        PendingOp::Assign { workspace, group } => {
            if let Some(bound) = state.ext_workspace.managers.get(&manager_id) {
                let _ = resolve_live_workspace(bound, &workspace);
                let _ = resolve_live_group(bound, &group);
            }
        }
        PendingOp::CreateWorkspace { group } => {
            let _ = state
                .ext_workspace
                .managers
                .get(&manager_id)
                .and_then(|bound| resolve_live_group(bound, &group));
        }
        PendingOp::Remove(workspace_obj) => {
            let _ = state
                .ext_workspace
                .managers
                .get(&manager_id)
                .and_then(|bound| resolve_live_workspace(bound, &workspace_obj));
        }
    }
}

impl GlobalDispatch<ExtWorkspaceManagerV1, ()> for KylverState {
    fn bind(
        state: &mut Self,
        handle: &DisplayHandle,
        client: &Client,
        resource: New<ExtWorkspaceManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        sync_ext_workspaces(state);
        let manager_id = state.ext_workspace.allocate_manager_id();
        let manager_res = data_init.init(resource, manager_id);
        let snapshot = snapshot_groups(state);
        let emitter = ManagerEmitter {
            manager_id,
            manager: &manager_res,
            display: handle,
            client,
        };
        let mut groups = BTreeMap::new();
        for (&out_id, snap) in &snapshot {
            if let Some(bound_group) = emitter.create_group(snap) {
                groups.insert(out_id, bound_group);
            }
        }
        manager_res.done();
        state.ext_workspace.managers.insert(
            manager_id,
            BoundManager {
                resource: manager_res,
                groups,
                pending_ops: Vec::new(),
                pending_overflow: false,
            },
        );
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        crate::security_context::can_view_privileged_desktop(&client)
    }
}

impl Dispatch<ExtWorkspaceManagerV1, WorkspaceManagerId> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ExtWorkspaceManagerV1,
        request: ext_workspace_manager_v1::Request,
        manager_id: &WorkspaceManagerId,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_workspace_manager_v1::Request::Commit => {
                commit_pending_ops(state, *manager_id);
            }
            ext_workspace_manager_v1::Request::Stop => {
                state.ext_workspace.managers.remove(manager_id);
                resource.finished();
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client_id: ClientId,
        _resource: &ExtWorkspaceManagerV1,
        manager_id: &WorkspaceManagerId,
    ) {
        state.ext_workspace.managers.remove(manager_id);
    }
}

impl Dispatch<ExtWorkspaceGroupHandleV1, ExtWorkspaceGroupData> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ExtWorkspaceGroupHandleV1,
        request: ext_workspace_group_handle_v1::Request,
        data: &ExtWorkspaceGroupData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_workspace_group_handle_v1::Request::CreateWorkspace { .. } => {
                let valid = state
                    .ext_workspace
                    .managers
                    .get(&data.manager_id)
                    .and_then(|bound| bound.groups.get(&data.output_id))
                    .is_some_and(|g| g.resource.as_ref().is_some_and(|r| r.id() == resource.id()));
                if valid {
                    queue_op(
                        state,
                        data.manager_id,
                        PendingOp::CreateWorkspace {
                            group: resource.id(),
                        },
                    );
                }
            }
            ext_workspace_group_handle_v1::Request::Destroy => {
                if let Some(group) = state
                    .ext_workspace
                    .managers
                    .get_mut(&data.manager_id)
                    .and_then(|bound| bound.groups.get_mut(&data.output_id))
                    && group
                        .resource
                        .as_ref()
                        .is_some_and(|r| r.id() == resource.id())
                {
                    group.resource = None;
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtWorkspaceHandleV1, ExtWorkspaceHandleData> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ExtWorkspaceHandleV1,
        request: ext_workspace_handle_v1::Request,
        data: &ExtWorkspaceHandleData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_workspace_handle_v1::Request::Activate => {
                if is_live_workspace_handle(state, data, resource) {
                    queue_op(
                        state,
                        data.manager_id,
                        PendingOp::Activate(ws_object_id(resource)),
                    );
                }
            }
            ext_workspace_handle_v1::Request::Deactivate => {
                if is_live_workspace_handle(state, data, resource) {
                    queue_op(
                        state,
                        data.manager_id,
                        PendingOp::Deactivate(ws_object_id(resource)),
                    );
                }
            }
            ext_workspace_handle_v1::Request::Assign { workspace_group } => {
                let Some(group_data) = workspace_group.data::<ExtWorkspaceGroupData>() else {
                    return;
                };
                if group_data.manager_id != data.manager_id {
                    return;
                }
                if is_live_workspace_handle(state, data, resource)
                    && state
                        .ext_workspace
                        .managers
                        .get(&data.manager_id)
                        .is_some_and(|bound| {
                            resolve_live_group(bound, &workspace_group.id()).is_some()
                        })
                {
                    queue_op(
                        state,
                        data.manager_id,
                        PendingOp::Assign {
                            workspace: ws_object_id(resource),
                            group: workspace_group.id(),
                        },
                    );
                }
            }
            ext_workspace_handle_v1::Request::Remove => {
                if is_live_workspace_handle(state, data, resource) {
                    queue_op(
                        state,
                        data.manager_id,
                        PendingOp::Remove(ws_object_id(resource)),
                    );
                }
            }
            ext_workspace_handle_v1::Request::Destroy => {
                if let Some(ws) = state
                    .ext_workspace
                    .managers
                    .get_mut(&data.manager_id)
                    .and_then(|bound| bound.groups.get_mut(&data.output_id))
                    .and_then(|group| group.workspaces.get_mut(&data.workspace))
                    && ws
                        .resource
                        .as_ref()
                        .is_some_and(|r| ws_object_id(r) == ws_object_id(resource))
                {
                    ws.resource = None;
                }
            }
            _ => {}
        }
    }
}

fn is_live_workspace_handle(
    state: &KylverState,
    data: &ExtWorkspaceHandleData,
    resource: &ExtWorkspaceHandleV1,
) -> bool {
    let target_id = ws_object_id(resource);
    state
        .ext_workspace
        .managers
        .get(&data.manager_id)
        .and_then(|bound| bound.groups.get(&data.output_id))
        .and_then(|group| group.workspaces.get(&data.workspace))
        .is_some_and(|ws| {
            ws.resource
                .as_ref()
                .is_some_and(|r| ws_object_id(r) == target_id)
        })
}

#[cfg(test)]
mod tests;
