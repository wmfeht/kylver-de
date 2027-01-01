// SPDX-License-Identifier: MIT

use std::{
    collections::HashMap,
    os::{fd::OwnedFd, unix::net::UnixStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use tokio::{
    sync::{Notify, mpsc},
    task::JoinHandle,
    time::timeout,
};
use tracing::{debug, warn};
use zbus::{
    Connection,
    zvariant::{OwnedObjectPath, OwnedValue, Str, Value},
};

use crate::{
    PORTAL_OBJECT_PATH,
    picker_client::{
        DbusPickerClient, InputCapturePickerDecision, InputCapturePickerOptions,
        PortalPickerTransport, bound_picker_request_id, run_input_capture_picker_dialog,
    },
    portal_wayland::{
        PortalCaptureZone, PortalInputCaptureEvent, PortalPointerBarrier,
        PortalSessionMonitorEvent, PortalWaylandClient,
    },
    remote_desktop::{DEVICE_TYPE_KEYBOARD, DEVICE_TYPE_POINTER, KeysymMapper},
    request::{
        PORTAL_RESPONSE_CANCELLED, PORTAL_RESPONSE_OTHER, PORTAL_RESPONSE_SUCCESS,
        PortalCallContext, RequestCancelToken, RequestRegistry, SessionRegistry,
        caller_matches_owner, validate_owned_object_path,
    },
    restore_tokens::{PersistMode, RestoreTokenRecord, RestoreTokenStore, current_unix_ms},
};

mod dbus_interface;
mod eis_sender;

use dbus_interface::InputCaptureDbusInterface;
use eis_sender::{EisSenderConfig, EisSenderMessage, spawn_eis_sender};

pub const INPUT_CAPTURE_VERSION: u32 = 1;
pub const SUPPORTED_CAPABILITIES: u32 = DEVICE_TYPE_KEYBOARD | DEVICE_TYPE_POINTER;
pub const MAX_INPUT_CAPTURE_SESSIONS: usize = 16;
const MAX_RESTORE_TOKEN_LEN: usize = 256;
const INPUT_CAPTURE_MONITOR_ID_BASE: u64 = 2_000_000;
const INITIAL_ZONES_TIMEOUT: Duration = Duration::from_secs(2);
const BARRIER_COMMIT_TIMEOUT: Duration = Duration::from_secs(5);
const EIS_TEARDOWN_GRACE_TIMEOUT: Duration = Duration::from_millis(300);

struct ActiveInputCaptureSession {
    owner_app_id: String,
    owner_bus_name: Option<String>,
    granted_capabilities: u32,
    bridge_session_id: u64,
    zone_set: u32,
    zones: Vec<PortalCaptureZone>,
    zones_notify: Arc<Notify>,
    active_activation_id: Option<u32>,
    eis_tx: Option<mpsc::UnboundedSender<EisSenderMessage>>,
    eis_cancel: Option<RequestCancelToken>,
    eis_task: Option<JoinHandle<()>>,
    monitor_id: Option<u64>,
    monitor_task: Option<JoinHandle<()>>,
    events_task: Option<JoinHandle<()>>,
}

#[derive(Clone)]
pub struct InputCaptureBackend {
    requests: RequestRegistry,
    sessions_registry: SessionRegistry,
    sessions: Arc<Mutex<HashMap<String, ActiveInputCaptureSession>>>,
    restore_store: Arc<Mutex<RestoreTokenStore>>,
    picker: Arc<dyn PortalPickerTransport>,
    wayland: Arc<PortalWaylandClient>,
    keysym_mapper: KeysymMapper,
    next_monitor_id: Arc<AtomicU64>,
}

struct CreateSessionOptions {
    capabilities: u32,
    restore_token: Option<String>,
    persist_mode: PersistMode,
}

impl InputCaptureBackend {
    #[must_use]
    pub fn live(
        connection: Connection,
        requests: RequestRegistry,
        sessions_registry: SessionRegistry,
        restore_store: Arc<Mutex<RestoreTokenStore>>,
        wayland: Arc<PortalWaylandClient>,
    ) -> Self {
        Self::with_shared_store(
            requests,
            sessions_registry,
            restore_store,
            Arc::new(DbusPickerClient::new(connection)),
            wayland,
        )
    }

    #[must_use]
    pub fn with_components(
        requests: RequestRegistry,
        sessions_registry: SessionRegistry,
        restore_store: RestoreTokenStore,
        picker: Arc<dyn PortalPickerTransport>,
        wayland: Arc<PortalWaylandClient>,
    ) -> Self {
        Self::with_shared_store(
            requests,
            sessions_registry,
            Arc::new(Mutex::new(restore_store)),
            picker,
            wayland,
        )
    }

    #[must_use]
    pub fn with_shared_store(
        requests: RequestRegistry,
        sessions_registry: SessionRegistry,
        restore_store: Arc<Mutex<RestoreTokenStore>>,
        picker: Arc<dyn PortalPickerTransport>,
        wayland: Arc<PortalWaylandClient>,
    ) -> Self {
        Self {
            requests,
            sessions_registry,
            sessions: Arc::new(Mutex::new(HashMap::new())),
            restore_store,
            picker,
            wayland,
            keysym_mapper: KeysymMapper::default_us(),
            next_monitor_id: Arc::new(AtomicU64::new(INPUT_CAPTURE_MONITOR_ID_BASE)),
        }
    }

    pub async fn register(&self, connection: &Connection) -> zbus::Result<()> {
        let iface = InputCaptureDbusInterface {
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
            .remove::<InputCaptureDbusInterface, _>(PORTAL_OBJECT_PATH)
            .await;
    }

    pub fn clear_connection(&self) {
        self.picker.clear_connection();
    }

    fn next_monitor_id(&self) -> u64 {
        self.next_monitor_id.fetch_add(1, Ordering::Relaxed)
    }

    fn redeem_restore_token(
        &self,
        app_id: &str,
        opts: &CreateSessionOptions,
    ) -> Option<(u32, String)> {
        let token = opts.restore_token.as_deref()?;
        let now = current_unix_ms();
        let consume_on_match = opts.persist_mode == PersistMode::DoNotPersist;
        let granted = {
            let mut store = self
                .restore_store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let validate = |rec: &RestoreTokenRecord| {
                let saved_caps = rec.input_capture_capabilities?;
                if (opts.capabilities & !saved_caps) != 0 {
                    return None;
                }
                Some(saved_caps & opts.capabilities)
            };
            if consume_on_match {
                store.redeem_and_consume_if(app_id, token, now, validate)?
            } else {
                store.redeem_if(app_id, token, now, validate)?
            }
        };
        Some((granted, token.to_owned()))
    }

    fn issue_restore_token(
        &self,
        app_id: &str,
        granted_capabilities: u32,
        persist_mode: PersistMode,
        redeemed_token: Option<&str>,
    ) -> Option<String> {
        let now = current_unix_ms();
        let rec = RestoreTokenRecord::for_input_capture(granted_capabilities, persist_mode, now);
        match self
            .restore_store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .rotate(app_id, redeemed_token, rec, now)
        {
            Ok(token) => token,
            Err(err) => {
                warn!(app_id, error = %err, "failed to store InputCapture restore token");
                None
            }
        }
    }

    async fn resolve_consent(
        &self,
        request_handle: &OwnedObjectPath,
        app_id: &str,
        opts: &CreateSessionOptions,
        cancel_token: &RequestCancelToken,
    ) -> Result<(u32, bool, Option<String>), u32> {
        if let Some((granted, token)) = self.redeem_restore_token(app_id, opts) {
            return Ok((
                granted,
                opts.persist_mode != PersistMode::DoNotPersist,
                Some(token),
            ));
        }
        let picker_opts = InputCapturePickerOptions {
            capabilities: opts.capabilities,
            allow_persist: opts.persist_mode != PersistMode::DoNotPersist,
        };
        let req_id = bound_picker_request_id(request_handle.as_str());
        match run_input_capture_picker_dialog(
            self.picker.as_ref(),
            &req_id,
            app_id,
            &picker_opts,
            cancel_token,
        )
        .await
        {
            Ok(InputCapturePickerDecision::Cancelled) => Err(PORTAL_RESPONSE_CANCELLED),
            Ok(InputCapturePickerDecision::Accepted {
                granted_capabilities,
                persist,
            }) => Ok((
                granted_capabilities,
                persist && opts.persist_mode != PersistMode::DoNotPersist,
                None,
            )),
            Err(err) => {
                warn!(app_id, error = %err, "InputCapture consent picker failed");
                Err(PORTAL_RESPONSE_OTHER)
            }
        }
    }

    fn close_callback(&self, session_key: String) -> crate::request::SessionCloseCallback {
        let sessions = Arc::clone(&self.sessions);
        let wayland = Arc::clone(&self.wayland);
        Arc::new(move || {
            let removed = sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&session_key);
            if let Some(session) = removed {
                stop_session(session, &wayland);
            }
        })
    }

    pub async fn create_session(
        &self,
        ctx: PortalCallContext<'_>,
        handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        app_id: String,
        _parent_window: String,
        options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        let Ok(validated_handle) = validate_owned_object_path(&handle) else {
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        };
        let Ok(validated_session) = validate_owned_object_path(&session_handle) else {
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        };
        let opts = match parse_create_session_options(&options) {
            Ok(opts) => opts,
            Err(err) => {
                debug!(session = %validated_session, error = %err, "invalid InputCapture.CreateSession options");
                return (PORTAL_RESPONSE_OTHER, HashMap::new());
            }
        };
        let session_key = validated_session.to_string();
        {
            let guard = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.contains_key(&session_key) || guard.len() >= MAX_INPUT_CAPTURE_SESSIONS {
                return (PORTAL_RESPONSE_OTHER, HashMap::new());
            }
        }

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
        let consent = self
            .resolve_consent(&validated_handle, &app_id, &opts, &cancel_token)
            .await;
        req_guard.finish().await;
        let (granted_capabilities, should_issue_token, redeemed_token) = match consent {
            Ok(res) => res,
            Err(code) => return (code, HashMap::new()),
        };

        let Ok((bridge_session_id, event_rx)) = self
            .wayland
            .create_input_capture_session(app_id.clone(), granted_capabilities)
        else {
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        };

        let zones_notify = Arc::new(Notify::new());
        let monitor_id = self.next_monitor_id();
        let monitor_task =
            self.wayland.add_monitor(monitor_id).ok().map(|rx| {
                self.spawn_lock_abort_watcher(session_key.clone(), bridge_session_id, rx)
            });
        let events_task =
            self.spawn_event_pump(ctx.connection.cloned(), validated_session.clone(), event_rx);

        let owner_bus_name = ctx.caller_bus_name.map(str::to_owned);
        let session = ActiveInputCaptureSession {
            owner_app_id: app_id.clone(),
            owner_bus_name: owner_bus_name.clone(),
            granted_capabilities,
            bridge_session_id,
            zone_set: 0,
            zones: Vec::new(),
            zones_notify,
            active_activation_id: None,
            eis_tx: None,
            eis_cancel: None,
            eis_task: None,
            monitor_id: monitor_task.as_ref().map(|_| monitor_id),
            monitor_task,
            events_task: Some(events_task),
        };

        {
            let mut guard = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.contains_key(&session_key) || guard.len() >= MAX_INPUT_CAPTURE_SESSIONS {
                stop_session(session, &self.wayland);
                return (PORTAL_RESPONSE_OTHER, HashMap::new());
            }
            guard.insert(session_key.clone(), session);
        }

        let on_close = self.close_callback(session_key.clone());
        let reg_res = match ctx.connection {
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
            warn!(session = %session_key, error = %err, "failed to register InputCapture Session");
            if let Some(removed) = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&session_key)
            {
                stop_session(removed, &self.wayland);
            }
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        }

        let mut results = HashMap::with_capacity(2);
        results.insert(
            "capabilities".to_owned(),
            OwnedValue::from(granted_capabilities),
        );
        if should_issue_token
            && let Some(token) = self.issue_restore_token(
                &app_id,
                granted_capabilities,
                opts.persist_mode,
                redeemed_token.as_deref(),
            )
        {
            results.insert(
                "restore_token".to_owned(),
                OwnedValue::from(Str::from(token)),
            );
        }
        (PORTAL_RESPONSE_SUCCESS, results)
    }

    fn spawn_lock_abort_watcher(
        &self,
        session_key: String,
        bridge_session_id: u64,
        mut rx: mpsc::UnboundedReceiver<PortalSessionMonitorEvent>,
    ) -> JoinHandle<()> {
        let wayland = Arc::clone(&self.wayland);
        let sessions = Arc::clone(&self.sessions);
        tokio::spawn(async move {
            while let Some(ev) = rx.recv().await {
                if matches!(
                    ev,
                    PortalSessionMonitorEvent::ScreensaverActiveChanged { active: true }
                ) {
                    let should_disable = sessions
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .contains_key(&session_key);
                    if should_disable {
                        debug!(session = %session_key, "disabling InputCapture on ext-session-lock");
                        let _ = wayland.disable_input_capture(bridge_session_id);
                    } else {
                        break;
                    }
                }
            }
        })
    }

    fn spawn_event_pump(
        &self,
        conn: Option<Connection>,
        session_path: OwnedObjectPath,
        mut rx: mpsc::UnboundedReceiver<PortalInputCaptureEvent>,
    ) -> JoinHandle<()> {
        let sessions = Arc::clone(&self.sessions);
        let session_key = session_path.to_string();
        tokio::spawn(async move {
            while let Some(ev) = rx.recv().await {
                match ev {
                    PortalInputCaptureEvent::ZonesChanged { zone_set, zones } => {
                        let notify = {
                            let mut guard = sessions
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            let Some(sess) = guard.get_mut(&session_key) else {
                                break;
                            };
                            sess.zone_set = zone_set;
                            sess.zones = zones;
                            Arc::clone(&sess.zones_notify)
                        };
                        notify.notify_waiters();
                        let mut opts = HashMap::new();
                        opts.insert("zone_set".to_owned(), OwnedValue::from(zone_set));
                        emit_signal(&conn, &session_path, SignalKind::ZonesChanged, opts).await;
                    }
                    PortalInputCaptureEvent::Activated {
                        activation_id,
                        barrier_id,
                        x,
                        y,
                    } => {
                        let eis_tx = {
                            let mut guard = sessions
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            let Some(sess) = guard.get_mut(&session_key) else {
                                break;
                            };
                            sess.active_activation_id = Some(activation_id);
                            sess.eis_tx.clone()
                        };
                        if let Some(tx) = eis_tx {
                            let _ = tx.send(EisSenderMessage::StartEmulating);
                        }
                        let mut opts = HashMap::new();
                        opts.insert("activation_id".to_owned(), OwnedValue::from(activation_id));
                        if let Ok(pos) = OwnedValue::try_from(Value::from((x, y))) {
                            opts.insert("cursor_position".to_owned(), pos);
                        }
                        if barrier_id > 0 {
                            opts.insert("barrier_id".to_owned(), OwnedValue::from(barrier_id));
                        }
                        emit_signal(&conn, &session_path, SignalKind::Activated, opts).await;
                    }
                    PortalInputCaptureEvent::Deactivated { activation_id } => {
                        let eis_tx = {
                            let mut guard = sessions
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            let Some(sess) = guard.get_mut(&session_key) else {
                                break;
                            };
                            sess.active_activation_id = None;
                            sess.eis_tx.clone()
                        };
                        if let Some(tx) = eis_tx {
                            let _ = tx.send(EisSenderMessage::StopEmulating);
                        }
                        let mut opts = HashMap::new();
                        opts.insert("activation_id".to_owned(), OwnedValue::from(activation_id));
                        emit_signal(&conn, &session_path, SignalKind::Deactivated, opts).await;
                    }
                    PortalInputCaptureEvent::Disabled => {
                        let eis_tx = {
                            let mut guard = sessions
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            let Some(sess) = guard.get_mut(&session_key) else {
                                break;
                            };
                            sess.active_activation_id = None;
                            sess.eis_tx.clone()
                        };
                        if let Some(tx) = eis_tx {
                            let _ = tx.send(EisSenderMessage::StopEmulating);
                        }
                        emit_signal(&conn, &session_path, SignalKind::Disabled, HashMap::new())
                            .await;
                    }
                    input => {
                        let eis_tx = sessions
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .get(&session_key)
                            .and_then(|s| s.eis_tx.clone());
                        if let Some(tx) = eis_tx {
                            let _ = tx.send(EisSenderMessage::Input(input));
                        }
                    }
                }
            }
        })
    }

    pub async fn get_zones(
        &self,
        ctx: PortalCallContext<'_>,
        handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        _options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        if validate_owned_object_path(&handle).is_err()
            || validate_owned_object_path(&session_handle).is_err()
        {
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        }
        let session_key = session_handle.as_str();
        let (initial_zone_set, zones_notify) = {
            let guard = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(sess) = guard.get(session_key) else {
                return (PORTAL_RESPONSE_OTHER, HashMap::new());
            };
            if !caller_matches_owner(sess.owner_bus_name.as_deref(), ctx.caller_bus_name) {
                return (PORTAL_RESPONSE_OTHER, HashMap::new());
            }
            (sess.zone_set, Arc::clone(&sess.zones_notify))
        };
        if initial_zone_set == 0 {
            let notified = zones_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let still_zero = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(session_key)
                .is_some_and(|s| s.zone_set == 0);
            if still_zero {
                let _ = timeout(INITIAL_ZONES_TIMEOUT, notified).await;
            }
        }
        let (zone_set, zones) = {
            let guard = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(sess) = guard.get(session_key) else {
                return (PORTAL_RESPONSE_OTHER, HashMap::new());
            };
            if !caller_matches_owner(sess.owner_bus_name.as_deref(), ctx.caller_bus_name) {
                return (PORTAL_RESPONSE_OTHER, HashMap::new());
            }
            (sess.zone_set, sess.zones.clone())
        };
        if zone_set == 0 {
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        }
        let tuples: Vec<(u32, u32, i32, i32)> = zones
            .into_iter()
            .map(|z| (z.width, z.height, z.x, z.y))
            .collect();
        let Ok(zones_val) = OwnedValue::try_from(Value::from(tuples)) else {
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        };
        let mut results = HashMap::with_capacity(2);
        results.insert("zones".to_owned(), zones_val);
        results.insert("zone_set".to_owned(), OwnedValue::from(zone_set));
        (PORTAL_RESPONSE_SUCCESS, results)
    }

    pub async fn set_pointer_barriers(
        &self,
        ctx: PortalCallContext<'_>,
        handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        _options: HashMap<String, OwnedValue>,
        barriers: Vec<HashMap<String, OwnedValue>>,
        zone_set: u32,
    ) -> (u32, HashMap<String, OwnedValue>) {
        if validate_owned_object_path(&handle).is_err()
            || validate_owned_object_path(&session_handle).is_err()
        {
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        }
        let parsed = match parse_barriers(&barriers) {
            Ok(list) => list,
            Err(err) => {
                debug!(session = %session_handle, error = %err, "invalid barrier list");
                return (PORTAL_RESPONSE_OTHER, HashMap::new());
            }
        };
        let bridge_session_id = {
            let guard = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(sess) = guard.get(session_handle.as_str()) else {
                return (PORTAL_RESPONSE_OTHER, HashMap::new());
            };
            if !caller_matches_owner(sess.owner_bus_name.as_deref(), ctx.caller_bus_name) {
                return (PORTAL_RESPONSE_OTHER, HashMap::new());
            }
            sess.bridge_session_id
        };
        let Ok(reply_rx) =
            self.wayland
                .commit_input_capture_barriers(bridge_session_id, zone_set, parsed)
        else {
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        };
        let failed_barriers = match timeout(BARRIER_COMMIT_TIMEOUT, reply_rx).await {
            Ok(Ok(Ok(failed))) => failed,
            _ => return (PORTAL_RESPONSE_OTHER, HashMap::new()),
        };
        let Ok(failed_val) = OwnedValue::try_from(Value::from(failed_barriers)) else {
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        };
        let mut results = HashMap::with_capacity(1);
        results.insert("failed_barriers".to_owned(), failed_val);
        (PORTAL_RESPONSE_SUCCESS, results)
    }

    pub fn enable(
        &self,
        caller_bus_name: Option<&str>,
        session_handle: &str,
    ) -> zbus::fdo::Result<()> {
        let bridge_session_id = self.session_bridge_id(caller_bus_name, session_handle)?;
        self.wayland
            .enable_input_capture(bridge_session_id)
            .map_err(|err| zbus::fdo::Error::Failed(err.to_string()))
    }

    pub fn disable(
        &self,
        caller_bus_name: Option<&str>,
        session_handle: &str,
    ) -> zbus::fdo::Result<()> {
        let bridge_session_id = self.session_bridge_id(caller_bus_name, session_handle)?;
        self.wayland
            .disable_input_capture(bridge_session_id)
            .map_err(|err| zbus::fdo::Error::Failed(err.to_string()))
    }

    pub fn release(
        &self,
        caller_bus_name: Option<&str>,
        session_handle: &str,
        options: &HashMap<String, OwnedValue>,
    ) -> zbus::fdo::Result<()> {
        let bridge_session_id = self.session_bridge_id(caller_bus_name, session_handle)?;
        let activation_id = options
            .get("activation_id")
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0);
        let cursor_pos = options
            .get("cursor_position")
            .and_then(|v| <(f64, f64)>::try_from(v.clone()).ok())
            .filter(|(x, y)| x.is_finite() && y.is_finite());
        self.wayland
            .release_input_capture(bridge_session_id, activation_id, cursor_pos)
            .map_err(|err| zbus::fdo::Error::Failed(err.to_string()))
    }

    fn session_bridge_id(
        &self,
        caller_bus_name: Option<&str>,
        session_handle: &str,
    ) -> zbus::fdo::Result<u64> {
        let guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(sess) = guard.get(session_handle) else {
            return Err(zbus::fdo::Error::Failed(
                "unknown InputCapture session".to_owned(),
            ));
        };
        if !caller_matches_owner(sess.owner_bus_name.as_deref(), caller_bus_name) {
            return Err(zbus::fdo::Error::AccessDenied(
                "caller does not own this InputCapture session".to_owned(),
            ));
        }
        Ok(sess.bridge_session_id)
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
        let (prev_cancel, prev_task, eis_cfg) = {
            let mut guard = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(sess) = guard.get_mut(session_handle) else {
                return Err(zbus::fdo::Error::Failed(
                    "unknown InputCapture session".to_owned(),
                ));
            };
            if sess.owner_app_id != app_id
                || !caller_matches_owner(sess.owner_bus_name.as_deref(), caller_bus_name)
            {
                return Err(zbus::fdo::Error::AccessDenied(
                    "caller does not own this InputCapture session".to_owned(),
                ));
            }
            let cancel = RequestCancelToken::new();
            let (event_tx, event_rx) = mpsc::unbounded_channel();
            let prev_cancel = sess.eis_cancel.replace(cancel.clone());
            let prev_task = sess.eis_task.take();
            sess.eis_tx = Some(event_tx);
            let cfg = EisSenderConfig {
                stream: server_stream,
                granted_capabilities: sess.granted_capabilities,
                keymap_bytes: self.keysym_mapper.keymap_bytes(),
                initial_active: sess.active_activation_id.is_some(),
                event_rx,
                cancel,
            };
            (prev_cancel, prev_task, cfg)
        };
        if let Some(cancel) = prev_cancel {
            cancel.cancel();
        }
        if let Some(task) = prev_task {
            stop_eis_task_gracefully(task);
        }
        let task = spawn_eis_sender(eis_cfg);
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(sess) = guard.get_mut(session_handle) {
            sess.eis_task = Some(task);
        } else {
            task.abort();
        }
        Ok(OwnedFd::from(client_stream))
    }
}

