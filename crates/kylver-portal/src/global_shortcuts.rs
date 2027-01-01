// SPDX-License-Identifier: MIT

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::Duration,
};

use kylver_tokens::AppShortcutsConfig;
use thiserror::Error;
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, warn};
use zbus::{
    Connection,
    zvariant::{OwnedObjectPath, OwnedValue, Str},
};

use crate::{
    PORTAL_OBJECT_PATH,
    picker_client::bound_picker_request_id,
    portal_wayland::{PortalHotkeyEvent, PortalWaylandClient},
    request::{
        ActiveRequestGuard, PORTAL_RESPONSE_CANCELLED, PORTAL_RESPONSE_OTHER,
        PORTAL_RESPONSE_SUCCESS, PortalCallContext, PortalLifecycleError, RequestCancelToken,
        RequestRegistry, SessionCloseCallback, SessionRegistry, caller_matches_owner,
        validate_owned_object_path,
    },
};

pub const GLOBAL_SHORTCUTS_VERSION: u32 = 2;

pub const MAX_SHORTCUTS_PER_SESSION: usize = 64;

pub const MAX_SHORTCUT_ID_LEN: usize = 128;

pub const MAX_SHORTCUT_DESCRIPTION_LEN: usize = 256;

pub const MAX_SHORTCUT_TRIGGER_LEN: usize = 128;

const CONFIG_WATCH_INTERVAL: Duration = Duration::from_millis(500);
const PORTAL_DENY_REASON_REVOKED: u32 = 2;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum GlobalShortcutsError {
    #[error("too many shortcuts ({count} > {MAX_SHORTCUTS_PER_SESSION})")]
    TooManyShortcuts { count: usize },
    #[error("invalid shortcut id: {0}")]
    InvalidId(String),
    #[error("duplicate shortcut id: {0}")]
    DuplicateId(String),
    #[error("invalid shortcut description for `{id}`: {reason}")]
    InvalidDescription { id: String, reason: String },
    #[error("invalid preferred_trigger for `{id}`: {reason}")]
    InvalidTrigger { id: String, reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutDescriptor {
    pub id: String,
    pub description: String,
    pub preferred_trigger: Option<String>,
    pub trigger_description: String,
}

mod bridge;
mod payload;
mod prompt;
mod store;

pub use bridge::{GlobalShortcutsBridge, WaylandGlobalShortcutsBridge};
pub use payload::{
    encode_shortcuts_owned_value, parse_bind_shortcuts, validate_preferred_trigger,
    validate_shortcut_id,
};
pub use prompt::{
    DbusGlobalShortcutsPromptClient, GlobalShortcutsPromptClient, PromptFuture,
    ShortcutApprovalDecision, ShortcutApprovalItem, ShortcutsPromptError,
    UnavailableShortcutsPromptClient,
};
pub use store::AppShortcutsStore;

struct GlobalShortcutsSession {
    app_id: String,
    owner_bus_name: Option<String>,
    shortcuts: Vec<ShortcutDescriptor>,
    cancel_token: RequestCancelToken,
    forward_task: Option<tokio::task::JoinHandle<()>>,
}

struct AutoApprovePromptClient;

impl GlobalShortcutsPromptClient for AutoApprovePromptClient {
    fn prompt_shortcuts<'a>(
        &'a self,
        _request_id: &'a str,
        _app_id: &'a str,
        _configure_only: bool,
        items: &'a [ShortcutApprovalItem],
        _cancel_token: &'a RequestCancelToken,
    ) -> PromptFuture<'a, Result<Option<Vec<ShortcutApprovalDecision>>, ShortcutsPromptError>> {
        let decisions = items
            .iter()
            .map(|item| ShortcutApprovalDecision {
                id: item.id.clone(),
                trigger: item.trigger.clone(),
                enabled: item.enabled,
            })
            .collect();
        Box::pin(async move { Ok(Some(decisions)) })
    }
}

pub struct ShortcutsConfigWatcherHandle {
    stop_tx: Option<oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<()>,
}

impl ShortcutsConfigWatcherHandle {
    pub async fn shutdown(mut self) {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
        let _ = self.task.await;
    }
}

#[derive(Clone)]
pub struct GlobalShortcutsBackend {
    requests: RequestRegistry,
    sessions_registry: SessionRegistry,
    sessions: Arc<Mutex<HashMap<String, GlobalShortcutsSession>>>,
    bridge: Arc<dyn GlobalShortcutsBridge>,
    store: AppShortcutsStore,
    prompt: Arc<dyn GlobalShortcutsPromptClient>,
}

