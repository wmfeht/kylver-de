// SPDX-License-Identifier: MIT

use super::FixtureProfile;
use kylver_services::network::VpnConnection;
use kylver_services::{
    ConnectivityState, NetworkDeviceInfo, NetworkKind, NetworkSnapshot, NetworkStats,
    WifiAccessPoint,
};

pub(super) fn build_network_snapshot(profile: FixtureProfile) -> NetworkSnapshot {
    match profile {
        FixtureProfile::Minimal => NetworkSnapshot {
            available: true,
            wireless_enabled: true,
            connectivity: ConnectivityState::None,
            active_kind: NetworkKind::Disconnected,
            active_iface: None,
            active_ssid: None,
            signal_strength: 0,
            ethernet_speed_mbps: None,
            ipv4_address: None,
            gateway: None,
            devices: vec![NetworkDeviceInfo {
                object_path: "/org/freedesktop/NetworkManager/Devices/2".to_owned(),
                iface: "wlan0".to_owned(),
                kind: NetworkKind::Wifi,
                state: 30,
                connected: false,
                ipv4_address: None,
                gateway: None,
                speed_mbps: None,
                carrier: None,
            }],
            access_points: Vec::new(),
            stats: None,
            ..NetworkSnapshot::default()
        },
        FixtureProfile::Rich | FixtureProfile::Stress | FixtureProfile::Recording => {
            NetworkSnapshot {
                available: true,
                wireless_enabled: true,
                connectivity: ConnectivityState::Full,
                active_kind: NetworkKind::Wifi,
                active_iface: Some("wlan0".to_owned()),
                active_ssid: Some("Studio-5G".to_owned()),
                signal_strength: 84,
                ethernet_speed_mbps: None,
                ipv4_address: Some("192.168.1.42".to_owned()),
                gateway: Some("192.168.1.1".to_owned()),
                devices: network_devices(),
                access_points: nearby_networks(profile),
                vpns: build_vpn_connections(profile),
                stats: Some(NetworkStats {
                    iface: "wlan0".to_owned(),
                    rx_bytes_per_sec: 1_840_000.0,
                    tx_bytes_per_sec: 420_000.0,
                    rx_bytes: 1_450_000_000,
                    tx_bytes: 310_000_000,
                }),
                ..NetworkSnapshot::default()
            }
        }
    }
}

fn network_devices() -> Vec<NetworkDeviceInfo> {
    vec![
        NetworkDeviceInfo {
            object_path: "/org/freedesktop/NetworkManager/Devices/2".to_owned(),
            iface: "wlan0".to_owned(),
            kind: NetworkKind::Wifi,
            state: 100,
            connected: true,
            ipv4_address: Some("192.168.1.42".to_owned()),
            gateway: Some("192.168.1.1".to_owned()),
            speed_mbps: None,
            carrier: None,
        },
        NetworkDeviceInfo {
            object_path: "/org/freedesktop/NetworkManager/Devices/1".to_owned(),
            iface: "enp4s0".to_owned(),
            kind: NetworkKind::Ethernet,
            state: 20,
            connected: false,
            ipv4_address: None,
            gateway: None,
            speed_mbps: Some(2500),
            carrier: Some(false),
        },
    ]
}

struct ApSpec {
    ssid: &'static str,
    bssid: &'static str,
    strength: u8,
    frequency_mhz: u32,
    band: &'static str,
    secured: bool,
    active: bool,
}

impl ApSpec {
    fn into_ap(self) -> WifiAccessPoint {
        WifiAccessPoint {
            ssid: self.ssid.to_owned(),
            bssid: self.bssid.to_owned(),
            strength: self.strength,
            frequency_mhz: self.frequency_mhz,
            band: self.band.to_owned(),
            secured: self.secured,
            active: self.active,
        }
    }
}

