// SPDX-License-Identifier: MIT

//! XDG Desktop Portal `Request` and `Session` lifecycle management.
//!
//! Provides transient `org.freedesktop.impl.portal.Request` registration with RAII cleanup and
//! `org.freedesktop.impl.portal.Session` registration with deterministic teardown on client
//! `Close()`, client session-bus disconnect (`org.freedesktop.DBus.NameOwnerChanged`), or
//! server-initiated termination (such as window close or monitor unplug emitting `Session.Closed`).
//!
//! This module is 100% safe Rust (zero `unsafe`).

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

/// XDG Desktop Portal response code indicating success (`0`).
pub const PORTAL_RESPONSE_SUCCESS: u32 = 0;

/// XDG Desktop Portal response code indicating user or `Request.Close()` cancellation (`1`).
pub const PORTAL_RESPONSE_CANCELLED: u32 = 1;

/// XDG Desktop Portal response code indicating an error or rejected state (`2`).
pub const PORTAL_RESPONSE_OTHER: u32 = 2;

/// D-Bus interface name for transient portal requests.
pub const PORTAL_REQUEST_INTERFACE: &str = "org.freedesktop.impl.portal.Request";

/// D-Bus interface name for persistent portal sessions.
pub const PORTAL_SESSION_INTERFACE: &str = "org.freedesktop.impl.portal.Session";

/// Interface version advertised on `org.freedesktop.impl.portal.Session`.
pub const PORTAL_SESSION_VERSION: u32 = 1;

/// Maximum number of concurrent portal sessions tracked simultaneously across interfaces.
pub const MAX_PORTAL_SESSIONS: usize = 64;

/// Maximum number of concurrent in-flight portal requests tracked simultaneously.
pub const MAX_PORTAL_REQUESTS: usize = 64;

/// Maximum accepted byte length for caller-provided D-Bus request or session object paths.
pub const MAX_OBJECT_PATH_LEN: usize = 512;

/// Errors returned while validating or registering portal `Request` / `Session` handles.
#[derive(Debug, Error)]
pub enum PortalLifecycleError {
    /// Caller supplied an empty, oversized, or syntactically invalid D-Bus object path.
    #[error("invalid portal D-Bus object path: {0}")]
    InvalidObjectPath(String),
    /// Concurrent request or session cap was reached (DoS protection).
    #[error("maximum concurrent portal {kind} limit ({limit}) exceeded")]
    LimitExceeded {
        /// Resource kind (`"requests"` or `"sessions"`).
        kind: &'static str,
        /// Configured upper bound.
        limit: usize,
    },
    /// Caller attempted to register a handle path that is already active.
    #[error("portal handle already active: {0}")]
    DuplicateHandle(String),
    /// Underlying `zbus` object server error.
    #[error("D-Bus lifecycle error: {0}")]
    Dbus(#[from] zbus::Error),
}

fn has_valid_path_prefix_and_length(raw: &str) -> bool {
    (1..=MAX_OBJECT_PATH_LEN).contains(&raw.len()) && raw.starts_with('/')
}

/// Validates a caller-provided D-Bus object path string for `Request` or `Session` registration.
///
/// Enforces bounded length, absence of NUL/control characters, leading `/`, and strict D-Bus
/// object path grammar via [`OwnedObjectPath::try_from`].
///
/// # Errors
/// Returns [`PortalLifecycleError::InvalidObjectPath`] when the path is empty, oversized, or
/// violates D-Bus object path rules.
pub fn validate_object_path(raw: &str) -> Result<OwnedObjectPath, PortalLifecycleError> {
    if !has_valid_path_prefix_and_length(raw) || raw.chars().any(char::is_control) {
        return Err(PortalLifecycleError::InvalidObjectPath(
            "path is empty, oversized, or contains invalid control characters".to_owned(),
        ));
    }
    OwnedObjectPath::try_from(raw.to_owned())
        .map_err(|err| PortalLifecycleError::InvalidObjectPath(err.to_string()))
}

/// Validates an already-typed [`OwnedObjectPath`] against portal length and syntax bounds.
///
/// # Errors
/// Returns [`PortalLifecycleError::InvalidObjectPath`] when the path exceeds bounds or is empty.
pub fn validate_owned_object_path(
    path: &OwnedObjectPath,
) -> Result<OwnedObjectPath, PortalLifecycleError> {
    validate_object_path(path.as_str())
}

/// Cooperative cancellation token backed by `tokio::sync::watch` (zero extra dependencies).
///
/// Triggers when `org.freedesktop.impl.portal.Request.Close()` is invoked or during daemon
/// shutdown so in-flight interactive operations abort promptly and return response code `1`.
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
    /// Creates a new uncancelled token.
    #[must_use]
    pub fn new() -> Self {
        let (tx, _rx) = watch::channel(false);
        Self { tx: Arc::new(tx) }
    }

