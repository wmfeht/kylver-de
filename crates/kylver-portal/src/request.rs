// SPDX-License-Identifier: MIT

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use thiserror::Error;
use tokio::sync::watch;
use tracing::debug;
use zbus::{
    Connection,
    zvariant::{OwnedObjectPath, OwnedValue},
};

mod watcher;
pub use watcher::SessionWatcherHandle;

pub const PORTAL_RESPONSE_SUCCESS: u32 = 0;

pub const PORTAL_RESPONSE_CANCELLED: u32 = 1;

pub const PORTAL_RESPONSE_OTHER: u32 = 2;

pub const PORTAL_REQUEST_INTERFACE: &str = "org.freedesktop.impl.portal.Request";

pub const PORTAL_SESSION_INTERFACE: &str = "org.freedesktop.impl.portal.Session";

pub const PORTAL_SESSION_VERSION: u32 = 1;

pub const MAX_PORTAL_SESSIONS: usize = 64;

pub const MAX_PORTAL_REQUESTS: usize = 64;

pub const MAX_OBJECT_PATH_LEN: usize = 512;

#[derive(Debug, Error)]
pub enum PortalLifecycleError {
    #[error("invalid portal D-Bus object path: {0}")]
    InvalidObjectPath(String),
    #[error("maximum concurrent portal {kind} limit ({limit}) exceeded")]
    LimitExceeded { kind: &'static str, limit: usize },
    #[error("portal handle already active: {0}")]
    DuplicateHandle(String),
    #[error("D-Bus lifecycle error: {0}")]
    Dbus(#[from] zbus::Error),
}

fn has_valid_path_prefix_and_length(raw: &str) -> bool {
    (1..=MAX_OBJECT_PATH_LEN).contains(&raw.len()) && raw.starts_with('/')
}

pub fn validate_object_path(raw: &str) -> Result<OwnedObjectPath, PortalLifecycleError> {
    if !has_valid_path_prefix_and_length(raw) || raw.chars().any(char::is_control) {
        return Err(PortalLifecycleError::InvalidObjectPath(
            "path is empty, oversized, or contains invalid control characters".to_owned(),
        ));
    }
    OwnedObjectPath::try_from(raw.to_owned())
        .map_err(|err| PortalLifecycleError::InvalidObjectPath(err.to_string()))
}

pub fn validate_owned_object_path(
    path: &OwnedObjectPath,
) -> Result<OwnedObjectPath, PortalLifecycleError> {
    validate_object_path(path.as_str())
}

#[derive(Debug, Clone)]
pub struct RequestCancelToken {
    tx: Arc<watch::Sender<bool>>,
}

impl Default for RequestCancelToken {
    fn default() -> Self {
        Self::new()
    }
}

impl RequestCancelToken {
    #[must_use]
    pub fn new() -> Self {
        let (tx, _rx) = watch::channel(false);
        Self { tx: Arc::new(tx) }
    }

    pub fn cancel(&self) {
        let _ = self.tx.send_replace(true);
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        *self.tx.borrow()
    }

    #[must_use]
    pub fn subscribe(&self) -> watch::Receiver<bool> {
        self.tx.subscribe()
    }

    pub async fn cancelled(&self) {
        let mut rx = self.tx.subscribe();
        if *rx.borrow_and_update() {
            return;
        }
        let _ = rx.wait_for(|cancelled| *cancelled).await;
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct PortalCallContext<'a> {
    pub connection: Option<&'a Connection>,
    pub caller_bus_name: Option<&'a str>,
}

impl<'a> PortalCallContext<'a> {
    #[must_use]
    pub const fn local() -> Self {
        Self {
            connection: None,
            caller_bus_name: None,
        }
    }

    #[must_use]
    pub const fn local_caller(caller_bus_name: &'a str) -> Self {
        Self {
            connection: None,
            caller_bus_name: Some(caller_bus_name),
        }
    }

    #[must_use]
    pub const fn dbus(connection: &'a Connection, caller_bus_name: Option<&'a str>) -> Self {
        Self {
            connection: Some(connection),
            caller_bus_name,
        }
    }
}

#[must_use]
pub fn caller_matches_owner(owner_bus_name: Option<&str>, caller_bus_name: Option<&str>) -> bool {
    match (owner_bus_name, caller_bus_name) {
        (Some(expected), Some(actual)) => expected == actual,
        (Some(_), None) => false,
        (None, _) => true,
    }
}

#[must_use]
pub fn is_unique_name_disconnect<'a>(
    name: &str,
    old_owner: Option<&'a str>,
    new_owner: Option<&str>,
) -> Option<&'a str> {
    let old = old_owner?;
    if new_owner.is_some_and(|owner| !owner.is_empty()) {
        return None;
    }
    (old.starts_with(':') && name == old).then_some(old)
}

mod request_dbus {
    use zbus::message::Header;

