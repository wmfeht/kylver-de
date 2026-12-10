//! NetworkManager D-Bus client (`org.freedesktop.NetworkManager`), `/sys/class/net` live rate
//! calculation, and native Wi-Fi connection management.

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
use zbus::{Connection, Proxy};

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

struct LastSample {
    iface: String,
    counters: IfaceByteCounters,
    at: Instant,
}

struct NetworkServiceInner {
    snapshot: RwLock<NetworkSnapshot>,
    connection: AsyncMutex<Option<Connection>>,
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
    pub fn start(
        &self,
        rt: &tokio::runtime::Handle,
        running: Arc<AtomicBool>,
        on_change: impl Fn(NetworkSnapshot) + Send + Sync + 'static,
    ) -> tokio::task::JoinHandle<()> {
        let service = self.clone();
        let on_change = Arc::new(on_change);
        rt.spawn(async move {
            let conn = match Connection::system().await {
                Ok(c) => c,
                Err(err) => {
                    tracing::debug!(error = %err, "system D-Bus unavailable; network service offline");
                    return;
                }
            };
            *service.inner.connection.lock().await = Some(conn.clone());

            service.refresh_from_dbus(&conn, &on_change).await;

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

            let had_streams = props_stream.is_some() || state_stream.is_some();

            while running.load(Ordering::Acquire) {
                if had_streams && props_stream.is_none() && state_stream.is_none() {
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
                                service.refresh_from_dbus(&conn, &on_change).await;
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
                                service.refresh_from_dbus(&conn, &on_change).await;
                            }
                            None => {
                                state_stream = None;
                            }
                        }
                    }
                    () = tokio::time::sleep(Duration::from_secs(30)) => {
                        if running.load(Ordering::Acquire) {
                            service.refresh_from_dbus(&conn, &on_change).await;
                        }
                    }
                }
            }
            *service.inner.connection.lock().await = None;
        })
    }

    async fn refresh_from_dbus(
        &self,
        conn: &Connection,
        on_change: &Arc<impl Fn(NetworkSnapshot) + Send + Sync + 'static>,
    ) {
        let Ok(nm) = Proxy::new(conn, NM_BUS_NAME, NM_OBJECT_PATH, NM_INTERFACE).await else {
            return;
        };
        let wireless_res = nm.get_property::<bool>("WirelessEnabled").await;
        let connectivity_res = nm.get_property::<u32>("Connectivity").await;
        let devices_res = nm.get_property::<Vec<OwnedObjectPath>>("Devices").await;

        let available = wireless_res.is_ok() || connectivity_res.is_ok() || devices_res.is_ok();
        if !available {
            return;
        }
        let wireless_enabled = wireless_res.unwrap_or(false);
        let connectivity = connectivity_res
            .map(ConnectivityState::from_nm_u32)
            .unwrap_or(ConnectivityState::Unknown);
        let device_paths = devices_res.unwrap_or_default();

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
            on_change(next);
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
}
