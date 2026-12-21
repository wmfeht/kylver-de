// SPDX-License-Identifier: MIT

//! VPN selection, activation and authorization fallback.

use super::{
    NM_ACTIVE_CONNECTION_STATE_ACTIVATING, NM_ACTIVE_CONNECTION_STATE_DEACTIVATING, NM_BUS_NAME,
    NM_INTERFACE, NM_OBJECT_PATH, NetworkService, VpnConnection, normalize_object_path,
    run_command_with_stdin,
};
use crate::ServiceError;
use zbus::{Proxy, zvariant::ObjectPath};

const MAX_VPN_UUID_LEN: usize = 128;

fn validate_vpn_identifier(uuid_or_name: &str) -> Result<&str, ServiceError> {
    let trimmed = uuid_or_name.trim();
    if trimmed.is_empty() {
        return Err(ServiceError::InvalidArgs(
            "VPN UUID or name must not be empty".to_owned(),
        ));
    }
    if trimmed.starts_with('-') {
        return Err(ServiceError::InvalidArgs(
            "VPN identifier must not start with '-'".to_owned(),
        ));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(ServiceError::InvalidArgs(
            "VPN identifier must not contain control characters".to_owned(),
        ));
    }
    Ok(trimmed)
}

fn allowed_uuid_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.')
}

fn valid_nmcli_uuid(uuid: &str) -> bool {
    !uuid.is_empty()
        && uuid.len() <= MAX_VPN_UUID_LEN
        && !uuid.starts_with('-')
        && uuid.bytes().all(allowed_uuid_byte)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NmcliUuidKind {
    VpnFallback,
    WifiFallback,
    Wifi,
    Profile,
}

impl NmcliUuidKind {
    const fn label(self) -> &'static str {
        match self {
            Self::VpnFallback => "VPN UUID for nmcli fallback",
            Self::WifiFallback => "Wi-Fi UUID for nmcli fallback",
            Self::Wifi => "Wi-Fi UUID",
            Self::Profile => "connection UUID",
        }
    }
}

pub(super) fn validate_nmcli_uuid_for(
    kind: NmcliUuidKind,
    uuid: &str,
) -> Result<&str, ServiceError> {
    let trimmed = uuid.trim();
    if !valid_nmcli_uuid(trimmed) {
        return Err(ServiceError::InvalidArgs(format!(
            "invalid {}: {trimmed}",
            kind.label()
        )));
    }
    Ok(trimmed)
}

pub(super) fn validate_nmcli_uuid(uuid: &str) -> Result<&str, ServiceError> {
    validate_nmcli_uuid_for(NmcliUuidKind::VpnFallback, uuid)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NmcliVpnAction {
    Up,
    Down,
}

impl NmcliVpnAction {
    const fn dbus_method(self) -> &'static str {
        match self {
            Self::Up => "ActivateConnection",
            Self::Down => "DeactivateConnection",
        }
    }

    fn needs_fallback(
        self,
        target: &VpnConnection,
        result: zbus::Result<zbus::Message>,
    ) -> Result<bool, ServiceError> {
        let Err(err) = result else { return Ok(false) };
        let method = self.dbus_method();
        if !is_dbus_auth_error(&err.to_string()) {
            return Err(ServiceError::Dbus(format!("{method} failed: {err}")));
        }
        tracing::debug!(uuid = %target.uuid, error = %err, "{method} unauthorized over D-Bus; falling back to nmcli");
        Ok(true)
    }

    async fn run(self, target: &VpnConnection) -> Result<(), ServiceError> {
        let args = build_nmcli_vpn_args(self, &target.uuid)?;
        run_command_with_stdin("nmcli", &args, None).await?;
        Ok(())
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Up => "up",
            Self::Down => "down",
        }
    }
}

pub(super) fn build_nmcli_vpn_args(
    action: NmcliVpnAction,
    uuid: &str,
) -> Result<Vec<String>, ServiceError> {
    let safe_uuid = validate_nmcli_uuid(uuid)?;
    Ok(vec![
        "connection".to_owned(),
        action.as_str().to_owned(),
        "uuid".to_owned(),
        safe_uuid.to_owned(),
    ])
}

pub(super) fn is_dbus_auth_error(err_msg: &str) -> bool {
    let lower = err_msg.to_ascii_lowercase();
    lower.contains("notauthorized")
        || lower.contains("permissiondenied")
        || lower.contains("accessdenied")
}

const fn is_vpn_disconnectable(vpn: &VpnConnection) -> bool {
    vpn.active
        || vpn.active_path.is_some()
        || vpn.state == NM_ACTIVE_CONNECTION_STATE_ACTIVATING
        || vpn.state == NM_ACTIVE_CONNECTION_STATE_DEACTIVATING
}

