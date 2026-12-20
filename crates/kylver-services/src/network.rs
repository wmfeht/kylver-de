// SPDX-License-Identifier: MIT

//! NetworkManager D-Bus client (`org.freedesktop.NetworkManager`), `/sys/class/net` live rate
//! calculation, and native Wi-Fi and VPN connection management.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};

use serde::{Deserialize, Serialize};
use tokio::sync::Mutex as AsyncMutex;
use zbus::zvariant::{ObjectPath, Value};
use zbus::{Connection, Proxy};

mod refresh;
mod stats;
mod vpn;
mod vpn_actions;
mod watcher;
pub use stats::{compute_net_rates, read_iface_bytes};
pub use vpn::reconcile_vpn_connections;
pub use vpn_actions::resolve_vpn_connection;

use crate::ServiceError;
use crate::io_host::{ProcessRunSpec, process_run};

const DEFAULT_NETWORK_CMD_TIMEOUT_MS: u64 = 30_000;

/// NetworkManager well-known D-Bus service name.
pub const NM_BUS_NAME: &str = "org.freedesktop.NetworkManager";
/// NetworkManager root D-Bus object path.
pub const NM_OBJECT_PATH: &str = "/org/freedesktop/NetworkManager";
/// NetworkManager root D-Bus interface name.
pub const NM_INTERFACE: &str = "org.freedesktop.NetworkManager";
/// NetworkManager generic device D-Bus interface name.
pub const NM_DEVICE_INTERFACE: &str = "org.freedesktop.NetworkManager.Device";
/// NetworkManager wired Ethernet device interface name.
pub const NM_WIRED_INTERFACE: &str = "org.freedesktop.NetworkManager.Device.Wired";
/// NetworkManager wireless device interface name.
pub const NM_WIRELESS_INTERFACE: &str = "org.freedesktop.NetworkManager.Device.Wireless";
/// NetworkManager Wi-Fi access point interface name.
pub const NM_AP_INTERFACE: &str = "org.freedesktop.NetworkManager.AccessPoint";
/// NetworkManager IPv4 configuration interface name.
pub const NM_IP4CONFIG_INTERFACE: &str = "org.freedesktop.NetworkManager.IP4Config";
/// NetworkManager settings D-Bus object path.
pub const NM_SETTINGS_PATH: &str = "/org/freedesktop/NetworkManager/Settings";
/// NetworkManager settings D-Bus interface name.
pub const NM_SETTINGS_INTERFACE: &str = "org.freedesktop.NetworkManager.Settings";
/// NetworkManager saved connection settings D-Bus interface name.
pub const NM_SETTINGS_CONNECTION_INTERFACE: &str =
    "org.freedesktop.NetworkManager.Settings.Connection";
/// NetworkManager active connection D-Bus interface name.
pub const NM_ACTIVE_CONNECTION_INTERFACE: &str = "org.freedesktop.NetworkManager.Connection.Active";

/// `NMActiveConnectionState`: connection state is unknown or inactive.
pub const NM_ACTIVE_CONNECTION_STATE_UNKNOWN: u32 = 0;
/// `NMActiveConnectionState`: connection is currently activating.
pub const NM_ACTIVE_CONNECTION_STATE_ACTIVATING: u32 = 1;
/// `NMActiveConnectionState`: connection is activated and ready.
pub const NM_ACTIVE_CONNECTION_STATE_ACTIVATED: u32 = 2;
/// `NMActiveConnectionState`: connection is currently deactivating.
pub const NM_ACTIVE_CONNECTION_STATE_DEACTIVATING: u32 = 3;
/// `NMActiveConnectionState`: connection has been deactivated.
pub const NM_ACTIVE_CONNECTION_STATE_DEACTIVATED: u32 = 4;

/// NetworkManager connectivity status (`NMConnectivityState`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConnectivityState {
    /// Connectivity state has not been determined.
    #[default]
    Unknown,
    /// Host is not connected to any network.
    None,
    /// Host is behind a captive portal.
    Portal,
    /// Host is connected to a network without full Internet reachability.
    Limited,
    /// Host has full Internet connectivity.
    Full,
}

impl ConnectivityState {
    /// Converts NetworkManager's `u32` connectivity enum (`0..=4`).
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

/// Primary active link transport kind.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NetworkKind {
    /// No active Ethernet or Wi-Fi connection.
    #[default]
    Disconnected,
    /// Active wired Ethernet link.
    Ethernet,
    /// Active wireless Wi-Fi link.
    Wifi,
}

