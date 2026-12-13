//! NetworkManager D-Bus client (`org.freedesktop.NetworkManager`), `/sys/class/net` live rate
//! calculation, and native Wi-Fi and VPN connection management.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex as AsyncMutex;
use zbus::fdo::PropertiesProxy;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};
use zbus::{Connection, MatchRule, MessageStream, Proxy};

use crate::ServiceError;
use crate::io_host::{ProcessRunSpec, process_run};

const DEFAULT_NETWORK_CMD_TIMEOUT_MS: u64 = 30_000;
const MAX_VPN_UUID_LEN: usize = 128;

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

const NM_DEVICE_TYPE_ETHERNET: u32 = 1;
const NM_DEVICE_TYPE_WIFI: u32 = 2;
const NM_DEVICE_STATE_ACTIVATED: u32 = 100;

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

/// Reads cumulative RX/TX byte counters from `<sys_net_root>/<iface>/statistics/{rx,tx}_bytes`.
///
/// # Errors
/// Returns [`ServiceError::Io`] or [`ServiceError::InvalidArgs`] if the interface or stat files
/// cannot be read or parsed.
pub fn read_iface_bytes(
    sys_net_root: &Path,
    iface: &str,
) -> Result<IfaceByteCounters, ServiceError> {
    let trimmed = iface.trim();
    if trimmed.is_empty() || trimmed.contains('/') || trimmed.contains("..") {
        return Err(ServiceError::InvalidArgs(format!(
            "invalid network interface name: {iface}"
        )));
    }
    let stats_dir = sys_net_root.join(trimmed).join("statistics");
    let rx_raw = fs::read_to_string(stats_dir.join("rx_bytes"))?;
    let tx_raw = fs::read_to_string(stats_dir.join("tx_bytes"))?;
    let rx_bytes = rx_raw
        .trim()
        .parse::<u64>()
        .map_err(|e| ServiceError::InvalidArgs(format!("invalid rx_bytes: {e}")))?;
    let tx_bytes = tx_raw
        .trim()
        .parse::<u64>()
        .map_err(|e| ServiceError::InvalidArgs(format!("invalid tx_bytes: {e}")))?;
    Ok(IfaceByteCounters { rx_bytes, tx_bytes })
}

/// Computes live RX/TX byte rates between two counter snapshots taken `elapsed_secs` apart.
#[must_use]
pub fn compute_net_rates(
    iface: &str,
    prev: IfaceByteCounters,
    curr: IfaceByteCounters,
    elapsed_secs: f64,
) -> NetworkStats {
    let (rx_rate, tx_rate) = if elapsed_secs > 0.0 && elapsed_secs.is_finite() {
        let rx_delta = curr.rx_bytes.saturating_sub(prev.rx_bytes);
        let tx_delta = curr.tx_bytes.saturating_sub(prev.tx_bytes);
        (
            rx_delta as f64 / elapsed_secs,
            tx_delta as f64 / elapsed_secs,
        )
    } else {
        (0.0, 0.0)
    };
    NetworkStats {
        iface: iface.to_owned(),
        rx_bytes: curr.rx_bytes,
        tx_bytes: curr.tx_bytes,
        rx_bytes_per_sec: rx_rate,
        tx_bytes_per_sec: tx_rate,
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

fn normalize_vpn_type(conn_type: &str) -> String {
    if conn_type.trim().eq_ignore_ascii_case("wireguard") {
        "wireguard".to_owned()
    } else {
        "vpn".to_owned()
    }
}

fn normalize_object_path(path: &str) -> Option<String> {
    let trimmed = path.trim();
    if trimmed.is_empty() || trimmed == "/" {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

const fn vpn_state_sort_rank(state: u32) -> u8 {
    match state {
        NM_ACTIVE_CONNECTION_STATE_ACTIVATED => 0,
        NM_ACTIVE_CONNECTION_STATE_ACTIVATING => 1,
        NM_ACTIVE_CONNECTION_STATE_DEACTIVATING => 2,
        _ => 3,
    }
}

/// Reconciles NetworkManager saved connection profiles and active connections into a
/// deterministically sorted list of [`VpnConnection`] entries and the active VPN display name.
///
/// Rules:
/// - Saved connections are filtered to `connection.type` in `{"vpn", "wireguard"}` (ignoring
///   `802-11-wireless`, `802-3-ethernet`, `loopback`, `bridge`, etc.).
/// - Active connections matching a saved VPN UUID, having `Type` in `{"vpn", "wireguard"}`, or
///   reporting `Vpn == true` are cross-referenced to populate `active`, `state`, and `active_path`
///   (and also surface active VPNs missing from `ListConnections`).
/// - `active` is `true` strictly when `state == NM_ACTIVE_CONNECTION_STATE_ACTIVATED` (`2`);
///   `activating` (`1`) and `deactivating` (`3`) preserve `state` and `active_path` with
///   `active = false`. `deactivated` (`4`) entries are treated as inactive.
/// - Sorting order: activated (`2`) -> activating (`1`) -> deactivating (`3`) -> inactive (`0`),
///   then case-insensitive alphabetical by `name`, then exact `name`, then `uuid` tie-breaker.
/// - `active_vpn` is the `name` of the first activated (`active == true`) VPN, or `None` if no VPN
///   is currently activated.
#[must_use]
pub fn reconcile_vpn_connections(
    saved: &[SavedConnectionInfo],
    active: &[ActiveConnectionInfo],
) -> (Vec<VpnConnection>, Option<String>) {
    let mut by_uuid: HashMap<String, VpnConnection> = HashMap::new();

    for entry in saved {
        if !is_vpn_connection_type(&entry.conn_type) {
            continue;
        }
        let uuid = entry.uuid.trim();
        if uuid.is_empty() {
            continue;
        }
        let name = {
            let trimmed = entry.name.trim();
            if trimmed.is_empty() {
                uuid.to_owned()
            } else {
                trimmed.to_owned()
            }
        };
        let settings_path = normalize_object_path(&entry.settings_path);
        let vpn_type = normalize_vpn_type(&entry.conn_type);

        by_uuid
            .entry(uuid.to_owned())
            .and_modify(|existing| {
                if existing.settings_path.is_none() {
                    existing.settings_path = settings_path.clone();
                }
            })
            .or_insert(VpnConnection {
                uuid: uuid.to_owned(),
                name,
                vpn_type,
                active: false,
                state: NM_ACTIVE_CONNECTION_STATE_UNKNOWN,
                settings_path,
                active_path: None,
            });
    }

    for act in active {
        if act.state == NM_ACTIVE_CONNECTION_STATE_DEACTIVATED {
            continue;
        }
        let uuid = act.uuid.trim();
        if uuid.is_empty() {
            continue;
        }
        let known_vpn = by_uuid.contains_key(uuid);
        if !known_vpn && !is_vpn_connection_type(&act.conn_type) && !act.is_vpn {
            continue;
        }

        let active_path = normalize_object_path(&act.active_path);
        let settings_path = act.settings_path.as_deref().and_then(normalize_object_path);
        let is_activated = act.state == NM_ACTIVE_CONNECTION_STATE_ACTIVATED;

        if let Some(existing) = by_uuid.get_mut(uuid) {
            let incoming_rank = vpn_state_sort_rank(act.state);
            let current_rank = vpn_state_sort_rank(existing.state);
            let should_replace = incoming_rank < current_rank
                || (incoming_rank == current_rank
                    && existing.active_path.is_none()
                    && active_path.is_some());
            if should_replace {
                existing.state = act.state;
                existing.active = is_activated;
                existing.active_path = active_path;
            }
            if existing.settings_path.is_none() {
                existing.settings_path = settings_path;
            }
        } else {
            let name = {
                let trimmed = act.name.trim();
                if trimmed.is_empty() {
                    uuid.to_owned()
                } else {
                    trimmed.to_owned()
                }
            };
            let vpn_type = normalize_vpn_type(&act.conn_type);
            by_uuid.insert(
                uuid.to_owned(),
                VpnConnection {
                    uuid: uuid.to_owned(),
                    name,
                    vpn_type,
                    active: is_activated,
                    state: act.state,
                    settings_path,
                    active_path,
                },
            );
        }
    }

    let mut vpns: Vec<VpnConnection> = by_uuid.into_values().collect();
    vpns.sort_by(|a, b| {
        vpn_state_sort_rank(a.state)
            .cmp(&vpn_state_sort_rank(b.state))
            .then_with(|| {
                a.name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase())
            })
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.uuid.cmp(&b.uuid))
    });

    let active_vpn = vpns.iter().find(|v| v.active).map(|v| v.name.clone());
    (vpns, active_vpn)
}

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

fn validate_nmcli_uuid(uuid: &str) -> Result<&str, ServiceError> {
    let trimmed = uuid.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_VPN_UUID_LEN
        || trimmed.starts_with('-')
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(ServiceError::InvalidArgs(format!(
            "invalid VPN UUID for nmcli fallback: {trimmed}"
        )));
    }
    Ok(trimmed)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NmcliVpnAction {
    Up,
    Down,
}

impl NmcliVpnAction {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Up => "up",
            Self::Down => "down",
        }
    }
}

