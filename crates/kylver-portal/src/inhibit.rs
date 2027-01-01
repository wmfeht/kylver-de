// SPDX-License-Identifier: MIT

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use tokio::{sync::mpsc, task::JoinHandle};
use tracing::debug;
use zbus::{
    Connection,
    zvariant::{OwnedObjectPath, OwnedValue},
};

use crate::{
    PORTAL_OBJECT_PATH,
    portal_wayland::{PortalSessionMonitorEvent, PortalWaylandClient},
    request::{
        PORTAL_RESPONSE_OTHER, PORTAL_RESPONSE_SUCCESS, PortalCallContext, SessionCloseCallback,
        SessionRegistry, SessionWatcherHandle, caller_matches_owner, spawn_disconnect_listener,
        validate_owned_object_path,
    },
};

mod bridge;
pub use bridge::{InhibitBridge, WaylandInhibitBridge};

pub const INHIBIT_VERSION: u32 = 3;

pub const INHIBIT_FLAG_LOGOUT: u32 = 1;

pub const INHIBIT_FLAG_USER_SWITCH: u32 = 2;

pub const INHIBIT_FLAG_SUSPEND: u32 = 4;

pub const INHIBIT_FLAG_IDLE: u32 = 8;

pub const INHIBIT_FLAGS_MASK: u32 =
    INHIBIT_FLAG_LOGOUT | INHIBIT_FLAG_USER_SWITCH | INHIBIT_FLAG_SUSPEND | INHIBIT_FLAG_IDLE;

pub const SESSION_STATE_RUNNING: u32 = 1;

pub const SESSION_STATE_QUERY_END: u32 = 2;

pub const SESSION_STATE_ENDING: u32 = 3;

pub const MAX_INHIBIT_HANDLES: usize = 64;

pub const MAX_INHIBIT_TEXT_BYTES: usize = 256;

#[must_use]
pub const fn validate_inhibit_flags(flags: u32) -> bool {
    flags != 0 && (flags & !INHIBIT_FLAGS_MASK) == 0
}

fn truncate_utf8(raw: &str, max_bytes: usize) -> String {
    if raw.len() <= max_bytes {
        return raw.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    raw[..end].to_owned()
}

fn extract_reason(options: &HashMap<String, OwnedValue>) -> String {
    options
        .get("reason")
        .and_then(|val| <&str>::try_from(val).ok())
        .map_or_else(String::new, |s| truncate_utf8(s, MAX_INHIBIT_TEXT_BYTES))
}

#[derive(Debug, Clone)]
struct ActiveInhibitEntry {
    id: u64,
    handle: OwnedObjectPath,
    owner_bus_name: Option<String>,
    connection: Option<Connection>,
}

struct MonitorEntry {
    id: u64,
    owner_bus_name: Option<String>,
    session_state: u32,
    screensaver_active: bool,
    forward_task: Option<JoinHandle<()>>,
}

#[derive(Clone)]
pub struct InhibitBackend {
    sessions_registry: SessionRegistry,
    bridge: Arc<dyn InhibitBridge>,
    next_id: Arc<AtomicU64>,
    inhibits: Arc<Mutex<HashMap<String, ActiveInhibitEntry>>>,
    monitors: Arc<Mutex<HashMap<String, MonitorEntry>>>,
}

impl std::fmt::Debug for InhibitBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InhibitBackend")
            .field("active_inhibits", &self.active_inhibit_count())
            .field("active_monitors", &self.active_monitor_count())
            .finish_non_exhaustive()
    }
}

impl InhibitBackend {
    #[must_use]
    pub fn live(wayland: Arc<PortalWaylandClient>, sessions_registry: SessionRegistry) -> Self {
        Self::with_bridge(
            sessions_registry,
            Arc::new(WaylandInhibitBridge::new(wayland)),
        )
    }

