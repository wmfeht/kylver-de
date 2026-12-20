// SPDX-License-Identifier: MIT

//! `org.freedesktop.impl.portal.GlobalShortcuts` (v1) D-Bus backend for `kylver-portal`.
//!
//! Allows sandboxed and native desktop applications (such as OBS push-to-talk or Discord mute) to
//! create a portal GlobalShortcuts session, bind validated shortcut descriptors, query currently
//! bound shortcuts, and receive `Activated`, `Deactivated`, and `ShortcutsChanged` signals while
//! bridging registrations cleanly to the `kylver` compositor via `kylver-protocol` IPC.
//!
//! This module is 100% safe Rust (zero `unsafe`).

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use thiserror::Error;
use tracing::debug;
use zbus::{
    Connection,
    zvariant::{OwnedObjectPath, OwnedValue},
};

use crate::{
    PORTAL_OBJECT_PATH,
    request::{
        ActiveRequestGuard, PORTAL_RESPONSE_CANCELLED, PORTAL_RESPONSE_OTHER,
        PORTAL_RESPONSE_SUCCESS, PortalCallContext, PortalLifecycleError, RequestRegistry,
        SessionCloseCallback, SessionRegistry, caller_matches_owner, validate_owned_object_path,
    },
};

/// Interface version advertised on `org.freedesktop.impl.portal.GlobalShortcuts`.
pub const GLOBAL_SHORTCUTS_VERSION: u32 = 1;

/// Maximum number of global shortcuts permitted within a single portal session.
pub const MAX_SHORTCUTS_PER_SESSION: usize = 64;

/// Maximum byte length for a shortcut identifier.
pub const MAX_SHORTCUT_ID_LEN: usize = 128;

/// Maximum byte length for a shortcut human-readable description.
pub const MAX_SHORTCUT_DESCRIPTION_LEN: usize = 256;

/// Maximum byte length for a preferred trigger specification.
pub const MAX_SHORTCUT_TRIGGER_LEN: usize = 128;

/// Errors returned while validating shortcut descriptors for `BindShortcuts`.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum GlobalShortcutsError {
    /// Caller supplied more than [`MAX_SHORTCUTS_PER_SESSION`] shortcuts.
    #[error("too many shortcuts ({count} > {MAX_SHORTCUTS_PER_SESSION})")]
    TooManyShortcuts {
        /// Number of shortcuts supplied by the caller.
        count: usize,
    },
    /// Shortcut identifier was empty, oversized, or contained control/whitespace-only characters.
    #[error("invalid shortcut id: {0}")]
    InvalidId(String),
    /// Two descriptors in the same `BindShortcuts` call reused the same shortcut identifier.
    #[error("duplicate shortcut id: {0}")]
    DuplicateId(String),
    /// Shortcut `description` exceeded length limits or had an invalid D-Bus variant type.
    #[error("invalid shortcut description for `{id}`: {reason}")]
    InvalidDescription {
        /// Shortcut identifier whose description failed validation.
        id: String,
        /// Validation failure explanation.
        reason: String,
    },
    /// Shortcut `preferred_trigger` exceeded length limits or contained invalid characters.
    #[error("invalid preferred_trigger for `{id}`: {reason}")]
    InvalidTrigger {
        /// Shortcut identifier whose trigger failed validation.
        id: String,
        /// Validation failure explanation.
        reason: String,
    },
}

/// Validated global shortcut entry bound within a portal session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutDescriptor {
    /// Application-defined unique shortcut identifier within the session (e.g. `"push-to-talk"`).
    pub id: String,
    /// Human-readable description shown in system settings (e.g. `"Push to Talk"`).
    pub description: String,
    /// Optional preferred trigger requested by the application (e.g. `"CTRL+SHIFT+m"`).
    pub preferred_trigger: Option<String>,
    /// Active human-readable trigger description returned by `BindShortcuts` / `ListShortcuts`.
    pub trigger_description: String,
}

