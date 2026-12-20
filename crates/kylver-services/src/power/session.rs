// SPDX-License-Identifier: MIT

use super::*;

const LOGIND_CALL_TIMEOUT: Duration = Duration::from_secs(5);

/// User-initiated session or machine power transition action.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SessionPowerAction {
    /// Lock the active Wayland desktop session.
    Lock,
    /// End the active compositor session and return to the login greeter.
    Logout,
    /// Suspend the machine to RAM via `org.freedesktop.login1.Manager.Suspend`.
    Suspend,
    /// Reboot the machine via `org.freedesktop.login1.Manager.Reboot`.
    Reboot,
    /// Power off the machine via `org.freedesktop.login1.Manager.PowerOff`.
    Shutdown,
}

impl SessionPowerAction {
    /// Returns the canonical lowercase kebab-case wire/UI identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Lock => "lock",
            Self::Logout => "logout",
            Self::Suspend => "suspend",
            Self::Reboot => "reboot",
            Self::Shutdown => "shutdown",
        }
    }

    /// Parses a session or power action name case-insensitively (accepting common aliases such as
    /// `"poweroff"` / `"power-off"` for [`Self::Shutdown`]).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "lock" => Some(Self::Lock),
            "logout" | "log-out" | "log_out" | "signout" => Some(Self::Logout),
            "suspend" | "sleep" => Some(Self::Suspend),
            "reboot" | "restart" => Some(Self::Reboot),
            "shutdown" | "shut-down" | "poweroff" | "power-off" | "power_off" => {
                Some(Self::Shutdown)
            }
            _ => None,
        }
    }
}

/// Machine power-transition capabilities reported by `org.freedesktop.login1.Manager`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PowerCapabilities {
    /// Whether `CanSuspend()` permits suspending (`"yes"` or `"challenge"`).
    pub can_suspend: bool,
    /// Whether `CanReboot()` permits rebooting (`"yes"` or `"challenge"`).
    pub can_reboot: bool,
    /// Whether `CanPowerOff()` permits shutting down (`"yes"` or `"challenge"`).
    pub can_poweroff: bool,
}

impl PowerCapabilities {
    /// Returns a [`PowerCapabilities`] value with suspend, reboot, and poweroff all enabled.
    #[must_use]
    pub const fn all_allowed() -> Self {
        Self {
            can_suspend: true,
            can_reboot: true,
            can_poweroff: true,
        }
    }
}

/// Interprets a `systemd-logind` `Can*()` string reply (`"yes"`, `"challenge"`, `"no"`, `"na"`).
#[must_use]
pub fn logind_can_result_is_allowed(reply: &str) -> bool {
    matches!(
        reply.trim().to_ascii_lowercase().as_str(),
        "yes" | "challenge"
    )
}

