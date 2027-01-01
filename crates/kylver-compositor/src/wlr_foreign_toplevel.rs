// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, HashMap};

use kylver_core::{Action, CloseOverviewMode, WindowId};
use smithay::{
    input::Seat,
    output::Output,
    reexports::{
        wayland_protocols_wlr::foreign_toplevel::v1::server::{
            zwlr_foreign_toplevel_handle_v1::{
                self, Error as HandleError, State as ToplevelState, ZwlrForeignToplevelHandleV1,
            },
            zwlr_foreign_toplevel_manager_v1::{self, ZwlrForeignToplevelManagerV1},
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak,
            backend::{ClientId, ObjectId},
            protocol::wl_output::WlOutput,
        },
    },
};

use crate::{
    ext_workspace::sync_wl_output_membership,
    state::{KylverState, managed_window_metadata},
    xwayland::ManagedWindow,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ForeignToplevelManagerId(u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WlrForeignToplevelHandleData {
    manager_id: ForeignToplevelManagerId,
    window_id: WindowId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ToplevelRectHint {
    surface_id: ObjectId,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct WindowSnapshot {
    title: String,
    app_id: String,
    output: Option<Output>,
    maximized: bool,
    minimized: bool,
    activated: bool,
    fullscreen: bool,
    parent: Option<WindowId>,
}

struct BoundHandle {
    resource: Option<ZwlrForeignToplevelHandleV1>,
    entered_outputs: Vec<Weak<WlOutput>>,
    last_sent: WindowSnapshot,
    rect: Option<ToplevelRectHint>,
}

struct BoundManager {
    resource: ZwlrForeignToplevelManagerV1,
    handles: BTreeMap<WindowId, BoundHandle>,
}

pub struct WlrForeignToplevelState {
    next_manager_id: u64,
    suppress_sync: bool,
    managers: HashMap<ForeignToplevelManagerId, BoundManager>,
}

impl Default for WlrForeignToplevelState {
    fn default() -> Self {
        Self::new()
    }
}

impl WlrForeignToplevelState {
    #[must_use]
    pub fn new() -> Self {
        Self {
            next_manager_id: 1,
            suppress_sync: false,
            managers: HashMap::new(),
        }
    }

    fn allocate_manager_id(&mut self) -> ForeignToplevelManagerId {
        let id = ForeignToplevelManagerId(self.next_manager_id);
        self.next_manager_id = self.next_manager_id.wrapping_add(1).max(1);
        id
    }

    pub(crate) fn set_suppress_sync(&mut self, suppress: bool) -> bool {
        let prev = self.suppress_sync;
        self.suppress_sync = suppress;
        prev
    }

    #[must_use]
    pub fn bound_manager_count(&self) -> usize {
        self.managers.len()
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) fn stored_rect(
        &self,
        window_id: WindowId,
    ) -> Option<(ObjectId, i32, i32, i32, i32)> {
        self.managers.values().find_map(|bound| {
            bound
                .handles
                .get(&window_id)
                .and_then(|h| h.rect.as_ref())
                .map(|r| (r.surface_id.clone(), r.x, r.y, r.width, r.height))
        })
    }
}

pub fn register_wlr_foreign_toplevel_global(display_handle: &DisplayHandle) {
    let _ = display_handle.create_global::<KylverState, ZwlrForeignToplevelManagerV1, ()>(
        ZwlrForeignToplevelManagerV1::interface().version,
        (),
    );
}

fn resolve_toplevel_parent(
    state: &KylverState,
    id: WindowId,
    managed: &ManagedWindow,
) -> Option<WindowId> {
    let raw_parent = match managed {
        ManagedWindow::Wayland(tl) => tl
            .parent()
            .and_then(|p| state.surface_to_window.get(&p.id()).copied())
            .or_else(|| {
                state
                    .headless_mode
                    .then(|| state.headless_modal_parents.get(&id).copied())
                    .flatten()
            }),
        ManagedWindow::X11(x11) => x11
            .is_transient_for()
            .and_then(|x11_id| state.x11_to_window.get(&x11_id).copied()),
    }?;
    (raw_parent != id
        && state.windows.contains_key(&raw_parent)
        && state.core.window(raw_parent).is_some())
    .then_some(raw_parent)
}

fn snapshot_windows(state: &KylverState) -> BTreeMap<WindowId, WindowSnapshot> {
    let focused = (!state.core.is_locked())
        .then(|| state.core.focused_window())
        .flatten();
    let mut snapshot = BTreeMap::new();
    for (&id, managed) in &state.windows {
        let Some(win) = state.core.window(id) else {
            continue;
        };
        let (app_id, title) = managed_window_metadata(managed);
        let output = state
            .core
            .output_for_window(id)
            .and_then(|oid| state.outputs.get(oid))
            .filter(|m| m.is_independent() && m.global.is_some())
            .map(|m| m.wl_output.clone());
        let parent = resolve_toplevel_parent(state, id, managed);
        snapshot.insert(
            id,
            WindowSnapshot {
                title,
                app_id,
                output,
                maximized: win.maximized,
                minimized: win.stashed,
                activated: focused == Some(id),
                fullscreen: win.fullscreen,
                parent,
            },
        );
    }
    snapshot
}

fn states_equal_for_version(a: &WindowSnapshot, b: &WindowSnapshot, version: u32) -> bool {
    let base_equal =
        a.maximized == b.maximized && a.minimized == b.minimized && a.activated == b.activated;
    if version >= 2 {
        base_equal && a.fullscreen == b.fullscreen
    } else {
        base_equal
    }
}

fn encode_states(snap: &WindowSnapshot, version: u32) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(16);
    if snap.maximized {
        bytes.extend_from_slice(&(ToplevelState::Maximized as u32).to_ne_bytes());
    }
    if snap.minimized {
        bytes.extend_from_slice(&(ToplevelState::Minimized as u32).to_ne_bytes());
    }
    if snap.activated {
        bytes.extend_from_slice(&(ToplevelState::Activated as u32).to_ne_bytes());
    }
    if version >= 2 && snap.fullscreen {
        bytes.extend_from_slice(&(ToplevelState::Fullscreen as u32).to_ne_bytes());
    }
    bytes
}

struct ManagerEmitter<'a> {
    manager_id: ForeignToplevelManagerId,
    manager: &'a ZwlrForeignToplevelManagerV1,
    display: &'a DisplayHandle,
    client: &'a Client,
}

impl ManagerEmitter<'_> {
    fn create_handle(&self, window_id: WindowId, snap: &WindowSnapshot) -> Option<BoundHandle> {
        let data = WlrForeignToplevelHandleData {
            manager_id: self.manager_id,
            window_id,
        };
        let handle = self
            .client
            .create_resource::<ZwlrForeignToplevelHandleV1, WlrForeignToplevelHandleData, KylverState>(
                self.display,
                self.manager.version(),
                data,
            )
            .ok()?;
        self.manager.toplevel(&handle);
        handle.title(snap.title.clone());
        handle.app_id(snap.app_id.clone());
        let desired_outputs = desired_wl_outputs(snap.output.as_ref(), self.client);
        let mut entered_outputs = Vec::new();
        let _ = sync_wl_output_membership(
            &mut entered_outputs,
            &desired_outputs,
            |out| handle.output_enter(out),
            |out| handle.output_leave(out),
        );
        handle.state(encode_states(snap, handle.version()));
        Some(BoundHandle {
            resource: Some(handle),
            entered_outputs,
            last_sent: WindowSnapshot {
                parent: None,
                ..snap.clone()
            },
            rect: None,
        })
    }

    fn update_handle_fields(&self, bound: &mut BoundHandle, snap: &WindowSnapshot) -> bool {
        let Some(handle) = bound.resource.as_ref() else {
            bound.last_sent = snap.clone();
            return false;
        };
        let mut changed = false;
        if bound.last_sent.title != snap.title {
            handle.title(snap.title.clone());
            bound.last_sent.title.clone_from(&snap.title);
            changed = true;
        }
        if bound.last_sent.app_id != snap.app_id {
            handle.app_id(snap.app_id.clone());
            bound.last_sent.app_id.clone_from(&snap.app_id);
            changed = true;
        }
        let desired_outputs = desired_wl_outputs(snap.output.as_ref(), self.client);
        if sync_wl_output_membership(
            &mut bound.entered_outputs,
            &desired_outputs,
            |out| handle.output_enter(out),
            |out| handle.output_leave(out),
        ) {
            changed = true;
        }
        bound.last_sent.output.clone_from(&snap.output);
        if !states_equal_for_version(&bound.last_sent, snap, handle.version()) {
            handle.state(encode_states(snap, handle.version()));
            bound.last_sent.maximized = snap.maximized;
            bound.last_sent.minimized = snap.minimized;
            bound.last_sent.activated = snap.activated;
            bound.last_sent.fullscreen = snap.fullscreen;
            changed = true;
        }
        changed
    }

    fn sync_all(
        &self,
        handles: &mut BTreeMap<WindowId, BoundHandle>,
        snapshot: &BTreeMap<WindowId, WindowSnapshot>,
    ) {
        let closed_ids: Vec<WindowId> = handles
            .keys()
            .copied()
            .filter(|id| !snapshot.contains_key(id))
            .collect();
        for win_id in closed_ids {
            if let Some(mut bound) = handles.remove(&win_id)
                && let Some(res) = bound.resource.take()
            {
                res.closed();
            }
        }

        let mut dirty_ids: Vec<WindowId> = Vec::new();
        for (&win_id, snap) in snapshot {
            if let Some(bound) = handles.get_mut(&win_id) {
                if self.update_handle_fields(bound, snap) {
                    dirty_ids.push(win_id);
                }
            } else if let Some(new_handle) = self.create_handle(win_id, snap) {
                handles.insert(win_id, new_handle);
                dirty_ids.push(win_id);
            }
        }

        // Emit parent changes after all new handles exist so parent references are always valid.
        for (&win_id, snap) in snapshot {
            let needs_parent_check = handles
                .get(&win_id)
                .is_some_and(|bound| bound.last_sent.parent != snap.parent);
            if !needs_parent_check {
                continue;
            }
            let parent_res = snap
                .parent
                .and_then(|pid| handles.get(&pid))
                .and_then(|parent_bound| parent_bound.resource.clone());
            let Some(bound) = handles.get_mut(&win_id) else {
                continue;
            };
            let prev_parent = bound.last_sent.parent;
            bound.last_sent.parent = snap.parent;
            let Some(handle) = bound.resource.as_ref() else {
                continue;
            };
            if handle.version() < 3 {
                continue;
            }
            if snap.parent.is_some() && parent_res.is_none() && prev_parent.is_none() {
                continue;
            }
            handle.parent(parent_res.as_ref());
            if !dirty_ids.contains(&win_id) {
                dirty_ids.push(win_id);
            }
        }

        for win_id in dirty_ids {
            if let Some(handle) = handles.get(&win_id).and_then(|b| b.resource.as_ref()) {
                handle.done();
            }
        }
    }
}

fn desired_wl_outputs(output: Option<&Output>, client: &Client) -> Vec<WlOutput> {
    output.map_or_else(Vec::new, |out| out.client_outputs(client).collect())
}

pub fn sync_wlr_foreign_toplevels(state: &mut KylverState) {
    if state.wlr_foreign_toplevel.suppress_sync || state.wlr_foreign_toplevel.managers.is_empty() {
        return;
    }
    let snapshot = snapshot_windows(state);
    let display = state.display_handle.clone();
    let mut disconnected = Vec::new();
    for (&manager_id, bound) in &mut state.wlr_foreign_toplevel.managers {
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
        emitter.sync_all(&mut bound.handles, &snapshot);
    }
    for manager_id in disconnected {
        state.wlr_foreign_toplevel.managers.remove(&manager_id);
    }
}

pub fn on_wl_output_bound(state: &mut KylverState, output: &Output, wl_output: &WlOutput) {
    if state.wlr_foreign_toplevel.suppress_sync || state.wlr_foreign_toplevel.managers.is_empty() {
        return;
    }
    let Some(output_id) = state.outputs.output_by_wl_output(output).map(|m| m.id) else {
        return;
    };
    let Some(client_id) = wl_output.client().map(|c| c.id()) else {
        return;
    };
    let window_ids: Vec<WindowId> = state
        .windows
        .keys()
        .copied()
        .filter(|&wid| state.core.output_for_window(wid) == Some(output_id))
        .collect();
    if window_ids.is_empty() {
        return;
    }
    for bound in state.wlr_foreign_toplevel.managers.values_mut() {
        if bound.resource.client().map(|c| c.id()).as_ref() != Some(&client_id) {
            continue;
        }
        for &wid in &window_ids {
            let Some(entry) = bound.handles.get_mut(&wid) else {
                continue;
            };
            let Some(handle) = entry.resource.as_ref() else {
                continue;
            };
            let already = entry
                .entered_outputs
                .iter()
                .filter_map(|w| w.upgrade().ok())
                .any(|o| o.id() == wl_output.id());
            if !already && wl_output.is_alive() {
                handle.output_enter(wl_output);
                entry.entered_outputs.push(wl_output.downgrade());
                handle.done();
            }
        }
    }
}

fn is_live_handle(
    state: &KylverState,
    data: &WlrForeignToplevelHandleData,
    resource: &ZwlrForeignToplevelHandleV1,
) -> bool {
    let handle_live = state
        .wlr_foreign_toplevel
        .managers
        .get(&data.manager_id)
        .and_then(|bound| bound.handles.get(&data.window_id))
        .is_some_and(|h| h.resource.as_ref().is_some_and(|r| r.id() == resource.id()));
    handle_live
        && state.windows.contains_key(&data.window_id)
        && state.core.window(data.window_id).is_some()
}

fn with_batched_sync(state: &mut KylverState, f: impl FnOnce(&mut KylverState)) {
    let prev = state.wlr_foreign_toplevel.suppress_sync;
    state.wlr_foreign_toplevel.suppress_sync = true;
    f(state);
    state.wlr_foreign_toplevel.suppress_sync = prev;
    sync_wlr_foreign_toplevels(state);
}

fn restore_stashed_window(state: &mut KylverState, window_id: WindowId) {
    let Some(win) = state.core.window(window_id) else {
        return;
    };
    if !win.stashed {
        return;
    }
    let origin_out = win.stash_origin_output.filter(|&oid| {
        state
            .outputs
            .get(oid)
            .is_some_and(crate::output_registry::ManagedOutput::is_independent)
    });
    let (target_out, target_ws) = match origin_out {
        Some(oid) => (
            oid,
            win.stash_origin_workspace
                .unwrap_or_else(|| state.core.active_workspace_on(oid))
                .max(1),
        ),
        None => {
            let focused = state.core.focused_output();
            let target = if state
                .outputs
                .get(focused)
                .is_some_and(crate::output_registry::ManagedOutput::is_independent)
            {
                focused
            } else if let Some(first) = state.outputs.iter().find(|o| o.is_independent()) {
                first.id
            } else {
                return;
            };
            (target, state.core.active_workspace_on(target).max(1))
        }
    };
    with_batched_sync(state, |st| {
        if st.core.focused_output() != target_out {
            st.dispatch(Action::FocusOutput { id: target_out });
        }
        st.dispatch(Action::UnstashWindow {
            id: window_id,
            target_workspace: target_ws,
        });
    });
}

fn handle_activate(state: &mut KylverState, window_id: WindowId) {
    let Some((stashed, win_output, win_workspace)) = state
        .core
        .window(window_id)
        .map(|w| (w.stashed, w.output, w.workspace))
    else {
        return;
    };
    with_batched_sync(state, |st| {
        if st.core.is_overview_active() {
            st.dispatch(Action::CloseOverview {
                mode: CloseOverviewMode::Cancel,
            });
        }
        if stashed {
            restore_stashed_window(st, window_id);
            return;
        }
        let target_out = if st
            .outputs
            .get(win_output)
            .is_some_and(crate::output_registry::ManagedOutput::is_independent)
        {
            win_output
        } else {
            st.core.focused_output()
        };
        if st.core.focused_output() != target_out {
            st.dispatch(Action::FocusOutput { id: target_out });
        }
        if st.core.active_workspace_on(target_out) != win_workspace {
            st.dispatch(Action::SwitchWorkspaceOnOutput {
                output: target_out,
                workspace: win_workspace,
            });
        }
        st.dispatch(Action::FocusWindow { id: window_id });
    });
}

fn handle_set_fullscreen(state: &mut KylverState, window_id: WindowId, output: Option<WlOutput>) {
    if state.core.is_window_stashed(window_id) {
        return;
    }
    let target_output = match output {
        Some(ref wl_output) => {
            let Some(oid) = state
                .outputs
                .output_by_resource(wl_output)
                .filter(|out| out.is_independent())
                .map(|out| out.id)
            else {
                return;
            };
            Some(oid)
        }
        None => None,
    };
    with_batched_sync(state, |st| {
        if let Some(oid) = target_output {
            if st.core.output_for_window(window_id) != Some(oid) {
                st.dispatch(Action::MoveWindowToOutput {
                    window: window_id,
                    output: oid,
                });
            }
            if !st.core.is_locked()
                && !st.core.is_overview_active()
                && st.core.focused_output() != oid
            {
                st.dispatch(Action::FocusOutput { id: oid });
            }
        }
        st.dispatch(Action::SetFullscreen {
            id: window_id,
            fullscreen: true,
        });
    });
}

fn handle_set_rectangle(
    state: &mut KylverState,
    resource: &ZwlrForeignToplevelHandleV1,
    data: &WlrForeignToplevelHandleData,
    rect: ToplevelRectHint,
) {
    if rect.width < 0 || rect.height < 0 {
        resource.post_error(
            HandleError::InvalidRectangle,
            "rectangle width and height must be non-negative",
        );
        return;
    }
    let Some(bound) = state
        .wlr_foreign_toplevel
        .managers
        .get_mut(&data.manager_id)
        .and_then(|mgr| mgr.handles.get_mut(&data.window_id))
    else {
        return;
    };
    if rect.width == 0 && rect.height == 0 {
        bound.rect = None;
    } else {
        bound.rect = Some(rect);
    }
}

impl GlobalDispatch<ZwlrForeignToplevelManagerV1, ()> for KylverState {
    fn bind(
        state: &mut Self,
        handle: &DisplayHandle,
        client: &Client,
        resource: New<ZwlrForeignToplevelManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        sync_wlr_foreign_toplevels(state);
        let manager_id = state.wlr_foreign_toplevel.allocate_manager_id();
        let manager_res = data_init.init(resource, manager_id);
        let snapshot = snapshot_windows(state);
        let emitter = ManagerEmitter {
            manager_id,
            manager: &manager_res,
            display: handle,
            client,
        };
        let mut handles = BTreeMap::new();
        emitter.sync_all(&mut handles, &snapshot);
        state.wlr_foreign_toplevel.managers.insert(
            manager_id,
            BoundManager {
                resource: manager_res,
                handles,
            },
        );
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        crate::security_context::can_view_privileged_desktop(&client)
    }
}

impl Dispatch<ZwlrForeignToplevelManagerV1, ForeignToplevelManagerId> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ZwlrForeignToplevelManagerV1,
        request: zwlr_foreign_toplevel_manager_v1::Request,
        manager_id: &ForeignToplevelManagerId,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if matches!(request, zwlr_foreign_toplevel_manager_v1::Request::Stop) {
            state.wlr_foreign_toplevel.managers.remove(manager_id);
            resource.finished();
        }
    }

    fn destroyed(
        state: &mut Self,
        _client_id: ClientId,
        _resource: &ZwlrForeignToplevelManagerV1,
        manager_id: &ForeignToplevelManagerId,
    ) {
        state.wlr_foreign_toplevel.managers.remove(manager_id);
    }
}