fn nearby_networks(profile: FixtureProfile) -> Vec<WifiAccessPoint> {
    let mut aps = vec![
        ApSpec {
            ssid: "Studio-5G",
            bssid: "AA:BB:CC:11:22:01",
            strength: 84,
            frequency_mhz: 5180,
            band: "5ghz",
            secured: true,
            active: true,
        }
        .into_ap(),
        ApSpec {
            ssid: "Studio-6E",
            bssid: "AA:BB:CC:11:22:02",
            strength: 76,
            frequency_mhz: 6115,
            band: "6ghz",
            secured: true,
            active: false,
        }
        .into_ap(),
        ApSpec {
            ssid: "Lab-Guest",
            bssid: "AA:BB:CC:11:22:03",
            strength: 58,
            frequency_mhz: 2437,
            band: "2.4ghz",
            secured: false,
            active: false,
        }
        .into_ap(),
        ApSpec {
            ssid: "NeighborMesh",
            bssid: "AA:BB:CC:11:22:04",
            strength: 34,
            frequency_mhz: 5745,
            band: "5ghz",
            secured: true,
            active: false,
        }
        .into_ap(),
    ];
    if matches!(profile, FixtureProfile::Stress) {
        aps.extend(stress_networks());
    }
    aps
}

fn stress_networks() -> Vec<WifiAccessPoint> {
    [
        ("Workshop-North", "05", 71, 5220, "5ghz", true),
        ("Conference-Room-A", "06", 66, 5500, "5ghz", true),
        ("Cafe-Public", "07", 52, 2412, "2.4ghz", false),
        ("IoT-VLAN-24", "08", 47, 2462, "2.4ghz", true),
        ("Testbed-6GHz-Lab", "09", 43, 6275, "6ghz", true),
        ("Printer-Direct-88", "10", 39, 2437, "2.4ghz", true),
        ("Rooftop-Mesh-East", "11", 28, 5765, "5ghz", true),
        ("Mobile-Hotspot-Backup", "12", 21, 5180, "5ghz", true),
    ]
    .into_iter()
    .map(
        |(ssid, oct, strength, freq, band, secured)| WifiAccessPoint {
            ssid: ssid.to_owned(),
            bssid: format!("AA:BB:CC:11:22:{oct}"),
            strength,
            frequency_mhz: freq,
            band: band.to_owned(),
            secured,
            active: false,
        },
    )
    .collect()
}

fn build_vpn_connections(profile: FixtureProfile) -> Vec<VpnConnection> {
    match profile {
        FixtureProfile::Minimal => Vec::new(),
        FixtureProfile::Rich | FixtureProfile::Recording => vec![
            VpnConnection {
                uuid: "wg-office".to_owned(),
                name: "Office WireGuard".to_owned(),
                vpn_type: "wireguard".to_owned(),
                active: true,
                state: 2,
                settings_path: Some("/org/freedesktop/NetworkManager/Settings/10".to_owned()),
                active_path: Some("/org/freedesktop/NetworkManager/ActiveConnection/10".to_owned()),
            },
            VpnConnection {
                uuid: "ovpn-home".to_owned(),
                name: "Home OpenVPN".to_owned(),
                vpn_type: "vpn".to_owned(),
                active: false,
                state: 0,
                settings_path: Some("/org/freedesktop/NetworkManager/Settings/11".to_owned()),
                active_path: None,
            },
        ],
        FixtureProfile::Stress => vec![
            VpnConnection {
                uuid: "wg-office".to_owned(),
                name: "Office WireGuard Mesh".to_owned(),
                vpn_type: "wireguard".to_owned(),
                active: true,
                state: 2,
                settings_path: Some("/org/freedesktop/NetworkManager/Settings/10".to_owned()),
                active_path: Some("/org/freedesktop/NetworkManager/ActiveConnection/10".to_owned()),
            },
            VpnConnection {
                uuid: "ovpn-eu".to_owned(),
                name: "Frankfurt OpenVPN".to_owned(),
                vpn_type: "vpn".to_owned(),
                active: true,
                state: 2,
                settings_path: Some("/org/freedesktop/NetworkManager/Settings/11".to_owned()),
                active_path: Some("/org/freedesktop/NetworkManager/ActiveConnection/11".to_owned()),
            },
            VpnConnection {
                uuid: "wg-lab".to_owned(),
                name: "Lab Staging Tunnel".to_owned(),
                vpn_type: "wireguard".to_owned(),
                active: false,
                state: 0,
                settings_path: Some("/org/freedesktop/NetworkManager/Settings/12".to_owned()),
                active_path: None,
            },
        ],
    }
}
