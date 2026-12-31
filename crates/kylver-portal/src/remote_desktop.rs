// SPDX-License-Identifier: MIT

use std::{
    collections::HashMap,
    os::{fd::OwnedFd, unix::net::UnixStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use tokio::task::JoinHandle;
use tracing::{debug, warn};
use zbus::{
    Connection,
    zvariant::{OwnedObjectPath, OwnedValue},
};

use crate::{
    PORTAL_OBJECT_PATH,
    picker_client::PortalPickerTransport,
    portal_wayland::PortalWaylandClient,
    request::{
        PORTAL_RESPONSE_OTHER, PORTAL_RESPONSE_SUCCESS, PortalCallContext, RequestCancelToken,
        RequestRegistry, SessionRegistry, caller_matches_owner, validate_owned_object_path,
    },
    restore_tokens::{PersistMode, RestoreTokenStore},
    screencast::{
        RemoteDesktopSelectSourcesHook, ScreenCastBackend, ScreenCastMediaBackend,
        SelectSourcesParams, StartedMediaStream,
    },
};

mod dbus_interface;
pub(crate) mod eis_server;
mod start;
pub mod translate;

use dbus_interface::RemoteDesktopDbusInterface;
use eis_server::{EisSessionConfig, spawn_eis_session};
use start::StartRequest;
pub use translate::{
    AVAILABLE_DEVICE_TYPES, DEVICE_TYPE_KEYBOARD, DEVICE_TYPE_POINTER, DEVICE_TYPE_TOUCHSCREEN,
    KeysymMapper, NormalizedInputEvent, RemoteInputTranslator, StreamRegion,
};

pub const REMOTE_DESKTOP_VERSION: u32 = 2;

const MAX_RESTORE_TOKEN_LEN: usize = 256;
// Distinct ID range from InhibitBackend's session monitor IDs (starting at 1).
const REMOTE_DESKTOP_MONITOR_ID_BASE: u64 = 1_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteDesktopPhase {
    Created,
    Configuring,
    Starting,
    Started,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SelectDevicesParams {
    pub types: u32,
    pub restore_token: Option<String>,
    pub persist_mode: PersistMode,
}

pub(super) struct StartedRemoteDesktop {
    granted_devices: u32,
    streams: Vec<StartedMediaStream>,
    translator: Arc<Mutex<RemoteInputTranslator>>,
    virtual_input_id: Option<u64>,
    monitor_id: Option<u64>,
    monitor_task: Option<JoinHandle<()>>,
    eis_cancel: Option<RequestCancelToken>,
    eis_task: Option<JoinHandle<()>>,
}

enum SessionState {
    Configuring {
        devices: Option<SelectDevicesParams>,
        screencast: Option<SelectSourcesParams>,
    },
    Starting {
        cancel: RequestCancelToken,
    },
    Started(StartedRemoteDesktop),
}

impl SessionState {
    const fn phase(&self) -> RemoteDesktopPhase {
        match self {
            Self::Configuring {
                devices: None,
                screencast: None,
            } => RemoteDesktopPhase::Created,
            Self::Configuring { .. } => RemoteDesktopPhase::Configuring,
            Self::Starting { .. } => RemoteDesktopPhase::Starting,
            Self::Started(_) => RemoteDesktopPhase::Started,
        }
    }
}

struct RemoteDesktopSessionRecord {
    owner_app_id: String,
    owner_bus_name: Option<String>,
    state: SessionState,
}

#[derive(Clone)]
pub struct RemoteDesktopBackend {
    requests: RequestRegistry,
    sessions_registry: SessionRegistry,
    sessions: Arc<Mutex<HashMap<String, RemoteDesktopSessionRecord>>>,
    restore_store: Arc<Mutex<RestoreTokenStore>>,
    media: Arc<dyn ScreenCastMediaBackend>,
    picker: Arc<dyn PortalPickerTransport>,
    thumb_root_override: Option<std::path::PathBuf>,
    wayland: Arc<PortalWaylandClient>,
    keysym_mapper: KeysymMapper,
    next_monitor_id: Arc<AtomicU64>,
}

struct CombinedSelectSourcesAdapter {
    backend: RemoteDesktopBackend,
}

impl RemoteDesktopSelectSourcesHook for CombinedSelectSourcesAdapter {
    fn try_select_sources(
        &self,
        caller_bus_name: Option<&str>,
        session_handle: &str,
        app_id: &str,
        params: SelectSourcesParams,
    ) -> Option<u32> {
        let mut guard = self
            .backend
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let rec = guard.get_mut(session_handle)?;
        if !caller_matches_session(rec, app_id, caller_bus_name) {
            return Some(PORTAL_RESPONSE_OTHER);
        }
        let SessionState::Configuring { screencast, .. } = &mut rec.state else {
            return Some(PORTAL_RESPONSE_OTHER);
        };
        if screencast.is_some() {
            return Some(PORTAL_RESPONSE_OTHER);
        }
        *screencast = Some(params);
        Some(PORTAL_RESPONSE_SUCCESS)
    }
}

impl RemoteDesktopBackend {
    #[must_use]
    pub fn from_screencast(
        screencast: &ScreenCastBackend,
        requests: RequestRegistry,
        sessions_registry: SessionRegistry,
        wayland: Arc<PortalWaylandClient>,
    ) -> Self {
        let backend = Self {
            requests,
            sessions_registry,
            sessions: Arc::new(Mutex::new(HashMap::new())),
            restore_store: screencast.restore_store(),
            media: screencast.media(),
            picker: screencast.picker(),
            thumb_root_override: screencast.thumb_root_override(),
            wayland,
            keysym_mapper: KeysymMapper::default_us(),
            next_monitor_id: Arc::new(AtomicU64::new(REMOTE_DESKTOP_MONITOR_ID_BASE)),
        };
        screencast.set_remote_desktop_hook(Arc::new(CombinedSelectSourcesAdapter {
            backend: backend.clone(),
        }));
        backend
    }

    pub async fn register(&self, connection: &Connection) -> zbus::Result<()> {
        let iface = RemoteDesktopDbusInterface {
            backend: self.clone(),
        };
        let _ = connection
            .object_server()
            .at(PORTAL_OBJECT_PATH, iface)
            .await?;
        Ok(())
    }

    #[must_use]
    pub fn session_phase(&self, session_handle: &str) -> Option<RemoteDesktopPhase> {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(session_handle)
            .map(|r| r.state.phase())
    }

    fn next_monitor_id(&self) -> u64 {
        self.next_monitor_id.fetch_add(1, Ordering::Relaxed)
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
                RemoteDesktopSessionRecord {
                    owner_app_id: app_id,
                    owner_bus_name: owner_bus_name.clone(),
                    state: SessionState::Configuring {
                        devices: None,
                        screencast: None,
                    },
                },
            );
        }

        let on_close = self.close_callback(session_key.clone());
        let reg_res = match connection {
            Some(conn) => {
                self.sessions_registry
                    .register_dbus(conn.clone(), validated_session, owner_bus_name, on_close)
                    .await
            }
            None => {
                self.sessions_registry
                    .register_local(validated_session, owner_bus_name, on_close)
            }
        };
        if let Err(err) = reg_res {
            warn!(session = %session_key, error = %err, "failed to register RemoteDesktop Session");
            let _ = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&session_key);
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        }
        (PORTAL_RESPONSE_SUCCESS, HashMap::new())
    }

    fn close_callback(&self, session_key: String) -> crate::request::SessionCloseCallback {
        let sessions = Arc::clone(&self.sessions);
        let wayland = Arc::clone(&self.wayland);
        Arc::new(move || {
            let removed = {
                let mut guard = sessions
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.remove(&session_key).map(|rec| rec.state)
            };
            match removed {
                Some(SessionState::Starting { cancel }) => cancel.cancel(),
                Some(SessionState::Started(started)) => stop_started_remote(started, &wayland),
                Some(SessionState::Configuring { .. }) | None => {}
            }
        })
    }

    pub fn select_devices(
        &self,
        caller_bus_name: Option<&str>,
        handle: &OwnedObjectPath,
        session_handle: &OwnedObjectPath,
        app_id: &str,
        options: &HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        if validate_owned_object_path(handle).is_err()
            || validate_owned_object_path(session_handle).is_err()
        {
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        }
        let params = match parse_select_devices_options(options) {
            Ok(p) => p,
            Err(err) => {
                debug!(session = %session_handle, error = %err, "rejected RemoteDesktop.SelectDevices options");
                return (PORTAL_RESPONSE_OTHER, HashMap::new());
            }
        };

        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(rec) = guard.get_mut(session_handle.as_str()) else {
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        };
        if !caller_matches_session(rec, app_id, caller_bus_name) {
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        }
        let SessionState::Configuring { devices, .. } = &mut rec.state else {
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        };
        if devices.is_some() {
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        }
        *devices = Some(params);
        (PORTAL_RESPONSE_SUCCESS, HashMap::new())
    }

    pub async fn start(
        &self,
        ctx: PortalCallContext<'_>,
        handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        app_id: String,
        _parent_window: String,
        _options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        let Ok(validated_handle) = validate_owned_object_path(&handle) else {
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        };
        let Ok(validated_session) = validate_owned_object_path(&session_handle) else {
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        };
        let session_key = validated_session.to_string();

        let req_guard = match ctx.connection {
            Some(conn) => {
                self.requests
                    .begin_dbus(
                        conn.clone(),
                        validated_handle.clone(),
                        ctx.caller_bus_name.map(str::to_owned),
                    )
                    .await
            }
            None => self.requests.begin_local(&validated_handle),
        };
        let Ok(req_guard) = req_guard else {
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        };
        let cancel_token = req_guard.cancel_token();
        let request = StartRequest {
            backend: self,
            request_handle: &validated_handle,
            session_key: &session_key,
            app_id: &app_id,
            cancel_token: &cancel_token,
        };
        let Some(params) = request.begin(ctx.caller_bus_name) else {
            req_guard.finish().await;
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        };
        let outcome = request.execute(&params).await;
        req_guard.finish().await;
        request.finish(params, outcome)
    }

    fn dispatch_notify(
        &self,
        caller_bus_name: Option<&str>,
        session_handle: &str,
        event: NormalizedInputEvent,
        append_pointer_frame: bool,
    ) {
        let (translator, virtual_input_id) = {
            let guard = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(rec) = guard.get(session_handle) else {
                return;
            };
            if !caller_matches_owner(rec.owner_bus_name.as_deref(), caller_bus_name) {
                return;
            }
            let SessionState::Started(ref started) = rec.state else {
                return;
            };
            let Some(vi_id) = started.virtual_input_id else {
                return;
            };
            (Arc::clone(&started.translator), vi_id)
        };
        let mut cmds = {
            let mut tr = translator
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut out = tr.translate(event);
            if append_pointer_frame && !out.is_empty() {
                out.extend(tr.translate(NormalizedInputEvent::PointerFrame));
            }
            out
        };
        if !cmds.is_empty() {
            let _ = self
                .wayland
                .send_virtual_input(virtual_input_id, std::mem::take(&mut cmds));
        }
    }

    pub fn connect_to_eis(
        &self,
        caller_bus_name: Option<&str>,
        session_handle: &str,
        app_id: &str,
    ) -> zbus::fdo::Result<OwnedFd> {
        let (server_stream, client_stream) = UnixStream::pair().map_err(|err| {
            zbus::fdo::Error::Failed(format!("failed to create EIS socket pair: {err}"))
        })?;
        let (prev_cancel, prev_task, had_prev, eis_cfg) = {
            let mut guard = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(rec) = guard.get_mut(session_handle) else {
                return Err(zbus::fdo::Error::Failed(
                    "unknown RemoteDesktop session".to_owned(),
                ));
            };
            if !caller_matches_session(rec, app_id, caller_bus_name) {
                return Err(zbus::fdo::Error::AccessDenied(
                    "caller does not own this RemoteDesktop session".to_owned(),
                ));
            }
            let SessionState::Started(ref mut started) = rec.state else {
                return Err(zbus::fdo::Error::Failed(
                    "RemoteDesktop session is not started".to_owned(),
                ));
            };
            let Some(virtual_input_id) = started.virtual_input_id else {
                return Err(zbus::fdo::Error::Failed(
                    "RemoteDesktop session has no granted input devices".to_owned(),
                ));
            };
            let cancel = RequestCancelToken::new();
            let prev_cancel = started.eis_cancel.replace(cancel.clone());
            let prev_task = started.eis_task.take();
            let cfg = EisSessionConfig {
                stream: server_stream,
                granted_devices: started.granted_devices,
                translator: Arc::clone(&started.translator),
                wayland: Arc::clone(&self.wayland),
                virtual_input_id,
                cancel,
            };
            let had_prev = prev_cancel.is_some() || prev_task.is_some();
            (prev_cancel, prev_task, had_prev, cfg)
        };
        if let Some(cancel) = prev_cancel {
            cancel.cancel();
        }
        if let Some(task) = prev_task {
            task.abort();
        }
        if had_prev {
            // prev_task.abort() stops run_eis_loop before its trailing release_all_inputs().
            let cmds = eis_cfg
                .translator
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .release_all(now_ms());
            if !cmds.is_empty() {
                let _ = self
                    .wayland
                    .send_virtual_input(eis_cfg.virtual_input_id, cmds);
            }
        }
        let task = spawn_eis_session(eis_cfg);
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(rec) = guard.get_mut(session_handle)
            && let SessionState::Started(ref mut started) = rec.state
        {
            started.eis_task = Some(task);
        } else {
            task.abort();
        }
        Ok(OwnedFd::from(client_stream))
    }
}

