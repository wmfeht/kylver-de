// SPDX-License-Identifier: MIT

use std::collections::HashMap;

use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};
use zbus::{Connection, Proxy};

use super::refresh::fetch_saved_connections;
use super::vpn_actions::{NmcliUuidKind, is_dbus_auth_error, validate_nmcli_uuid_for};
use super::{
    NM_BUS_NAME, NM_INTERFACE, NM_OBJECT_PATH, NM_SETTINGS_CONNECTION_INTERFACE,
    NM_SETTINGS_INTERFACE, NM_SETTINGS_PATH, NetworkKind, NetworkService, SavedConnectionInfo,
    normalize_object_path, run_command_with_stdin,
};
use crate::ServiceError;

#[must_use]
pub fn is_wifi_connection_type(conn_type: &str) -> bool {
    matches!(
        conn_type.trim().to_ascii_lowercase().as_str(),
        "802-11-wireless" | "wifi" | "wi-fi" | "wireless"
    )
}

fn find_unique_wifi_match(
    saved: &[SavedConnectionInfo],
    predicate: impl Fn(&SavedConnectionInfo) -> bool,
) -> (Option<&SavedConnectionInfo>, bool) {
    let mut matched = None;
    for entry in saved {
        if is_wifi_connection_type(&entry.conn_type) && predicate(entry) {
            if matched.is_some() {
                return (None, true);
            }
            matched = Some(entry);
        }
    }
    (matched, false)
}

#[must_use]
pub fn resolve_saved_wifi_connection<'a>(
    saved: &'a [SavedConnectionInfo],
    ssid: &str,
    uuid: Option<&str>,
) -> Option<&'a SavedConnectionInfo> {
    if let Some(target_uuid) = uuid.map(str::trim).filter(|s| !s.is_empty()) {
        return saved
            .iter()
            .find(|c| is_wifi_connection_type(&c.conn_type) && c.uuid.trim() == target_uuid);
    }

    let target_ssid = ssid.trim();
    if target_ssid.is_empty() {
        return None;
    }

    let (by_ssid, ambiguous_ssid) =
        find_unique_wifi_match(saved, |c| c.ssid.as_deref() == Some(target_ssid));
    if by_ssid.is_some() || ambiguous_ssid {
        return by_ssid;
    }

    find_unique_wifi_match(saved, |c| c.ssid.is_none() && c.name.trim() == target_ssid).0
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum WifiConnectPlan {
    ActivateExisting {
        uuid: String,
        settings_path: Option<String>,
    },
    UpdateAndActivate {
        uuid: String,
        settings_path: Option<String>,
        psk: String,
    },
    AddAndActivate {
        ssid: String,
        psk: Option<String>,
    },
}

fn existing_profile_plan(
    uuid: String,
    settings_path: Option<String>,
    clean_psk: Option<String>,
) -> WifiConnectPlan {
    match clean_psk {
        Some(psk) => WifiConnectPlan::UpdateAndActivate {
            uuid,
            settings_path,
            psk,
        },
        None => WifiConnectPlan::ActivateExisting {
            uuid,
            settings_path,
        },
    }
}

pub(super) fn plan_wifi_connect(
    ssid: &str,
    password: Option<&str>,
    uuid: Option<&str>,
    saved: &[SavedConnectionInfo],
) -> WifiConnectPlan {
    let trimmed_ssid = ssid.trim();
    let clean_psk = password.filter(|s| !s.is_empty()).map(str::to_owned);
    if let Some(target_uuid) = uuid.map(str::trim).filter(|s| !s.is_empty()) {
        let settings_path = resolve_saved_wifi_connection(saved, trimmed_ssid, Some(target_uuid))
            .and_then(|c| normalize_object_path(&c.settings_path));
        return existing_profile_plan(target_uuid.to_owned(), settings_path, clean_psk);
    }

    if let Some(existing) = resolve_saved_wifi_connection(saved, trimmed_ssid, None) {
        let settings_path = normalize_object_path(&existing.settings_path);
        return existing_profile_plan(existing.uuid.clone(), settings_path, clean_psk);
    }

    WifiConnectPlan::AddAndActivate {
        ssid: trimmed_ssid.to_owned(),
        psk: clean_psk,
    }
}