impl GlobalShortcutsBackend {
    #[must_use]
    pub fn live(
        connection: Connection,
        requests: RequestRegistry,
        sessions_registry: SessionRegistry,
        wayland: Arc<PortalWaylandClient>,
    ) -> Self {
        Self::with_deps(
            requests,
            sessions_registry,
            Arc::new(WaylandGlobalShortcutsBridge::new(wayland)),
            AppShortcutsStore::default_disk(),
            Arc::new(DbusGlobalShortcutsPromptClient::new(connection)),
        )
    }

    #[must_use]
    pub fn with_bridge(
        requests: RequestRegistry,
        sessions_registry: SessionRegistry,
        bridge: Arc<dyn GlobalShortcutsBridge>,
    ) -> Self {
        Self::with_deps(
            requests,
            sessions_registry,
            bridge,
            AppShortcutsStore::in_memory(AppShortcutsConfig::default()),
            Arc::new(AutoApprovePromptClient),
        )
    }

    #[must_use]
    pub fn with_deps(
        requests: RequestRegistry,
        sessions_registry: SessionRegistry,
        bridge: Arc<dyn GlobalShortcutsBridge>,
        store: AppShortcutsStore,
        prompt: Arc<dyn GlobalShortcutsPromptClient>,
    ) -> Self {
        Self {
            requests,
            sessions_registry,
            sessions: Arc::new(Mutex::new(HashMap::new())),
            bridge,
            store,
            prompt,
        }
    }

    #[must_use]
    pub fn store(&self) -> &AppShortcutsStore {
        &self.store
    }

    #[must_use]
    pub fn shortcuts_for_session(&self, session_handle: &str) -> Option<Vec<ShortcutDescriptor>> {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(session_handle)
            .map(|s| s.shortcuts.clone())
    }