    #[must_use]
    pub fn with_bridge(sessions_registry: SessionRegistry, bridge: Arc<dyn InhibitBridge>) -> Self {
        Self {
            sessions_registry,
            bridge,
            next_id: Arc::new(AtomicU64::new(1)),
            inhibits: Arc::new(Mutex::new(HashMap::new())),
            monitors: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    #[must_use]
    pub fn active_inhibit_count(&self) -> usize {
        self.inhibits
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    #[must_use]
    pub fn active_monitor_count(&self) -> usize {
        self.monitors
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    #[must_use]
    pub fn spawn_owner_disconnect_watcher(&self, connection: Connection) -> SessionWatcherHandle {
        let backend = self.clone();
        spawn_disconnect_listener(connection, "inhibit", move |owner| {
            let backend = backend.clone();
            async move {
                let removed = backend.release_inhibits_for_owner(&owner).await;
                if removed > 0 {
                    debug!(
                        bus_owner = %owner,
                        removed_inhibits = removed,
                        "released portal inhibit handles after caller disconnected from D-Bus"
                    );
                }
            }
        })
    }

    pub async fn register(&self, connection: &Connection) -> zbus::Result<()> {
        let iface = InhibitDbusInterface {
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
            .remove::<InhibitDbusInterface, _>(PORTAL_OBJECT_PATH)
            .await;
    }

    pub async fn inhibit(
        &self,
        ctx: PortalCallContext<'_>,
        handle: OwnedObjectPath,
        app_id: String,
        _window: String,
        flags: u32,
        options: HashMap<String, OwnedValue>,
    ) -> zbus::fdo::Result<()> {
        if !validate_inhibit_flags(flags) {
            return Err(zbus::fdo::Error::InvalidArgs(format!(
                "invalid Inhibit flags bitmask: {flags:#x}"
            )));
        }
        let validated = validate_owned_object_path(&handle)
            .map_err(|err| zbus::fdo::Error::InvalidArgs(err.to_string()))?;
        let handle_key = validated.to_string();
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let app_id = truncate_utf8(&app_id, MAX_INHIBIT_TEXT_BYTES);
        let reason = extract_reason(&options);

        let entry = ActiveInhibitEntry {
            id,
            handle: validated.clone(),
            owner_bus_name: ctx.caller_bus_name.map(str::to_owned),
            connection: ctx.connection.cloned(),
        };
        self.insert_inhibit_entry(&handle_key, entry)?;

        if let Some(conn) = ctx.connection {
            let req_iface = InhibitRequestInterface {
                handle: handle_key.clone(),
                backend: self.clone(),
            };
            match conn.object_server().at(&validated, req_iface).await {
                Ok(true) => {}
                Ok(false) => {
                    let _ = self
                        .inhibits
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .remove(&handle_key);
                    return Err(zbus::fdo::Error::InvalidArgs(format!(
                        "request handle already registered: {handle_key}"
                    )));
                }
                Err(err) => {
                    let _ = self
                        .inhibits
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .remove(&handle_key);
                    return Err(zbus::fdo::Error::Failed(err.to_string()));
                }
            }
        }

        let guard = self
            .inhibits
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard
            .get(&handle_key)
            .is_some_and(|existing| existing.id == id)
        {
            self.bridge.add_inhibit(id, &app_id, &reason, flags);
        }
        Ok(())
    }

    fn insert_inhibit_entry(&self, key: &str, entry: ActiveInhibitEntry) -> zbus::fdo::Result<()> {
        let mut guard = self
            .inhibits
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.contains_key(key) {
            return Err(zbus::fdo::Error::InvalidArgs(format!(
                "inhibit handle already active: {key}"
            )));
        }
        if guard.len() >= MAX_INHIBIT_HANDLES {
            return Err(zbus::fdo::Error::LimitsExceeded(format!(
                "maximum concurrent inhibit handles ({MAX_INHIBIT_HANDLES}) exceeded"
            )));
        }
        guard.insert(key.to_owned(), entry);
        Ok(())
    }

    pub async fn close_inhibit_for_caller(
        &self,
        handle_key: &str,
        caller_bus_name: Option<&str>,
    ) -> zbus::fdo::Result<()> {
        let removed = {
            let mut guard = self
                .inhibits
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(existing) = guard.get(handle_key) else {
                return Ok(());
            };
            if !caller_matches_owner(existing.owner_bus_name.as_deref(), caller_bus_name) {
                return Err(zbus::fdo::Error::AccessDenied(
                    "caller does not own this portal Inhibit request".to_owned(),
                ));
            }
            guard.remove(handle_key)
        };
        if let Some(entry) = removed {
            self.teardown_inhibit_entry(entry).await;
        }
        Ok(())
    }

    pub async fn release_inhibits_for_owner(&self, owner_bus_name: &str) -> usize {
        if owner_bus_name.is_empty() {
            return 0;
        }
        let entries: Vec<ActiveInhibitEntry> = {
            let mut guard = self
                .inhibits
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let keys: Vec<String> = guard
                .iter()
                .filter(|(_, entry)| entry.owner_bus_name.as_deref() == Some(owner_bus_name))
                .map(|(k, _)| k.clone())
                .collect();
            keys.into_iter().filter_map(|k| guard.remove(&k)).collect()
        };
        let count = entries.len();
        for entry in entries {
            self.teardown_inhibit_entry(entry).await;
        }
        count
    }

    async fn teardown_inhibit_entry(&self, entry: ActiveInhibitEntry) {
        self.bridge.remove_inhibit(entry.id);
        if let Some(conn) = entry.connection {
            let _ = conn
                .object_server()
                .remove::<InhibitRequestInterface, _>(&entry.handle)
                .await;
        }
    }

    pub async fn create_monitor(
        &self,
        connection: Option<&Connection>,
        owner_bus_name: Option<String>,
        handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        _app_id: String,
        _window: String,
    ) -> u32 {
        if validate_owned_object_path(&handle).is_err() {
            return PORTAL_RESPONSE_OTHER;
        }
        let Ok(validated_session) = validate_owned_object_path(&session_handle) else {
            return PORTAL_RESPONSE_OTHER;
        };
        let session_key = validated_session.to_string();
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);

        {
            let mut guard = self
                .monitors
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.contains_key(&session_key) {
                return PORTAL_RESPONSE_OTHER;
            }
            guard.insert(
                session_key.clone(),
                MonitorEntry {
                    id,
                    owner_bus_name: owner_bus_name.clone(),
                    session_state: SESSION_STATE_RUNNING,
                    screensaver_active: false,
                    forward_task: None,
                },
            );
        }

        let monitors_for_close = Arc::clone(&self.monitors);
        let bridge_for_close = Arc::clone(&self.bridge);
        let key_for_close = session_key.clone();
        let on_close: SessionCloseCallback = Arc::new(move || {
            let removed = monitors_for_close
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&key_for_close);
            if let Some(mut entry) = removed {
                if let Some(task) = entry.forward_task.take() {
                    task.abort();
                }
                bridge_for_close.remove_monitor(entry.id);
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
                .monitors
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&session_key);
            return PORTAL_RESPONSE_OTHER;
        }

        let still_active = self
            .monitors
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&session_key)
            .is_some_and(|entry| entry.id == id);
        if !still_active {
            return PORTAL_RESPONSE_SUCCESS;
        }

        let maybe_rx = self.bridge.add_monitor(id);
        let mut maybe_task = if let (Some(rx), Some(conn)) = (maybe_rx, connection) {
            Some(self.spawn_monitor_forwarder(id, conn.clone(), validated_session, rx))
        } else {
            None
        };

        let attached = {
            let mut guard = self
                .monitors
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(entry) = guard.get_mut(&session_key)
                && entry.id == id
            {
                entry.forward_task = maybe_task.take();
                true
            } else {
                false
            }
        };
        if !attached {
            if let Some(task) = maybe_task {
                task.abort();
            }
            self.bridge.remove_monitor(id);
        }

        PORTAL_RESPONSE_SUCCESS
    }

    fn spawn_monitor_forwarder(
        &self,
        id: u64,
        connection: Connection,
        session_handle: OwnedObjectPath,
        mut rx: mpsc::UnboundedReceiver<PortalSessionMonitorEvent>,
    ) -> JoinHandle<()> {
        let backend = self.clone();
        let session_key = session_handle.to_string();
        tokio::spawn(async move {
            while let Some(event) = rx.recv().await {
                let state_pair = {
                    let mut guard = backend
                        .monitors
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let Some(entry) = guard.get_mut(&session_key) else {
                        break;
                    };
                    if entry.id != id {
                        break;
                    }
                    match event {
                        PortalSessionMonitorEvent::StateChanged { state } => {
                            entry.session_state = state;
                        }
                        PortalSessionMonitorEvent::ScreensaverActiveChanged { active } => {
                            entry.screensaver_active = active;
                        }
                    }
                    (entry.session_state, entry.screensaver_active)
                };
                if let Err(err) = backend
                    .emit_state_changed(&connection, &session_handle, state_pair.0, state_pair.1)
                    .await
                {
                    debug!(
                        session = %session_handle,
                        error = %err,
                        "failed to emit org.freedesktop.impl.portal.Inhibit.StateChanged"
                    );
                }
            }
        })
    }

    pub fn query_end_response(
        &self,
        session_handle: &OwnedObjectPath,
        caller_bus_name: Option<&str>,
    ) -> zbus::fdo::Result<()> {
        let monitor_id = {
            let guard = self
                .monitors
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(entry) = guard.get(session_handle.as_str()) else {
                return Ok(());
            };
            if !caller_matches_owner(entry.owner_bus_name.as_deref(), caller_bus_name) {
                return Err(zbus::fdo::Error::AccessDenied(
                    "caller does not own this portal Inhibit monitor session".to_owned(),
                ));
            }
            entry.id
        };
        self.bridge.query_end_response(monitor_id);
        Ok(())
    }

    pub async fn emit_state_changed(
        &self,
        connection: &Connection,
        session_handle: &OwnedObjectPath,
        session_state: u32,
        screensaver_active: bool,
    ) -> zbus::Result<()> {
        let iface_ref = connection
            .object_server()
            .interface::<_, InhibitDbusInterface>(PORTAL_OBJECT_PATH)
            .await?;
        let mut state: HashMap<String, OwnedValue> = HashMap::with_capacity(2);
        state.insert(
            "screensaver-active".to_owned(),
            OwnedValue::from(screensaver_active),
        );
        state.insert("session-state".to_owned(), OwnedValue::from(session_state));
        InhibitDbusInterface::state_changed(
            iface_ref.signal_emitter(),
            session_handle.clone(),
            state,
        )
        .await
    }

    pub async fn close_all(&self) {
        let entries: Vec<ActiveInhibitEntry> = {
            let mut guard = self
                .inhibits
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.drain().map(|(_, entry)| entry).collect()
        };
        for entry in entries {
            self.teardown_inhibit_entry(entry).await;
        }
        let monitors: Vec<MonitorEntry> = {
            let mut guard = self
                .monitors
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.drain().map(|(_, entry)| entry).collect()
        };
        for mut entry in monitors {
            if let Some(task) = entry.forward_task.take() {
                task.abort();
            }
            self.bridge.remove_monitor(entry.id);
        }
    }
}

mod dbus_interface {
    use std::collections::HashMap;

    use zbus::{
        Connection, message::Header, object_server::SignalEmitter, zvariant::OwnedObjectPath,
        zvariant::OwnedValue,
    };

    use super::{INHIBIT_VERSION, InhibitBackend, PortalCallContext};

    pub(super) struct InhibitRequestInterface {
        pub(super) handle: String,
        pub(super) backend: InhibitBackend,
    }

    #[zbus::interface(name = "org.freedesktop.impl.portal.Request")]
    impl InhibitRequestInterface {
        #[zbus(name = "Close")]
        pub(super) async fn close(
            &self,
            #[zbus(header)] header: Header<'_>,
        ) -> zbus::fdo::Result<()> {
            let caller = header.sender().map(|s| s.as_str());
            self.backend
                .close_inhibit_for_caller(&self.handle, caller)
                .await
        }
    }

    pub(super) struct InhibitDbusInterface {
        pub(super) backend: InhibitBackend,
    }

    #[zbus::interface(name = "org.freedesktop.impl.portal.Inhibit")]
    impl InhibitDbusInterface {
        #[zbus(name = "Inhibit")]
        #[expect(
            clippy::too_many_arguments,
            reason = "D-Bus method signature mirrors XDG Inhibit.Inhibit plus zbus header/connection"
        )]
        pub(super) async fn inhibit(
            &self,
            #[zbus(connection)] conn: &Connection,
            #[zbus(header)] header: Header<'_>,
            handle: OwnedObjectPath,
            app_id: String,
            window: String,
            flags: u32,
            options: HashMap<String, OwnedValue>,
        ) -> zbus::fdo::Result<()> {
            let sender = header.sender().map(|s| s.to_string());
            let ctx = PortalCallContext {
                connection: Some(conn),
                caller_bus_name: sender.as_deref(),
            };
            self.backend
                .inhibit(ctx, handle, app_id, window, flags, options)
                .await
        }

        #[zbus(name = "CreateMonitor")]
        pub(super) async fn create_monitor(
            &self,
            #[zbus(connection)] conn: &Connection,
            #[zbus(header)] header: Header<'_>,
            handle: OwnedObjectPath,
            session_handle: OwnedObjectPath,
            app_id: String,
            window: String,
        ) -> u32 {
            let sender = header.sender().map(|s| s.to_string());
            self.backend
                .create_monitor(Some(conn), sender, handle, session_handle, app_id, window)
                .await
        }

        #[zbus(name = "QueryEndResponse")]
        pub(super) fn query_end_response(
            &self,
            #[zbus(header)] header: Header<'_>,
            session_handle: OwnedObjectPath,
        ) -> zbus::fdo::Result<()> {
            let caller = header.sender().map(|s| s.as_str());
            self.backend.query_end_response(&session_handle, caller)
        }

        #[zbus(signal, name = "StateChanged")]
        pub(super) async fn state_changed(
            emitter: &SignalEmitter<'_>,
            session_handle: OwnedObjectPath,
            state: HashMap<String, OwnedValue>,
        ) -> zbus::Result<()>;

        #[zbus(property, name = "version")]
        pub(super) fn version(&self) -> u32 {
            INHIBIT_VERSION
        }
    }
}

use dbus_interface::{InhibitDbusInterface, InhibitRequestInterface};

#[cfg(test)]
mod tests {
    use super::*;
    use zbus::zvariant::Str;