/// Discovered Wi-Fi access point from NetworkManager.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WifiAccessPoint {
    /// Network SSID.
    pub ssid: String,
    /// Access point BSSID (`XX:XX:XX:XX:XX:XX`).
    pub bssid: String,
    /// Signal strength percentage (`0..=100`).
    pub strength: u8,
    /// Channel center frequency in MHz.
    pub frequency_mhz: u32,
    /// Classified radio band (`"2.4ghz"`, `"5ghz"`, `"6ghz"`, or `"unknown"`).
    pub band: String,
    /// Whether WPA/WPA2/WPA3/WEP security flags are advertised.
    pub secured: bool,
    /// Whether this access point is currently active.
    pub active: bool,
}

/// Summary of a NetworkManager network device.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkDeviceInfo {
    /// NetworkManager D-Bus object path for the device.
    pub object_path: String,
    /// Linux network interface name (e.g. `"eth0"`, `"wlan0"`).
    pub iface: String,
    /// Device transport kind.
    pub kind: NetworkKind,
    /// Raw NetworkManager `NMDeviceState` numeric code (`100` == activated).
    pub state: u32,
    /// Whether the device is in `NM_DEVICE_STATE_ACTIVATED`.
    pub connected: bool,
    /// Primary IPv4 address if configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ipv4_address: Option<String>,
    /// Default IPv4 gateway if configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway: Option<String>,
    /// Negotiated wired link speed in Mbps (Ethernet devices only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed_mbps: Option<u32>,
}

/// Saved or active NetworkManager VPN connection (`vpn` or `wireguard`).
///
/// Follows standard NetworkManager `NMActiveConnectionState` semantics:
/// - `state == NM_ACTIVE_CONNECTION_STATE_ACTIVATED` (`2`) sets `active = true`.
/// - `state == NM_ACTIVE_CONNECTION_STATE_ACTIVATING` (`1`) and
///   `state == NM_ACTIVE_CONNECTION_STATE_DEACTIVATING` (`3`) keep `active = false` while
///   preserving `state` and `active_path` so callers can display transition state or cancel it.
/// - Inactive profiles report `active = false`, `state = 0`, and `active_path = None`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VpnConnection {
    /// Stable NetworkManager connection UUID.
    pub uuid: String,
    /// Human-readable NetworkManager connection profile name (`connection.id`).
    pub name: String,
    /// Connection profile type (`"vpn"` or `"wireguard"`).
    pub vpn_type: String,
    /// Whether this VPN connection is fully activated (`state == NM_ACTIVE_CONNECTION_STATE_ACTIVATED`).
    pub active: bool,
    /// Raw NetworkManager `NMActiveConnectionState` numeric code
    /// (`0` = unknown/inactive, `1` = activating, `2` = activated, `3` = deactivating).
    pub state: u32,
    /// NetworkManager `Settings.Connection` D-Bus object path for this profile, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings_path: Option<String>,
    /// NetworkManager `Connection.Active` D-Bus object path while active or transitioning.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_path: Option<String>,
}

/// Raw saved connection metadata extracted from `NetworkManager.Settings.Connection::GetSettings`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedConnectionInfo {
    /// NetworkManager `Settings.Connection` D-Bus object path.
    pub settings_path: String,
    /// NetworkManager connection UUID (`connection.uuid`).
    pub uuid: String,
    /// Human-readable profile name (`connection.id`).
    pub name: String,
    /// NetworkManager connection type (`connection.type`, e.g. `"vpn"`, `"wireguard"`, `"802-11-wireless"`).
    pub conn_type: String,
}

/// Raw active connection metadata extracted from `NetworkManager.Connection.Active` properties.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveConnectionInfo {
    /// NetworkManager `Connection.Active` D-Bus object path.
    pub active_path: String,
    /// Backing `Settings.Connection` D-Bus object path (`Connection` property), if available.
    pub settings_path: Option<String>,
    /// NetworkManager connection UUID (`Uuid` property).
    pub uuid: String,
    /// Human-readable connection name (`Id` property).
    pub name: String,
    /// NetworkManager connection type (`Type` property).
    pub conn_type: String,
    /// NetworkManager `Vpn` boolean property (`true` for plugin VPNs; typically `false` for WireGuard).
    pub is_vpn: bool,
    /// Raw `NMActiveConnectionState` (`0..=4`).
    pub state: u32,
}