    #[must_use]
    pub fn active_session_count(&self) -> usize {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    pub async fn register(&self, connection: &Connection) -> zbus::Result<()> {
        let iface = GlobalShortcutsDbusInterface {
            backend: self.clone(),
        };
        let _ = connection
            .object_server()
            .at(PORTAL_OBJECT_PATH, iface)
            .await?;
        Ok(())
    }

    pub async fn unregister(&self, connection: &Connection) {
        let _ = connection
            .object_server()
            .remove::<GlobalShortcutsDbusInterface, _>(PORTAL_OBJECT_PATH)
            .await;
    }

    pub fn clear_connection(&self) {
        self.prompt.clear_connection();
    }

    pub fn close_all(&self) {
        let removed: Vec<(String, GlobalShortcutsSession)> = {
            let mut guard = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.drain().collect()
        };
        for (session_key, mut session) in removed {
            session.cancel_token.cancel();
            if let Some(task) = session.forward_task.take() {
                task.abort();
            }
            self.bridge.on_session_closed(&session_key, &session.app_id);
        }
    }

    #[must_use]
    pub fn spawn_config_watcher(&self, connection: Connection) -> ShortcutsConfigWatcherHandle {
        let (stop_tx, mut stop_rx) = oneshot::channel();
        let backend = self.clone();
        let task = tokio::spawn(async move {
            let mut interval = tokio::time::interval(CONFIG_WATCH_INTERVAL);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    biased;
                    _ = &mut stop_rx => break,
                    _ = interval.tick() => {
                        if let Some(cfg) = backend.store.reload_if_changed() {
                            backend.reconcile_sessions_from_config(Some(&connection), &cfg).await;
                        }
                    }
                }
            }
        });
        ShortcutsConfigWatcherHandle {
            stop_tx: Some(stop_tx),
            task,
        }
    }

    pub async fn reconcile_sessions_from_config(
        &self,
        connection: Option<&Connection>,
        cfg: &AppShortcutsConfig,
    ) {
        self.reconcile_sessions_inner(connection, cfg, None).await;
    }

    async fn reconcile_sessions_inner(
        &self,
        connection: Option<&Connection>,
        cfg: &AppShortcutsConfig,
        app_filter: Option<&str>,
    ) {
        let updates: Vec<(String, String, Vec<ShortcutDescriptor>)> = {
            let mut guard = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut changed = Vec::new();
            for (session_handle, session) in guard.iter_mut() {
                if app_filter.is_some_and(|target| session.app_id != target) {
                    continue;
                }
                let mut next = session.shortcuts.clone();
                let mut dirty = false;
                for sc in &mut next {
                    let desired_trigger = cfg
                        .get(&session.app_id, &sc.id)
                        .map_or("", |saved| saved.effective_trigger())
                        .to_owned();
                    if sc.trigger_description != desired_trigger {
                        sc.trigger_description = desired_trigger;
                        dirty = true;
                    }
                }
                if dirty {
                    session.shortcuts.clone_from(&next);
                    changed.push((session_handle.clone(), session.app_id.clone(), next));
                }
            }
            changed
        };

        for (session_handle, app_id, shortcuts) in updates {
            self.bridge
                .on_shortcuts_bound(&session_handle, &app_id, &shortcuts);
            if let Some(conn) = connection
                && let Ok(obj_path) = OwnedObjectPath::try_from(session_handle)
            {
                let _ = self
                    .emit_shortcuts_changed(conn, obj_path, &shortcuts)
                    .await;
            }
        }
    }

    fn saved_descriptors_for_app(&self, app_id: &str) -> Vec<ShortcutDescriptor> {
        let cfg = self.store.load();
        let Some(entries) = cfg.app_shortcuts(app_id) else {
            return Vec::new();
        };
        entries
            .iter()
            .map(|(id, saved)| ShortcutDescriptor {
                id: id.clone(),
                description: saved.description.clone(),
                preferred_trigger: (!saved.trigger.trim().is_empty())
                    .then(|| saved.trigger.trim().to_owned()),
                trigger_description: saved.effective_trigger().to_owned(),
            })
            .collect()
    }

    fn spawn_event_forwarder(
        &self,
        connection: Option<Connection>,
        session_handle: OwnedObjectPath,
        app_id: String,
    ) {
        let Some(rx) = self.bridge.take_event_receiver(session_handle.as_str()) else {
            return;
        };
        let backend = self.clone();
        let session_key = session_handle.to_string();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let task = handle.spawn(async move {
                run_event_forwarder(backend, connection, session_handle, app_id, rx).await;
            });
            let mut guard = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(session) = guard.get_mut(&session_key) {
                session.forward_task = Some(task);
            } else {
                task.abort();
            }
        }
    }

    pub async fn create_session(
        &self,
        connection: Option<&Connection>,
        owner_bus_name: Option<String>,
        handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        app_id: String,
        _options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        if validate_owned_object_path(&handle).is_err() {
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        }
        let Ok(validated_session) = validate_owned_object_path(&session_handle) else {
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        };
        let session_key = validated_session.to_string();
        let initial_shortcuts = self.saved_descriptors_for_app(&app_id);

        {
            let mut guard = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.contains_key(&session_key) {
                return (PORTAL_RESPONSE_OTHER, HashMap::new());
            }
            guard.insert(
                session_key.clone(),
                GlobalShortcutsSession {
                    app_id: app_id.clone(),
                    owner_bus_name: owner_bus_name.clone(),
                    shortcuts: initial_shortcuts,
                    cancel_token: RequestCancelToken::new(),
                    forward_task: None,
                },
            );
        }

        let sessions_for_close = Arc::clone(&self.sessions);
        let bridge_for_close = Arc::clone(&self.bridge);
        let key_for_close = session_key.clone();
        let on_close: SessionCloseCallback = Arc::new(move || {
            let removed = sessions_for_close
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&key_for_close);
            if let Some(mut session) = removed {
                session.cancel_token.cancel();
                if let Some(task) = session.forward_task.take() {
                    task.abort();
                }
                bridge_for_close.on_session_closed(&key_for_close, &session.app_id);
            }
        });

        let reg_res = match connection {
            Some(conn) => {
                self.sessions_registry
                    .register_dbus(
                        conn.clone(),
                        validated_session.clone(),
                        owner_bus_name,
                        on_close,
                    )
                    .await
            }
            None => self.sessions_registry.register_local(
                validated_session.clone(),
                owner_bus_name,
                on_close,
            ),
        };

        if reg_res.is_err() {
            let _ = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&session_key);
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        }

        self.bridge.on_session_opened(&session_key, &app_id);
        self.spawn_event_forwarder(connection.cloned(), validated_session, app_id);

        (PORTAL_RESPONSE_SUCCESS, HashMap::new())
    }

    pub fn list_shortcuts(
        &self,
        caller_bus_name: Option<&str>,
        handle: &OwnedObjectPath,
        session_handle: &OwnedObjectPath,
    ) -> (u32, HashMap<String, OwnedValue>) {
        if validate_owned_object_path(handle).is_err()
            || validate_owned_object_path(session_handle).is_err()
        {
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        }

        let shortcuts = {
            let guard = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(session) = guard.get(session_handle.as_str()) else {
                return (PORTAL_RESPONSE_OTHER, HashMap::new());
            };
            if !caller_matches_owner(session.owner_bus_name.as_deref(), caller_bus_name) {
                return (PORTAL_RESPONSE_OTHER, HashMap::new());
            }
            session.shortcuts.clone()
        };

        payload::shortcuts_response(&shortcuts)
    }

    fn owned_session_app_id(
        &self,
        session_handle: &str,
        caller: Option<&str>,
    ) -> Option<(String, Vec<ShortcutDescriptor>)> {
        let guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let session = guard.get(session_handle)?;
        if !caller_matches_owner(session.owner_bus_name.as_deref(), caller) {
            return None;
        }
        Some((session.app_id.clone(), session.shortcuts.clone()))
    }

    fn replace_owned_shortcuts(
        &self,
        session_handle: &str,
        caller: Option<&str>,
        shortcuts: &[ShortcutDescriptor],
    ) -> Option<String> {
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let session = guard.get_mut(session_handle)?;
        if !caller_matches_owner(session.owner_bus_name.as_deref(), caller) {
            return None;
        }
        session.shortcuts = shortcuts.to_vec();
        Some(session.app_id.clone())
    }

    fn update_single_shortcut_trigger(
        &self,
        session_handle: &str,
        shortcut_id: &str,
        trigger: String,
    ) -> Option<(String, Vec<ShortcutDescriptor>)> {
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let session = guard.get_mut(session_handle)?;
        let entry = session
            .shortcuts
            .iter_mut()
            .find(|sc| sc.id == shortcut_id)?;
        if entry.trigger_description == trigger {
            return None;
        }
        entry.trigger_description = trigger;
        Some((session.app_id.clone(), session.shortcuts.clone()))
    }

    async fn begin_bind(
        &self,
        ctx: &PortalCallContext<'_>,
        handle: &OwnedObjectPath,
        session_handle: &OwnedObjectPath,
    ) -> Result<(ActiveRequestGuard, OwnedObjectPath), PortalLifecycleError> {
        let handle = validate_owned_object_path(handle)?;
        let session = validate_owned_object_path(session_handle)?;
        let guard = match ctx.connection {
            Some(conn) => {
                self.requests
                    .begin_dbus(conn.clone(), handle, ctx.caller_bus_name.map(str::to_owned))
                    .await?
            }
            None => self.requests.begin_local(&handle)?,
        };
        Ok((guard, session))
    }

    fn build_approval_items(
        cfg: &AppShortcutsConfig,
        app_id: &str,
        descriptors: &[ShortcutDescriptor],
    ) -> Vec<ShortcutApprovalItem> {
        let mut seen_triggers: HashMap<String, String> = HashMap::new();
        descriptors
            .iter()
            .map(|sc| {
                let saved = cfg.get(app_id, &sc.id);
                let trigger = saved.map_or_else(
                    || sc.preferred_trigger.clone().unwrap_or_default(),
                    |entry| entry.trigger.clone(),
                );
                let enabled = saved.is_none_or(|entry| entry.enabled);
                let mut conflict = if enabled {
                    cfg.find_trigger_conflict(app_id, &sc.id, &trigger)
                        .map(|(other_app, other_id)| format!("{other_app} ({other_id})"))
                } else {
                    None
                };
                if conflict.is_none() && enabled && !trigger.trim().is_empty() {
                    let key = trigger.trim().to_ascii_uppercase();
                    if let Some(prev_id) = seen_triggers.get(&key) {
                        conflict = Some(format!("Duplicate in this app ({prev_id})"));
                    } else {
                        seen_triggers.insert(key, sc.id.clone());
                    }
                }
                ShortcutApprovalItem {
                    id: sc.id.clone(),
                    description: sc.description.clone(),
                    trigger,
                    preferred_trigger: sc.preferred_trigger.clone(),
                    enabled,
                    conflict,
                }
            })
            .collect()
    }

    fn apply_decisions_to_descriptors(
        requested: &[ShortcutDescriptor],
        decisions: &[ShortcutApprovalDecision],
    ) -> Result<Vec<(ShortcutDescriptor, String, bool)>, GlobalShortcutsError> {
        let mut by_id: HashMap<&str, &ShortcutApprovalDecision> = HashMap::new();
        for dec in decisions {
            if !by_id.insert(dec.id.as_str(), dec).is_none() {
                return Err(GlobalShortcutsError::DuplicateId(dec.id.clone()));
            }
        }
        let mut out = Vec::with_capacity(requested.len());
        for sc in requested {
            let Some(dec) = by_id.get(sc.id.as_str()) else {
                out.push((
                    ShortcutDescriptor {
                        id: sc.id.clone(),
                        description: sc.description.clone(),
                        preferred_trigger: sc.preferred_trigger.clone(),
                        trigger_description: String::new(),
                    },
                    String::new(),
                    false,
                ));
                continue;
            };
            let validated_trigger = validate_preferred_trigger(&sc.id, &dec.trigger)?;
            let effective = if dec.enabled {
                validated_trigger.clone()
            } else {
                String::new()
            };
            out.push((
                ShortcutDescriptor {
                    id: sc.id.clone(),
                    description: sc.description.clone(),
                    preferred_trigger: sc.preferred_trigger.clone(),
                    trigger_description: effective,
                },
                validated_trigger,
                dec.enabled,
            ));
        }
        Ok(out)
    }

    fn resolve_saved_descriptors(
        cfg: &AppShortcutsConfig,
        app_id: &str,
        parsed: &[ShortcutDescriptor],
    ) -> Vec<ShortcutDescriptor> {
        parsed
            .iter()
            .map(|sc| {
                let effective = cfg
                    .get(app_id, &sc.id)
                    .map_or("", |saved| saved.effective_trigger())
                    .to_owned();
                ShortcutDescriptor {
                    id: sc.id.clone(),
                    description: sc.description.clone(),
                    preferred_trigger: sc.preferred_trigger.clone(),
                    trigger_description: effective,
                }
            })
            .collect()
    }

    pub async fn bind_shortcuts(
        &self,
        ctx: PortalCallContext<'_>,
        handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        shortcuts: Vec<(String, HashMap<String, OwnedValue>)>,
        _parent_window: String,
        _options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        let Ok((req_guard, validated_session)) =
            self.begin_bind(&ctx, &handle, &session_handle).await
        else {
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        };

        if req_guard.is_cancelled() {
            req_guard.finish().await;
            return (PORTAL_RESPONSE_CANCELLED, HashMap::new());
        }

        let parsed = match parse_bind_shortcuts(&shortcuts) {
            Ok(list) => list,
            Err(err) => {
                debug!(session = %validated_session, error = %err, "rejected BindShortcuts payload");
                req_guard.finish().await;
                return (PORTAL_RESPONSE_OTHER, HashMap::new());
            }
        };

        let Some((app_id, _)) =
            self.owned_session_app_id(validated_session.as_str(), ctx.caller_bus_name)
        else {
            req_guard.finish().await;
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        };

        let cfg = self.store.load();
        let req_ids: Vec<&str> = parsed.iter().map(|sc| sc.id.as_str()).collect();
        let (final_descriptors, pending_persist) = if cfg.has_all_shortcut_ids(&app_id, &req_ids) {
            let resolved = Self::resolve_saved_descriptors(&cfg, &app_id, &parsed);
            let persist_desc = descriptions_differ(&cfg, &app_id, &resolved);
            (resolved, if persist_desc { Some(Vec::new()) } else { None })
        } else {
            let items = Self::build_approval_items(&cfg, &app_id, &parsed);
            let request_id = bound_picker_request_id(handle.as_str());
            let cancel_token = req_guard.cancel_token();
            let prompt_res = self
                .prompt
                .prompt_shortcuts(&request_id, &app_id, false, &items, &cancel_token)
                .await;
            let decisions = match prompt_res {
                Ok(Some(list)) => list,
                Ok(None) => {
                    req_guard.finish().await;
                    return (PORTAL_RESPONSE_CANCELLED, HashMap::new());
                }
                Err(err) => {
                    warn!(session = %validated_session, error = %err, "global shortcuts approval failed; failing closed");
                    req_guard.finish().await;
                    return (PORTAL_RESPONSE_CANCELLED, HashMap::new());
                }
            };
            let applied = match Self::apply_decisions_to_descriptors(&parsed, &decisions) {
                Ok(list) => list,
                Err(err) => {
                    debug!(session = %validated_session, error = %err, "invalid shortcuts decision payload");
                    req_guard.finish().await;
                    return (PORTAL_RESPONSE_OTHER, HashMap::new());
                }
            };
            let descs: Vec<ShortcutDescriptor> =
                applied.iter().map(|(sc, _, _)| sc.clone()).collect();
            (descs, Some(applied))
        };

        let Some(bound_app_id) = self.replace_owned_shortcuts(
            validated_session.as_str(),
            ctx.caller_bus_name,
            &final_descriptors,
        ) else {
            req_guard.finish().await;
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        };

        let updated_cfg = match pending_persist {
            Some(applied) if !applied.is_empty() => match self.store.update(|c| {
                for (sc, raw_trigger, enabled) in &applied {
                    c.upsert_shortcut(
                        &bound_app_id,
                        &sc.id,
                        sc.description.clone(),
                        raw_trigger.clone(),
                        *enabled,
                    );
                }
            }) {
                Ok(next) => Some(next),
                Err(err) => {
                    warn!(error = %err, "failed to persist app-shortcuts.toml");
                    None
                }
            },
            Some(_) => {
                let _ = self.store.update(|c| {
                    for sc in &final_descriptors {
                        if let Some(entry) = c
                            .apps
                            .get_mut(&bound_app_id)
                            .and_then(|a| a.shortcuts.get_mut(&sc.id))
                        {
                            entry.description.clone_from(&sc.description);
                        }
                    }
                });
                None
            }
            None => None,
        };

        self.bridge.on_shortcuts_bound(
            validated_session.as_str(),
            &bound_app_id,
            &final_descriptors,
        );

        if let Some(conn) = ctx.connection {
            let _ = self
                .emit_shortcuts_changed(conn, validated_session.clone(), &final_descriptors)
                .await;
        }
        if let Some(ref cfg) = updated_cfg {
            self.reconcile_sessions_inner(ctx.connection, cfg, Some(&bound_app_id))
                .await;
        }

        req_guard.finish().await;
        payload::shortcuts_response(&final_descriptors)
    }

    pub async fn configure_shortcuts_and_wait(
        &self,
        ctx: PortalCallContext<'_>,
        session_handle: OwnedObjectPath,
        _parent_window: String,
        _options: HashMap<String, OwnedValue>,
    ) -> bool {
        let Ok(validated_session) = validate_owned_object_path(&session_handle) else {
            return false;
        };
        let Some((app_id, session_shortcuts)) =
            self.owned_session_app_id(validated_session.as_str(), ctx.caller_bus_name)
        else {
            return false;
        };
        let cfg = self.store.load();
        let mut combined = session_shortcuts;
        let mut seen: HashSet<String> = combined.iter().map(|sc| sc.id.clone()).collect();
        if let Some(saved_map) = cfg.app_shortcuts(&app_id) {
            for (id, saved) in saved_map {
                if seen.insert(id.clone()) {
                    combined.push(ShortcutDescriptor {
                        id: id.clone(),
                        description: saved.description.clone(),
                        preferred_trigger: (!saved.trigger.trim().is_empty())
                            .then(|| saved.trigger.trim().to_owned()),
                        trigger_description: saved.effective_trigger().to_owned(),
                    });
                }
            }
        }
        let items = Self::build_approval_items(&cfg, &app_id, &combined);
        let request_id = bound_picker_request_id(&format!("cfg:{}", validated_session.as_str()));
        let cancel_token = {
            let guard = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(session) = guard.get(validated_session.as_str()) else {
                return false;
            };
            session.cancel_token.clone()
        };
        let Ok(Some(decisions)) = self
            .prompt
            .prompt_shortcuts(&request_id, &app_id, true, &items, &cancel_token)
            .await
        else {
            return false;
        };
        let Ok(applied) = Self::apply_decisions_to_descriptors(&combined, &decisions) else {
            return false;
        };
        let updated: Vec<ShortcutDescriptor> =
            applied.iter().map(|(sc, _, _)| sc.clone()).collect();
        let Some(bound_app_id) =
            self.replace_owned_shortcuts(validated_session.as_str(), ctx.caller_bus_name, &updated)
        else {
            return false;
        };
        let updated_cfg = match self.store.update(|c| {
            for (sc, raw_trigger, enabled) in &applied {
                c.upsert_shortcut(
                    &bound_app_id,
                    &sc.id,
                    sc.description.clone(),
                    raw_trigger.clone(),
                    *enabled,
                );
            }
        }) {
            Ok(next) => Some(next),
            Err(err) => {
                warn!(error = %err, "failed to persist configured app-shortcuts.toml");
                None
            }
        };
        self.bridge
            .on_shortcuts_bound(validated_session.as_str(), &bound_app_id, &updated);
        if let Some(conn) = ctx.connection {
            let _ = self
                .emit_shortcuts_changed(conn, validated_session, &updated)
                .await;
        }
        if let Some(ref cfg) = updated_cfg {
            self.reconcile_sessions_inner(ctx.connection, cfg, Some(&bound_app_id))
                .await;
        }
        true
    }

    pub async fn emit_activated(
        &self,
        connection: &Connection,
        session_handle: OwnedObjectPath,
        shortcut_id: &str,
        timestamp: u64,
        options: HashMap<String, OwnedValue>,
    ) -> zbus::Result<()> {
        let iface_ref = shortcuts_interface(connection).await?;
        GlobalShortcutsDbusInterface::activated(
            iface_ref.signal_emitter(),
            session_handle,
            shortcut_id,
            timestamp,
            options,
        )
        .await
    }

    pub async fn emit_deactivated(
        &self,
        connection: &Connection,
        session_handle: OwnedObjectPath,
        shortcut_id: &str,
        timestamp: u64,
        options: HashMap<String, OwnedValue>,
    ) -> zbus::Result<()> {
        let iface_ref = shortcuts_interface(connection).await?;
        GlobalShortcutsDbusInterface::deactivated(
            iface_ref.signal_emitter(),
            session_handle,
            shortcut_id,
            timestamp,
            options,
        )
        .await
    }

    pub async fn emit_shortcuts_changed(
        &self,
        connection: &Connection,
        session_handle: OwnedObjectPath,
        shortcuts: &[ShortcutDescriptor],
    ) -> zbus::Result<()> {
        let iface_ref = shortcuts_interface(connection).await?;
        let wire: Vec<(String, HashMap<String, OwnedValue>)> = shortcuts
            .iter()
            .map(ShortcutDescriptor::to_portal_entry)
            .collect();
        GlobalShortcutsDbusInterface::shortcuts_changed(
            iface_ref.signal_emitter(),
            session_handle,
            wire,
        )
        .await
    }
}

