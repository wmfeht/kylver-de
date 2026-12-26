// SPDX-License-Identifier: MIT

//! Sequential NetworkManager reads for a single snapshot.

use super::{
    ActiveConnectionInfo, ConnectivityState, NM_ACTIVE_CONNECTION_INTERFACE,
    NM_ACTIVE_CONNECTION_STATE_UNKNOWN, NM_AP_INTERFACE, NM_BUS_NAME, NM_DEVICE_INTERFACE,
    NM_DEVICE_STATE_ACTIVATED, NM_INTERFACE, NM_IP4CONFIG_INTERFACE, NM_OBJECT_PATH,
    NM_SETTINGS_CONNECTION_INTERFACE, NM_SETTINGS_INTERFACE, NM_SETTINGS_PATH, NM_WIRED_INTERFACE,
    NM_WIRELESS_INTERFACE, NetworkDeviceInfo, NetworkKind, NetworkService, NetworkSnapshot,
    SavedConnectionInfo, WifiAccessPoint, frequency_to_band, normalize_object_path,
    reconcile_vpn_connections,
};
use std::collections::HashMap;
use zbus::zvariant::{OwnedObjectPath, OwnedValue};
use zbus::{Connection, Proxy};

const NM_DEVICE_TYPE_ETHERNET: u32 = 1;
const NM_DEVICE_TYPE_WIFI: u32 = 2;

impl NetworkService {
    pub(super) async fn refresh_from_dbus(&self, conn: &Connection) {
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

        let mut next = NetworkSnapshot {
            available: true,
            wireless_enabled,
            connectivity,
            ..NetworkSnapshot::default()
        };
        for path in device_paths {
            next.read_device(conn, path.to_string()).await;
        }

        let saved_conns = fetch_saved_connections(conn).await;
        let active_conns = fetch_active_connections(conn, &active_conn_paths).await;
        *self
            .inner
            .saved_connections
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = saved_conns.clone();
        (next.vpns, next.active_vpn) = reconcile_vpn_connections(&saved_conns, &active_conns);
        next.select_primary();
        next.stats = self.snapshot().stats;
        self.publish_if_changed(next);
    }

    fn publish_if_changed(&self, next: NetworkSnapshot) {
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
}

impl NetworkSnapshot {
    fn select_primary(&mut self) {
        let primary = self
            .devices
            .iter()
            .find(|d| d.connected && d.kind == NetworkKind::Ethernet)
            .or_else(|| {
                self.devices
                    .iter()
                    .find(|d| d.connected && d.kind == NetworkKind::Wifi)
            });

        if let Some(dev) = primary {
            self.active_kind = dev.kind;
            self.active_iface = Some(dev.iface.clone());
            self.ethernet_speed_mbps = dev.speed_mbps;
            self.ipv4_address.clone_from(&dev.ipv4_address);
            self.gateway.clone_from(&dev.gateway);
        } else {
            self.active_kind = NetworkKind::Disconnected;
        }
    }

    async fn read_device(&mut self, conn: &Connection, path_str: String) {
        let Ok(dev_proxy) =
            Proxy::new(conn, NM_BUS_NAME, path_str.as_str(), NM_DEVICE_INTERFACE).await
        else {
            return;
        };
        let dev_type = dev_proxy
            .get_property::<u32>("DeviceType")
            .await
            .unwrap_or(0);
        let kind = match dev_type {
            NM_DEVICE_TYPE_ETHERNET => NetworkKind::Ethernet,
            NM_DEVICE_TYPE_WIFI => NetworkKind::Wifi,
            _ => return,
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

        let (speed_mbps, carrier) = if kind == NetworkKind::Ethernet {
            wired_info(conn, &path_str).await
        } else {
            (None, None)
        };
        if kind == NetworkKind::Wifi {
            self.read_wifi(conn, &path_str).await;
        }
        self.devices.push(NetworkDeviceInfo {
            object_path: path_str,
            iface,
            kind,
            state,
            connected,
            ipv4_address,
            gateway,
            speed_mbps,
            carrier,
        });
    }

    async fn read_wifi(&mut self, conn: &Connection, path: &str) {
        let Ok(wifi) = Proxy::new(conn, NM_BUS_NAME, path, NM_WIRELESS_INTERFACE).await else {
            return;
        };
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
            if let Some(ap) = fetch_access_point(conn, &ap_str, active_ap_path.as_deref()).await {
                self.record_access_point(&mut by_ssid, ap);
            }
        }
        let mut list: Vec<WifiAccessPoint> = by_ssid.into_values().collect();
        list.sort_by(|a, b| {
            b.active
                .cmp(&a.active)
                .then_with(|| b.strength.cmp(&a.strength))
                .then_with(|| a.ssid.cmp(&b.ssid))
        });
        self.access_points = list;
    }

