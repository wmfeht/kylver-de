// SPDX-License-Identifier: MIT

use super::*;

const LOGIND_CALL_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SessionPowerAction {
    Lock,
    Logout,
    Suspend,
    Reboot,
    Shutdown,
}

impl SessionPowerAction {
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PowerCapabilities {
    pub can_suspend: bool,
    pub can_reboot: bool,
    pub can_poweroff: bool,
}

impl PowerCapabilities {
    #[must_use]
    pub const fn all_allowed() -> Self {
        Self {
            can_suspend: true,
            can_reboot: true,
            can_poweroff: true,
        }
    }
}

#[must_use]
pub fn logind_can_result_is_allowed(reply: &str) -> bool {
    matches!(
        reply.trim().to_ascii_lowercase().as_str(),
        "yes" | "challenge"
    )
}

impl PowerService {
    #[must_use]
    pub fn capabilities(&self) -> PowerCapabilities {
        *self
            .inner
            .capabilities
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn set_capabilities(&self, capabilities: PowerCapabilities) {
        *self
            .inner
            .capabilities
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = capabilities;
    }

    #[must_use]
    pub fn recorded_session_actions(&self) -> Vec<SessionPowerAction> {
        self.inner
            .recorded_session_actions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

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

    pub async fn suspend(&self) -> Result<(), ServiceError> {
        self.execute_session_action(SessionPowerAction::Suspend)
            .await
    }

    pub async fn reboot(&self) -> Result<(), ServiceError> {
        self.execute_session_action(SessionPowerAction::Reboot)
            .await
    }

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