impl PowerService {
    /// Returns the most recently probed (or configured) [`PowerCapabilities`].
    #[must_use]
    pub fn capabilities(&self) -> PowerCapabilities {
        *self
            .inner
            .capabilities
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Replaces cached [`PowerCapabilities`] directly (useful for headless tests).
    pub fn set_capabilities(&self, capabilities: PowerCapabilities) {
        *self
            .inner
            .capabilities
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = capabilities;
    }

    /// Returns all [`SessionPowerAction`]s recorded while running in [`Self::offline`] mode.
    #[must_use]
    pub fn recorded_session_actions(&self) -> Vec<SessionPowerAction> {
        self.inner
            .recorded_session_actions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Drains and returns all [`SessionPowerAction`]s recorded while running in [`Self::offline`]
    /// mode.
    #[must_use]
    pub fn take_recorded_session_actions(&self) -> Vec<SessionPowerAction> {
        std::mem::take(
            &mut *self
                .inner
                .recorded_session_actions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    /// Probes `org.freedesktop.login1.Manager` for `CanSuspend()`, `CanReboot()`, and
    /// `CanPowerOff()`, updating and returning the cached [`PowerCapabilities`].
    ///
    /// In [`Self::offline`] mode this returns the in-memory capabilities without touching D-Bus.
    pub async fn probe_capabilities(&self) -> PowerCapabilities {
        if self.inner.offline_mode.load(Ordering::Acquire) {
            return self.capabilities();
        }
        let conn = match self.system_connection().await {
            Ok(conn) => conn,
            Err(err) => {
                tracing::debug!(error = %err, "logind capability probe skipped: system D-Bus unavailable");
                return self.capabilities();
            }
        };
        self.probe_capabilities_with_conn(&conn).await
    }

    pub(super) async fn probe_capabilities_with_conn(
        &self,
        conn: &Connection,
    ) -> PowerCapabilities {
        let probed = tokio::time::timeout(LOGIND_CALL_TIMEOUT, async {
            let proxy = Proxy::new(
                conn,
                LOGIND_BUS_NAME,
                LOGIND_OBJECT_PATH,
                LOGIND_MANAGER_INTERFACE,
            )
            .await
            .ok()?;
            let can_suspend = proxy
                .call::<_, _, String>("CanSuspend", &())
                .await
                .map(|reply| logind_can_result_is_allowed(&reply))
                .unwrap_or(false);
            let can_reboot = proxy
                .call::<_, _, String>("CanReboot", &())
                .await
                .map(|reply| logind_can_result_is_allowed(&reply))
                .unwrap_or(false);
            let can_poweroff = proxy
                .call::<_, _, String>("CanPowerOff", &())
                .await
                .map(|reply| logind_can_result_is_allowed(&reply))
                .unwrap_or(false);
            Some(PowerCapabilities {
                can_suspend,
                can_reboot,
                can_poweroff,
            })
        })
        .await
        .ok()
        .flatten();

        if let Some(caps) = probed {
            self.set_capabilities(caps);
            caps
        } else {
            self.capabilities()
        }
    }

    /// Executes a machine power transition (`Suspend`, `Reboot`, or `Shutdown`) natively over
    /// system D-Bus (`org.freedesktop.login1.Manager.{Suspend,Reboot,PowerOff}(true)`).
    ///
    /// When created via [`Self::offline`], deterministically records `action` in memory and
    /// returns `Ok(())` without touching D-Bus.
    ///
    /// # Errors
    /// Returns [`ServiceError::InvalidArgs`] if `Lock` or `Logout` is invoked in live mode (those
    /// transitions must be dispatched through the compositor Wayland protocol), or
    /// [`ServiceError::Dbus`] if `logind` rejects or times out.
    pub async fn execute_session_action(
        &self,
        action: SessionPowerAction,
    ) -> Result<(), ServiceError> {
        if self.inner.offline_mode.load(Ordering::Acquire) {
            self.inner
                .recorded_session_actions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(action);
            return Ok(());
        }

        let method = match action {
            SessionPowerAction::Suspend => "Suspend",
            SessionPowerAction::Reboot => "Reboot",
            SessionPowerAction::Shutdown => "PowerOff",
            SessionPowerAction::Lock | SessionPowerAction::Logout => {
                return Err(ServiceError::InvalidArgs(format!(
                    "session action `{}` must be executed via compositor Wayland transport, not logind",
                    action.as_str()
                )));
            }
        };

        let conn = self.system_connection().await?;
        tokio::time::timeout(LOGIND_CALL_TIMEOUT, async {
            let proxy = Proxy::new(
                &conn,
                LOGIND_BUS_NAME,
                LOGIND_OBJECT_PATH,
                LOGIND_MANAGER_INTERFACE,
            )
            .await
            .map_err(|err| {
                ServiceError::Dbus(format!("failed to create logind Manager proxy: {err}"))
            })?;
            proxy.call_method(method, &(true,)).await.map_err(|err| {
                ServiceError::Dbus(format!("logind Manager.{method}(true) failed: {err}"))
            })?;
            Ok(())
        })
        .await
        .map_err(|_| {
            ServiceError::Dbus(format!(
                "logind Manager.{method}(true) timed out after {}s",
                LOGIND_CALL_TIMEOUT.as_secs()
            ))
        })?
    }

    /// Suspends the machine via `org.freedesktop.login1.Manager.Suspend(true)` (or records
    /// [`SessionPowerAction::Suspend`] in offline mode).
    ///
    /// # Errors
    /// Returns [`ServiceError`] if `logind` rejects or times out.
    pub async fn suspend(&self) -> Result<(), ServiceError> {
        self.execute_session_action(SessionPowerAction::Suspend)
            .await
    }

    /// Reboots the machine via `org.freedesktop.login1.Manager.Reboot(true)` (or records
    /// [`SessionPowerAction::Reboot`] in offline mode).
    ///
    /// # Errors
    /// Returns [`ServiceError`] if `logind` rejects or times out.
    pub async fn reboot(&self) -> Result<(), ServiceError> {
        self.execute_session_action(SessionPowerAction::Reboot)
            .await
    }

    /// Powers off the machine via `org.freedesktop.login1.Manager.PowerOff(true)` (or records
    /// [`SessionPowerAction::Shutdown`] in offline mode).
    ///
    /// # Errors
    /// Returns [`ServiceError`] if `logind` rejects or times out.
    pub async fn power_off(&self) -> Result<(), ServiceError> {
        self.execute_session_action(SessionPowerAction::Shutdown)
            .await
    }

    async fn system_connection(&self) -> Result<Connection, ServiceError> {
        if let Some(existing) = self.inner.connection.lock().await.clone() {
            return Ok(existing);
        }
        let conn = Connection::system().await.map_err(|err| {
            ServiceError::Dbus(format!("failed to connect to system D-Bus: {err}"))
        })?;
        *self.inner.connection.lock().await = Some(conn.clone());
        Ok(conn)
    }
}