pub(super) fn build_nmcli_wifi_up_args(uuid: &str) -> Result<Vec<String>, ServiceError> {
    let safe_uuid = validate_nmcli_uuid_for(NmcliUuidKind::WifiFallback, uuid)?;
    Ok(vec![
        "connection".to_owned(),
        "up".to_owned(),
        "uuid".to_owned(),
        safe_uuid.to_owned(),
    ])
}

pub(super) fn build_nmcli_delete_uuid_args(uuid: &str) -> Result<Vec<String>, ServiceError> {
    let safe_uuid = validate_nmcli_uuid_for(NmcliUuidKind::Profile, uuid)?;
    Ok(vec![
        "connection".to_owned(),
        "delete".to_owned(),
        "uuid".to_owned(),
        safe_uuid.to_owned(),
    ])
}

pub(super) fn ensure_saved_uuid_is_wifi(
    uuid: &str,
    saved: &[SavedConnectionInfo],
) -> Result<(), ServiceError> {
    if let Some(entry) = saved.iter().find(|c| c.uuid.trim() == uuid)
        && !is_wifi_connection_type(&entry.conn_type)
    {
        return Err(ServiceError::InvalidArgs(format!(
            "saved profile `{uuid}` is not a Wi-Fi connection (`{}`)",
            entry.conn_type
        )));
    }
    Ok(())
}

pub(super) fn ensure_wifi_connection_settings(
    uuid: &str,
    settings: &HashMap<String, HashMap<String, OwnedValue>>,
) -> Result<(), ServiceError> {
    let conn_type = settings
        .get("connection")
        .and_then(|c| c.get("type"))
        .and_then(|v| String::try_from(v.clone()).ok());
    match conn_type {
        Some(ref value) if is_wifi_connection_type(value) => Ok(()),
        Some(value) => Err(ServiceError::InvalidArgs(format!(
            "saved profile `{uuid}` is not a Wi-Fi connection (`{value}`)"
        ))),
        None => Err(ServiceError::InvalidArgs(format!(
            "saved profile `{uuid}` is missing connection.type"
        ))),
    }
}

pub(super) fn update_wifi_psk_settings(
    settings: &mut HashMap<String, HashMap<String, OwnedValue>>,
    psk: &str,
) -> Result<(), ServiceError> {
    let sec = settings
        .entry("802-11-wireless-security".to_owned())
        .or_default();
    let has_key_mgmt = sec
        .get("key-mgmt")
        .and_then(|v| String::try_from(v.clone()).ok())
        .is_some_and(|s| !s.trim().is_empty());
    if !has_key_mgmt {
        let value = OwnedValue::try_from(Value::from("wpa-psk"))
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        sec.insert("key-mgmt".to_owned(), value);
    }
    let psk_value =
        OwnedValue::try_from(Value::from(psk)).map_err(|e| ServiceError::Dbus(e.to_string()))?;
    sec.insert("psk".to_owned(), psk_value);
    sec.remove("psk-flags");
    Ok(())
}

struct WifiConnectRequest<'a> {
    ssid: &'a str,
    uuid: Option<&'a str>,
    password: Option<&'a str>,
}

struct ExistingWifiTarget<'a> {
    wifi_path: &'a str,
    uuid: &'a str,
    cached_path: Option<&'a str>,
}