mod bridge;
mod payload;

pub use bridge::{CompositorGlobalShortcutsBridge, GlobalShortcutsBridge};
pub use payload::{
    encode_shortcuts_owned_value, parse_bind_shortcuts, validate_preferred_trigger,
    validate_shortcut_id,
};

struct GlobalShortcutsSession {
    app_id: String,
    owner_bus_name: Option<String>,
    shortcuts: Vec<ShortcutDescriptor>,
}

/// Shared state controller and D-Bus registrar for `org.freedesktop.impl.portal.GlobalShortcuts`
/// (v1).
#[derive(Clone)]
pub struct GlobalShortcutsBackend {
    requests: RequestRegistry,
    sessions_registry: SessionRegistry,
    sessions: Arc<Mutex<HashMap<String, GlobalShortcutsSession>>>,
    bridge: Arc<dyn GlobalShortcutsBridge>,
}

impl GlobalShortcutsBackend {
    /// Creates a production [`GlobalShortcutsBackend`] wired to [`CompositorGlobalShortcutsBridge`].
    #[must_use]
    pub fn live(requests: RequestRegistry, sessions_registry: SessionRegistry) -> Self {
        Self::with_bridge(
            requests,
            sessions_registry,
            Arc::new(CompositorGlobalShortcutsBridge::new()),
        )
    }

    /// Creates a [`GlobalShortcutsBackend`] with an explicit [`GlobalShortcutsBridge`].
    #[must_use]
    pub fn with_bridge(
        requests: RequestRegistry,
        sessions_registry: SessionRegistry,
        bridge: Arc<dyn GlobalShortcutsBridge>,
    ) -> Self {
        Self {
            requests,
            sessions_registry,
            sessions: Arc::new(Mutex::new(HashMap::new())),
            bridge,
        }
    }

    /// Returns a snapshot of the shortcuts currently bound to `session_handle`, if active.
    #[must_use]
    pub fn shortcuts_for_session(&self, session_handle: &str) -> Option<Vec<ShortcutDescriptor>> {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(session_handle)
            .map(|s| s.shortcuts.clone())
    }

    /// Returns the count of currently active GlobalShortcuts sessions.
    #[must_use]
    pub fn active_session_count(&self) -> usize {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Registers `org.freedesktop.impl.portal.GlobalShortcuts` at [`PORTAL_OBJECT_PATH`] on
    /// `connection`.
    ///
    /// # Errors
    /// Returns [`zbus::Error`] if exporting the interface fails.
    pub async fn register(&self, connection: &Connection) -> zbus::Result<()> {
        let iface = GlobalShortcutsDbusInterface {
            backend: self.clone(),
            connection: Some(connection.clone()),
        };
        let _ = connection
            .object_server()
            .at(PORTAL_OBJECT_PATH, iface)
            .await?;
        Ok(())
    }

    /// Handles `org.freedesktop.impl.portal.GlobalShortcuts.CreateSession`.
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
                GlobalShortcutsSession {
                    app_id: app_id.clone(),
                    owner_bus_name: owner_bus_name.clone(),
                    shortcuts: Vec::new(),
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
            if let Some(session) = removed {
                bridge_for_close.on_session_closed(&key_for_close, &session.app_id);
            }
        });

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

