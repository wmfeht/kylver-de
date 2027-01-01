// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};

use serde::{Deserialize, Serialize};
use tokio::sync::Mutex as AsyncMutex;
use zbus::zvariant::Value;
use zbus::{Connection, Proxy};

mod device_actions;
mod refresh;
mod stats;
mod vpn;
mod vpn_actions;
mod watcher;
mod wifi_actions;
pub use device_actions::{classify_wired_connect_error, validate_iface_name};
pub use stats::{compute_net_rates, read_iface_bytes};
pub use vpn::reconcile_vpn_connections;
pub use vpn_actions::resolve_vpn_connection;
pub use wifi_actions::{is_wifi_connection_type, resolve_saved_wifi_connection};

use crate::ServiceError;
use crate::io_host::{ProcessRunSpec, process_run};

const DEFAULT_NETWORK_CMD_TIMEOUT_MS: u64 = 30_000;

pub const NM_BUS_NAME: &str = "org.freedesktop.NetworkManager";
pub const NM_OBJECT_PATH: &str = "/org/freedesktop/NetworkManager";
pub const NM_INTERFACE: &str = "org.freedesktop.NetworkManager";
pub const NM_DEVICE_INTERFACE: &str = "org.freedesktop.NetworkManager.Device";
pub const NM_WIRED_INTERFACE: &str = "org.freedesktop.NetworkManager.Device.Wired";
pub const NM_WIRELESS_INTERFACE: &str = "org.freedesktop.NetworkManager.Device.Wireless";
pub const NM_AP_INTERFACE: &str = "org.freedesktop.NetworkManager.AccessPoint";
pub const NM_IP4CONFIG_INTERFACE: &str = "org.freedesktop.NetworkManager.IP4Config";
pub const NM_SETTINGS_PATH: &str = "/org/freedesktop/NetworkManager/Settings";
pub const NM_SETTINGS_INTERFACE: &str = "org.freedesktop.NetworkManager.Settings";
pub const NM_SETTINGS_CONNECTION_INTERFACE: &str =
    "org.freedesktop.NetworkManager.Settings.Connection";
pub const NM_ACTIVE_CONNECTION_INTERFACE: &str = "org.freedesktop.NetworkManager.Connection.Active";

pub const NM_ACTIVE_CONNECTION_STATE_UNKNOWN: u32 = 0;
pub const NM_ACTIVE_CONNECTION_STATE_ACTIVATING: u32 = 1;
pub const NM_ACTIVE_CONNECTION_STATE_ACTIVATED: u32 = 2;
pub const NM_ACTIVE_CONNECTION_STATE_DEACTIVATING: u32 = 3;
pub const NM_ACTIVE_CONNECTION_STATE_DEACTIVATED: u32 = 4;

pub const NM_DEVICE_STATE_UNKNOWN: u32 = 0;
pub const NM_DEVICE_STATE_UNMANAGED: u32 = 10;
pub const NM_DEVICE_STATE_UNAVAILABLE: u32 = 20;
pub const NM_DEVICE_STATE_DISCONNECTED: u32 = 30;
pub const NM_DEVICE_STATE_PREPARE: u32 = 40;
pub const NM_DEVICE_STATE_CONFIG: u32 = 50;
pub const NM_DEVICE_STATE_NEED_AUTH: u32 = 60;
pub const NM_DEVICE_STATE_IP_CONFIG: u32 = 70;
pub const NM_DEVICE_STATE_IP_CHECK: u32 = 80;
pub const NM_DEVICE_STATE_SECONDARIES: u32 = 90;
pub const NM_DEVICE_STATE_ACTIVATED: u32 = 100;
pub const NM_DEVICE_STATE_DEACTIVATING: u32 = 110;
pub const NM_DEVICE_STATE_FAILED: u32 = 120;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConnectivityState {
    #[default]
    Unknown,
    None,
    Portal,
    Limited,
    Full,
}