    struct RecordingBridge {
        events: Mutex<Vec<String>>,
    }

    impl RecordingBridge {
        fn new() -> Self {
            Self {
                events: Mutex::new(Vec::new()),
            }
        }

        fn take_events(&self) -> Vec<String> {
            std::mem::take(
                &mut *self
                    .events
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            )
        }
    }

    impl InhibitBridge for RecordingBridge {
        fn add_inhibit(&self, id: u64, app_id: &str, reason: &str, flags: u32) {
            self.events
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(format!("add:{id}:{app_id}:{reason}:{flags}"));
        }

        fn remove_inhibit(&self, id: u64) {
            self.events
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(format!("remove:{id}"));
        }

        fn add_monitor(
            &self,
            id: u64,
        ) -> Option<mpsc::UnboundedReceiver<PortalSessionMonitorEvent>> {
            self.events
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(format!("add_monitor:{id}"));
            None
        }

        fn query_end_response(&self, id: u64) {
            self.events
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(format!("query_end_response:{id}"));
        }

        fn remove_monitor(&self, id: u64) {
            self.events
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(format!("remove_monitor:{id}"));
        }
    }

    #[test]
    fn flag_validation_accepts_standard_bitmasks_and_rejects_empty_or_unknown() {
        assert!(!validate_inhibit_flags(0));
        assert!(validate_inhibit_flags(INHIBIT_FLAG_LOGOUT));
        assert!(validate_inhibit_flags(INHIBIT_FLAG_USER_SWITCH));
        assert!(validate_inhibit_flags(INHIBIT_FLAG_SUSPEND));
        assert!(validate_inhibit_flags(INHIBIT_FLAG_IDLE));
        assert!(validate_inhibit_flags(INHIBIT_FLAGS_MASK));
        assert!(!validate_inhibit_flags(16));
        assert!(!validate_inhibit_flags(INHIBIT_FLAG_IDLE | 32));
    }