impl Dispatch<ZwlrForeignToplevelHandleV1, WlrForeignToplevelHandleData> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ZwlrForeignToplevelHandleV1,
        request: zwlr_foreign_toplevel_handle_v1::Request,
        data: &WlrForeignToplevelHandleData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if matches!(request, zwlr_foreign_toplevel_handle_v1::Request::Destroy) {
            if let Some(bound) = state
                .wlr_foreign_toplevel
                .managers
                .get_mut(&data.manager_id)
                .and_then(|mgr| mgr.handles.get_mut(&data.window_id))
                && bound
                    .resource
                    .as_ref()
                    .is_some_and(|r| r.id() == resource.id())
            {
                bound.resource = None;
                bound.rect = None;
            }
            return;
        }
        if !is_live_handle(state, data, resource) {
            return;
        }
        if let zwlr_foreign_toplevel_handle_v1::Request::SetRectangle {
            surface,
            x,
            y,
            width,
            height,
        } = request
        {
            handle_set_rectangle(
                state,
                resource,
                data,
                ToplevelRectHint {
                    surface_id: surface.id(),
                    x,
                    y,
                    width,
                    height,
                },
            );
            return;
        }
        if state.core.is_locked() {
            return;
        }
        match request {
            zwlr_foreign_toplevel_handle_v1::Request::Activate { seat } => {
                if Seat::<Self>::from_resource(&seat).is_some_and(|s| s == state.seat) {
                    handle_activate(state, data.window_id);
                }
            }
            zwlr_foreign_toplevel_handle_v1::Request::Close => {
                let _ = state.close_window(data.window_id);
            }
            zwlr_foreign_toplevel_handle_v1::Request::SetMaximized => {
                state.dispatch(Action::SetMaximized {
                    id: data.window_id,
                    maximized: true,
                });
            }
            zwlr_foreign_toplevel_handle_v1::Request::UnsetMaximized => {
                state.dispatch(Action::SetMaximized {
                    id: data.window_id,
                    maximized: false,
                });
            }
            zwlr_foreign_toplevel_handle_v1::Request::SetMinimized => {
                state.dispatch(Action::StashWindow(data.window_id));
            }
            zwlr_foreign_toplevel_handle_v1::Request::UnsetMinimized => {
                restore_stashed_window(state, data.window_id);
            }
            zwlr_foreign_toplevel_handle_v1::Request::SetFullscreen { output } => {
                handle_set_fullscreen(state, data.window_id, output);
            }
            zwlr_foreign_toplevel_handle_v1::Request::UnsetFullscreen => {
                state.dispatch(Action::SetFullscreen {
                    id: data.window_id,
                    fullscreen: false,
                });
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests;
