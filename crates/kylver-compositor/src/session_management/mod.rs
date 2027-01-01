// SPDX-License-Identifier: MIT

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    time::Instant,
};

use kylver_core::{Action, OutputId, Rect, WindowId, WorkspaceKey, clamp_floating_rect_to_usable};
use kylver_protocol::wayland::server::{
    xdg_session_manager_v1::{self, Error as ManagerError, Reason, XdgSessionManagerV1},
    xdg_session_v1::{self, Error as SessionError, XdgSessionV1},
    xdg_toplevel_session_v1::{self, XdgToplevelSessionV1},
};
use smithay::{
    reexports::{
        wayland_protocols::xdg::shell::server::xdg_toplevel::XdgToplevel,
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum,
            backend::{ClientId, GlobalId, ObjectId},
        },
    },
    wayland::shell::xdg::ToplevelSurface,
};
use tracing::error;

use crate::{
    state::{ClientState, KylverState},
    xwayland::ManagedWindow,
};

pub mod store;
#[cfg(test)]
mod tests;

pub use store::{
    MAX_ACTIVE_SESSIONS_PER_CLIENT, MAX_ENCODED_NAMESPACE_COMPONENT_BYTES,
    MAX_NAMESPACE_COMPONENT_BYTES, MAX_SESSION_FILE_BYTES, MAX_SESSION_ID_BYTES, MAX_SESSIONS,
    MAX_SESSIONS_PER_SANDBOX_NAMESPACE, MAX_TOPLEVEL_NAME_BYTES, MAX_TOPLEVELS_PER_SESSION,
    PersistedSession, PersistedToplevelState, SESSION_DEBOUNCE_DELAY, SESSION_DIR_MODE,
    SESSION_FILE_MODE, SESSION_SCHEMA_VERSION, SESSION_TTL_SECS, SavedRect, SessionKey,
    SessionNamespace, SessionStore, default_session_store_dir, is_valid_generated_session_id,
    is_valid_sanitized_component, is_valid_session_id, is_valid_toplevel_name, now_epoch_secs,
    sanitize_namespace_component, sanitize_tiled_weight,
};

const INERT_HANDLE_ID: u64 = 0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionReason {
    Launch,
    Recover,
    SessionRestore,
}