    use super::{RequestCancelToken, caller_matches_owner};

    pub(super) struct PortalRequestInterface {
        pub(super) cancel_token: RequestCancelToken,
        pub(super) owner_bus_name: Option<String>,
    }

    #[zbus::interface(name = "org.freedesktop.impl.portal.Request")]
    impl PortalRequestInterface {
        #[zbus(name = "Close")]
        pub(super) fn close(&self, #[zbus(header)] header: Header<'_>) -> zbus::fdo::Result<()> {
            let caller = header.sender().map(|s| s.as_str());
            if !caller_matches_owner(self.owner_bus_name.as_deref(), caller) {
                return Err(zbus::fdo::Error::AccessDenied(
                    "caller does not own this portal Request".to_owned(),
                ));
            }
            self.cancel_token.cancel();
            Ok(())
        }
    }
}

use request_dbus::PortalRequestInterface;

#[derive(Debug, Clone, Default)]
pub struct RequestRegistry {
    active: Arc<Mutex<HashMap<String, RequestCancelToken>>>,
}

impl RequestRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn active_count(&self) -> usize {
        self.active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    pub fn begin_local(
        &self,
        handle: &OwnedObjectPath,
    ) -> Result<ActiveRequestGuard, PortalLifecycleError> {
        let validated = validate_owned_object_path(handle)?;
        let token = self.insert_entry(validated.as_str())?;
        Ok(ActiveRequestGuard {
            handle: validated,
            cancel_token: token,
            registry: self.clone(),
            connection: None,
            finished: false,
        })
    }

    pub async fn begin_dbus(
        &self,
        connection: Connection,
        handle: OwnedObjectPath,
        owner_bus_name: Option<String>,
    ) -> Result<ActiveRequestGuard, PortalLifecycleError> {
        let validated = validate_owned_object_path(&handle)?;
        let token = self.insert_entry(validated.as_str())?;
        let iface = PortalRequestInterface {
            cancel_token: token.clone(),
            owner_bus_name,
        };
        if let Err(err) = connection.object_server().at(&validated, iface).await {
            self.remove_entry(validated.as_str());
            return Err(PortalLifecycleError::Dbus(err));
        }
        Ok(ActiveRequestGuard {
            handle: validated,
            cancel_token: token,
            registry: self.clone(),
            connection: Some(connection),
            finished: false,
        })
    }

    pub fn cancel_by_path(&self, handle_path: &str) -> bool {
        let token = self
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(handle_path)
            .cloned();
        if let Some(tok) = token {
            tok.cancel();
            true
        } else {
            false
        }
    }

    pub fn cancel_all(&self) {
        let tokens: Vec<RequestCancelToken> = self
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .cloned()
            .collect();
        for tok in tokens {
            tok.cancel();
        }
    }

    fn insert_entry(&self, key: &str) -> Result<RequestCancelToken, PortalLifecycleError> {
        let mut guard = self
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.contains_key(key) {
            return Err(PortalLifecycleError::DuplicateHandle(key.to_owned()));
        }
        if guard.len() >= MAX_PORTAL_REQUESTS {
            return Err(PortalLifecycleError::LimitExceeded {
                kind: "requests",
                limit: MAX_PORTAL_REQUESTS,
            });
        }
        let token = RequestCancelToken::new();
        guard.insert(key.to_owned(), token.clone());
        Ok(token)
    }

    fn remove_entry(&self, key: &str) {
        let _ = self
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(key);
    }
}

#[derive(Debug)]
pub struct ActiveRequestGuard {
    handle: OwnedObjectPath,
    cancel_token: RequestCancelToken,
    registry: RequestRegistry,
    connection: Option<Connection>,
    finished: bool,
}

impl ActiveRequestGuard {
    #[must_use]
    pub const fn handle(&self) -> &OwnedObjectPath {
        &self.handle
    }