/// Raw byte counters read from `/sys/class/net/<iface>/statistics/{rx,tx}_bytes`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IfaceByteCounters {
    /// Cumulative received bytes.
    pub rx_bytes: u64,
    /// Cumulative transmitted bytes.
    pub tx_bytes: u64,
}

/// Live interface throughput rates and cumulative totals.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NetworkStats {
    /// Linux network interface name.
    pub iface: String,
    /// Cumulative received bytes.
    pub rx_bytes: u64,
    /// Cumulative transmitted bytes.
    pub tx_bytes: u64,
    /// Instantaneous receive throughput in bytes per second.
    pub rx_bytes_per_sec: f64,
    /// Instantaneous transmit throughput in bytes per second.
    pub tx_bytes_per_sec: f64,
}

/// Reactive network state exposed through [`crate::ShellSnapshot`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NetworkSnapshot {
    /// Whether NetworkManager is reachable on system D-Bus.
    pub available: bool,
    /// Whether Wi-Fi radios are software-enabled.
    pub wireless_enabled: bool,
    /// Aggregate Internet connectivity state.
    pub connectivity: ConnectivityState,
    /// Active primary link kind (prefers Ethernet over Wi-Fi).
    pub active_kind: NetworkKind,
    /// Active primary interface name, if connected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_iface: Option<String>,
    /// Active Wi-Fi SSID, if connected over Wi-Fi.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_ssid: Option<String>,
    /// Active Wi-Fi signal strength (`0..=100`).
    pub signal_strength: u8,
    /// Active Ethernet speed in Mbps, if wired.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ethernet_speed_mbps: Option<u32>,
    /// Primary IPv4 address, if assigned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ipv4_address: Option<String>,
    /// Default IPv4 gateway, if assigned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway: Option<String>,
    /// Discovered Ethernet and Wi-Fi devices.
    pub devices: Vec<NetworkDeviceInfo>,
    /// Deduplicated, signal-sorted Wi-Fi access points.
    pub access_points: Vec<WifiAccessPoint>,
    /// Saved and active VPN connections (`vpn` and `wireguard`), deterministically sorted
    /// with activated profiles first, then transitioning, then inactive, then alphabetically.
    #[serde(default)]
    pub vpns: Vec<VpnConnection>,
    /// Display name of the first activated (`state == NM_ACTIVE_CONNECTION_STATE_ACTIVATED`) VPN
    /// connection, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_vpn: Option<String>,
    /// Latest sampled RX/TX throughput statistics, if available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stats: Option<NetworkStats>,
}

/// Classifies a Wi-Fi channel frequency in MHz into `"2.4ghz"`, `"5ghz"`, or `"6ghz"`.
#[must_use]
pub const fn frequency_to_band(freq_mhz: u32) -> &'static str {
    match freq_mhz {
        2400..=2500 => "2.4ghz",
        5000..=5924 => "5ghz",
        5925..=7125 => "6ghz",
        _ => "unknown",
    }
}

/// Runs `program` with `args`, optionally piping `stdin_secret` over stdin (never in argv),
/// enforcing `.kill_on_drop(true)` and a bounded timeout.
///
/// # Errors
/// Returns [`ServiceError`] if spawning fails, the command times out, or it exits non-zero.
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

/// Returns `true` when `conn_type` identifies a NetworkManager VPN profile (`"vpn"` or `"wireguard"`).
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
    connection: AsyncMutex<Option<Connection>>,
    on_change: RwLock<Option<NetworkChangeCallback>>,
    sys_net_root: PathBuf,
    last_sample: Mutex<Option<stats::LastSample>>,
}

/// Reactive NetworkManager D-Bus & `/sys/class/net` throughput service.
#[derive(Clone)]
pub struct NetworkService {
    inner: Arc<NetworkServiceInner>,
}

impl NetworkService {
    /// Creates an offline [`NetworkService`] without probing system D-Bus.
    #[must_use]
    pub fn offline() -> Self {
        Self::with_sys_net_root(PathBuf::from("/sys/class/net"))
    }