    #[tokio::test]
    async fn local_inhibit_lifecycle_validates_owner_and_cleans_up_on_disconnect() {
        let bridge = Arc::new(RecordingBridge::new());
        let sessions = SessionRegistry::new();
        let backend = InhibitBackend::with_bridge(sessions.clone(), bridge.clone());
        let h1 =
            OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/i1").expect("h1");
        let h2 =
            OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/i2").expect("h2");
        let mut opts = HashMap::new();
        opts.insert("reason".to_owned(), OwnedValue::from(Str::from("movie")));

        assert!(
            backend
                .inhibit(
                    PortalCallContext::local_caller(":1.10"),
                    h1.clone(),
                    "mpv".to_owned(),
                    String::new(),
                    0,
                    opts.clone(),
                )
                .await
                .is_err()
        );
        backend
            .inhibit(
                PortalCallContext::local_caller(":1.10"),
                h1.clone(),
                "mpv".to_owned(),
                String::new(),
                INHIBIT_FLAG_IDLE | INHIBIT_FLAG_SUSPEND,
                opts,
            )
            .await
            .expect("inhibit h1");
        assert_eq!(backend.active_inhibit_count(), 1);
        assert!(
            backend
                .close_inhibit_for_caller(h1.as_str(), Some(":1.99"))
                .await
                .is_err()
        );
        assert_eq!(backend.active_inhibit_count(), 1);

        backend
            .inhibit(
                PortalCallContext::local_caller(":1.20"),
                h2.clone(),
                "steam".to_owned(),
                String::new(),
                INHIBIT_FLAG_LOGOUT,
                HashMap::new(),
            )
            .await
            .expect("inhibit h2");
        assert_eq!(backend.release_inhibits_for_owner(":1.20").await, 1);
        assert_eq!(backend.active_inhibit_count(), 1);

        backend
            .close_inhibit_for_caller(h1.as_str(), Some(":1.10"))
            .await
            .expect("close h1");
        assert_eq!(backend.active_inhibit_count(), 0);
        assert_eq!(
            bridge.take_events(),
            vec![
                "add:1:mpv:movie:12".to_owned(),
                "add:2:steam::1".to_owned(),
                "remove:2".to_owned(),
                "remove:1".to_owned(),
            ]
        );
    }