/// Resolves a VPN target from `vpns` by exact `uuid` first, then exact `name`, then unique
/// case-insensitive `name`.
///
/// # Errors
/// Returns [`ServiceError::InvalidArgs`] if `uuid_or_name` is invalid, ambiguous, or not found.
pub fn resolve_vpn_connection<'a>(
    vpns: &'a [VpnConnection],
    uuid_or_name: &str,
) -> Result<&'a VpnConnection, ServiceError> {
    let query = validate_vpn_identifier(uuid_or_name)?;

    if let Some(exact_uuid) = vpns.iter().find(|v| v.uuid == query) {
        return Ok(exact_uuid);
    }

    let exact_names: Vec<&VpnConnection> = vpns.iter().filter(|v| v.name == query).collect();
    match exact_names.as_slice() {
        [single] => return Ok(*single),
        [] => {}
        _ => {
            return Err(ServiceError::InvalidArgs(format!(
                "ambiguous VPN name `{query}`; specify UUID instead"
            )));
        }
    }

    let ci_names: Vec<&VpnConnection> = vpns
        .iter()
        .filter(|v| v.name.eq_ignore_ascii_case(query))
        .collect();
    match ci_names.as_slice() {
        [single] => Ok(*single),
        [] => Err(ServiceError::InvalidArgs(format!(
            "unknown VPN connection: {query}"
        ))),
        _ => Err(ServiceError::InvalidArgs(format!(
            "ambiguous VPN name `{query}`; specify UUID instead"
        ))),
    }
}

impl NetworkService {
    /// Activates a saved NetworkManager VPN connection by exact UUID, exact name, or unique
    /// case-insensitive name.
    ///
    /// Calls `org.freedesktop.NetworkManager.ActivateConnection(settings_path, "/", "/")` via
    /// D-Bus and falls back to `nmcli connection up uuid <uuid>` only when D-Bus returns an
    /// authorization error or `settings_path` is unavailable (with strict UUID validation before
    /// spawning `nmcli`). Refreshes the snapshot after success.
    ///
    /// # Errors
    /// Returns [`ServiceError::InvalidArgs`] if `uuid_or_name` is empty, unsafe, ambiguous, or
    /// unknown, or [`ServiceError::Dbus`] if offline or activation fails.
    pub async fn vpn_connect(&self, uuid_or_name: &str) -> Result<(), ServiceError> {
        let query = validate_vpn_identifier(uuid_or_name)?;
        let snap = self.snapshot();
        let target = resolve_vpn_connection(&snap.vpns, query)?.clone();
        let conn = self.connection().await?;

        let action = NmcliVpnAction::Up;
        let use_nmcli_fallback = if let Some(settings_path) = target
            .settings_path
            .as_deref()
            .and_then(normalize_object_path)
        {
            let nm = Proxy::new(&conn, NM_BUS_NAME, NM_OBJECT_PATH, NM_INTERFACE)
                .await
                .map_err(|e| ServiceError::Dbus(e.to_string()))?;
            let settings_obj = ObjectPath::try_from(settings_path.as_str())
                .map_err(|e| ServiceError::InvalidArgs(format!("invalid settings path: {e}")))?;
            let root_obj = ObjectPath::try_from("/")
                .map_err(|e| ServiceError::InvalidArgs(format!("invalid root path: {e}")))?;

            let result = nm
                .call_method(
                    action.dbus_method(),
                    &(settings_obj, root_obj.clone(), root_obj),
                )
                .await;
            action.needs_fallback(&target, result)?
        } else {
            true
        };

        if use_nmcli_fallback {
            action.run(&target).await?;
        }

        self.refresh_from_dbus(&conn).await;
        Ok(())
    }

    /// Deactivates an active or transitioning NetworkManager VPN connection by exact UUID, exact
    /// name, or unique case-insensitive name.
    ///
    /// Calls `org.freedesktop.NetworkManager.DeactivateConnection(active_path)` via D-Bus and
    /// falls back to `nmcli connection down uuid <uuid>` only when D-Bus returns an
    /// authorization error or `active_path` is unavailable (with strict UUID validation before
    /// spawning `nmcli`). Refreshes the snapshot after success.
    ///
    /// # Errors
    /// Returns [`ServiceError::InvalidArgs`] if `uuid_or_name` is empty, unsafe, ambiguous,
    /// unknown, or not active, or [`ServiceError::Dbus`] if offline or deactivation fails.
    pub async fn vpn_disconnect(&self, uuid_or_name: &str) -> Result<(), ServiceError> {
        let query = validate_vpn_identifier(uuid_or_name)?;
        let snap = self.snapshot();
        let target = resolve_vpn_connection(&snap.vpns, query)?.clone();
        if !is_vpn_disconnectable(&target) {
            return Err(ServiceError::InvalidArgs(format!(
                "VPN connection `{}` is not active",
                target.name
            )));
        }
        let conn = self.connection().await?;

        let action = NmcliVpnAction::Down;
        let use_nmcli_fallback = if let Some(active_path) = target
            .active_path
            .as_deref()
            .and_then(normalize_object_path)
        {
            let nm = Proxy::new(&conn, NM_BUS_NAME, NM_OBJECT_PATH, NM_INTERFACE)
                .await
                .map_err(|e| ServiceError::Dbus(e.to_string()))?;
            let active_obj = ObjectPath::try_from(active_path.as_str()).map_err(|e| {
                ServiceError::InvalidArgs(format!("invalid active connection path: {e}"))
            })?;

            let result = nm.call_method(action.dbus_method(), &(active_obj,)).await;
            action.needs_fallback(&target, result)?
        } else {
            true
        };

        if use_nmcli_fallback {
            action.run(&target).await?;
        }

        self.refresh_from_dbus(&conn).await;
        Ok(())
    }
}