enum SignalKind {
    Disabled,
    Activated,
    Deactivated,
    ZonesChanged,
}

async fn emit_signal(
    conn: &Option<Connection>,
    session_path: &OwnedObjectPath,
    kind: SignalKind,
    options: HashMap<String, OwnedValue>,
) {
    let Some(conn) = conn.as_ref() else {
        return;
    };
    let Ok(iface_ref) = conn
        .object_server()
        .interface::<_, InputCaptureDbusInterface>(PORTAL_OBJECT_PATH)
        .await
    else {
        return;
    };
    let emitter = iface_ref.signal_emitter();
    let path = session_path.clone();
    let res = match kind {
        SignalKind::Disabled => InputCaptureDbusInterface::disabled(emitter, path, options).await,
        SignalKind::Activated => InputCaptureDbusInterface::activated(emitter, path, options).await,
        SignalKind::Deactivated => {
            InputCaptureDbusInterface::deactivated(emitter, path, options).await
        }
        SignalKind::ZonesChanged => {
            InputCaptureDbusInterface::zones_changed(emitter, path, options).await
        }
    };
    if let Err(err) = res {
        debug!(error = %err, "failed to emit InputCapture D-Bus signal");
    }
}

fn parse_create_session_options(
    options: &HashMap<String, OwnedValue>,
) -> Result<CreateSessionOptions, String> {
    let capabilities = options
        .get("capabilities")
        .ok_or_else(|| "missing `capabilities` option".to_owned())
        .and_then(|v| u32::try_from(v).map_err(|_| "`capabilities` must be u32".to_owned()))?;
    if capabilities == 0 || (capabilities & !SUPPORTED_CAPABILITIES) != 0 {
        return Err(format!("invalid `capabilities` bitmask: {capabilities}"));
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
    Ok(CreateSessionOptions {
        capabilities,
        restore_token,
        persist_mode,
    })
}

const MAX_BARRIERS_PER_COMMIT: usize = 1024;

fn parse_barriers(
    raw: &[HashMap<String, OwnedValue>],
) -> Result<Vec<PortalPointerBarrier>, String> {
    if raw.len() > MAX_BARRIERS_PER_COMMIT {
        return Err(format!(
            "barrier count {} exceeds limit {MAX_BARRIERS_PER_COMMIT}",
            raw.len()
        ));
    }
    let mut out = Vec::with_capacity(raw.len());
    for entry in raw {
        let id = entry
            .get("barrier_id")
            .ok_or_else(|| "barrier missing `barrier_id`".to_owned())
            .and_then(|v| u32::try_from(v).map_err(|_| "`barrier_id` must be u32".to_owned()))?;
        let (x1, y1, x2, y2): (i32, i32, i32, i32) = entry
            .get("position")
            .ok_or_else(|| "barrier missing `position`".to_owned())
            .and_then(|v| {
                v.clone()
                    .try_into()
                    .map_err(|_| "`position` must be (iiii)".to_owned())
            })?;
        out.push(PortalPointerBarrier { id, x1, y1, x2, y2 });
    }
    Ok(out)
}

fn stop_eis_task_gracefully(mut task: JoinHandle<()>) {
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(async move {
            if timeout(EIS_TEARDOWN_GRACE_TIMEOUT, &mut task)
                .await
                .is_err()
            {
                task.abort();
            }
        });
    } else {
        task.abort();
    }
}

fn stop_session(mut session: ActiveInputCaptureSession, wayland: &PortalWaylandClient) {
    drop(session.eis_tx.take());
    if let Some(cancel) = session.eis_cancel.take() {
        cancel.cancel();
    }
    if let Some(task) = session.eis_task.take() {
        stop_eis_task_gracefully(task);
    }
    if let Some(task) = session.monitor_task.take() {
        task.abort();
    }
    if let Some(task) = session.events_task.take() {
        task.abort();
    }
    if let Some(mon_id) = session.monitor_id.take() {
        let _ = wayland.remove_monitor(mon_id);
    }
    let _ = wayland.remove_input_capture_session(session.bridge_session_id);
}