impl NetworkService {
    pub async fn wifi_connect_profile(
        &self,
        ssid: &str,
        uuid: Option<&str>,
        password: Option<&str>,
    ) -> Result<(), ServiceError> {
        let trimmed_ssid = ssid.trim();
        if trimmed_ssid.is_empty() {
            return Err(ServiceError::InvalidArgs(
                "Wi-Fi SSID must not be empty".to_owned(),
            ));
        }
        let validated_uuid = match uuid.map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw) => Some(validate_nmcli_uuid_for(NmcliUuidKind::Wifi, raw)?),
            None => None,
        };
        let saved = self.saved_connections_snapshot();
        if let Some(target_uuid) = validated_uuid {
            ensure_saved_uuid_is_wifi(target_uuid, &saved)?;
        }
        let wifi_path = self
            .snapshot()
            .devices
            .into_iter()
            .find(|d| d.kind == NetworkKind::Wifi)
            .map(|d| d.object_path)
            .ok_or_else(|| ServiceError::Dbus("no Wi-Fi device available".to_owned()))?;

        let conn = self.connection().await?;
        let req = WifiConnectRequest {
            ssid: trimmed_ssid,
            uuid: validated_uuid,
            password,
        };
        let plan = self.resolve_connect_plan(&conn, &req, &saved).await;

        execute_connect_plan(&conn, &wifi_path, plan).await?;
        self.refresh_from_dbus(&conn).await;
        Ok(())
    }

    fn saved_connections_snapshot(&self) -> Vec<SavedConnectionInfo> {
        self.inner
            .saved_connections
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    async fn resolve_connect_plan(
        &self,
        conn: &Connection,
        req: &WifiConnectRequest<'_>,
        saved: &[SavedConnectionInfo],
    ) -> WifiConnectPlan {
        let plan = plan_wifi_connect(req.ssid, req.password, req.uuid, saved);
        if req.uuid.is_some() || !matches!(plan, WifiConnectPlan::AddAndActivate { .. }) {
            return plan;
        }
        let fresh = fetch_saved_connections(conn).await;
        if fresh.is_empty() {
            return plan;
        }
        *self
            .inner
            .saved_connections
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = fresh.clone();
        plan_wifi_connect(req.ssid, req.password, None, &fresh)
    }
}

async fn execute_connect_plan(
    conn: &Connection,
    wifi_path: &str,
    plan: WifiConnectPlan,
) -> Result<(), ServiceError> {
    match plan {
        WifiConnectPlan::ActivateExisting {
            uuid,
            settings_path,
        } => {
            let target = ExistingWifiTarget {
                wifi_path,
                uuid: &uuid,
                cached_path: settings_path.as_deref(),
            };
            activate_existing_wifi(conn, &target).await
        }
        WifiConnectPlan::UpdateAndActivate {
            uuid,
            settings_path,
            psk,
        } => {
            let target = ExistingWifiTarget {
                wifi_path,
                uuid: &uuid,
                cached_path: settings_path.as_deref(),
            };
            update_and_activate_wifi(conn, &target, &psk).await
        }
        WifiConnectPlan::AddAndActivate { ssid, psk } => {
            add_and_activate_wifi(conn, wifi_path, &ssid, psk.as_deref()).await
        }
    }
}

async fn resolve_settings_path_by_uuid(
    conn: &Connection,
    target: &ExistingWifiTarget<'_>,
) -> Result<String, ServiceError> {
    let settings_proxy = Proxy::new(conn, NM_BUS_NAME, NM_SETTINGS_PATH, NM_SETTINGS_INTERFACE)
        .await
        .map_err(|e| ServiceError::Dbus(e.to_string()))?;
    match settings_proxy
        .call_method("GetConnectionByUuid", &(target.uuid,))
        .await
    {
        Ok(reply) => {
            let path: OwnedObjectPath = reply
                .body()
                .deserialize()
                .map_err(|e| ServiceError::Dbus(e.to_string()))?;
            normalize_object_path(path.as_str()).ok_or_else(|| {
                ServiceError::Dbus(format!(
                    "saved Wi-Fi profile `{}` has empty object path",
                    target.uuid
                ))
            })
        }
        Err(err) => {
            if is_dbus_auth_error(&err.to_string())
                && let Some(cached) = target.cached_path.and_then(normalize_object_path)
            {
                return Ok(cached);
            }
            Err(ServiceError::Dbus(format!(
                "GetConnectionByUuid failed for saved Wi-Fi profile `{}`: {err}",
                target.uuid
            )))
        }
    }
}

async fn call_activate_connection(
    conn: &Connection,
    settings_path: &str,
    wifi_path: &str,
) -> Result<(), zbus::Error> {
    let nm = Proxy::new(conn, NM_BUS_NAME, NM_OBJECT_PATH, NM_INTERFACE).await?;
    let settings_obj = ObjectPath::try_from(settings_path)?;
    let dev_obj = ObjectPath::try_from(wifi_path)?;
    let specific_obj = ObjectPath::try_from("/")?;
    nm.call_method("ActivateConnection", &(settings_obj, dev_obj, specific_obj))
        .await?;
    Ok(())
}

async fn fallback_nmcli_if_unauthorized(
    uuid: &str,
    err_msg: &str,
    wrapped: ServiceError,
) -> Result<(), ServiceError> {
    if is_dbus_auth_error(err_msg) {
        let args = build_nmcli_wifi_up_args(uuid)?;
        run_command_with_stdin("nmcli", &args, None).await?;
        return Ok(());
    }
    Err(wrapped)
}