    #[must_use]
    pub fn cancel_token(&self) -> RequestCancelToken {
        self.cancel_token.clone()
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancel_token.is_cancelled()
    }

    pub async fn cancelled(&self) {
        self.cancel_token.cancelled().await;
    }

    pub async fn finish(mut self) {
        self.finished = true;
        if let Some(conn) = self.connection.take() {
            let _ = conn
                .object_server()
                .remove::<PortalRequestInterface, _>(&self.handle)
                .await;
        }
        self.registry.remove_entry(self.handle.as_str());
    }
}

impl Drop for ActiveRequestGuard {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;
        if let Some(conn) = self.connection.take()
            && let Ok(rt) = tokio::runtime::Handle::try_current()
        {
            let handle = self.handle.clone();
            let registry = self.registry.clone();
            rt.spawn(async move {
                let _ = conn
                    .object_server()
                    .remove::<PortalRequestInterface, _>(&handle)
                    .await;
                registry.remove_entry(handle.as_str());
            });
            return;
        }
        self.registry.remove_entry(self.handle.as_str());
    }
}

mod session_dbus {
    use std::collections::HashMap;

    use zbus::{
        message::Header,
        object_server::SignalEmitter,
        zvariant::{OwnedObjectPath, OwnedValue},
    };

    use super::{PORTAL_SESSION_VERSION, SessionRegistry};

    pub(super) struct PortalSessionInterface {
        pub(super) handle: OwnedObjectPath,
        pub(super) registry: SessionRegistry,
    }

    #[zbus::interface(name = "org.freedesktop.impl.portal.Session")]
    impl PortalSessionInterface {
        #[zbus(name = "Close")]
        pub(super) async fn close(
            &self,
            #[zbus(header)] header: Header<'_>,
        ) -> zbus::fdo::Result<()> {
            let caller = header.sender().map(|s| s.as_str());
            self.registry
                .close_session_for_caller(self.handle.as_str(), caller)
                .await
        }

        #[zbus(signal, name = "Closed")]
        pub(super) async fn closed(
            emitter: &SignalEmitter<'_>,
            details: HashMap<String, OwnedValue>,
        ) -> zbus::Result<()>;

        #[zbus(property, name = "version")]
        pub(super) fn version(&self) -> u32 {
            PORTAL_SESSION_VERSION
        }
    }
}

use session_dbus::PortalSessionInterface;

pub type SessionCloseCallback = Arc<dyn Fn() + Send + Sync>;

struct SessionEntry {
    handle: OwnedObjectPath,
    owner_bus_name: Option<String>,
    connection: Option<Connection>,
    closed: Arc<AtomicBool>,
    on_close: SessionCloseCallback,
}

impl SessionEntry {
    fn new(
        handle: OwnedObjectPath,
        owner_bus_name: Option<String>,
        connection: Option<Connection>,
        on_close: SessionCloseCallback,
    ) -> Self {
        Self {
            handle,
            owner_bus_name,
            connection,
            closed: Arc::new(AtomicBool::new(false)),
            on_close,
        }
    }
}

#[derive(Clone, Default)]
pub struct SessionRegistry {
    sessions: Arc<Mutex<HashMap<String, SessionEntry>>>,
}

impl std::fmt::Debug for SessionRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionRegistry")
            .field("active_count", &self.active_count())
            .finish()
    }
}

impl SessionRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn active_count(&self) -> usize {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    #[must_use]
    pub fn contains(&self, session_handle: &str) -> bool {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(session_handle)
    }

    pub fn register_local(
        &self,
        session_handle: OwnedObjectPath,
        owner_bus_name: Option<String>,
        on_close: SessionCloseCallback,
    ) -> Result<(), PortalLifecycleError> {
        let validated = validate_owned_object_path(&session_handle)?;
        self.insert_entry(SessionEntry::new(validated, owner_bus_name, None, on_close))
    }