        if reg_res.is_err() {
            let _ = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&session_key);
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        }

        (PORTAL_RESPONSE_SUCCESS, HashMap::new())
    }

    /// Handles `org.freedesktop.impl.portal.GlobalShortcuts.ListShortcuts`.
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

    /// Handles `org.freedesktop.impl.portal.GlobalShortcuts.BindShortcuts`.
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

        let Some(app_id) =
            self.replace_owned_shortcuts(validated_session.as_str(), ctx.caller_bus_name, &parsed)
        else {
            req_guard.finish().await;
            return (PORTAL_RESPONSE_OTHER, HashMap::new());
        };

        self.bridge
            .on_shortcuts_bound(validated_session.as_str(), &app_id, &parsed);

        if let Some(conn) = ctx.connection {
            let _ = self
                .emit_shortcuts_changed(conn, validated_session.clone(), &parsed)
                .await;
        }

        req_guard.finish().await;

        payload::shortcuts_response(&parsed)
    }

    /// Emits `org.freedesktop.impl.portal.GlobalShortcuts.Activated` on `connection`.
    ///
    /// # Errors
    /// Returns [`zbus::Error`] if the interface is not registered or signal emission fails.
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

    /// Emits `org.freedesktop.impl.portal.GlobalShortcuts.Deactivated` on `connection`.
    ///
    /// # Errors
    /// Returns [`zbus::Error`] if the interface is not registered or signal emission fails.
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

    /// Emits `org.freedesktop.impl.portal.GlobalShortcuts.ShortcutsChanged` on `connection`.
    ///
    /// # Errors
    /// Returns [`zbus::Error`] if the interface is not registered or signal emission fails.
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
        pub(super) connection: Option<Connection>,
    }

    #[zbus::interface(name = "org.freedesktop.impl.portal.GlobalShortcuts")]
    impl GlobalShortcutsDbusInterface {
        #[zbus(name = "CreateSession")]
        pub(super) async fn create_session(
            &self,
            #[zbus(header)] header: Header<'_>,
            handle: OwnedObjectPath,
            session_handle: OwnedObjectPath,
            app_id: String,
            options: HashMap<String, OwnedValue>,
        ) -> (u32, HashMap<String, OwnedValue>) {
            let sender = header.sender().map(|s| s.to_string());
            self.backend
                .create_session(
                    self.connection.as_ref(),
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
        pub(super) async fn bind_shortcuts(
            &self,
            #[zbus(header)] header: Header<'_>,
            handle: OwnedObjectPath,
            session_handle: OwnedObjectPath,
            shortcuts: Vec<(String, HashMap<String, OwnedValue>)>,
            parent_window: String,
            options: HashMap<String, OwnedValue>,
        ) -> (u32, HashMap<String, OwnedValue>) {
            let sender = header.sender().map(|s| s.to_string());
            let ctx = PortalCallContext {
                connection: self.connection.as_ref(),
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
mod tests {
    use std::sync::{Arc, Mutex};

    use zbus::zvariant::Str;

    use super::*;
    use crate::request::validate_object_path;

    struct RecordingBridge {
        bound_events: Mutex<Vec<(String, String, usize)>>,
        closed_events: Mutex<Vec<(String, String)>>,
    }

    impl RecordingBridge {
        fn new() -> Self {
            Self {
                bound_events: Mutex::new(Vec::new()),
                closed_events: Mutex::new(Vec::new()),
            }
        }
    }

    impl GlobalShortcutsBridge for RecordingBridge {
        fn on_shortcuts_bound(
            &self,
            session_handle: &str,
            app_id: &str,
            shortcuts: &[ShortcutDescriptor],
        ) {
            self.bound_events
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push((
                    session_handle.to_owned(),
                    app_id.to_owned(),
                    shortcuts.len(),
                ));
        }

        fn on_session_closed(&self, session_handle: &str, app_id: &str) {
            self.closed_events
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push((session_handle.to_owned(), app_id.to_owned()));
        }
    }

    fn make_shortcut(
        id: &str,
        desc: &str,
        trigger: Option<&str>,
    ) -> (String, HashMap<String, OwnedValue>) {
        let mut opts = HashMap::new();
        opts.insert(
            "description".to_owned(),
            OwnedValue::from(Str::from(desc.to_owned())),
        );
        if let Some(t) = trigger {
            opts.insert(
                "preferred_trigger".to_owned(),
                OwnedValue::from(Str::from(t.to_owned())),
            );
        }
        (id.to_owned(), opts)
    }

    #[test]
    fn validates_shortcut_descriptors_duplicates_and_session_cap() {
        // Duplicate ID rejected.
        let dup = vec![
            make_shortcut("mute", "Mute Mic", Some("CTRL+SHIFT+m")),
            make_shortcut("mute", "Duplicate", None),
        ];
        assert!(matches!(
            parse_bind_shortcuts(&dup),
            Err(GlobalShortcutsError::DuplicateId(_))
        ));

        // Empty / control-char ID rejected.
        let bad_id = vec![make_shortcut("   ", "Blank", None)];
        assert!(matches!(
            parse_bind_shortcuts(&bad_id),
            Err(GlobalShortcutsError::InvalidId(_))
        ));

        // Malformed trigger rejected.
        let bad_trig = vec![make_shortcut("ptt", "PTT", Some("CTRL++m"))];
        assert!(matches!(
            parse_bind_shortcuts(&bad_trig),
            Err(GlobalShortcutsError::InvalidTrigger { .. })
        ));

        // Exceeding MAX_SHORTCUTS_PER_SESSION rejected.
        let too_many: Vec<_> = (0..=MAX_SHORTCUTS_PER_SESSION)
            .map(|i| make_shortcut(&format!("sc-{i}"), "Desc", None))
            .collect();
        assert!(matches!(
            parse_bind_shortcuts(&too_many),
            Err(GlobalShortcutsError::TooManyShortcuts { .. })
        ));
    }

    #[tokio::test]
    async fn full_global_shortcuts_session_bind_list_and_close_cleanup() {
        let req_reg = RequestRegistry::new();
        let sess_reg = SessionRegistry::new();
        let bridge = Arc::new(RecordingBridge::new());
        let backend = GlobalShortcutsBackend::with_bridge(
            req_reg,
            sess_reg.clone(),
            Arc::clone(&bridge) as Arc<dyn GlobalShortcutsBridge>,
        );

        let h1 = validate_object_path("/org/freedesktop/portal/desktop/request/1/gs1").expect("h1");
        let s1 = validate_object_path("/org/freedesktop/portal/desktop/session/1/gs1").expect("s1");

        let (create_code, _) = backend
            .create_session(
                None,
                Some(":1.77".to_owned()),
                h1.clone(),
                s1.clone(),
                "com.discordapp.Discord".to_owned(),
                HashMap::new(),
            )
            .await;
        assert_eq!(create_code, PORTAL_RESPONSE_SUCCESS);
        assert_eq!(backend.active_session_count(), 1);

        bind_voice_shortcuts(&backend, &s1).await;
        assert_list_and_caller_checks(&backend, &h1, &s1).await;

        // Closing the Session removes all shortcuts and notifies the compositor bridge.
        assert!(
            sess_reg
                .close_session(s1.as_str(), false, HashMap::new())
                .await
        );
        assert_eq!(backend.active_session_count(), 0);
        assert!(backend.shortcuts_for_session(s1.as_str()).is_none());
        assert_bridge_events(&bridge, &s1);
    }

    async fn bind_voice_shortcuts(backend: &GlobalShortcutsBackend, s1: &OwnedObjectPath) {
        let h2 = validate_object_path("/org/freedesktop/portal/desktop/request/1/gs2").expect("h2");
        let (bind_code, bind_res) = backend
            .bind_shortcuts(
                PortalCallContext::local_caller(":1.77"),
                h2,
                s1.clone(),
                vec![
                    make_shortcut("toggle-mute", "Toggle Mute", Some("CTRL+SHIFT+m")),
                    make_shortcut("push-to-talk", "Push to Talk", Some("ALT+v")),
                ],
                String::new(),
                HashMap::new(),
            )
            .await;
        assert_eq!(bind_code, PORTAL_RESPONSE_SUCCESS);

        let bound_wire: Vec<(String, HashMap<String, OwnedValue>)> = bind_res
            .get("shortcuts")
            .expect("shortcuts key")
            .clone()
            .try_into()
            .expect("decode a(sa{sv})");
        assert_eq!(bound_wire.len(), 2);
        assert_eq!(bound_wire[0].0, "toggle-mute");
        let trig0: &str = bound_wire[0]
            .1
            .get("trigger_description")
            .expect("trigger_description")
            .try_into()
            .expect("str");
        assert_eq!(trig0, "CTRL+SHIFT+m");
    }

    async fn assert_list_and_caller_checks(
        backend: &GlobalShortcutsBackend,
        h1: &OwnedObjectPath,
        s1: &OwnedObjectPath,
    ) {
        let (list_code, list_res) = backend.list_shortcuts(Some(":1.77"), h1, s1);
        assert_eq!(list_code, PORTAL_RESPONSE_SUCCESS);
        let listed_wire: Vec<(String, HashMap<String, OwnedValue>)> = list_res
            .get("shortcuts")
            .expect("shortcuts key")
            .clone()
            .try_into()
            .expect("decode a(sa{sv})");
        assert_eq!(listed_wire.len(), 2);

        // Unauthorized or missing caller bus name fails closed cleanly.
        let (unauth_code, _) = backend.list_shortcuts(Some(":1.999"), h1, s1);
        assert_eq!(unauth_code, PORTAL_RESPONSE_OTHER);
        let (missing_list_code, _) = backend.list_shortcuts(None, h1, s1);
        assert_eq!(missing_list_code, PORTAL_RESPONSE_OTHER);
        let h_missing = validate_object_path("/org/freedesktop/portal/desktop/request/1/gsm")
            .expect("h_missing");
        let (missing_bind_code, _) = backend
            .bind_shortcuts(
                PortalCallContext::local(),
                h_missing,
                s1.clone(),
                vec![make_shortcut("other", "Other", None)],
                String::new(),
                HashMap::new(),
            )
            .await;
        assert_eq!(missing_bind_code, PORTAL_RESPONSE_OTHER);
    }

    fn assert_bridge_events(bridge: &RecordingBridge, s1: &OwnedObjectPath) {
        let bound_log = bridge
            .bound_events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(bound_log.len(), 1);
        assert_eq!(bound_log[0].2, 2);

        let closed_log = bridge
            .closed_events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(
            closed_log.as_slice(),
            &[(s1.to_string(), "com.discordapp.Discord".to_owned())]
        );
    }

    #[test]
    fn dbus_interface_exposes_global_shortcuts_v1_contract() {
        use zbus::object_server::Interface;

        let iface = GlobalShortcutsDbusInterface {
            backend: GlobalShortcutsBackend::with_bridge(
                RequestRegistry::new(),
                SessionRegistry::new(),
                Arc::new(RecordingBridge::new()),
            ),
            connection: None,
        };
        assert_eq!(
            GlobalShortcutsDbusInterface::name(),
            crate::PORTAL_GLOBAL_SHORTCUTS_INTERFACE
        );
        assert_eq!(iface.version(), GLOBAL_SHORTCUTS_VERSION);

        let mut xml = String::new();
        iface.introspect_to_writer(&mut xml, 0);
        for symbol in [
            "CreateSession",
            "ListShortcuts",
            "BindShortcuts",
            "Activated",
            "Deactivated",
            "ShortcutsChanged",
        ] {
            assert!(xml.contains(symbol), "missing `{symbol}` in XML: {xml}");
        }
        assert!(
            xml.contains("name=\"version\" type=\"u\" access=\"read\""),
            "missing version property in XML: {xml}"
        );

        let encoded = encode_shortcuts_owned_value(&[ShortcutDescriptor {
            id: "ptt".to_owned(),
            description: "Push to Talk".to_owned(),
            preferred_trigger: Some("CTRL+SHIFT+m".to_owned()),
            trigger_description: "CTRL+SHIFT+m".to_owned(),
        }])
        .expect("encode shortcuts");
        assert_eq!(encoded.value_signature(), "a(sa{sv})");
    }
}