fn build_nmcli_vpn_args(action: NmcliVpnAction, uuid: &str) -> Result<Vec<String>, ServiceError> {
    let safe_uuid = validate_nmcli_uuid(uuid)?;
    Ok(vec![
        "connection".to_owned(),
        action.as_str().to_owned(),
        "uuid".to_owned(),
        safe_uuid.to_owned(),
    ])
}

fn is_dbus_auth_error(err_msg: &str) -> bool {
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

type NetworkChangeCallback = Arc<dyn Fn(NetworkSnapshot) + Send + Sync>;

struct LastSample {
    iface: String,
    counters: IfaceByteCounters,
    at: Instant,
}

struct NetworkServiceInner {
    snapshot: RwLock<NetworkSnapshot>,
    connection: AsyncMutex<Option<Connection>>,
    on_change: RwLock<Option<NetworkChangeCallback>>,
    sys_net_root: PathBuf,
    last_sample: Mutex<Option<LastSample>>,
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

    /// Samples `/sys/class/net/<iface>/statistics/{rx,tx}_bytes` for the specified (or currently
    /// active) interface and computes live RX/TX rates since the previous sample.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if no interface is active or the sysfs counters cannot be read.
    pub fn sample_stats(&self, iface_override: Option<&str>) -> Result<NetworkStats, ServiceError> {
        let iface = match iface_override.map(str::trim).filter(|s| !s.is_empty()) {
            Some(name) => name.to_owned(),
            None => self.snapshot().active_iface.ok_or_else(|| {
                ServiceError::InvalidArgs("no active network interface".to_owned())
            })?,
        };
        let curr = read_iface_bytes(&self.inner.sys_net_root, &iface)?;
        let now = Instant::now();
        let stats = {
            let mut guard = self
                .inner
                .last_sample
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let computed = match guard.as_ref() {
                Some(prev) if prev.iface == iface => {
                    let elapsed = now.saturating_duration_since(prev.at).as_secs_f64();
                    compute_net_rates(&iface, prev.counters, curr, elapsed)
                }
                _ => compute_net_rates(&iface, curr, curr, 0.0),
            };
            *guard = Some(LastSample {
                iface,
                counters: curr,
                at: now,
            });
            computed
        };
        self.inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .stats = Some(stats.clone());
        Ok(stats)
    }

    /// Starts the async system D-Bus NetworkManager watcher on `rt`.
    ///
    /// Subscribes to NetworkManager `PropertiesChanged` (including `ActiveConnections`),
    /// `StateChanged`, `Settings.NewConnection`, `Settings.ConnectionRemoved`, and
    /// `Connection.Active.StateChanged` signals so Wi-Fi, Ethernet, and VPN state update
    /// reactively without polling loops.
    pub fn start(
        &self,
        rt: &tokio::runtime::Handle,
        running: Arc<AtomicBool>,
        on_change: impl Fn(NetworkSnapshot) + Send + Sync + 'static,
    ) -> tokio::task::JoinHandle<()> {
        let service = self.clone();
        let on_change: NetworkChangeCallback = Arc::new(on_change);
        rt.spawn(async move {
            let conn = match Connection::system().await {
                Ok(c) => c,
                Err(err) => {
                    tracing::debug!(error = %err, "system D-Bus unavailable; network service offline");
                    return;
                }
            };
            *service.inner.connection.lock().await = Some(conn.clone());
            *service
                .inner
                .on_change
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::clone(&on_change));

            service.refresh_from_dbus(&conn).await;

            let built_props = match PropertiesProxy::builder(&conn)
                .destination(NM_BUS_NAME)
                .ok()
                .and_then(|b| b.path(NM_OBJECT_PATH).ok())
            {
                Some(b) => b.build().await.ok(),
                None => None,
            };
            let mut props_stream = match &built_props {
                Some(p) => p.receive_properties_changed().await.ok(),
                None => None,
            };

            let nm_proxy = Proxy::new(&conn, NM_BUS_NAME, NM_OBJECT_PATH, NM_INTERFACE)
                .await
                .ok();
            let mut state_stream = match &nm_proxy {
                Some(p) => p.receive_signal("StateChanged").await.ok(),
                None => None,
            };

            let settings_proxy =
                Proxy::new(&conn, NM_BUS_NAME, NM_SETTINGS_PATH, NM_SETTINGS_INTERFACE)
                    .await
                    .ok();
            let mut settings_new_stream = match &settings_proxy {
                Some(p) => p.receive_signal("NewConnection").await.ok(),
                None => None,
            };
            let mut settings_removed_stream = match &settings_proxy {
                Some(p) => p.receive_signal("ConnectionRemoved").await.ok(),
                None => None,
            };

            let mut active_state_stream = match MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .sender(NM_BUS_NAME)
                .and_then(|b| b.interface(NM_ACTIVE_CONNECTION_INTERFACE))
                .and_then(|b| b.member("StateChanged"))
                .and_then(|b| b.path_namespace("/org/freedesktop/NetworkManager/ActiveConnection"))
            {
                Ok(builder) => MessageStream::for_match_rule(builder.build(), &conn, Some(64))
                    .await
                    .ok(),
                Err(_) => None,
            };

            let had_streams = props_stream.is_some()
                || state_stream.is_some()
                || settings_new_stream.is_some()
                || settings_removed_stream.is_some()
                || active_state_stream.is_some();

            while running.load(Ordering::Acquire) {
                if had_streams
                    && props_stream.is_none()
                    && state_stream.is_none()
                    && settings_new_stream.is_none()
                    && settings_removed_stream.is_none()
                    && active_state_stream.is_none()
                {
                    tracing::debug!("all NetworkManager D-Bus streams closed; exiting watcher");
                    break;
                }
                tokio::select! {
                    sig_opt = async {
                        match props_stream.as_mut() {
                            Some(s) => s.next().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        match sig_opt {
                            Some(_) => {
                                service.refresh_from_dbus(&conn).await;
                            }
                            None => {
                                props_stream = None;
                            }
                        }
                    }
                    sig_opt = async {
                        match state_stream.as_mut() {
                            Some(s) => s.next().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        match sig_opt {
                            Some(_) => {
                                service.refresh_from_dbus(&conn).await;
                            }
                            None => {
                                state_stream = None;
                            }
                        }
                    }
                    sig_opt = async {
                        match settings_new_stream.as_mut() {
                            Some(s) => s.next().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        match sig_opt {
                            Some(_) => {
                                service.refresh_from_dbus(&conn).await;
                            }
                            None => {
                                settings_new_stream = None;
                            }
                        }
                    }
                    sig_opt = async {
                        match settings_removed_stream.as_mut() {
                            Some(s) => s.next().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        match sig_opt {
                            Some(_) => {
                                service.refresh_from_dbus(&conn).await;
                            }
                            None => {
                                settings_removed_stream = None;
                            }
                        }
                    }
                    sig_opt = async {
                        match active_state_stream.as_mut() {
                            Some(s) => s.next().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        match sig_opt {
                            Some(Ok(_)) => {
                                service.refresh_from_dbus(&conn).await;
                            }
                            Some(Err(err)) => {
                                tracing::debug!(
                                    error = %err,
                                    "NetworkManager active connection signal stream error"
                                );
                            }
                            None => {
                                active_state_stream = None;
                            }
                        }
                    }
                    () = tokio::time::sleep(Duration::from_secs(30)) => {
                        if running.load(Ordering::Acquire) {
                            service.refresh_from_dbus(&conn).await;
                        }
                    }
                }
            }
            *service.inner.connection.lock().await = None;
            *service
                .inner
                .on_change
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        })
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

    async fn refresh_from_dbus(&self, conn: &Connection) {
        let Ok(nm) = Proxy::new(conn, NM_BUS_NAME, NM_OBJECT_PATH, NM_INTERFACE).await else {
            return;
        };
        let wireless_res = nm.get_property::<bool>("WirelessEnabled").await;
        let connectivity_res = nm.get_property::<u32>("Connectivity").await;
        let devices_res = nm.get_property::<Vec<OwnedObjectPath>>("Devices").await;
        let active_conns_res = nm
            .get_property::<Vec<OwnedObjectPath>>("ActiveConnections")
            .await;

        let available = wireless_res.is_ok()
            || connectivity_res.is_ok()
            || devices_res.is_ok()
            || active_conns_res.is_ok();
        if !available {
            return;
        }
        let wireless_enabled = wireless_res.unwrap_or(false);
        let connectivity = connectivity_res
            .map(ConnectivityState::from_nm_u32)
            .unwrap_or(ConnectivityState::Unknown);
        let device_paths = devices_res.unwrap_or_default();
        let active_conn_paths = active_conns_res.unwrap_or_default();

        let mut devices = Vec::new();
        let mut access_points = Vec::new();
        let mut active_ssid: Option<String> = None;
        let mut signal_strength: u8 = 0;

        for path in device_paths {
            let path_str = path.to_string();
            let Ok(dev_proxy) =
                Proxy::new(conn, NM_BUS_NAME, path_str.as_str(), NM_DEVICE_INTERFACE).await
            else {
                continue;
            };
            let dev_type = dev_proxy
                .get_property::<u32>("DeviceType")
                .await
                .unwrap_or(0);
            let kind = match dev_type {
                NM_DEVICE_TYPE_ETHERNET => NetworkKind::Ethernet,
                NM_DEVICE_TYPE_WIFI => NetworkKind::Wifi,
                _ => continue,
            };
            let iface = dev_proxy
                .get_property::<String>("Interface")
                .await
                .unwrap_or_default();
            let state = dev_proxy.get_property::<u32>("State").await.unwrap_or(0);
            let connected = state == NM_DEVICE_STATE_ACTIVATED;

            let (ipv4_address, gateway) =
                match dev_proxy.get_property::<OwnedObjectPath>("Ip4Config").await {
                    Ok(ip4_path) if ip4_path.as_str() != "/" => {
                        fetch_ip4_info(conn, ip4_path.as_str()).await
                    }
                    _ => (None, None),
                };

            let speed_mbps = if kind == NetworkKind::Ethernet {
                match Proxy::new(conn, NM_BUS_NAME, path_str.as_str(), NM_WIRED_INTERFACE).await {
                    Ok(wired) => wired
                        .get_property::<u32>("Speed")
                        .await
                        .ok()
                        .filter(|s| *s > 0),
                    Err(_) => None,
                }
            } else {
                None
            };

            if kind == NetworkKind::Wifi
                && let Ok(wifi) =
                    Proxy::new(conn, NM_BUS_NAME, path_str.as_str(), NM_WIRELESS_INTERFACE).await
            {
                let active_ap_path = wifi
                    .get_property::<OwnedObjectPath>("ActiveAccessPoint")
                    .await
                    .ok()
                    .map(|p| p.to_string())
                    .filter(|p| p != "/");

                let ap_paths = wifi
                    .get_property::<Vec<OwnedObjectPath>>("AccessPoints")
                    .await
                    .unwrap_or_default();
                let mut by_ssid: HashMap<String, WifiAccessPoint> = HashMap::new();
                for ap_path in ap_paths {
                    let ap_str = ap_path.to_string();
                    if let Some(ap) =
                        fetch_access_point(conn, &ap_str, active_ap_path.as_deref()).await
                    {
                        if ap.active {
                            active_ssid = Some(ap.ssid.clone());
                            signal_strength = ap.strength;
                        }
                        by_ssid
                            .entry(ap.ssid.clone())
                            .and_modify(|existing| {
                                if ap.active
                                    || (!existing.active && ap.strength > existing.strength)
                                {
                                    *existing = ap.clone();
                                }
                            })
                            .or_insert(ap);
                    }
                }
                let mut list: Vec<WifiAccessPoint> = by_ssid.into_values().collect();
                list.sort_by(|a, b| {
                    b.active
                        .cmp(&a.active)
                        .then_with(|| b.strength.cmp(&a.strength))
                        .then_with(|| a.ssid.cmp(&b.ssid))
                });
                access_points = list;
            }

            devices.push(NetworkDeviceInfo {
                object_path: path_str,
                iface,
                kind,
                state,
                connected,
                ipv4_address,
                gateway,
                speed_mbps,
            });
        }

        let saved_conns = fetch_saved_connections(conn).await;
        let active_conns = fetch_active_connections(conn, &active_conn_paths).await;
        let (vpns, active_vpn) = reconcile_vpn_connections(&saved_conns, &active_conns);

        let primary = devices
            .iter()
            .find(|d| d.connected && d.kind == NetworkKind::Ethernet)
            .or_else(|| {
                devices
                    .iter()
                    .find(|d| d.connected && d.kind == NetworkKind::Wifi)
            });

        let (active_kind, active_iface, ethernet_speed_mbps, ipv4_address, gateway) = match primary
        {
            Some(dev) => (
                dev.kind,
                Some(dev.iface.clone()),
                dev.speed_mbps,
                dev.ipv4_address.clone(),
                dev.gateway.clone(),
            ),
            None => (NetworkKind::Disconnected, None, None, None, None),
        };

        let existing_stats = self.snapshot().stats;
        let next = NetworkSnapshot {
            available: true,
            wireless_enabled,
            connectivity,
            active_kind,
            active_iface,
            active_ssid,
            signal_strength,
            ethernet_speed_mbps,
            ipv4_address,
            gateway,
            devices,
            access_points,
            vpns,
            active_vpn,
            stats: existing_stats,
        };

        let changed = {
            let mut guard = self
                .inner
                .snapshot
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if *guard != next {
                *guard = next.clone();
                true
            } else {
                false
            }
        };
        if changed {
            let callback = self
                .inner
                .on_change
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            if let Some(cb) = callback {
                cb(next);
            }
        }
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

        let mut use_nmcli_fallback = false;
        if let Some(settings_path) = target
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

            match nm
                .call_method(
                    "ActivateConnection",
                    &(settings_obj, root_obj.clone(), root_obj),
                )
                .await
            {
                Ok(_) => {}
                Err(err) if is_dbus_auth_error(&err.to_string()) => {
                    tracing::debug!(
                        uuid = %target.uuid,
                        error = %err,
                        "ActivateConnection unauthorized over D-Bus; falling back to nmcli"
                    );
                    use_nmcli_fallback = true;
                }
                Err(err) => {
                    return Err(ServiceError::Dbus(format!(
                        "ActivateConnection failed: {err}"
                    )));
                }
            }
        } else {
            use_nmcli_fallback = true;
        }

        if use_nmcli_fallback {
            let args = build_nmcli_vpn_args(NmcliVpnAction::Up, &target.uuid)?;
            run_command_with_stdin("nmcli", &args, None).await?;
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

        let mut use_nmcli_fallback = false;
        if let Some(active_path) = target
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

            match nm.call_method("DeactivateConnection", &(active_obj,)).await {
                Ok(_) => {}
                Err(err) if is_dbus_auth_error(&err.to_string()) => {
                    tracing::debug!(
                        uuid = %target.uuid,
                        error = %err,
                        "DeactivateConnection unauthorized over D-Bus; falling back to nmcli"
                    );
                    use_nmcli_fallback = true;
                }
                Err(err) => {
                    return Err(ServiceError::Dbus(format!(
                        "DeactivateConnection failed: {err}"
                    )));
                }
            }
        } else {
            use_nmcli_fallback = true;
        }

        if use_nmcli_fallback {
            let args = build_nmcli_vpn_args(NmcliVpnAction::Down, &target.uuid)?;
            run_command_with_stdin("nmcli", &args, None).await?;
        }

        self.refresh_from_dbus(&conn).await;
        Ok(())
    }
}

fn extract_string_value(map: &HashMap<String, OwnedValue>, key: &str) -> Option<String> {
    map.get(key)
        .and_then(|v| String::try_from(v.clone()).ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn parse_saved_connection_settings(
    settings_path: &str,
    settings: &HashMap<String, HashMap<String, OwnedValue>>,
) -> Option<SavedConnectionInfo> {
    let conn_section = settings.get("connection")?;
    let uuid = extract_string_value(conn_section, "uuid")?;
    let conn_type = extract_string_value(conn_section, "type")?;
    let name = extract_string_value(conn_section, "id").unwrap_or_else(|| uuid.clone());
    Some(SavedConnectionInfo {
        settings_path: settings_path.to_owned(),
        uuid,
        name,
        conn_type,
    })
}

async fn fetch_saved_connections(conn: &Connection) -> Vec<SavedConnectionInfo> {
    let Ok(settings_proxy) =
        Proxy::new(conn, NM_BUS_NAME, NM_SETTINGS_PATH, NM_SETTINGS_INTERFACE).await
    else {
        return Vec::new();
    };
    let reply = match settings_proxy.call_method("ListConnections", &()).await {
        Ok(r) => r,
        Err(err) => {
            tracing::debug!(error = %err, "NetworkManager Settings.ListConnections failed");
            return Vec::new();
        }
    };
    let paths: Vec<OwnedObjectPath> = match reply.body().deserialize() {
        Ok(list) => list,
        Err(err) => {
            tracing::debug!(error = %err, "failed to decode ListConnections reply");
            return Vec::new();
        }
    };

    let mut out = Vec::new();
    for path in paths {
        let path_str = path.to_string();
        if normalize_object_path(&path_str).is_none() {
            continue;
        }
        let Ok(conn_proxy) = Proxy::new(
            conn,
            NM_BUS_NAME,
            path_str.as_str(),
            NM_SETTINGS_CONNECTION_INTERFACE,
        )
        .await
        else {
            continue;
        };
        let Ok(settings_reply) = conn_proxy.call_method("GetSettings", &()).await else {
            continue;
        };
        let Ok(settings) = settings_reply
            .body()
            .deserialize::<HashMap<String, HashMap<String, OwnedValue>>>()
        else {
            continue;
        };
        if let Some(info) = parse_saved_connection_settings(&path_str, &settings) {
            out.push(info);
        }
    }
    out
}

async fn fetch_active_connections(
    conn: &Connection,
    active_paths: &[OwnedObjectPath],
) -> Vec<ActiveConnectionInfo> {
    let mut out = Vec::new();
    for path in active_paths {
        let path_str = path.to_string();
        if normalize_object_path(&path_str).is_none() {
            continue;
        }
        let Ok(proxy) = Proxy::new(
            conn,
            NM_BUS_NAME,
            path_str.as_str(),
            NM_ACTIVE_CONNECTION_INTERFACE,
        )
        .await
        else {
            continue;
        };
        let Ok(uuid) = proxy.get_property::<String>("Uuid").await else {
            continue;
        };
        if uuid.trim().is_empty() {
            continue;
        }
        let name = proxy.get_property::<String>("Id").await.unwrap_or_default();
        let conn_type = proxy
            .get_property::<String>("Type")
            .await
            .unwrap_or_default();
        let is_vpn = proxy.get_property::<bool>("Vpn").await.unwrap_or(false);
        let state = proxy
            .get_property::<u32>("State")
            .await
            .unwrap_or(NM_ACTIVE_CONNECTION_STATE_UNKNOWN);
        let settings_path = proxy
            .get_property::<OwnedObjectPath>("Connection")
            .await
            .ok()
            .and_then(|p| normalize_object_path(p.as_str()));

        out.push(ActiveConnectionInfo {
            active_path: path_str,
            settings_path,
            uuid,
            name,
            conn_type,
            is_vpn,
            state,
        });
    }
    out
}

async fn fetch_ip4_info(conn: &Connection, ip4_path: &str) -> (Option<String>, Option<String>) {
    let Ok(proxy) = Proxy::new(conn, NM_BUS_NAME, ip4_path, NM_IP4CONFIG_INTERFACE).await else {
        return (None, None);
    };
    let gateway = proxy
        .get_property::<String>("Gateway")
        .await
        .ok()
        .filter(|s| !s.trim().is_empty());
    let address = proxy
        .get_property::<Vec<HashMap<String, OwnedValue>>>("AddressData")
        .await
        .ok()
        .and_then(|list| {
            list.into_iter().find_map(|entry| {
                entry
                    .get("address")
                    .and_then(|v| String::try_from(v.clone()).ok())
                    .filter(|s| !s.is_empty())
            })
        });
    (address, gateway)
}

async fn fetch_access_point(
    conn: &Connection,
    ap_path: &str,
    active_ap_path: Option<&str>,
) -> Option<WifiAccessPoint> {
    let proxy = Proxy::new(conn, NM_BUS_NAME, ap_path, NM_AP_INTERFACE)
        .await
        .ok()?;
    let ssid_bytes = proxy.get_property::<Vec<u8>>("Ssid").await.ok()?;
    let ssid = String::from_utf8_lossy(&ssid_bytes).trim().to_owned();
    if ssid.is_empty() {
        return None;
    }
    let bssid = proxy
        .get_property::<String>("HwAddress")
        .await
        .unwrap_or_default();
    let strength = proxy.get_property::<u8>("Strength").await.unwrap_or(0);
    let frequency_mhz = proxy.get_property::<u32>("Frequency").await.unwrap_or(0);
    let flags = proxy.get_property::<u32>("Flags").await.unwrap_or(0);
    let wpa_flags = proxy.get_property::<u32>("WpaFlags").await.unwrap_or(0);
    let rsn_flags = proxy.get_property::<u32>("RsnFlags").await.unwrap_or(0);
    let secured = (flags != 0) || (wpa_flags != 0) || (rsn_flags != 0);
    let active = active_ap_path == Some(ap_path);

    Some(WifiAccessPoint {
        ssid,
        bssid,
        strength,
        frequency_mhz,
        band: frequency_to_band(frequency_mhz).to_owned(),
        secured,
        active,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved_conn(path: &str, uuid: &str, name: &str, conn_type: &str) -> SavedConnectionInfo {
        SavedConnectionInfo {
            settings_path: path.to_owned(),
            uuid: uuid.to_owned(),
            name: name.to_owned(),
            conn_type: conn_type.to_owned(),
        }
    }

    fn active_conn(
        active_path: &str,
        settings_path: Option<&str>,
        uuid: &str,
        name: &str,
        conn_type: &str,
        is_vpn: bool,
        state: u32,
    ) -> ActiveConnectionInfo {
        ActiveConnectionInfo {
            active_path: active_path.to_owned(),
            settings_path: settings_path.map(str::to_owned),
            uuid: uuid.to_owned(),
            name: name.to_owned(),
            conn_type: conn_type.to_owned(),
            is_vpn,
            state,
        }
    }

    #[test]
    fn sys_class_net_reads_counters_and_computes_rate_deltas() {
        let dir = tempfile::tempdir().expect("tempdir");
        let stats_dir = dir.path().join("wlan0/statistics");
        fs::create_dir_all(&stats_dir).expect("mkdir");
        fs::write(stats_dir.join("rx_bytes"), "10000\n").expect("write rx");
        fs::write(stats_dir.join("tx_bytes"), "2000\n").expect("write tx");

        let c1 = read_iface_bytes(dir.path(), "wlan0").expect("read c1");
        assert_eq!(c1.rx_bytes, 10_000);
        assert_eq!(c1.tx_bytes, 2_000);

        fs::write(stats_dir.join("rx_bytes"), "25000\n").expect("write rx2");
        fs::write(stats_dir.join("tx_bytes"), "5000\n").expect("write tx2");
        let c2 = read_iface_bytes(dir.path(), "wlan0").expect("read c2");

        let rates = compute_net_rates("wlan0", c1, c2, 1.5);
        assert_eq!(rates.iface, "wlan0");
        assert_eq!(rates.rx_bytes, 25_000);
        assert_eq!(rates.tx_bytes, 5_000);
        assert!((rates.rx_bytes_per_sec - 10_000.0).abs() < 1e-6);
        assert!((rates.tx_bytes_per_sec - 2_000.0).abs() < 1e-6);

        // Rejects path traversal in interface name.
        assert!(read_iface_bytes(dir.path(), "../etc").is_err());
    }

    #[test]
    fn connectivity_and_frequency_band_mapping() {
        assert_eq!(ConnectivityState::from_nm_u32(4), ConnectivityState::Full);
        assert_eq!(ConnectivityState::from_nm_u32(2), ConnectivityState::Portal);
        assert_eq!(
            ConnectivityState::from_nm_u32(3),
            ConnectivityState::Limited
        );
        assert_eq!(ConnectivityState::from_nm_u32(1), ConnectivityState::None);
        assert_eq!(frequency_to_band(2437), "2.4ghz");
        assert_eq!(frequency_to_band(5180), "5ghz");
        assert_eq!(frequency_to_band(6115), "6ghz");
        assert_eq!(frequency_to_band(900), "unknown");
    }

    #[test]
    fn reconcile_filters_only_vpn_and_wireguard_connections() {
        let saved = vec![
            saved_conn(
                "/org/freedesktop/NetworkManager/Settings/1",
                "uuid-wifi",
                "Studio-5G",
                "802-11-wireless",
            ),
            saved_conn(
                "/org/freedesktop/NetworkManager/Settings/2",
                "uuid-eth",
                "Wired 1",
                "802-3-ethernet",
            ),
            saved_conn(
                "/org/freedesktop/NetworkManager/Settings/3",
                "uuid-lo",
                "lo",
                "loopback",
            ),
            saved_conn(
                "/org/freedesktop/NetworkManager/Settings/4",
                "uuid-br",
                "virbr0",
                "bridge",
            ),
            saved_conn(
                "/org/freedesktop/NetworkManager/Settings/5",
                "uuid-ovpn",
                "Corp OpenVPN",
                "vpn",
            ),
            saved_conn(
                "/org/freedesktop/NetworkManager/Settings/6",
                "uuid-wg",
                "Home WireGuard",
                "wireguard",
            ),
        ];
        let active = vec![active_conn(
            "/org/freedesktop/NetworkManager/ActiveConnection/1",
            Some("/org/freedesktop/NetworkManager/Settings/1"),
            "uuid-wifi",
            "Studio-5G",
            "802-11-wireless",
            false,
            NM_ACTIVE_CONNECTION_STATE_ACTIVATED,
        )];

        let (vpns, active_vpn) = reconcile_vpn_connections(&saved, &active);
        assert_eq!(active_vpn, None);
        assert_eq!(vpns.len(), 2);
        assert_eq!(vpns[0].uuid, "uuid-ovpn");
        assert_eq!(vpns[0].vpn_type, "vpn");
        assert!(!vpns[0].active);
        assert_eq!(vpns[0].state, NM_ACTIVE_CONNECTION_STATE_UNKNOWN);
        assert_eq!(vpns[1].uuid, "uuid-wg");
        assert_eq!(vpns[1].vpn_type, "wireguard");
        assert!(!vpns[1].active);
    }

    #[test]
    fn reconcile_active_states_wireguard_and_transient_vpns() {
        let saved = vec![
            saved_conn(
                "/org/freedesktop/NetworkManager/Settings/10",
                "uuid-activated",
                "Mullvad WireGuard",
                "wireguard",
            ),
            saved_conn(
                "/org/freedesktop/NetworkManager/Settings/11",
                "uuid-activating",
                "Alpha OpenVPN",
                "vpn",
            ),
            saved_conn(
                "/org/freedesktop/NetworkManager/Settings/12",
                "uuid-deactivating",
                "Beta OpenVPN",
                "vpn",
            ),
            saved_conn(
                "/org/freedesktop/NetworkManager/Settings/13",
                "uuid-deactivated",
                "Gamma OpenVPN",
                "vpn",
            ),
        ];
        let active = vec![
            // WireGuard typically reports Vpn == false in NetworkManager, Type == "wireguard".
            active_conn(
                "/org/freedesktop/NetworkManager/ActiveConnection/10",
                Some("/org/freedesktop/NetworkManager/Settings/10"),
                "uuid-activated",
                "Mullvad WireGuard",
                "wireguard",
                false,
                NM_ACTIVE_CONNECTION_STATE_ACTIVATED,
            ),
            active_conn(
                "/org/freedesktop/NetworkManager/ActiveConnection/11",
                Some("/org/freedesktop/NetworkManager/Settings/11"),
                "uuid-activating",
                "Alpha OpenVPN",
                "vpn",
                true,
                NM_ACTIVE_CONNECTION_STATE_ACTIVATING,
            ),
            active_conn(
                "/org/freedesktop/NetworkManager/ActiveConnection/12",
                Some("/org/freedesktop/NetworkManager/Settings/12"),
                "uuid-deactivating",
                "Beta OpenVPN",
                "vpn",
                true,
                NM_ACTIVE_CONNECTION_STATE_DEACTIVATING,
            ),
            // Deactivated entries are ignored so they remain inactive.
            active_conn(
                "/org/freedesktop/NetworkManager/ActiveConnection/13",
                Some("/org/freedesktop/NetworkManager/Settings/13"),
                "uuid-deactivated",
                "Gamma OpenVPN",
                "vpn",
                true,
                NM_ACTIVE_CONNECTION_STATE_DEACTIVATED,
            ),
            // Active VPN absent from ListConnections still surfaces cleanly.
            active_conn(
                "/org/freedesktop/NetworkManager/ActiveConnection/14",
                Some("/org/freedesktop/NetworkManager/Settings/14"),
                "uuid-transient",
                "Transient Corp",
                "vpn",
                true,
                NM_ACTIVE_CONNECTION_STATE_ACTIVATED,
            ),
        ];

        let (vpns, active_vpn) = reconcile_vpn_connections(&saved, &active);
        assert_eq!(active_vpn.as_deref(), Some("Mullvad WireGuard"));
        assert_eq!(vpns.len(), 5);

        // Activated entries come first (alphabetically: Mullvad WireGuard, then Transient Corp).
        assert_eq!(vpns[0].uuid, "uuid-activated");
        assert!(vpns[0].active);
        assert_eq!(vpns[0].state, NM_ACTIVE_CONNECTION_STATE_ACTIVATED);
        assert_eq!(
            vpns[0].active_path.as_deref(),
            Some("/org/freedesktop/NetworkManager/ActiveConnection/10")
        );

        assert_eq!(vpns[1].uuid, "uuid-transient");
        assert!(vpns[1].active);
        assert_eq!(vpns[1].state, NM_ACTIVE_CONNECTION_STATE_ACTIVATED);
        assert_eq!(
            vpns[1].settings_path.as_deref(),
            Some("/org/freedesktop/NetworkManager/Settings/14")
        );

        // Activating preserves state=1 and active_path, with active=false.
        assert_eq!(vpns[2].uuid, "uuid-activating");
        assert!(!vpns[2].active);
        assert_eq!(vpns[2].state, NM_ACTIVE_CONNECTION_STATE_ACTIVATING);
        assert_eq!(
            vpns[2].active_path.as_deref(),
            Some("/org/freedesktop/NetworkManager/ActiveConnection/11")
        );

        // Deactivating preserves state=3 and active_path, with active=false.
        assert_eq!(vpns[3].uuid, "uuid-deactivating");
        assert!(!vpns[3].active);
        assert_eq!(vpns[3].state, NM_ACTIVE_CONNECTION_STATE_DEACTIVATING);
        assert_eq!(
            vpns[3].active_path.as_deref(),
            Some("/org/freedesktop/NetworkManager/ActiveConnection/12")
        );

        // Deactivated entry is treated as inactive (state=0, active_path=None).
        assert_eq!(vpns[4].uuid, "uuid-deactivated");
        assert!(!vpns[4].active);
        assert_eq!(vpns[4].state, NM_ACTIVE_CONNECTION_STATE_UNKNOWN);
        assert_eq!(vpns[4].active_path, None);
    }

    #[test]
    fn reconcile_activating_only_leaves_active_vpn_none() {
        let saved = vec![saved_conn(
            "/org/freedesktop/NetworkManager/Settings/1",
            "uuid-1",
            "Connecting VPN",
            "vpn",
        )];
        let active = vec![active_conn(
            "/org/freedesktop/NetworkManager/ActiveConnection/1",
            Some("/org/freedesktop/NetworkManager/Settings/1"),
            "uuid-1",
            "Connecting VPN",
            "vpn",
            true,
            NM_ACTIVE_CONNECTION_STATE_ACTIVATING,
        )];
        let (vpns, active_vpn) = reconcile_vpn_connections(&saved, &active);
        assert_eq!(active_vpn, None);
        assert_eq!(vpns.len(), 1);
        assert!(!vpns[0].active);
        assert_eq!(vpns[0].state, NM_ACTIVE_CONNECTION_STATE_ACTIVATING);
    }

    #[test]
    fn reconcile_deterministic_sorting_by_state_name_and_uuid() {
        let saved = vec![
            saved_conn("/s/1", "uuid-b", "Office", "vpn"),
            saved_conn("/s/2", "uuid-a", "office", "vpn"),
            saved_conn("/s/3", "uuid-c", "zeta", "wireguard"),
            saved_conn("/s/4", "uuid-d", "Alpha", "vpn"),
            saved_conn("/s/5", "uuid-e", "deact", "vpn"),
            saved_conn("/s/6", "uuid-f", "act-ing", "wireguard"),
            saved_conn("/s/7", "uuid-g", "Zebra Active", "vpn"),
            saved_conn("/s/8", "uuid-h", "Office", "vpn"),
        ];
        let active = vec![
            active_conn(
                "/a/5",
                Some("/s/5"),
                "uuid-e",
                "deact",
                "vpn",
                true,
                NM_ACTIVE_CONNECTION_STATE_DEACTIVATING,
            ),
            active_conn(
                "/a/6",
                Some("/s/6"),
                "uuid-f",
                "act-ing",
                "wireguard",
                false,
                NM_ACTIVE_CONNECTION_STATE_ACTIVATING,
            ),
            active_conn(
                "/a/7",
                Some("/s/7"),
                "uuid-g",
                "Zebra Active",
                "vpn",
                true,
                NM_ACTIVE_CONNECTION_STATE_ACTIVATED,
            ),
        ];

        let (vpns, active_vpn) = reconcile_vpn_connections(&saved, &active);
        assert_eq!(active_vpn.as_deref(), Some("Zebra Active"));
        let order: Vec<&str> = vpns.iter().map(|v| v.uuid.as_str()).collect();
        assert_eq!(
            order,
            vec![
                "uuid-g", // state=2 (activated)
                "uuid-f", // state=1 (activating)
                "uuid-e", // state=3 (deactivating)
                "uuid-d", // inactive: "Alpha"
                "uuid-b", // inactive: "Office" (uuid-b < uuid-h)
                "uuid-h", // inactive: "Office"
                "uuid-a", // inactive: "office" ('O' < 'o' in ASCII tie-break)
                "uuid-c", // inactive: "zeta"
            ]
        );
    }

    #[test]
    fn parse_saved_connection_settings_extracts_vpn_metadata() {
        let mut conn_section: HashMap<String, OwnedValue> = HashMap::new();
        conn_section.insert(
            "uuid".to_owned(),
            OwnedValue::try_from(Value::from("550e8400-e29b-41d4-a716-446655440000"))
                .expect("owned uuid"),
        );
        conn_section.insert(
            "id".to_owned(),
            OwnedValue::try_from(Value::from("Work WireGuard")).expect("owned id"),
        );
        conn_section.insert(
            "type".to_owned(),
            OwnedValue::try_from(Value::from("wireguard")).expect("owned type"),
        );
        let mut settings = HashMap::new();
        settings.insert("connection".to_owned(), conn_section);

        let parsed = parse_saved_connection_settings(
            "/org/freedesktop/NetworkManager/Settings/42",
            &settings,
        )
        .expect("parsed connection");
        assert_eq!(parsed.uuid, "550e8400-e29b-41d4-a716-446655440000");
        assert_eq!(parsed.name, "Work WireGuard");
        assert_eq!(parsed.conn_type, "wireguard");
        assert_eq!(
            parsed.settings_path,
            "/org/freedesktop/NetworkManager/Settings/42"
        );
    }

    #[test]
    fn network_snapshot_deserializes_without_vpn_fields_backwards_compatibly() {
        let legacy_json = r#"{
            "available": true,
            "wireless_enabled": true,
            "connectivity": "full",
            "active_kind": "wifi",
            "active_iface": "wlan0",
            "active_ssid": "Studio-5G",
            "signal_strength": 80,
            "devices": [],
            "access_points": []
        }"#;
        let snap: NetworkSnapshot =
            serde_json::from_str(legacy_json).expect("legacy NetworkSnapshot json");
        assert!(snap.available);
        assert_eq!(snap.active_ssid.as_deref(), Some("Studio-5G"));
        assert!(snap.vpns.is_empty());
        assert_eq!(snap.active_vpn, None);

        // Serializing a default snapshot omits optional active_vpn while keeping vpns.
        let serialized = serde_json::to_string(&snap).expect("serialize");
        assert!(!serialized.contains("active_vpn"));
        assert!(serialized.contains("\"vpns\":[]"));
    }

    #[test]
    fn resolve_vpn_connection_prefers_uuid_then_exact_then_unique_ci() {
        let vpns = vec![
            VpnConnection {
                uuid: "11111111-1111-1111-1111-111111111111".to_owned(),
                name: "Work".to_owned(),
                vpn_type: "vpn".to_owned(),
                active: true,
                state: NM_ACTIVE_CONNECTION_STATE_ACTIVATED,
                settings_path: Some("/s/1".to_owned()),
                active_path: Some("/a/1".to_owned()),
            },
            VpnConnection {
                uuid: "22222222-2222-2222-2222-222222222222".to_owned(),
                name: "work".to_owned(),
                vpn_type: "wireguard".to_owned(),
                active: false,
                state: NM_ACTIVE_CONNECTION_STATE_UNKNOWN,
                settings_path: Some("/s/2".to_owned()),
                active_path: None,
            },
            VpnConnection {
                uuid: "33333333-3333-3333-3333-333333333333".to_owned(),
                name: "Home Tunnel".to_owned(),
                vpn_type: "wireguard".to_owned(),
                active: false,
                state: NM_ACTIVE_CONNECTION_STATE_UNKNOWN,
                settings_path: Some("/s/3".to_owned()),
                active_path: None,
            },
        ];

        assert_eq!(
            resolve_vpn_connection(&vpns, "22222222-2222-2222-2222-222222222222")
                .expect("uuid match")
                .name,
            "work"
        );
        assert_eq!(
            resolve_vpn_connection(&vpns, "Work")
                .expect("exact name match")
                .uuid,
            "11111111-1111-1111-1111-111111111111"
        );
        assert_eq!(
            resolve_vpn_connection(&vpns, "home tunnel")
                .expect("unique case-insensitive match")
                .uuid,
            "33333333-3333-3333-3333-333333333333"
        );
        assert!(matches!(
            resolve_vpn_connection(&vpns, "WORK"),
            Err(ServiceError::InvalidArgs(_))
        ));
        assert!(matches!(
            resolve_vpn_connection(&vpns, "missing"),
            Err(ServiceError::InvalidArgs(_))
        ));
    }

    #[test]
    fn reconcile_duplicate_uuid_active_connections_never_downgrade_priority() {
        let saved = vec![saved_conn("/s/1", "uuid-dup", "Corp VPN", "vpn")];

        // Case 1: deactivating followed by activated -> activated wins.
        let active_upgrade = vec![
            active_conn(
                "/a/1",
                Some("/s/1"),
                "uuid-dup",
                "Corp VPN",
                "vpn",
                true,
                NM_ACTIVE_CONNECTION_STATE_DEACTIVATING,
            ),
            active_conn(
                "/a/2",
                Some("/s/1"),
                "uuid-dup",
                "Corp VPN",
                "vpn",
                true,
                NM_ACTIVE_CONNECTION_STATE_ACTIVATED,
            ),
        ];
        let (vpns, active_vpn) = reconcile_vpn_connections(&saved, &active_upgrade);
        assert_eq!(active_vpn.as_deref(), Some("Corp VPN"));
        assert_eq!(vpns.len(), 1);
        assert!(vpns[0].active);
        assert_eq!(vpns[0].state, NM_ACTIVE_CONNECTION_STATE_ACTIVATED);
        assert_eq!(vpns[0].active_path.as_deref(), Some("/a/2"));

        // Case 2: activated followed by deactivating -> activated is preserved.
        let active_no_downgrade = vec![active_upgrade[1].clone(), active_upgrade[0].clone()];
        let (vpns, active_vpn) = reconcile_vpn_connections(&saved, &active_no_downgrade);
        assert_eq!(active_vpn.as_deref(), Some("Corp VPN"));
        assert_eq!(vpns.len(), 1);
        assert!(vpns[0].active);
        assert_eq!(vpns[0].state, NM_ACTIVE_CONNECTION_STATE_ACTIVATED);
        assert_eq!(vpns[0].active_path.as_deref(), Some("/a/2"));

        // Case 3: deactivating + activating in both orders -> activating wins.
        let deact = active_conn(
            "/a/3",
            Some("/s/1"),
            "uuid-dup",
            "Corp VPN",
            "vpn",
            true,
            NM_ACTIVE_CONNECTION_STATE_DEACTIVATING,
        );
        let acting = active_conn(
            "/a/4",
            Some("/s/1"),
            "uuid-dup",
            "Corp VPN",
            "vpn",
            true,
            NM_ACTIVE_CONNECTION_STATE_ACTIVATING,
        );
        for pair in [
            vec![deact.clone(), acting.clone()],
            vec![acting.clone(), deact.clone()],
        ] {
            let (vpns, active_vpn) = reconcile_vpn_connections(&saved, &pair);
            assert_eq!(active_vpn, None);
            assert_eq!(vpns.len(), 1);
            assert!(!vpns[0].active);
            assert_eq!(vpns[0].state, NM_ACTIVE_CONNECTION_STATE_ACTIVATING);
            assert_eq!(vpns[0].active_path.as_deref(), Some("/a/4"));
        }

        // Case 4: higher-priority activated with active_path="/" must NOT be downgraded by
        // a lower-priority deactivating entry with a real active_path.
        let activated_root_path = active_conn(
            "/",
            Some("/s/1"),
            "uuid-dup",
            "Corp VPN",
            "vpn",
            true,
            NM_ACTIVE_CONNECTION_STATE_ACTIVATED,
        );
        let (vpns, active_vpn) =
            reconcile_vpn_connections(&saved, &[activated_root_path.clone(), deact]);
        assert_eq!(active_vpn.as_deref(), Some("Corp VPN"));
        assert_eq!(vpns.len(), 1);
        assert!(vpns[0].active);
        assert_eq!(vpns[0].state, NM_ACTIVE_CONNECTION_STATE_ACTIVATED);
        assert_eq!(vpns[0].active_path, None);

        // Case 5: equal-priority activated entry with a real active_path fills missing path.
        let activated_real_path = active_conn(
            "/a/5",
            Some("/s/1"),
            "uuid-dup",
            "Corp VPN",
            "vpn",
            true,
            NM_ACTIVE_CONNECTION_STATE_ACTIVATED,
        );
        let (vpns, active_vpn) =
            reconcile_vpn_connections(&saved, &[activated_root_path, activated_real_path]);
        assert_eq!(active_vpn.as_deref(), Some("Corp VPN"));
        assert_eq!(vpns.len(), 1);
        assert!(vpns[0].active);
        assert_eq!(vpns[0].state, NM_ACTIVE_CONNECTION_STATE_ACTIVATED);
        assert_eq!(vpns[0].active_path.as_deref(), Some("/a/5"));
    }

    #[test]
    fn nmcli_args_and_auth_error_helpers_guard_option_injection() {
        let up = build_nmcli_vpn_args(NmcliVpnAction::Up, "550e8400-e29b-41d4-a716-446655440000")
            .expect("valid up uuid");
        assert_eq!(
            up,
            vec![
                "connection",
                "up",
                "uuid",
                "550e8400-e29b-41d4-a716-446655440000"
            ]
        );
        let down =
            build_nmcli_vpn_args(NmcliVpnAction::Down, "550e8400-e29b-41d4-a716-446655440000")
                .expect("valid down uuid");
        assert_eq!(
            down,
            vec![
                "connection",
                "down",
                "uuid",
                "550e8400-e29b-41d4-a716-446655440000"
            ]
        );
        assert!(build_nmcli_vpn_args(NmcliVpnAction::Up, "--ask").is_err());
        assert!(build_nmcli_vpn_args(NmcliVpnAction::Down, "-evil").is_err());
        assert!(build_nmcli_vpn_args(NmcliVpnAction::Up, "bad uuid").is_err());
        assert!(build_nmcli_vpn_args(NmcliVpnAction::Up, "").is_err());

        assert!(is_dbus_auth_error(
            "org.freedesktop.NetworkManager.PermissionDenied: Not authorized"
        ));
        assert!(is_dbus_auth_error(
            "org.freedesktop.PolicyKit1.Error.NotAuthorized"
        ));
        assert!(is_dbus_auth_error(
            "org.freedesktop.DBus.Error.AccessDenied"
        ));
        assert!(!is_dbus_auth_error(
            "org.freedesktop.NetworkManager.UnknownConnection"
        ));
    }

    #[tokio::test]
    async fn offline_vpn_connect_and_disconnect_reject_cleanly_without_host_calls() {
        let svc = NetworkService::offline();
        svc.set_snapshot(NetworkSnapshot {
            available: false,
            vpns: vec![
                VpnConnection {
                    uuid: "550e8400-e29b-41d4-a716-446655440001".to_owned(),
                    name: "Work VPN".to_owned(),
                    vpn_type: "vpn".to_owned(),
                    active: true,
                    state: NM_ACTIVE_CONNECTION_STATE_ACTIVATED,
                    settings_path: Some("/org/freedesktop/NetworkManager/Settings/1".to_owned()),
                    active_path: Some(
                        "/org/freedesktop/NetworkManager/ActiveConnection/1".to_owned(),
                    ),
                },
                VpnConnection {
                    uuid: "550e8400-e29b-41d4-a716-446655440002".to_owned(),
                    name: "Home WG".to_owned(),
                    vpn_type: "wireguard".to_owned(),
                    active: false,
                    state: NM_ACTIVE_CONNECTION_STATE_UNKNOWN,
                    settings_path: None,
                    active_path: None,
                },
                VpnConnection {
                    uuid: "550e8400-e29b-41d4-a716-446655440003".to_owned(),
                    name: "Connecting VPN".to_owned(),
                    vpn_type: "vpn".to_owned(),
                    active: false,
                    state: NM_ACTIVE_CONNECTION_STATE_ACTIVATING,
                    settings_path: Some("/org/freedesktop/NetworkManager/Settings/3".to_owned()),
                    active_path: Some(
                        "/org/freedesktop/NetworkManager/ActiveConnection/3".to_owned(),
                    ),
                },
            ],
            active_vpn: Some("Work VPN".to_owned()),
            ..NetworkSnapshot::default()
        });

        // Empty / whitespace identifiers rejected as InvalidArgs.
        assert!(matches!(
            svc.vpn_connect("").await,
            Err(ServiceError::InvalidArgs(_))
        ));
        assert!(matches!(
            svc.vpn_connect("   ").await,
            Err(ServiceError::InvalidArgs(_))
        ));
        assert!(matches!(
            svc.vpn_disconnect("").await,
            Err(ServiceError::InvalidArgs(_))
        ));

        // Option-injection and control-character identifiers rejected as InvalidArgs.
        assert!(matches!(
            svc.vpn_connect("--help").await,
            Err(ServiceError::InvalidArgs(_))
        ));
        assert!(matches!(
            svc.vpn_disconnect("-f").await,
            Err(ServiceError::InvalidArgs(_))
        ));
        assert!(matches!(
            svc.vpn_connect("Work\nVPN").await,
            Err(ServiceError::InvalidArgs(_))
        ));

        // Unknown VPN rejected as InvalidArgs.
        assert!(matches!(
            svc.vpn_connect("nonexistent").await,
            Err(ServiceError::InvalidArgs(_))
        ));
        assert!(matches!(
            svc.vpn_disconnect("nonexistent").await,
            Err(ServiceError::InvalidArgs(_))
        ));

        // Disconnecting an inactive VPN rejected as InvalidArgs.
        assert!(matches!(
            svc.vpn_disconnect("Home WG").await,
            Err(ServiceError::InvalidArgs(_))
        ));

        // Known VPNs while offline return ServiceError::Dbus without touching D-Bus or nmcli,
        // even when settings_path is None (verifies nmcli fallback is not invoked offline).
        assert!(matches!(
            svc.vpn_connect("Work VPN").await,
            Err(ServiceError::Dbus(_))
        ));
        assert!(matches!(
            svc.vpn_connect("Home WG").await,
            Err(ServiceError::Dbus(_))
        ));
        assert!(matches!(
            svc.vpn_disconnect("Work VPN").await,
            Err(ServiceError::Dbus(_))
        ));
        assert!(matches!(
            svc.vpn_disconnect("550e8400-e29b-41d4-a716-446655440001")
                .await,
            Err(ServiceError::Dbus(_))
        ));
        // An activating VPN is disconnectable (passes validation and reaches offline D-Bus error).
        assert!(matches!(
            svc.vpn_disconnect("Connecting VPN").await,
            Err(ServiceError::Dbus(_))
        ));
        assert!(matches!(svc.refresh().await, Err(ServiceError::Dbus(_))));
    }
}