    /// Marks the token cancelled and wakes all current and future waiters.
    pub fn cancel(&self) {
        let _ = self.tx.send_replace(true);
    }

    /// Returns `true` if cancellation has already been triggered.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        *self.tx.borrow()
    }

    /// Returns a watch receiver observing the cancellation boolean.
    #[must_use]
    pub fn subscribe(&self) -> watch::Receiver<bool> {
        self.tx.subscribe()
    }

    /// Resolves once cancellation is triggered (or immediately if already cancelled).
    pub async fn cancelled(&self) {
        let mut rx = self.tx.subscribe();
        if *rx.borrow_and_update() {
            return;
        }
        let _ = rx.wait_for(|cancelled| *cancelled).await;
    }
}

/// Caller metadata passed to portal backend methods (`Connection` when invoked over D-Bus and
/// the D-Bus unique sender bus name for ownership authorization).
#[derive(Debug, Clone, Copy, Default)]
pub struct PortalCallContext<'a> {
    /// Active session D-Bus connection when called over D-Bus (`None` in offline tests).
    pub connection: Option<&'a Connection>,
    /// D-Bus unique sender name of the caller (e.g. `":1.42"`), when available.
    pub caller_bus_name: Option<&'a str>,
}

impl<'a> PortalCallContext<'a> {
    /// Creates an offline/local call context with no D-Bus connection or sender identity.
    #[must_use]
    pub const fn local() -> Self {
        Self {
            connection: None,
            caller_bus_name: None,
        }
    }

    /// Creates an offline/local call context carrying an explicit simulated D-Bus sender name.
    #[must_use]
    pub const fn local_caller(caller_bus_name: &'a str) -> Self {
        Self {
            connection: None,
            caller_bus_name: Some(caller_bus_name),
        }
    }

    /// Creates a live D-Bus call context with `connection` and optional `caller_bus_name`.
    #[must_use]
    pub const fn dbus(connection: &'a Connection, caller_bus_name: Option<&'a str>) -> Self {
        Self {
            connection: Some(connection),
            caller_bus_name,
        }
    }
}

/// Checks whether a D-Bus caller bus name matches the recorded owner bus name, failing closed
/// when an owner was recorded (`Some(_)`) but the caller has no sender identity (`None`).
#[must_use]
pub fn caller_matches_owner(owner_bus_name: Option<&str>, caller_bus_name: Option<&str>) -> bool {
    match (owner_bus_name, caller_bus_name) {
        (Some(expected), Some(actual)) => expected == actual,
        (Some(_), None) => false,
        (None, _) => true,
    }
}

/// Evaluates whether a `org.freedesktop.DBus.NameOwnerChanged(name, old_owner, new_owner)` event
/// represents a client unique-name disconnect (and NOT an unrelated well-known bus name release).
///
/// Returns `Some(unique_name)` only when `old_owner` is a unique bus name (`starts_with(':')`),
/// `name == old_owner`, and `new_owner` is absent or empty.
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

/// Registry tracking active in-flight `org.freedesktop.impl.portal.Request` objects up to
/// [`MAX_PORTAL_REQUESTS`].
#[derive(Debug, Clone, Default)]
pub struct RequestRegistry {
    active: Arc<Mutex<HashMap<String, RequestCancelToken>>>,
}