impl SessionReason {
    const fn from_wire(reason: WEnum<Reason>) -> Option<Self> {
        match reason {
            WEnum::Value(Reason::Launch) => Some(Self::Launch),
            WEnum::Value(Reason::Recover) => Some(Self::Recover),
            WEnum::Value(Reason::SessionRestore) => Some(Self::SessionRestore),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct SessionHandleData {
    handle_id: u64,
}

impl SessionHandleData {
    const fn inert() -> Self {
        Self {
            handle_id: INERT_HANDLE_ID,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ToplevelSessionHandleData {
    handle_id: u64,
}

impl ToplevelSessionHandleData {
    const fn inert() -> Self {
        Self {
            handle_id: INERT_HANDLE_ID,
        }
    }
}

#[derive(Debug)]
struct ActiveSession {
    resource: XdgSessionV1,
    client_id: ClientId,
    key: SessionKey,
    reason: SessionReason,
    toplevel_ids: HashSet<ObjectId>,
}

#[derive(Debug)]
struct ToplevelBinding {
    session_handle_id: u64,
    wl_surface_id: ObjectId,
    window_id: Option<WindowId>,
    name: String,
    toplevel_handle_id: Option<u64>,
    pending_restore: Option<PersistedToplevelState>,
}

#[derive(Debug)]
struct ToplevelHandleEntry {
    toplevel_id: ObjectId,
    resource: XdgToplevelSessionV1,
}

#[derive(Debug)]
pub(crate) struct RestoredToplevelPlan {
    pub(crate) reason: SessionReason,
    pub(crate) state: PersistedToplevelState,
    pub(crate) toplevel_session: Option<XdgToplevelSessionV1>,
}

struct AddOrRestoreRequest<'a> {
    session_res: &'a XdgSessionV1,
    session_handle_id: u64,
    id: New<XdgToplevelSessionV1>,
    toplevel: &'a XdgToplevel,
    name: String,
    is_restore: bool,
}

struct ToplevelBindSpec {
    session_handle_id: u64,
    toplevel_id: ObjectId,
    wl_surface_id: ObjectId,
    name: String,
    toplevel_res: XdgToplevelSessionV1,
    tl_handle_id: u64,
    pending_restore: Option<PersistedToplevelState>,
}

#[must_use]
pub fn client_session_namespace(client: &Client) -> SessionNamespace {
    match client.get_data::<ClientState>() {
        Some(data) => match data.security_context.as_ref() {
            Some(ctx) => {
                SessionNamespace::sandboxed(ctx.sandbox_engine.as_deref(), ctx.app_id.as_deref())
            }
            None => SessionNamespace::Unsandboxed,
        },
        // Fail-closed: isolate clients lacking ClientState from unsandboxed and sandboxed namespaces.
        None => SessionNamespace::MissingClientState,
    }
}

#[derive(Debug)]
pub struct SessionManagementState {
    global: GlobalId,
    store: SessionStore,
    next_handle_id: u64,
    active_sessions: HashMap<u64, ActiveSession>,
    active_owners: HashMap<SessionKey, u64>,
    toplevel_bindings: HashMap<ObjectId, ToplevelBinding>,
    toplevel_handles: HashMap<u64, ToplevelHandleEntry>,
    wl_to_toplevel: HashMap<ObjectId, ObjectId>,
    window_to_toplevel: HashMap<WindowId, ObjectId>,
}

impl SessionManagementState {
    #[must_use]
    pub fn new(display: &DisplayHandle, store_dir: Option<PathBuf>) -> Self {
        // Advertise to all clients (including wp_security_context_v1 sandboxes);
        // isolation is enforced per `(sandbox_engine, app_id)` namespace.
        let global = display.create_global::<KylverState, XdgSessionManagerV1, ()>(1, ());
        let store = match store_dir {
            Some(dir) => SessionStore::load_from_dir(Some(dir), now_epoch_secs()),
            None => SessionStore::in_memory(),
        };
        Self {
            global,
            store,
            next_handle_id: 1,
            active_sessions: HashMap::new(),
            active_owners: HashMap::new(),
            toplevel_bindings: HashMap::new(),
            toplevel_handles: HashMap::new(),
            wl_to_toplevel: HashMap::new(),
            window_to_toplevel: HashMap::new(),
        }
    }

    #[must_use]
    pub fn global(&self) -> GlobalId {
        self.global.clone()
    }

    #[must_use]
    pub fn store(&self) -> &SessionStore {
        &self.store
    }

    #[must_use]
    pub fn active_session_count(&self) -> usize {
        self.active_sessions.len()
    }

    #[must_use]
    pub fn tracked_window_count(&self) -> usize {
        self.window_to_toplevel.len()
    }

    #[must_use]
    pub fn tracked_window_ids(&self) -> Vec<WindowId> {
        self.window_to_toplevel.keys().copied().collect()
    }

    pub fn set_store_dir(&mut self, dir: Option<PathBuf>) {
        self.store.set_dir_and_reload(dir, now_epoch_secs());
    }

    pub fn flush_due(&mut self, now: Instant) -> usize {
        self.store.flush_due(now)
    }

    pub fn flush_all(&mut self) -> usize {
        self.store.flush_all()
    }

    fn alloc_handle_id(&mut self) -> u64 {
        let id = self.next_handle_id.max(1);
        self.next_handle_id = id.saturating_add(1);
        id
    }

    fn active_keys(&self) -> HashSet<SessionKey> {
        self.active_owners.keys().cloned().collect()
    }

    fn active_session_count_for_client(&self, client_id: &ClientId) -> usize {
        self.active_sessions
            .values()
            .filter(|s| s.client_id == *client_id)
            .count()
    }

    fn live_names_for_session(&self, handle_id: u64) -> HashSet<String> {
        let Some(session) = self.active_sessions.get(&handle_id) else {
            return HashSet::new();
        };
        session
            .toplevel_ids
            .iter()
            .filter_map(|tl_id| self.toplevel_bindings.get(tl_id).map(|b| b.name.clone()))
            .collect()
    }

    fn name_granted_in_session(&self, handle_id: u64, name: &str) -> bool {
        self.active_sessions.get(&handle_id).is_some_and(|s| {
            s.toplevel_ids.iter().any(|tl_id| {
                self.toplevel_bindings
                    .get(tl_id)
                    .is_some_and(|b| b.name == name)
            })
        })
    }

    fn name_known_in_session(&self, handle_id: u64, key: &SessionKey, name: &str) -> bool {
        self.name_granted_in_session(handle_id, name)
            || self
                .store
                .get(key)
                .is_some_and(|s| s.toplevels.contains_key(name))
    }

    fn deactivate_session(&mut self, handle_id: u64, emit_replaced: bool) -> Option<SessionKey> {
        let session = self.active_sessions.remove(&handle_id)?;
        if self.active_owners.get(&session.key) == Some(&handle_id) {
            self.active_owners.remove(&session.key);
        }
        for tl_id in session.toplevel_ids {
            self.detach_toplevel_binding(&tl_id);
        }
        if emit_replaced && session.resource.is_alive() {
            session.resource.replaced();
        }
        Some(session.key)
    }

    fn detach_toplevel_binding(&mut self, toplevel_id: &ObjectId) -> Option<ToplevelBinding> {
        let binding = self.toplevel_bindings.remove(toplevel_id)?;
        if self.wl_to_toplevel.get(&binding.wl_surface_id) == Some(toplevel_id) {
            self.wl_to_toplevel.remove(&binding.wl_surface_id);
        }
        if let Some(win_id) = binding.window_id
            && self.window_to_toplevel.get(&win_id) == Some(toplevel_id)
        {
            self.window_to_toplevel.remove(&win_id);
        }
        if let Some(handle_id) = binding.toplevel_handle_id {
            self.toplevel_handles.remove(&handle_id);
        }
        if let Some(session) = self.active_sessions.get_mut(&binding.session_handle_id) {
            session.toplevel_ids.remove(toplevel_id);
        }
        Some(binding)
    }

    fn detach_evicted_sessions(&mut self, evicted: &[SessionKey]) {
        for key in evicted {
            if let Some(handle_id) = self.active_owners.remove(key) {
                let _ = self.deactivate_session(handle_id, true);
            }
        }
    }

    fn detach_toplevels_matching(
        &mut self,
        session_handle_id: u64,
        predicate: impl Fn(&str) -> bool,
    ) {
        let victims: Vec<ObjectId> = self
            .active_sessions
            .get(&session_handle_id)
            .map(|s| {
                s.toplevel_ids
                    .iter()
                    .filter(|tl_id| {
                        self.toplevel_bindings
                            .get(*tl_id)
                            .is_some_and(|b| predicate(&b.name))
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        for tl_id in victims {
            self.detach_toplevel_binding(&tl_id);
        }
    }

    fn detach_evicted_toplevel_names(&mut self, session_handle_id: u64, evicted: &[String]) {
        if evicted.is_empty() {
            return;
        }
        self.detach_toplevels_matching(session_handle_id, |name| evicted.iter().any(|e| e == name));
    }

    fn release_toplevel_handle(&mut self, handle_id: u64) {
        if let Some(entry) = self.toplevel_handles.remove(&handle_id)
            && let Some(binding) = self.toplevel_bindings.get_mut(&entry.toplevel_id)
            && binding.toplevel_handle_id == Some(handle_id)
        {
            binding.toplevel_handle_id = None;
        }
    }

    fn session_window_ids(&self, handle_id: u64) -> Vec<WindowId> {
        let Some(session) = self.active_sessions.get(&handle_id) else {
            return Vec::new();
        };
        session
            .toplevel_ids
            .iter()
            .filter_map(|tl_id| self.toplevel_bindings.get(tl_id).and_then(|b| b.window_id))
            .collect()
    }

    fn all_active_window_ids(&self) -> Vec<WindowId> {
        self.window_to_toplevel.keys().copied().collect()
    }

    fn record_window_snapshot(&mut self, win_id: WindowId, snapshot: PersistedToplevelState) {
        let Some(tl_id) = self.window_to_toplevel.get(&win_id).cloned() else {
            return;
        };
        let Some((session_handle_id, name)) = self
            .toplevel_bindings
            .get(&tl_id)
            .map(|b| (b.session_handle_id, b.name.clone()))
        else {
            return;
        };
        let Some(key) = self
            .active_sessions
            .get(&session_handle_id)
            .map(|s| s.key.clone())
        else {
            return;
        };
        let _ = self.store.update_toplevel_state(
            &key,
            &name,
            snapshot,
            now_epoch_secs(),
            Instant::now(),
        );
    }

    fn take_pending_restore(&mut self, wl_id: &ObjectId) -> Option<RestoredToplevelPlan> {
        let tl_id = self.wl_to_toplevel.get(wl_id).cloned()?;
        let binding = self.toplevel_bindings.get_mut(&tl_id)?;
        let saved = binding.pending_restore.take()?;
        let session = self.active_sessions.get(&binding.session_handle_id)?;
        let toplevel_session = binding
            .toplevel_handle_id
            .and_then(|hid| self.toplevel_handles.get(&hid))
            .map(|entry| entry.resource.clone());
        Some(RestoredToplevelPlan {
            reason: session.reason,
            state: saved,
            toplevel_session,
        })
    }

    fn bind_window_to_surface(&mut self, wl_id: &ObjectId, win_id: WindowId) {
        let Some(tl_id) = self.wl_to_toplevel.get(wl_id).cloned() else {
            return;
        };
        if let Some(binding) = self.toplevel_bindings.get_mut(&tl_id) {
            if let Some(prev_win) = binding.window_id.replace(win_id)
                && self.window_to_toplevel.get(&prev_win) == Some(&tl_id)
            {
                self.window_to_toplevel.remove(&prev_win);
            }
            self.window_to_toplevel.insert(win_id, tl_id);
        }
    }

    fn on_window_unmapped(&mut self, win_id: WindowId) {
        let Some(tl_id) = self.window_to_toplevel.remove(&win_id) else {
            return;
        };
        if let Some(binding) = self.toplevel_bindings.get_mut(&tl_id) {
            binding.window_id = None;
            binding.pending_restore = None;
        }
    }

    fn on_surface_toplevel_destroyed(&mut self, wl_id: &ObjectId) {
        if let Some(tl_id) = self.wl_to_toplevel.get(wl_id).cloned() {
            self.detach_toplevel_binding(&tl_id);
        }
    }

    fn insert_toplevel_binding(&mut self, spec: ToplevelBindSpec) {
        self.toplevel_handles.insert(
            spec.tl_handle_id,
            ToplevelHandleEntry {
                toplevel_id: spec.toplevel_id.clone(),
                resource: spec.toplevel_res,
            },
        );
        self.wl_to_toplevel
            .insert(spec.wl_surface_id.clone(), spec.toplevel_id.clone());
        self.toplevel_bindings.insert(
            spec.toplevel_id.clone(),
            ToplevelBinding {
                session_handle_id: spec.session_handle_id,
                wl_surface_id: spec.wl_surface_id,
                window_id: None,
                name: spec.name,
                toplevel_handle_id: Some(spec.tl_handle_id),
                pending_restore: spec.pending_restore,
            },
        );
        if let Some(session) = self.active_sessions.get_mut(&spec.session_handle_id) {
            session.toplevel_ids.insert(spec.toplevel_id);
        }
    }
}

fn find_independent_output_for_saved(
    state: &KylverState,
    saved: &PersistedToplevelState,
) -> Option<OutputId> {
    let want_serial = saved.output_serial.trim();
    if !want_serial.is_empty()
        && let Some(out) = state.outputs.iter().find(|o| {
            o.is_independent() && sanitize_namespace_component(o.info.serial.trim()) == want_serial
        })
    {
        return Some(out.id);
    }
    let want_name = saved.output_name.trim();
    if !want_name.is_empty()
        && let Some(out) = state.outputs.iter().find(|o| {
            o.is_independent() && sanitize_namespace_component(o.info.name.trim()) == want_name
        })
    {
        return Some(out.id);
    }
    None
}

impl KylverState {
    fn snapshot_window_for_session(&self, win_id: WindowId) -> Option<PersistedToplevelState> {
        let win = self.core.window(win_id)?;
        let (output_name, output_serial) = self
            .outputs
            .get(win.output)
            .map_or((String::new(), String::new()), |out| {
                (out.info.name.clone(), out.info.serial.clone())
            });
        let raw_floating_rect = if win.maximized && win.floating {
            win.pre_maximize_floating_rect.or(win.floating_rect)
        } else {
            win.floating_rect
        };
        Some(
            PersistedToplevelState {
                has_saved_state: true,
                output_serial: String::new(),
                output_name: String::new(),
                workspace: win.workspace.max(1),
                floating: win.floating,
                floating_rect: raw_floating_rect.and_then(SavedRect::from_rect),
                maximized: win.maximized,
                fullscreen: win.fullscreen,
                tiled_weight: sanitize_tiled_weight(Some(win.weight)),
                last_used_epoch_secs: now_epoch_secs(),
            }
            .from_raw_output(&output_serial, &output_name),
        )
    }

    pub(crate) fn record_session_state_for_window(&mut self, win_id: WindowId) {
        if let Some(snapshot) = self.snapshot_window_for_session(win_id) {
            self.session_management
                .record_window_snapshot(win_id, snapshot);
        }
    }

    pub(crate) fn record_session_states_for_windows(&mut self, win_ids: Vec<WindowId>) {
        for win_id in win_ids {
            self.record_session_state_for_window(win_id);
        }
    }

    pub(crate) fn sync_session_states_for_tracked_windows(&mut self) {
        if self.session_management.tracked_window_count() == 0 {
            return;
        }
        let ids = self.session_management.tracked_window_ids();
        self.record_session_states_for_windows(ids);
    }

    pub(crate) fn take_pending_session_restore(
        &mut self,
        wl_id: &ObjectId,
    ) -> Option<RestoredToplevelPlan> {
        self.session_management.take_pending_restore(wl_id)
    }

    pub(crate) fn resolve_session_restore_target(
        &self,
        reason: SessionReason,
        saved: &PersistedToplevelState,
    ) -> WorkspaceKey {
        let fallback = WorkspaceKey::new(self.core.focused_output(), self.core.active_workspace());
        if reason == SessionReason::Launch {
            return fallback;
        }
        let Some(output_id) = find_independent_output_for_saved(self, saved) else {
            return fallback;
        };
        let max_ws = self.core.workspace_count().max(1);
        let workspace = if saved.workspace >= 1 && saved.workspace <= max_ws {
            saved.workspace
        } else {
            self.core.active_workspace_on(output_id)
        };
        WorkspaceKey::new(output_id, workspace)
    }

    pub(crate) fn clamped_restored_floating_rect(
        &self,
        key: WorkspaceKey,
        saved: &PersistedToplevelState,
    ) -> Option<Rect> {
        let saved_rect = saved.floating_rect?.to_rect()?;
        let usable = self.core.usable_rect_for_output(key.output);
        Some(clamp_floating_rect_to_usable(saved_rect, usable))
    }

    pub(crate) fn apply_restored_session_state(
        &mut self,
        id: WindowId,
        saved: &PersistedToplevelState,
    ) {
        if let Some(weight) = saved.tiled_weight {
            let changed = self.core.set_window_weight(id, weight);
            if changed && !saved.floating {
                self.dispatch(Action::Relayout);
            }
        }
        if saved.maximized {
            self.dispatch(Action::SetMaximized {
                id,
                maximized: true,
            });
        }
        if saved.fullscreen {
            self.dispatch(Action::SetFullscreen {
                id,
                fullscreen: true,
            });
        }
        let need_force = self
            .windows
            .get(&id)
            .and_then(ManagedWindow::as_wayland)
            .is_some_and(|tl| !tl.is_initial_configure_sent());
        self.configure_xdg_placement(id, need_force);
    }

    pub(crate) fn bind_session_window(&mut self, wl_id: &ObjectId, id: WindowId) {
        self.session_management.bind_window_to_surface(wl_id, id);
    }

    pub(crate) fn on_session_window_unmanaged(&mut self, win_id: WindowId) {
        self.record_session_state_for_window(win_id);
        self.session_management.on_window_unmapped(win_id);
    }

    pub(crate) fn on_session_toplevel_destroyed(&mut self, wl_id: &ObjectId) {
        self.session_management.on_surface_toplevel_destroyed(wl_id);
    }

    pub fn set_session_store_dir(&mut self, dir: PathBuf) {
        self.session_management.set_store_dir(Some(dir));
    }

    pub fn flush_session_store(&mut self) -> usize {
        self.session_management.flush_all()
    }

    pub fn shutdown_session_state(&mut self) {
        let ids = self.session_management.all_active_window_ids();
        self.record_session_states_for_windows(ids);
        let written = self.session_management.flush_all();
        if written > 0 {
            tracing::debug!(written, "flushed window session state on shutdown");
        }
    }

    fn resolve_session_toplevel(&self, toplevel: &XdgToplevel) -> Option<ToplevelSurface> {
        let surface = self.xdg_shell_state.get_toplevel(toplevel)?;
        surface.wl_surface().is_alive().then_some(surface)
    }

    fn handle_get_session(
        &mut self,
        client: &Client,
        manager: &XdgSessionManagerV1,
        id: New<XdgSessionV1>,
        reason: WEnum<Reason>,
        session_id: Option<String>,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let Some(reason) = SessionReason::from_wire(reason) else {
            data_init.init(id, SessionHandleData::inert());
            manager.post_error(ManagerError::InvalidReason, "invalid session reason");
            return;
        };
        if let Some(ref raw_id) = session_id
            && !is_valid_session_id(raw_id)
        {
            data_init.init(id, SessionHandleData::inert());
            manager.post_error(ManagerError::InvalidSessionId, "invalid session_id");
            return;
        }
        let namespace = client_session_namespace(client);
        let existing_key = session_id.and_then(|sid| {
            let candidate = SessionKey {
                namespace: namespace.clone(),
                session_id: sid,
            };
            self.session_management
                .store
                .get(&candidate)
                .is_some()
                .then_some(candidate)
        });
        if let Some(key) = existing_key {
            self.activate_existing_session(client, manager, id, reason, key, data_init);
        } else {
            self.create_and_activate_session(client, id, reason, namespace, data_init);
        }
    }

    fn activate_existing_session(
        &mut self,
        client: &Client,
        manager: &XdgSessionManagerV1,
        id: New<XdgSessionV1>,
        reason: SessionReason,
        key: SessionKey,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let client_id = client.id();
        if self
            .session_management
            .active_session_count_for_client(&client_id)
            >= MAX_ACTIVE_SESSIONS_PER_CLIENT
        {
            tracing::warn!("client reached active session limit; refusing activate");
            data_init.init(id, SessionHandleData::inert());
            return;
        }
        if let Some(&prev_handle) = self.session_management.active_owners.get(&key) {
            let same_client = self
                .session_management
                .active_sessions
                .get(&prev_handle)
                .is_some_and(|s| s.client_id == client_id);
            if same_client {
                data_init.init(id, SessionHandleData::inert());
                manager.post_error(
                    ManagerError::InUse,
                    "session is already in use by this client",
                );
                return;
            }
            let prev_windows = self.session_management.session_window_ids(prev_handle);
            self.record_session_states_for_windows(prev_windows);
            let _ = self
                .session_management
                .deactivate_session(prev_handle, true);
        }
        let handle_id = self.session_management.alloc_handle_id();
        let resource = data_init.init(id, SessionHandleData { handle_id });
        self.session_management
            .active_owners
            .insert(key.clone(), handle_id);
        self.session_management.active_sessions.insert(
            handle_id,
            ActiveSession {
                resource: resource.clone(),
                client_id,
                key: key.clone(),
                reason,
                toplevel_ids: HashSet::new(),
            },
        );
        self.session_management
            .store
            .touch_session(&key, now_epoch_secs(), Instant::now());
        resource.restored();
    }

    fn create_and_activate_session(
        &mut self,
        client: &Client,
        id: New<XdgSessionV1>,
        reason: SessionReason,
        namespace: SessionNamespace,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if self
            .session_management
            .active_session_count_for_client(&client.id())
            >= MAX_ACTIVE_SESSIONS_PER_CLIENT
        {
            tracing::warn!("client reached active session limit; refusing create");
            data_init.init(id, SessionHandleData::inert());
            return;
        }
        let active_keys = self.session_management.active_keys();
        let (key, evicted) = match self.session_management.store.create_session(
            namespace,
            &active_keys,
            now_epoch_secs(),
            Instant::now(),
        ) {
            Ok(result) => result,
            Err(err) => {
                error!(error = %err, "failed to create session");
                data_init.init(id, SessionHandleData::inert());
                return;
            }
        };
        self.session_management.detach_evicted_sessions(&evicted);
        let handle_id = self.session_management.alloc_handle_id();
        let resource = data_init.init(id, SessionHandleData { handle_id });
        let session_id = key.session_id.clone();
        self.session_management
            .active_owners
            .insert(key.clone(), handle_id);
        self.session_management.active_sessions.insert(
            handle_id,
            ActiveSession {
                resource: resource.clone(),
                client_id: client.id(),
                key,
                reason,
                toplevel_ids: HashSet::new(),
            },
        );
        resource.created(session_id);
    }

    fn handle_session_add_or_restore(
        &mut self,
        req: AddOrRestoreRequest<'_>,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let Some(session_key) = self
            .session_management
            .active_sessions
            .get(&req.session_handle_id)
            .map(|s| s.key.clone())
        else {
            data_init.init(req.id, ToplevelSessionHandleData::inert());
            return;
        };
        if !is_valid_toplevel_name(&req.name) {
            data_init.init(req.id, ToplevelSessionHandleData::inert());
            req.session_res
                .post_error(SessionError::InvalidName, "invalid toplevel session name");
            return;
        }
        let toplevel_id = req.toplevel.id();
        if self
            .session_management
            .toplevel_bindings
            .contains_key(&toplevel_id)
        {
            data_init.init(req.id, ToplevelSessionHandleData::inert());
            req.session_res.post_error(
                SessionError::AlreadyAdded,
                "xdg_toplevel is already added to a session",
            );
            return;
        }
        let Some(toplevel_surface) = self.resolve_session_toplevel(req.toplevel) else {
            data_init.init(req.id, ToplevelSessionHandleData::inert());
            return;
        };
        let wl_id = toplevel_surface.wl_surface().id();
        let name_conflict = if req.is_restore {
            self.session_management
                .name_granted_in_session(req.session_handle_id, &req.name)
        } else {
            self.session_management.name_known_in_session(
                req.session_handle_id,
                &session_key,
                &req.name,
            )
        };
        if name_conflict {
            data_init.init(req.id, ToplevelSessionHandleData::inert());
            req.session_res
                .post_error(SessionError::NameInUse, "toplevel name is already in use");
            return;
        }
        if req.is_restore && !self.is_pre_initial_commit_toplevel(&wl_id) {
            data_init.init(req.id, ToplevelSessionHandleData::inert());
            req.session_res.post_error(
                SessionError::AlreadyMapped,
                "restore_toplevel must be called before the initial surface commit",
            );
            return;
        }
        let now_secs = now_epoch_secs();
        let pending_restore = if req.is_restore {
            self.session_management
                .store
                .get(&session_key)
                .and_then(|s| s.toplevels.get(&req.name))
                .filter(|entry| entry.has_saved_state)
                .cloned()
        } else {
            None
        };
        if pending_restore.is_none() {
            let live_names = self
                .session_management
                .live_names_for_session(req.session_handle_id);
            let evicted = self.session_management.store.insert_toplevel_entry(
                &session_key,
                req.name.clone(),
                PersistedToplevelState::empty(now_secs),
                &live_names,
                now_secs,
                Instant::now(),
            );
            self.session_management
                .detach_evicted_toplevel_names(req.session_handle_id, &evicted);
        }
        let tl_handle_id = self.session_management.alloc_handle_id();
        let tl_res = data_init.init(
            req.id,
            ToplevelSessionHandleData {
                handle_id: tl_handle_id,
            },
        );
        self.session_management
            .insert_toplevel_binding(ToplevelBindSpec {
                session_handle_id: req.session_handle_id,
                toplevel_id,
                wl_surface_id: wl_id.clone(),
                name: req.name,
                toplevel_res: tl_res,
                tl_handle_id,
                pending_restore,
            });
        if !req.is_restore
            && let Some(&win_id) = self.surface_to_window.get(&wl_id)
        {
            self.bind_session_window(&wl_id, win_id);
            self.record_session_state_for_window(win_id);
        }
    }

    fn handle_session_remove_toplevel(&mut self, session_handle_id: u64, name: &str) {
        let Some(session_key) = self
            .session_management
            .active_sessions
            .get(&session_handle_id)
            .map(|s| s.key.clone())
        else {
            return;
        };
        if !is_valid_toplevel_name(name) {
            return;
        }
        self.session_management
            .detach_toplevels_matching(session_handle_id, |entry_name| entry_name == name);
        let _ = self.session_management.store.remove_toplevel_immediately(
            &session_key,
            name,
            now_epoch_secs(),
        );
    }

    fn handle_toplevel_session_rename(&mut self, tl_handle_id: u64, new_name: String) {
        let Some(toplevel_id) = self
            .session_management
            .toplevel_handles
            .get(&tl_handle_id)
            .map(|e| e.toplevel_id.clone())
        else {
            return;
        };
        let Some((session_handle_id, old_name)) = self
            .session_management
            .toplevel_bindings
            .get(&toplevel_id)
            .map(|b| (b.session_handle_id, b.name.clone()))
        else {
            return;
        };
        let Some((session_res, session_key)) = self
            .session_management
            .active_sessions
            .get(&session_handle_id)
            .map(|s| (s.resource.clone(), s.key.clone()))
        else {
            return;
        };
        if !is_valid_toplevel_name(&new_name) {
            if session_res.is_alive() {
                session_res.post_error(SessionError::InvalidName, "invalid toplevel session name");
            }
            return;
        }
        if new_name == old_name {
            return;
        }
        if self
            .session_management
            .name_known_in_session(session_handle_id, &session_key, &new_name)
        {
            if session_res.is_alive() {
                session_res.post_error(SessionError::NameInUse, "toplevel name is already in use");
            }
            return;
        }
        if self.session_management.store.rename_toplevel(
            &session_key,
            &old_name,
            new_name.clone(),
            now_epoch_secs(),
            Instant::now(),
        ) && let Some(binding) = self
            .session_management
            .toplevel_bindings
            .get_mut(&toplevel_id)
        {
            binding.name = new_name;
        }
    }

    fn release_active_session(&mut self, handle_id: u64) {
        if handle_id == INERT_HANDLE_ID {
            return;
        }
        let win_ids = self.session_management.session_window_ids(handle_id);
        self.record_session_states_for_windows(win_ids);
        let _ = self.session_management.deactivate_session(handle_id, false);
    }
}

impl GlobalDispatch<XdgSessionManagerV1, ()> for KylverState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<XdgSessionManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<XdgSessionManagerV1, ()> for KylverState {
    fn request(
        state: &mut Self,
        client: &Client,
        manager: &XdgSessionManagerV1,
        request: xdg_session_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            xdg_session_manager_v1::Request::GetSession {
                id,
                reason,
                session_id,
            } => state.handle_get_session(client, manager, id, reason, session_id, data_init),
            xdg_session_manager_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch<XdgSessionV1, SessionHandleData> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &XdgSessionV1,
        request: xdg_session_v1::Request,
        data: &SessionHandleData,
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            xdg_session_v1::Request::Destroy => state.release_active_session(data.handle_id),
            xdg_session_v1::Request::Remove => {
                if let Some(key) = state
                    .session_management
                    .deactivate_session(data.handle_id, false)
                {
                    let _ = state
                        .session_management
                        .store
                        .remove_session_immediately(&key);
                }
            }
            xdg_session_v1::Request::AddToplevel { id, toplevel, name } => {
                state.handle_session_add_or_restore(
                    AddOrRestoreRequest {
                        session_res: resource,
                        session_handle_id: data.handle_id,
                        id,
                        toplevel: &toplevel,
                        name,
                        is_restore: false,
                    },
                    data_init,
                );
            }
            xdg_session_v1::Request::RestoreToplevel { id, toplevel, name } => {
                state.handle_session_add_or_restore(
                    AddOrRestoreRequest {
                        session_res: resource,
                        session_handle_id: data.handle_id,
                        id,
                        toplevel: &toplevel,
                        name,
                        is_restore: true,
                    },
                    data_init,
                );
            }
            xdg_session_v1::Request::RemoveToplevel { name } => {
                state.handle_session_remove_toplevel(data.handle_id, &name);
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        _resource: &XdgSessionV1,
        data: &SessionHandleData,
    ) {
        state.release_active_session(data.handle_id);
    }
}

impl Dispatch<XdgToplevelSessionV1, ToplevelSessionHandleData> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &XdgToplevelSessionV1,
        request: xdg_toplevel_session_v1::Request,
        data: &ToplevelSessionHandleData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            xdg_toplevel_session_v1::Request::Destroy => {
                state
                    .session_management
                    .release_toplevel_handle(data.handle_id);
            }
            xdg_toplevel_session_v1::Request::Rename { name } => {
                state.handle_toplevel_session_rename(data.handle_id, name);
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        _resource: &XdgToplevelSessionV1,
        data: &ToplevelSessionHandleData,
    ) {
        state
            .session_management
            .release_toplevel_handle(data.handle_id);
    }
}