async fn activate_existing_wifi(
    conn: &Connection,
    target: &ExistingWifiTarget<'_>,
) -> Result<(), ServiceError> {
    let settings_path = match resolve_settings_path_by_uuid(conn, target).await {
        Ok(path) => path,
        Err(err) => {
            let msg = err.to_string();
            return fallback_nmcli_if_unauthorized(target.uuid, &msg, err).await;
        }
    };

    if let Err(err) = call_activate_connection(conn, &settings_path, target.wifi_path).await {
        let msg = err.to_string();
        let wrapped = ServiceError::Dbus(format!("ActivateConnection failed: {msg}"));
        return fallback_nmcli_if_unauthorized(target.uuid, &msg, wrapped).await;
    }
    Ok(())
}

async fn update_and_activate_wifi(
    conn: &Connection,
    target: &ExistingWifiTarget<'_>,
    psk: &str,
) -> Result<(), ServiceError> {
    let settings_path = resolve_settings_path_by_uuid(conn, target).await?;
    let conn_proxy = Proxy::new(
        conn,
        NM_BUS_NAME,
        settings_path.as_str(),
        NM_SETTINGS_CONNECTION_INTERFACE,
    )
    .await
    .map_err(|e| ServiceError::Dbus(e.to_string()))?;
    let reply = conn_proxy
        .call_method("GetSettings", &())
        .await
        .map_err(|e| ServiceError::Dbus(format!("GetSettings failed: {e}")))?;
    let mut settings: HashMap<String, HashMap<String, OwnedValue>> = reply
        .body()
        .deserialize()
        .map_err(|e| ServiceError::Dbus(e.to_string()))?;

    ensure_wifi_connection_settings(target.uuid, &settings)?;
    update_wifi_psk_settings(&mut settings, psk)?;
    conn_proxy
        .call_method("Update", &(settings,))
        .await
        .map_err(|e| ServiceError::Dbus(format!("Update failed: {e}")))?;

    call_activate_connection(conn, &settings_path, target.wifi_path)
        .await
        .map_err(|e| ServiceError::Dbus(format!("ActivateConnection failed: {e}")))?;
    Ok(())
}

async fn add_and_activate_wifi(
    conn: &Connection,
    wifi_path: &str,
    ssid: &str,
    psk: Option<&str>,
) -> Result<(), ServiceError> {
    let nm = Proxy::new(conn, NM_BUS_NAME, NM_OBJECT_PATH, NM_INTERFACE)
        .await
        .map_err(|e| ServiceError::Dbus(e.to_string()))?;

    let mut settings: HashMap<&str, HashMap<&str, Value<'_>>> = HashMap::new();
    let mut conn_section: HashMap<&str, Value<'_>> = HashMap::new();
    conn_section.insert("type", Value::from("802-11-wireless"));
    conn_section.insert("id", Value::from(ssid));
    settings.insert("connection", conn_section);

    let mut wifi_section: HashMap<&str, Value<'_>> = HashMap::new();
    wifi_section.insert("ssid", Value::from(ssid.as_bytes().to_vec()));
    wifi_section.insert("mode", Value::from("infrastructure"));
    settings.insert("802-11-wireless", wifi_section);

    if let Some(secret) = psk.filter(|s| !s.is_empty()) {
        let mut sec_section: HashMap<&str, Value<'_>> = HashMap::new();
        sec_section.insert("key-mgmt", Value::from("wpa-psk"));
        sec_section.insert("psk", Value::from(secret));
        settings.insert("802-11-wireless-security", sec_section);
    }

    let dev_obj = ObjectPath::try_from(wifi_path)
        .map_err(|e| ServiceError::InvalidArgs(format!("invalid device path: {e}")))?;
    let specific_obj = ObjectPath::try_from("/")
        .map_err(|e| ServiceError::InvalidArgs(format!("invalid root path: {e}")))?;

    nm.call_method(
        "AddAndActivateConnection",
        &(settings, dev_obj, specific_obj),
    )
    .await
    .map_err(|e| ServiceError::Dbus(format!("AddAndActivateConnection failed: {e}")))?;
    Ok(())
}