    /// Creates an offline [`NetworkService`] rooted at an explicit `sys_net_root` for tests.
    #[must_use]
    pub fn with_sys_net_root(sys_net_root: PathBuf) -> Self {
        Self {
            inner: Arc::new(NetworkServiceInner {
                snapshot: RwLock::new(NetworkSnapshot::default()),
                connection: AsyncMutex::new(None),
                on_change: RwLock::new(None),
                sys_net_root,
                last_sample: Mutex::new(None),
            }),
        }
    }

    /// Returns a cloned copy of the latest [`NetworkSnapshot`].
    #[must_use]
    pub fn snapshot(&self) -> NetworkSnapshot {
        self.inner
            .snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Replaces the in-memory snapshot directly (useful for headless tests).
    pub fn set_snapshot(&self, snapshot: NetworkSnapshot) {
        *self
            .inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = snapshot;
    }

    /// Forces an immediate NetworkManager D-Bus refresh and notifies listeners if state changed.
    ///
    /// # Errors
    /// Returns [`ServiceError::Dbus`] if system D-Bus is not connected.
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

    /// Triggers `RequestScan` on all Wi-Fi devices.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if system D-Bus is unavailable.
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

    /// Invokes `org.freedesktop.NetworkManager.CheckConnectivity`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if system D-Bus is unavailable or the call fails.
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

    /// Enables or disables the Wi-Fi radio (`WirelessEnabled` property).
    ///
    /// # Errors
    /// Returns [`ServiceError`] if system D-Bus is unavailable or rejects the change.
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

    /// Disconnects a network device by interface name (or the currently active interface).
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the device is not found or D-Bus rejects the call.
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
        Ok(())
    }

    /// Connects to a Wi-Fi network natively over NetworkManager D-Bus (`AddAndActivateConnection`)
    /// so passphrases are never placed in process command-line arguments.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if `ssid` is empty, no Wi-Fi device is available, or D-Bus fails.
    pub async fn wifi_connect(
        &self,
        ssid: &str,
        password: Option<&str>,
    ) -> Result<(), ServiceError> {
        let trimmed = ssid.trim();
        if trimmed.is_empty() {
            return Err(ServiceError::InvalidArgs(
                "Wi-Fi SSID must not be empty".to_owned(),
            ));
        }
        let wifi_path = self
            .snapshot()
            .devices
            .into_iter()
            .find(|d| d.kind == NetworkKind::Wifi)
            .map(|d| d.object_path)
            .ok_or_else(|| ServiceError::Dbus("no Wi-Fi device available".to_owned()))?;

        let conn = self.connection().await?;
        let nm = Proxy::new(&conn, NM_BUS_NAME, NM_OBJECT_PATH, NM_INTERFACE)
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;

        let mut settings: HashMap<&str, HashMap<&str, Value<'_>>> = HashMap::new();
        let mut conn_section: HashMap<&str, Value<'_>> = HashMap::new();
        conn_section.insert("type", Value::from("802-11-wireless"));
        conn_section.insert("id", Value::from(trimmed));
        settings.insert("connection", conn_section);

        let mut wifi_section: HashMap<&str, Value<'_>> = HashMap::new();
        wifi_section.insert("ssid", Value::from(trimmed.as_bytes().to_vec()));
        wifi_section.insert("mode", Value::from("infrastructure"));
        settings.insert("802-11-wireless", wifi_section);

        if let Some(psk) = password.filter(|s| !s.is_empty()) {
            let mut sec_section: HashMap<&str, Value<'_>> = HashMap::new();
            sec_section.insert("key-mgmt", Value::from("wpa-psk"));
            sec_section.insert("psk", Value::from(psk));
            settings.insert("802-11-wireless-security", sec_section);
        }

        let dev_obj = ObjectPath::try_from(wifi_path.as_str())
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

    /// Forgets a saved Wi-Fi connection profile via standard `nmcli connection delete <ssid>`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if `ssid` is empty or `nmcli` fails.
    pub async fn wifi_forget(&self, ssid: &str) -> Result<String, ServiceError> {
        let trimmed = ssid.trim();
        if trimmed.is_empty() {
            return Err(ServiceError::InvalidArgs(
                "Wi-Fi SSID must not be empty".to_owned(),
            ));
        }
        let args = vec![
            "connection".to_owned(),
            "delete".to_owned(),
            "id".to_owned(),
            trimmed.to_owned(),
        ];
        run_command_with_stdin("nmcli", &args, None).await
    }
}

#[cfg(test)]
mod tests;
