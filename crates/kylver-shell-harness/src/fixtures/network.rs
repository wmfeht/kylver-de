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
                access_points: nearby_networks(),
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

fn nearby_networks() -> Vec<WifiAccessPoint> {
    vec![
        WifiAccessPoint {
            ssid: "Studio-5G".to_owned(),
            bssid: "AA:BB:CC:11:22:01".to_owned(),
            strength: 84,
            frequency_mhz: 5180,
            band: "5ghz".to_owned(),
            secured: true,
            active: true,
        },
        WifiAccessPoint {
            ssid: "Studio-6E".to_owned(),
            bssid: "AA:BB:CC:11:22:02".to_owned(),
            strength: 76,
            frequency_mhz: 6115,
            band: "6ghz".to_owned(),
            secured: true,
            active: false,
        },
        WifiAccessPoint {
            ssid: "Lab-Guest".to_owned(),
            bssid: "AA:BB:CC:11:22:03".to_owned(),
            strength: 58,
            frequency_mhz: 2437,
            band: "2.4ghz".to_owned(),
            secured: false,
            active: false,
        },
        WifiAccessPoint {
            ssid: "NeighborMesh".to_owned(),
            bssid: "AA:BB:CC:11:22:04".to_owned(),
            strength: 34,
            frequency_mhz: 5745,
            band: "5ghz".to_owned(),
            secured: true,
            active: false,
        },
    ]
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