fn caller_matches_session(
    record: &RemoteDesktopSessionRecord,
    app_id: &str,
    caller_bus_name: Option<&str>,
) -> bool {
    if record.owner_app_id != app_id {
        return false;
    }
    caller_matches_owner(record.owner_bus_name.as_deref(), caller_bus_name)
}

fn parse_select_devices_options(
    options: &HashMap<String, OwnedValue>,
) -> Result<SelectDevicesParams, String> {
    let types = match options.get("types") {
        Some(v) => u32::try_from(v).map_err(|_| "`types` must be u32".to_owned())?,
        None => AVAILABLE_DEVICE_TYPES,
    };
    if types == 0 || (types & !AVAILABLE_DEVICE_TYPES) != 0 {
        return Err(format!("invalid `types` bitmask: {types}"));
    }
    let restore_token = match options.get("restore_token") {
        Some(v) => {
            let s: &str = v
                .try_into()
                .map_err(|_| "`restore_token` must be string".to_owned())?;
            if s.is_empty() || s.len() > MAX_RESTORE_TOKEN_LEN || s.chars().any(char::is_control) {
                return Err("invalid `restore_token`".to_owned());
            }
            Some(s.to_owned())
        }
        None => None,
    };
    let persist_raw = match options.get("persist_mode") {
        Some(v) => u32::try_from(v).map_err(|_| "`persist_mode` must be u32".to_owned())?,
        None => 0,
    };
    let persist_mode = PersistMode::from_portal_u32(persist_raw)
        .ok_or_else(|| format!("invalid `persist_mode`: {persist_raw}"))?;
    Ok(SelectDevicesParams {
        types,
        restore_token,
        persist_mode,
    })
}

fn stop_started_remote(mut started: StartedRemoteDesktop, wayland: &PortalWaylandClient) {
    if let Some(cancel) = started.eis_cancel.take() {
        cancel.cancel();
    }
    if let Some(task) = started.eis_task.take() {
        task.abort();
    }
    if let Some(task) = started.monitor_task.take() {
        task.abort();
    }
    if let Some(mon_id) = started.monitor_id.take() {
        let _ = wayland.remove_monitor(mon_id);
    }
    if let Some(vi_id) = started.virtual_input_id.take() {
        let cmds = started
            .translator
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .release_all(now_ms());
        if !cmds.is_empty() {
            let _ = wayland.send_virtual_input(vi_id, cmds);
        }
        let _ = wayland.remove_virtual_input_session(vi_id);
    }
    for mut stream in started.streams {
        stream.stop();
    }
}

fn now_ms() -> u32 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map_or(0, |d| {
            u32::try_from(d.as_millis() & u128::from(u32::MAX)).unwrap_or(0)
        })
}

#[cfg(test)]
mod tests;
