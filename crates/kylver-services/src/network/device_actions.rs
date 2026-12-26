// SPDX-License-Identifier: MIT

use std::collections::HashMap;

use zbus::zvariant::{ObjectPath, OwnedObjectPath, Value};
use zbus::{Connection, Proxy};

use super::vpn_actions::is_dbus_auth_error;
use super::{
    NM_BUS_NAME, NM_DEVICE_INTERFACE, NM_DEVICE_STATE_ACTIVATED, NM_DEVICE_STATE_UNAVAILABLE,
    NM_DEVICE_STATE_UNMANAGED, NM_INTERFACE, NM_OBJECT_PATH, NetworkDeviceInfo, NetworkKind,
    NetworkService, normalize_object_path, run_command_with_stdin,
};
use crate::ServiceError;

const MAX_IFACE_NAME_LEN: usize = 64;

fn is_valid_iface_byte(byte: u8) -> bool {
    !byte.is_ascii_control() && !byte.is_ascii_whitespace() && byte != b'/'
}

fn is_valid_iface_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_IFACE_NAME_LEN
        && !name.starts_with('-')
        && name.bytes().all(is_valid_iface_byte)
}

pub fn validate_iface_name(iface: &str) -> Result<&str, ServiceError> {
    let trimmed = iface.trim();
    if !is_valid_iface_name(trimmed) {
        return Err(ServiceError::InvalidArgs(format!(
            "invalid network interface name: {trimmed}"
        )));
    }
    Ok(trimmed)
}

#[must_use]
pub fn classify_wired_connect_error(dev: &NetworkDeviceInfo) -> Option<String> {
    if dev.kind != NetworkKind::Ethernet {
        return Some(format!(
            "Interface `{}` is not a wired Ethernet adapter",
            dev.iface
        ));
    }
    match dev.state {
        NM_DEVICE_STATE_UNMANAGED => Some(format!(
            "Interface `{}` is unmanaged by NetworkManager. Enable management in NetworkManager to connect.",
            dev.iface
        )),
        NM_DEVICE_STATE_UNAVAILABLE => Some(format!(
            "No Ethernet cable detected on `{}`. Plug in a cable to connect.",
            dev.iface
        )),
        _ if dev.carrier == Some(false) => Some(format!(
            "No Ethernet cable detected on `{}`. Plug in a cable to connect.",
            dev.iface
        )),
        _ => None,
    }
}

pub(super) fn choose_wired_connection_path(available: &[OwnedObjectPath]) -> Option<String> {
    available
        .iter()
        .find_map(|path| normalize_object_path(path.as_str()))
}

pub(super) fn build_nmcli_device_connect_args(iface: &str) -> Result<Vec<String>, ServiceError> {
    let safe_iface = validate_iface_name(iface)?;
    Ok(vec![
        "device".to_owned(),
        "connect".to_owned(),
        safe_iface.to_owned(),
    ])
}

impl NetworkService {
    pub async fn connect_device(&self, iface: &str) -> Result<(), ServiceError> {
        let target_iface = validate_iface_name(iface)?;
        let snap = self.snapshot();
        let dev = snap
            .devices
            .iter()
            .find(|d| d.iface == target_iface)
            .ok_or_else(|| {
                ServiceError::InvalidArgs(format!("unknown network interface: {target_iface}"))
            })?;
        if let Some(reason) = classify_wired_connect_error(dev) {
            return Err(ServiceError::InvalidArgs(reason));
        }
        if dev.connected || dev.state == NM_DEVICE_STATE_ACTIVATED {
            return Ok(());
        }

        let conn = self.connection().await?;
        let dev_path = dev.object_path.clone();
        if let Err(err) = activate_wired_device(&conn, target_iface, &dev_path).await {
            let msg = err.to_string();
            if is_dbus_auth_error(&msg) {
                let args = build_nmcli_device_connect_args(target_iface)?;
                run_command_with_stdin("nmcli", &args, None).await?;
            } else {
                return Err(err);
            }
        }
        self.refresh_from_dbus(&conn).await;
        Ok(())
    }
}

async fn activate_wired_device(
    conn: &Connection,
    iface: &str,
    dev_path: &str,
) -> Result<(), ServiceError> {
    let dev_proxy = Proxy::new(conn, NM_BUS_NAME, dev_path, NM_DEVICE_INTERFACE)
        .await
        .map_err(|e| ServiceError::Dbus(e.to_string()))?;
    let available = dev_proxy
        .get_property::<Vec<OwnedObjectPath>>("AvailableConnections")
        .await
        .unwrap_or_default();

    let nm = Proxy::new(conn, NM_BUS_NAME, NM_OBJECT_PATH, NM_INTERFACE)
        .await
        .map_err(|e| ServiceError::Dbus(e.to_string()))?;
    let dev_obj = ObjectPath::try_from(dev_path)
        .map_err(|e| ServiceError::InvalidArgs(format!("invalid device path: {e}")))?;
    let specific_obj = ObjectPath::try_from("/")
        .map_err(|e| ServiceError::InvalidArgs(format!("invalid root path: {e}")))?;

    if let Some(conn_path) = choose_wired_connection_path(&available) {
        let conn_obj = ObjectPath::try_from(conn_path.as_str())
            .map_err(|e| ServiceError::InvalidArgs(format!("invalid connection path: {e}")))?;
        nm.call_method("ActivateConnection", &(conn_obj, dev_obj, specific_obj))
            .await
            .map_err(|e| ServiceError::Dbus(format!("ActivateConnection failed: {e}")))?;
        return Ok(());
    }

    let mut settings: HashMap<&str, HashMap<&str, Value<'_>>> = HashMap::new();
    let mut conn_section: HashMap<&str, Value<'_>> = HashMap::new();
    conn_section.insert("type", Value::from("802-3-ethernet"));
    conn_section.insert("id", Value::from(iface));
    conn_section.insert("interface-name", Value::from(iface));
    settings.insert("connection", conn_section);

    nm.call_method(
        "AddAndActivateConnection",
        &(settings, dev_obj, specific_obj),
    )
    .await
    .map_err(|e| ServiceError::Dbus(format!("AddAndActivateConnection failed: {e}")))?;
    Ok(())
}
