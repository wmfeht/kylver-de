// SPDX-License-Identifier: MIT

use std::collections::HashMap;
use std::sync::Arc;

use zbus::zvariant::{OwnedObjectPath, Value};
use zbus::{Connection, Proxy};

use super::{
    LOGIND_BUS_NAME, LOGIND_MANAGER_INTERFACE, LOGIND_MANAGER_PATH, LOGIND_SESSION_INTERFACE,
    LOGIND_USER_INTERFACE, POLKIT_AGENT_PATH, POLKIT_AUTHORITY_INTERFACE, POLKIT_AUTHORITY_PATH,
    POLKIT_BUS_NAME, PolkitAgent, PolkitDbusInterface, ServiceError,
};

impl PolkitAgent {
    /// Connects to the system D-Bus, exports `org.freedesktop.PolicyKit1.AuthenticationAgent` at
    /// `/org/freedesktop/PolicyKit1/AuthenticationAgent`, and registers with
    /// `org.freedesktop.PolicyKit1.Authority` for the active logind session.
    ///
    /// Calling `register` when already registered is a no-op returning `Ok(())`.
    ///
    /// # Errors
    /// Returns [`ServiceError::Dbus`] if the system bus, session ID lookup, or authority
    /// registration fails.
    pub async fn register(&self, rt: &tokio::runtime::Handle) -> Result<(), ServiceError> {
        if self
            .inner
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .registered
        {
            return Ok(());
        }

        let conn = Connection::system()
            .await
            .map_err(|e| ServiceError::Dbus(format!("system bus unavailable: {e}")))?;

        let session_id = resolve_session_id(&conn).await?;
        let iface = PolkitDbusInterface {
            inner: Arc::clone(&self.inner),
        };
        conn.object_server()
            .at(POLKIT_AGENT_PATH, iface)
            .await
            .map_err(|e| ServiceError::Dbus(format!("failed to export polkit agent: {e}")))?;

        let authority = Proxy::new(
            &conn,
            POLKIT_BUS_NAME,
            POLKIT_AUTHORITY_PATH,
            POLKIT_AUTHORITY_INTERFACE,
        )
        .await
        .map_err(|e| ServiceError::Dbus(format!("polkit authority proxy failed: {e}")))?;

        let locale = std::env::var("LC_ALL")
            .or_else(|_| std::env::var("LANG"))
            .unwrap_or_default();
        let mut subject_details: HashMap<&str, Value<'_>> = HashMap::new();
        subject_details.insert("session-id", Value::from(session_id.as_str()));

        authority
            .call_method(
                "RegisterAuthenticationAgent",
                &(
                    ("unix-session", subject_details),
                    locale.as_str(),
                    POLKIT_AGENT_PATH,
                ),
            )
            .await
            .map_err(|e| ServiceError::Dbus(format!("RegisterAuthenticationAgent failed: {e}")))?;

        self.record_registration(conn, session_id, rt);
        Ok(())
    }

    fn record_registration(
        &self,
        conn: Connection,
        session_id: String,
        rt: &tokio::runtime::Handle,
    ) {
        *self
            .inner
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(conn);
        *self
            .inner
            .session_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(session_id);
        *self
            .inner
            .rt_handle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(rt.clone());
        {
            let mut st = self
                .inner
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.registered = true;
        }
        self.inner.notify();
    }

    fn take_registration(&self) -> (Option<Connection>, Option<String>) {
        let conn = self
            .inner
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let session_id = self
            .inner
            .session_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        (conn, session_id)
    }

    /// Unregisters the PolicyKit1 authentication agent cleanly from
    /// `org.freedesktop.PolicyKit1.Authority`.
    pub async fn unregister(&self) {
        let _ = self.inner.cancel_all();
        let (conn, session_id) = self.take_registration();

        {
            let mut st = self
                .inner
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.registered = false;
        }
        self.inner.notify();

        if let (Some(conn), Some(session_id)) = (conn, session_id) {
            unregister_on_connection(&conn, &session_id).await;
        }
    }
}

impl Drop for PolkitAgent {
    fn drop(&mut self) {
        let _ = self.inner.cancel_all();
        let (conn, session_id) = self.take_registration();
        let rt = self
            .inner
            .rt_handle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();

        if let (Some(conn), Some(session_id), Some(rt)) = (conn, session_id, rt) {
            rt.spawn(async move {
                unregister_on_connection(&conn, &session_id).await;
            });
        }
    }
}