    fn record_access_point(
        &mut self,
        by_ssid: &mut HashMap<String, WifiAccessPoint>,
        ap: WifiAccessPoint,
    ) {
        if ap.active {
            self.active_ssid = Some(ap.ssid.clone());
            self.signal_strength = ap.strength;
        }
        by_ssid
            .entry(ap.ssid.clone())
            .and_modify(|existing| {
                if preferred_access_point(&ap, existing) {
                    *existing = ap.clone();
                }
            })
            .or_insert(ap);
    }
}

fn preferred_access_point(candidate: &WifiAccessPoint, current: &WifiAccessPoint) -> bool {
    candidate.active || (!current.active && candidate.strength > current.strength)
}

async fn wired_info(conn: &Connection, path: &str) -> (Option<u32>, Option<bool>) {
    let Ok(wired) = Proxy::new(conn, NM_BUS_NAME, path, NM_WIRED_INTERFACE).await else {
        return (None, None);
    };
    let speed = wired
        .get_property::<u32>("Speed")
        .await
        .ok()
        .filter(|s| *s > 0);
    let carrier = wired.get_property::<bool>("Carrier").await.ok();
    (speed, carrier)
}

fn extract_string_value(map: &HashMap<String, OwnedValue>, key: &str) -> Option<String> {
    map.get(key)
        .and_then(|v| String::try_from(v.clone()).ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn extract_ssid_value(settings: &HashMap<String, HashMap<String, OwnedValue>>) -> Option<String> {
    let bytes = settings
        .get("802-11-wireless")
        .and_then(|s| s.get("ssid"))
        .and_then(|v| Vec::<u8>::try_from(v.clone()).ok())?;
    let ssid = String::from_utf8_lossy(&bytes).trim().to_owned();
    (!ssid.is_empty()).then_some(ssid)
}

pub(super) fn parse_saved_connection_settings(
    settings_path: &str,
    settings: &HashMap<String, HashMap<String, OwnedValue>>,
) -> Option<SavedConnectionInfo> {
    let conn_section = settings.get("connection")?;
    let uuid = extract_string_value(conn_section, "uuid")?;
    let conn_type = extract_string_value(conn_section, "type")?;
    let name = extract_string_value(conn_section, "id").unwrap_or_else(|| uuid.clone());
    let ssid = extract_ssid_value(settings);
    Some(SavedConnectionInfo {
        settings_path: settings_path.to_owned(),
        uuid,
        name,
        conn_type,
        ssid,
    })
}

pub(super) async fn fetch_saved_connections(conn: &Connection) -> Vec<SavedConnectionInfo> {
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
        if let Some(info) = fetch_saved_profile(conn, &path_str).await {
            out.push(info);
        }
    }
    out
}

async fn fetch_saved_profile(conn: &Connection, path: &str) -> Option<SavedConnectionInfo> {
    normalize_object_path(path)?;
    let proxy = Proxy::new(conn, NM_BUS_NAME, path, NM_SETTINGS_CONNECTION_INTERFACE)
        .await
        .ok()?;
    let reply = proxy.call_method("GetSettings", &()).await.ok()?;
    let settings = reply.body().deserialize().ok()?;
    parse_saved_connection_settings(path, &settings)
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