    #[tokio::test]
    async fn local_monitor_enforces_owner_and_cleans_up_on_session_close() {
        let bridge = Arc::new(RecordingBridge::new());
        let sessions = SessionRegistry::new();
        let backend = InhibitBackend::with_bridge(sessions.clone(), bridge.clone());
        let handle =
            OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/m1").expect("h");
        let sess =
            OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/session/m1").expect("s");

        let code = backend
            .create_monitor(
                None,
                Some(":1.42".to_owned()),
                handle,
                sess.clone(),
                "app".to_owned(),
                String::new(),
            )
            .await;
        assert_eq!(code, PORTAL_RESPONSE_SUCCESS);
        assert_eq!(backend.active_monitor_count(), 1);
        assert!(backend.query_end_response(&sess, Some(":1.99")).is_err());
        backend
            .query_end_response(&sess, Some(":1.42"))
            .expect("owner query_end_response");
        assert_eq!(sessions.close_sessions_for_owner(":1.42").await, 1);
        assert_eq!(backend.active_monitor_count(), 0);
        assert_eq!(
            bridge.take_events(),
            vec![
                "add_monitor:1".to_owned(),
                "query_end_response:1".to_owned(),
                "remove_monitor:1".to_owned(),
            ]
        );
    }

    #[test]
    fn dbus_interface_exposes_version_three() {
        let iface = InhibitDbusInterface {
            backend: InhibitBackend::with_bridge(
                SessionRegistry::new(),
                Arc::new(RecordingBridge::new()),
            ),
        };
        assert_eq!(iface.version(), 3);
    }