async fn unregister_on_connection(conn: &Connection, session_id: &str) {
    if let Ok(authority) = Proxy::new(
        conn,
        POLKIT_BUS_NAME,
        POLKIT_AUTHORITY_PATH,
        POLKIT_AUTHORITY_INTERFACE,
    )
    .await
    {
        let mut subject_details: HashMap<&str, Value<'_>> = HashMap::new();
        subject_details.insert("session-id", Value::from(session_id));
        let _ = authority
            .call_method(
                "UnregisterAuthenticationAgent",
                &(("unix-session", subject_details), POLKIT_AGENT_PATH),
            )
            .await;
    }
    let _ = conn
        .object_server()
        .remove::<PolkitDbusInterface, _>(POLKIT_AGENT_PATH)
        .await;
}

async fn resolve_session_id(conn: &Connection) -> Result<String, ServiceError> {
    if let Ok(session_id) = std::env::var("XDG_SESSION_ID")
        && !session_id.trim().is_empty()
    {
        return Ok(session_id.trim().to_owned());
    }

    let manager = Proxy::new(
        conn,
        LOGIND_BUS_NAME,
        LOGIND_MANAGER_PATH,
        LOGIND_MANAGER_INTERFACE,
    )
    .await
    .map_err(|e| ServiceError::Dbus(format!("logind manager proxy failed: {e}")))?;

    let pid_err = match lookup_logind_session(conn, &manager, SessionLookup::ByPid).await {
        Ok(id) => return Ok(id),
        Err(err) => err,
    };

    // Processes started under systemd --user sit outside any session scope, so GetSessionByPID fails.
    match lookup_logind_session(conn, &manager, SessionLookup::DisplayUser).await {
        Ok(id) => {
            tracing::debug!(
                target: "kylver_services::polkit",
                session_id = %id,
                pid_error = %pid_err,
                "resolved logind session via User.Display fallback"
            );
            Ok(id)
        }
        Err(display_err) => Err(ServiceError::Dbus(format!(
            "{pid_err}; User.Display fallback failed: {display_err}"
        ))),
    }
}

enum SessionLookup {
    ByPid,
    DisplayUser,
}

async fn lookup_logind_session(
    conn: &Connection,
    manager: &Proxy<'_>,
    lookup: SessionLookup,
) -> Result<String, ServiceError> {
    let (method, arg, iface) = match lookup {
        SessionLookup::ByPid => (
            "GetSessionByPID",
            std::process::id(),
            LOGIND_SESSION_INTERFACE,
        ),
        SessionLookup::DisplayUser => (
            "GetUser",
            rustix::process::getuid().as_raw(),
            LOGIND_USER_INTERFACE,
        ),
    };
    let reply = manager
        .call_method(method, &(arg,))
        .await
        .map_err(|e| ServiceError::Dbus(format!("logind {method} failed: {e}")))?;
    let object_path: OwnedObjectPath = reply
        .body()
        .deserialize()
        .map_err(|e| ServiceError::Dbus(format!("invalid logind object path for {method}: {e}")))?;
    let proxy = Proxy::new(conn, LOGIND_BUS_NAME, object_path, iface)
        .await
        .map_err(|e| ServiceError::Dbus(format!("logind {iface} proxy failed: {e}")))?;
    let (id, err_msg) = match lookup {
        SessionLookup::ByPid => (
            proxy
                .get_property::<String>("Id")
                .await
                .map_err(|e| ServiceError::Dbus(format!("logind Session.Id lookup failed: {e}")))?,
            "logind returned empty session id",
        ),
        SessionLookup::DisplayUser => (
            proxy
                .get_property::<(String, OwnedObjectPath)>("Display")
                .await
                .map_err(|e| ServiceError::Dbus(format!("logind User.Display lookup failed: {e}")))?
                .0,
            "logind User.Display returned empty session id",
        ),
    };
    non_empty_session_id(id, err_msg)
}

fn non_empty_session_id(id: String, err_msg: &str) -> Result<String, ServiceError> {
    if id.trim().is_empty() {
        return Err(ServiceError::Dbus(err_msg.to_owned()));
    }
    Ok(id)
}