fn descriptions_differ(
    cfg: &AppShortcutsConfig,
    app_id: &str,
    descriptors: &[ShortcutDescriptor],
) -> bool {
    descriptors.iter().any(|sc| {
        cfg.get(app_id, &sc.id)
            .is_some_and(|saved| saved.description != sc.description)
    })
}

async fn run_event_forwarder(
    backend: GlobalShortcutsBackend,
    connection: Option<Connection>,
    session_handle: OwnedObjectPath,
    app_id: String,
    mut rx: mpsc::UnboundedReceiver<PortalHotkeyEvent>,
) {
    while let Some(event) = rx.recv().await {
        match event {
            PortalHotkeyEvent::Activated {
                shortcut_id,
                timestamp_ms,
                activation_token,
            } => {
                if let Some(ref conn) = connection {
                    let mut opts = HashMap::new();
                    if !activation_token.is_empty() {
                        opts.insert(
                            "activation_token".to_owned(),
                            OwnedValue::from(Str::from(activation_token)),
                        );
                    }
                    let _ = backend
                        .emit_activated(
                            conn,
                            session_handle.clone(),
                            &shortcut_id,
                            timestamp_ms,
                            opts,
                        )
                        .await;
                }
            }
            PortalHotkeyEvent::Deactivated {
                shortcut_id,
                timestamp_ms,
            } => {
                if let Some(ref conn) = connection {
                    let _ = backend
                        .emit_deactivated(
                            conn,
                            session_handle.clone(),
                            &shortcut_id,
                            timestamp_ms,
                            HashMap::new(),
                        )
                        .await;
                }
            }
            PortalHotkeyEvent::Bound {
                shortcut_id,
                trigger,
            } => {
                if let Some((_, updated)) = backend.update_single_shortcut_trigger(
                    session_handle.as_str(),
                    &shortcut_id,
                    trigger,
                ) && let Some(ref conn) = connection
                {
                    let _ = backend
                        .emit_shortcuts_changed(conn, session_handle.clone(), &updated)
                        .await;
                }
            }
            PortalHotkeyEvent::BindFailed {
                shortcut_id,
                reason,
                message,
            } => {
                debug!(
                    session = %session_handle,
                    shortcut_id = %shortcut_id,
                    reason,
                    message = %message,
                    "compositor rejected portal shortcut binding"
                );
                backend
                    .bridge
                    .on_shortcut_unbound(session_handle.as_str(), &app_id, &shortcut_id);
                if let Some((_, updated)) = backend.update_single_shortcut_trigger(
                    session_handle.as_str(),
                    &shortcut_id,
                    String::new(),
                ) && let Some(ref conn) = connection
                {
                    let _ = backend
                        .emit_shortcuts_changed(conn, session_handle.clone(), &updated)
                        .await;
                }
            }
            PortalHotkeyEvent::Revoked {
                shortcut_id,
                reason,
                message,
            } => {
                debug!(
                    session = %session_handle,
                    shortcut_id = %shortcut_id,
                    reason,
                    message = %message,
                    "compositor revoked portal shortcut binding"
                );
                if reason == PORTAL_DENY_REASON_REVOKED {
                    let _ = backend.store.update(|cfg| {
                        let _ = cfg.set_enabled(&app_id, &shortcut_id, false);
                    });
                }
                backend
                    .bridge
                    .on_shortcut_unbound(session_handle.as_str(), &app_id, &shortcut_id);
                if let Some((_, updated)) = backend.update_single_shortcut_trigger(
                    session_handle.as_str(),
                    &shortcut_id,
                    String::new(),
                ) && let Some(ref conn) = connection
                {
                    let _ = backend
                        .emit_shortcuts_changed(conn, session_handle.clone(), &updated)
                        .await;
                }
            }
        }
    }
}