impl ConnectivityState {
    #[must_use]
    pub const fn from_nm_u32(val: u32) -> Self {
        match val {
            1 => Self::None,
            2 => Self::Portal,
            3 => Self::Limited,
            4 => Self::Full,
            _ => Self::Unknown,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NetworkKind {
    #[default]
    Disconnected,
    Ethernet,
    Wifi,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WifiAccessPoint {
    pub ssid: String,
    pub bssid: String,
    pub strength: u8,
    pub frequency_mhz: u32,
    pub band: String,
    pub secured: bool,
    pub active: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkDeviceInfo {
    pub object_path: String,
    pub iface: String,
    pub kind: NetworkKind,
    pub state: u32,
    pub connected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ipv4_address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed_mbps: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub carrier: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VpnConnection {
    pub uuid: String,
    pub name: String,
    pub vpn_type: String,
    pub active: bool,
    pub state: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_path: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedConnectionInfo {
    pub settings_path: String,
    pub uuid: String,
    pub name: String,
    pub conn_type: String,
    pub ssid: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveConnectionInfo {
    pub active_path: String,
    pub settings_path: Option<String>,
    pub uuid: String,
    pub name: String,
    pub conn_type: String,
    pub is_vpn: bool,
    pub state: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IfaceByteCounters {
    pub rx_bytes: u64,
    pub tx_bytes: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NetworkStats {
    pub iface: String,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub rx_bytes_per_sec: f64,
    pub tx_bytes_per_sec: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NetworkSnapshot {
    pub available: bool,
    pub wireless_enabled: bool,
    pub connectivity: ConnectivityState,
    pub active_kind: NetworkKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_iface: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_ssid: Option<String>,
    pub signal_strength: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ethernet_speed_mbps: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ipv4_address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway: Option<String>,
    pub devices: Vec<NetworkDeviceInfo>,
    pub access_points: Vec<WifiAccessPoint>,
    #[serde(default)]
    pub vpns: Vec<VpnConnection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_vpn: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stats: Option<NetworkStats>,
}

#[must_use]
pub const fn frequency_to_band(freq_mhz: u32) -> &'static str {
    match freq_mhz {
        2400..=2500 => "2.4ghz",
        5000..=5924 => "5ghz",
        5925..=7125 => "6ghz",
        _ => "unknown",
    }
}

pub async fn run_command_with_stdin(
    program: &str,
    args: &[String],
    stdin_secret: Option<&str>,
) -> Result<String, ServiceError> {
    let stdin_payload = stdin_secret.map(|secret| {
        if secret.ends_with('\n') {
            secret.to_owned()
        } else {
            format!("{secret}\n")
        }
    });

    let res = process_run(ProcessRunSpec {
        program: program.to_owned(),
        args: args.to_vec(),
        stdin: stdin_payload,
        timeout_ms: Some(DEFAULT_NETWORK_CMD_TIMEOUT_MS),
        cwd: None,
        env: BTreeMap::new(),
    })
    .await?;

    if res.timed_out {
        return Err(ServiceError::Dbus(format!(
            "{program} timed out after {DEFAULT_NETWORK_CMD_TIMEOUT_MS}ms"
        )));
    }
    if res.exit_code == 0 {
        Ok(res.stdout.trim().to_owned())
    } else {
        let stderr = res.stderr.trim();
        let stdout = res.stdout.trim();
        let msg = if !stderr.is_empty() { stderr } else { stdout };
        Err(ServiceError::Dbus(format!(
            "{program} failed (code {}): {msg}",
            res.exit_code
        )))
    }
}

#[must_use]
pub fn is_vpn_connection_type(conn_type: &str) -> bool {
    matches!(
        conn_type.trim().to_ascii_lowercase().as_str(),
        "vpn" | "wireguard"
    )
}

fn normalize_object_path(path: &str) -> Option<String> {
    let trimmed = path.trim();
    if trimmed.is_empty() || trimmed == "/" {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

type NetworkChangeCallback = Arc<dyn Fn(NetworkSnapshot) + Send + Sync>;

struct NetworkServiceInner {
    snapshot: RwLock<NetworkSnapshot>,
    saved_connections: RwLock<Vec<SavedConnectionInfo>>,
    connection: AsyncMutex<Option<Connection>>,
    on_change: RwLock<Option<NetworkChangeCallback>>,
    sys_net_root: PathBuf,
    last_sample: Mutex<Option<stats::LastSample>>,
}

#[derive(Clone)]
pub struct NetworkService {
    inner: Arc<NetworkServiceInner>,
}

impl NetworkService {
    #[must_use]
    pub fn offline() -> Self {
        Self::with_sys_net_root(PathBuf::from("/nonexistent/kylver-offline-sys-class-net"))
    }

    #[must_use]
    pub fn with_sys_net_root(sys_net_root: PathBuf) -> Self {
        Self {
            inner: Arc::new(NetworkServiceInner {
                snapshot: RwLock::new(NetworkSnapshot::default()),
                saved_connections: RwLock::new(Vec::new()),
                connection: AsyncMutex::new(None),
                on_change: RwLock::new(None),
                sys_net_root,
                last_sample: Mutex::new(None),
            }),
        }
    }

    #[must_use]
    pub fn snapshot(&self) -> NetworkSnapshot {
        self.inner
            .snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn set_snapshot(&self, snapshot: NetworkSnapshot) {
        *self
            .inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = snapshot;
    }

    pub async fn refresh(&self) -> Result<(), ServiceError> {
        let conn = self.connection().await?;
        self.refresh_from_dbus(&conn).await;
        Ok(())
    }

    async fn connection(&self) -> Result<Connection, ServiceError> {
        self.inner.connection.lock().await.clone().ok_or_else(|| {
            ServiceError::Dbus("NetworkManager system D-Bus not connected".to_owned())
        })
    }

    pub async fn request_scan(&self) -> Result<(), ServiceError> {
        let conn = self.connection().await?;
        let wifi_paths: Vec<String> = self
            .snapshot()
            .devices
            .into_iter()
            .filter(|d| d.kind == NetworkKind::Wifi)
            .map(|d| d.object_path)
            .collect();
        let empty_opts: HashMap<&str, Value<'_>> = HashMap::new();
        for path in wifi_paths {
            let proxy = Proxy::new(&conn, NM_BUS_NAME, path, NM_WIRELESS_INTERFACE)
                .await
                .map_err(|e| ServiceError::Dbus(e.to_string()))?;
            let _ = proxy
                .call_method("RequestScan", &(empty_opts.clone(),))
                .await;
        }
        Ok(())
    }

    pub async fn check_connectivity(&self) -> Result<ConnectivityState, ServiceError> {
        let conn = self.connection().await?;
        let nm = Proxy::new(&conn, NM_BUS_NAME, NM_OBJECT_PATH, NM_INTERFACE)
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        let reply = nm
            .call_method("CheckConnectivity", &())
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        let code: u32 = reply
            .body()
            .deserialize()
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        Ok(ConnectivityState::from_nm_u32(code))
    }

    pub async fn set_wireless_enabled(&self, enabled: bool) -> Result<(), ServiceError> {
        let conn = self.connection().await?;
        let nm = Proxy::new(&conn, NM_BUS_NAME, NM_OBJECT_PATH, NM_INTERFACE)
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        nm.set_property("WirelessEnabled", enabled)
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        Ok(())
    }

    pub async fn disconnect(&self, iface: Option<&str>) -> Result<(), ServiceError> {
        let snap = self.snapshot();
        let target_iface = iface
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(snap.active_iface.as_deref())
            .ok_or_else(|| ServiceError::InvalidArgs("no interface to disconnect".to_owned()))?;
        let dev = snap
            .devices
            .iter()
            .find(|d| d.iface == target_iface)
            .ok_or_else(|| {
                ServiceError::InvalidArgs(format!("unknown network interface: {target_iface}"))
            })?;
        let conn = self.connection().await?;
        let proxy = Proxy::new(
            &conn,
            NM_BUS_NAME,
            dev.object_path.as_str(),
            NM_DEVICE_INTERFACE,
        )
        .await
        .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        proxy
            .call_method("Disconnect", &())
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        self.refresh_from_dbus(&conn).await;
        Ok(())
    }

    pub async fn wifi_connect(
        &self,
        ssid: &str,
        password: Option<&str>,
    ) -> Result<(), ServiceError> {
        self.wifi_connect_profile(ssid, None, password).await
    }

    pub async fn wifi_forget(&self, ssid: &str) -> Result<String, ServiceError> {
        let trimmed = ssid.trim();
        if trimmed.is_empty() {
            return Err(ServiceError::InvalidArgs(
                "Wi-Fi SSID must not be empty".to_owned(),
            ));
        }
        let _conn = self.connection().await?;
        let args = vec![
            "connection".to_owned(),
            "delete".to_owned(),
            "id".to_owned(),
            trimmed.to_owned(),
        ];
        run_command_with_stdin("nmcli", &args, None).await
    }

    pub async fn connection_forget_uuid(&self, uuid: &str) -> Result<String, ServiceError> {
        let args = wifi_actions::build_nmcli_delete_uuid_args(uuid)?;
        let _conn = self.connection().await?;
        run_command_with_stdin("nmcli", &args, None).await
    }
}

#[cfg(test)]
mod tests;