impl RequestRegistry {
    /// Creates an empty [`RequestRegistry`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the number of currently active in-flight portal requests.
    #[must_use]
    pub fn active_count(&self) -> usize {
        self.active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Registers a transient local request guard without attaching to a D-Bus `Connection`
    /// (ideal for offline unit tests).
    ///
    /// # Errors
    /// Returns [`PortalLifecycleError`] if `handle` is invalid, duplicate, or the concurrent cap
    /// [`MAX_PORTAL_REQUESTS`] has been reached.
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

    /// Exports `org.freedesktop.impl.portal.Request` at `handle` on `connection`, authorized
    /// exclusively for `owner_bus_name`, and returns an RAII [`ActiveRequestGuard`] that removes
    /// the object on [`ActiveRequestGuard::finish`] or drop.
    ///
    /// # Errors
    /// Returns [`PortalLifecycleError`] if `handle` is invalid, duplicate, the concurrent cap
    /// [`MAX_PORTAL_REQUESTS`] is reached, or `zbus` fails to export the object.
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

    /// Triggers cancellation for the active request registered at `handle_path`.
    ///
    /// Returns `true` when an active request matched `handle_path`.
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

    /// Triggers cancellation on every active in-flight portal request (used during daemon exit).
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

/// RAII guard for a transient `org.freedesktop.impl.portal.Request` export.
///
/// Calling [`Self::finish`] deterministically removes the object from the D-Bus object server
/// before releasing the registry entry. Dropping the guard early (e.g. on cancellation or error
/// return) removes the D-Bus object asynchronously first and only then frees the registry entry so
/// a reused handle can never race a still-exported object.
#[derive(Debug)]
pub struct ActiveRequestGuard {
    handle: OwnedObjectPath,
    cancel_token: RequestCancelToken,
    registry: RequestRegistry,
    connection: Option<Connection>,
    finished: bool,
}

impl ActiveRequestGuard {
    /// Returns the validated D-Bus object path of this request.
    #[must_use]
    pub const fn handle(&self) -> &OwnedObjectPath {
        &self.handle
    }

    /// Returns a clone of the cooperative [`RequestCancelToken`] wired to `Request.Close()`.
    #[must_use]
    pub fn cancel_token(&self) -> RequestCancelToken {
        self.cancel_token.clone()
    }

    /// Returns `true` if `Request.Close()` has already cancelled this request.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancel_token.is_cancelled()
    }

    /// Resolves once `Request.Close()` cancels this request.
    pub async fn cancelled(&self) {
        self.cancel_token.cancelled().await;
    }

    /// Deterministically removes the D-Bus `org.freedesktop.impl.portal.Request` object (if
    /// exported) and unregisters the request from [`RequestRegistry`].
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

/// Callback invoked at most once when a portal `Session` closes via client `Close()`, client
/// session-bus disconnect, or server-initiated teardown.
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

/// Registry managing active `org.freedesktop.impl.portal.Session` objects up to
/// [`MAX_PORTAL_SESSIONS`] (`64`) with deterministic idempotent teardown.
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
    /// Creates an empty [`SessionRegistry`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the number of currently active portal sessions.
    #[must_use]
    pub fn active_count(&self) -> usize {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Returns `true` if a session is currently registered at `session_handle`.
    #[must_use]
    pub fn contains(&self, session_handle: &str) -> bool {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(session_handle)
    }

    /// Registers a session locally without attaching to a D-Bus `Connection` (for offline unit
    /// tests).
    ///
    /// # Errors
    /// Returns [`PortalLifecycleError`] if `session_handle` is invalid, already active, or the
    /// concurrent session limit [`MAX_PORTAL_SESSIONS`] has been reached.
    pub fn register_local(
        &self,
        session_handle: OwnedObjectPath,
        owner_bus_name: Option<String>,
        on_close: SessionCloseCallback,
    ) -> Result<(), PortalLifecycleError> {
        let validated = validate_owned_object_path(&session_handle)?;
        self.insert_entry(SessionEntry::new(validated, owner_bus_name, None, on_close))
    }

    /// Exports `org.freedesktop.impl.portal.Session` at `session_handle` on `connection` and
    /// registers `on_close` for deterministic teardown.
    ///
    /// # Errors
    /// Returns [`PortalLifecycleError`] if `session_handle` is invalid, already active, the
    /// concurrent session limit [`MAX_PORTAL_SESSIONS`] is reached, or `zbus` object export fails.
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

    /// Closes the session at `session_handle` idempotently.
    ///
    /// When `emit_closed_signal` is `true` (server-initiated close such as target window/output
    /// destruction) and the session is exported on D-Bus, emits
    /// `org.freedesktop.impl.portal.Session.Closed(details)` before removing the object. Always
    /// runs the registered `on_close` callback at most once.
    ///
    /// Returns `true` when this call performed the close transition.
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

    /// Closes the session at `session_handle` on behalf of a D-Bus `Session.Close()` caller after
    /// verifying that `caller_bus_name` matches the recorded session owner (failing closed when an
    /// owner is recorded and `caller_bus_name` is missing or different).
    ///
    /// # Errors
    /// Returns [`zbus::fdo::Error::AccessDenied`] when `caller_bus_name` does not own the session.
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

    /// Closes every active session owned by the disconnected D-Bus unique name `owner_bus_name`.
    ///
    /// Returns the number of sessions closed.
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

    /// Closes all active sessions cleanly during daemon shutdown.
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