async fn shortcuts_interface(
    connection: &Connection,
) -> zbus::Result<zbus::object_server::InterfaceRef<GlobalShortcutsDbusInterface>> {
    connection
        .object_server()
        .interface(PORTAL_OBJECT_PATH)
        .await
}

mod dbus_interface {
    use std::collections::HashMap;

    use zbus::{
        Connection,
        message::Header,
        object_server::SignalEmitter,
        zvariant::{OwnedObjectPath, OwnedValue},
    };

    use super::{GLOBAL_SHORTCUTS_VERSION, GlobalShortcutsBackend, PortalCallContext};

    pub(super) struct GlobalShortcutsDbusInterface {
        pub(super) backend: GlobalShortcutsBackend,
    }

    #[zbus::interface(name = "org.freedesktop.impl.portal.GlobalShortcuts")]
    impl GlobalShortcutsDbusInterface {
        #[zbus(name = "CreateSession")]
        pub(super) async fn create_session(
            &self,
            #[zbus(connection)] connection: &Connection,
            #[zbus(header)] header: Header<'_>,
            handle: OwnedObjectPath,
            session_handle: OwnedObjectPath,
            app_id: String,
            options: HashMap<String, OwnedValue>,
        ) -> (u32, HashMap<String, OwnedValue>) {
            let sender = header.sender().map(|s| s.to_string());
            self.backend
                .create_session(
                    Some(connection),
                    sender,
                    handle,
                    session_handle,
                    app_id,
                    options,
                )
                .await
        }