    struct ClosingBridge {
        sessions: SessionRegistry,
        owner: String,
        active: Mutex<std::collections::BTreeSet<u64>>,
    }

    impl InhibitBridge for ClosingBridge {
        fn add_inhibit(&self, _id: u64, _app_id: &str, _reason: &str, _flags: u32) {}

        fn remove_inhibit(&self, _id: u64) {}

        fn add_monitor(
            &self,
            id: u64,
        ) -> Option<mpsc::UnboundedReceiver<PortalSessionMonitorEvent>> {
            self.active
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(id);
            let sessions = self.sessions.clone();
            let owner = self.owner.clone();
            let rt = tokio::runtime::Handle::current();
            std::thread::spawn(move || {
                let _ = rt.block_on(sessions.close_sessions_for_owner(&owner));
            })
            .join()
            .expect("close_sessions_for_owner thread");
            None
        }

        fn query_end_response(&self, _id: u64) {}

        fn remove_monitor(&self, id: u64) {
            self.active
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&id);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn create_monitor_cleans_up_bridge_when_session_closes_concurrently() {
        for idx in 0..32_u32 {
            let sessions = SessionRegistry::new();
            let owner = format!(":1.{}", 900 + idx);
            let bridge = Arc::new(ClosingBridge {
                sessions: sessions.clone(),
                owner: owner.clone(),
                active: Mutex::new(std::collections::BTreeSet::new()),
            });
            let backend = InhibitBackend::with_bridge(sessions.clone(), bridge.clone());
            let handle = OwnedObjectPath::try_from(format!(
                "/org/freedesktop/portal/desktop/request/race_{idx}"
            ))
            .expect("handle");
            let sess = OwnedObjectPath::try_from(format!(
                "/org/freedesktop/portal/desktop/session/race_{idx}"
            ))
            .expect("sess");
            let code = backend
                .create_monitor(
                    None,
                    Some(owner.clone()),
                    handle,
                    sess,
                    "race".to_owned(),
                    String::new(),
                )
                .await;
            assert_eq!(code, PORTAL_RESPONSE_SUCCESS);
            let _ = sessions.close_sessions_for_owner(&owner).await;
            assert_eq!(backend.active_monitor_count(), 0);
            assert!(
                bridge
                    .active
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .is_empty(),
                "monitor leaked on concurrent close at iteration {idx}"
            );
        }
    }
}