    pub async fn register_dbus(
        &self,
        connection: Connection,
        session_handle: OwnedObjectPath,
        owner_bus_name: Option<String>,
        on_close: SessionCloseCallback,
    ) -> Result<(), PortalLifecycleError> {
        let validated = validate_owned_object_path(&session_handle)?;
        self.insert_entry(SessionEntry::new(
            validated.clone(),
            owner_bus_name,
            Some(connection.clone()),
            on_close,
        ))?;
        let iface = PortalSessionInterface {
            handle: validated.clone(),
            registry: self.clone(),
        };
        if let Err(err) = connection.object_server().at(&validated, iface).await {
            let _ = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(validated.as_str());
            return Err(PortalLifecycleError::Dbus(err));
        }
        Ok(())
    }

    pub async fn close_session(
        &self,
        session_handle: &str,
        emit_closed_signal: bool,
        details: HashMap<String, OwnedValue>,
    ) -> bool {
        let entry = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(session_handle);
        let Some(entry) = entry else {
            return false;
        };
        if entry.closed.swap(true, Ordering::AcqRel) {
            return false;
        }
        teardown_session_entry(entry, emit_closed_signal, details).await;
        true
    }

    pub async fn close_session_for_caller(
        &self,
        session_handle: &str,
        caller_bus_name: Option<&str>,
    ) -> zbus::fdo::Result<()> {
        let entry = {
            let mut guard = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(existing) = guard.get(session_handle) else {
                return Ok(());
            };
            if !caller_matches_owner(existing.owner_bus_name.as_deref(), caller_bus_name) {
                return Err(zbus::fdo::Error::AccessDenied(
                    "caller does not own this portal Session".to_owned(),
                ));
            }
            guard.remove(session_handle)
        };
        if let Some(entry) = entry
            && !entry.closed.swap(true, Ordering::AcqRel)
        {
            teardown_session_entry(entry, false, HashMap::new()).await;
        }
        Ok(())
    }

    pub async fn close_sessions_for_owner(&self, owner_bus_name: &str) -> usize {
        if owner_bus_name.is_empty() {
            return 0;
        }
        let matching_keys: Vec<String> = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|(_, entry)| entry.owner_bus_name.as_deref() == Some(owner_bus_name))
            .map(|(key, _)| key.clone())
            .collect();

        let mut closed_count = 0usize;
        for key in matching_keys {
            if self.close_session(&key, false, HashMap::new()).await {
                closed_count = closed_count.saturating_add(1);
            }
        }
        closed_count
    }

    pub async fn close_all(&self) {
        let keys: Vec<String> = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .keys()
            .cloned()
            .collect();
        for key in keys {
            let _ = self.close_session(&key, true, HashMap::new()).await;
        }
    }

    fn insert_entry(&self, entry: SessionEntry) -> Result<(), PortalLifecycleError> {
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.contains_key(entry.handle.as_str()) {
            return Err(PortalLifecycleError::DuplicateHandle(
                entry.handle.to_string(),
            ));
        }
        if guard.len() >= MAX_PORTAL_SESSIONS {
            return Err(PortalLifecycleError::LimitExceeded {
                kind: "sessions",
                limit: MAX_PORTAL_SESSIONS,
            });
        }
        guard.insert(entry.handle.to_string(), entry);
        Ok(())
    }
}

async fn teardown_session_entry(
    entry: SessionEntry,
    emit_closed_signal: bool,
    details: HashMap<String, OwnedValue>,
) {
    (entry.on_close)();

    if let Some(conn) = entry.connection {
        if emit_closed_signal
            && let Ok(iface_ref) = conn
                .object_server()
                .interface::<_, PortalSessionInterface>(&entry.handle)
                .await
        {
            emit_session_closed(iface_ref.signal_emitter(), &entry.handle, details).await;
        }
        let _ = conn
            .object_server()
            .remove::<PortalSessionInterface, _>(&entry.handle)
            .await;
    }
}

async fn emit_session_closed(
    emitter: &zbus::object_server::SignalEmitter<'_>,
    handle: &OwnedObjectPath,
    details: HashMap<String, OwnedValue>,
) {
    if let Err(err) = PortalSessionInterface::closed(emitter, details).await {
        debug!(
            session = %handle,
            error = %err,
            "failed to emit org.freedesktop.impl.portal.Session.Closed"
        );
    }
}

#[cfg(test)]
mod tests;