        #[zbus(name = "ListShortcuts")]
        pub(super) fn list_shortcuts(
            &self,
            #[zbus(header)] header: Header<'_>,
            handle: OwnedObjectPath,
            session_handle: OwnedObjectPath,
        ) -> (u32, HashMap<String, OwnedValue>) {
            let sender = header.sender().map(|s| s.to_string());
            self.backend
                .list_shortcuts(sender.as_deref(), &handle, &session_handle)
        }

        #[zbus(name = "BindShortcuts")]
        #[expect(
            clippy::too_many_arguments,
            reason = "D-Bus BindShortcuts signature requires 5 args plus injected zbus connection and header"
        )]
        pub(super) async fn bind_shortcuts(
            &self,
            #[zbus(connection)] connection: &Connection,
            #[zbus(header)] header: Header<'_>,
            handle: OwnedObjectPath,
            session_handle: OwnedObjectPath,
            shortcuts: Vec<(String, HashMap<String, OwnedValue>)>,
            parent_window: String,
            options: HashMap<String, OwnedValue>,
        ) -> (u32, HashMap<String, OwnedValue>) {
            let sender = header.sender().map(|s| s.to_string());
            let ctx = PortalCallContext {
                connection: Some(connection),
                caller_bus_name: sender.as_deref(),
            };
            self.backend
                .bind_shortcuts(
                    ctx,
                    handle,
                    session_handle,
                    shortcuts,
                    parent_window,
                    options,
                )
                .await
        }

        #[zbus(name = "ConfigureShortcuts")]
        pub(super) async fn configure_shortcuts(
            &self,
            #[zbus(connection)] connection: &Connection,
            #[zbus(header)] header: Header<'_>,
            session_handle: OwnedObjectPath,
            parent_window: String,
            options: HashMap<String, OwnedValue>,
        ) {
            let sender = header.sender().map(|s| s.to_string());
            let backend = self.backend.clone();
            let conn = connection.clone();
            tokio::spawn(async move {
                let ctx = PortalCallContext {
                    connection: Some(&conn),
                    caller_bus_name: sender.as_deref(),
                };
                let _ = backend
                    .configure_shortcuts_and_wait(ctx, session_handle, parent_window, options)
                    .await;
            });
        }

        #[zbus(signal, name = "Activated")]
        pub(super) async fn activated(
            emitter: &SignalEmitter<'_>,
            session_handle: OwnedObjectPath,
            shortcut_id: &str,
            timestamp: u64,
            options: HashMap<String, OwnedValue>,
        ) -> zbus::Result<()>;

        #[zbus(signal, name = "Deactivated")]
        pub(super) async fn deactivated(
            emitter: &SignalEmitter<'_>,
            session_handle: OwnedObjectPath,
            shortcut_id: &str,
            timestamp: u64,
            options: HashMap<String, OwnedValue>,
        ) -> zbus::Result<()>;

        #[zbus(signal, name = "ShortcutsChanged")]
        pub(super) async fn shortcuts_changed(
            emitter: &SignalEmitter<'_>,
            session_handle: OwnedObjectPath,
            shortcuts: Vec<(String, HashMap<String, OwnedValue>)>,
        ) -> zbus::Result<()>;

        #[zbus(property, name = "version")]
        pub(super) fn version(&self) -> u32 {
            GLOBAL_SHORTCUTS_VERSION
        }
    }
}

use dbus_interface::GlobalShortcutsDbusInterface;

#[cfg(test)]
mod tests;
