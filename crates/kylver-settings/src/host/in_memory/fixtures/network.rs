// SPDX-License-Identifier: MIT

//! Network profiles, interfaces and Bluetooth devices.

use kylver_services::network::VpnConnection;
use kylver_services::{
    BluetoothAdapter, BluetoothDevice, BluetoothSnapshot, ConnectivityState, NetworkDeviceInfo,
    NetworkKind, NetworkSnapshot, WifiAccessPoint,
};

use crate::host::{NetworkSettingsSnapshot, SavedNetworkProfile};

pub(super) fn network() -> NetworkSettingsSnapshot {
    NetworkSettingsSnapshot {
        snapshot: NetworkSnapshot {
            available: true,
            wireless_enabled: true,
            connectivity: ConnectivityState::Full,
            active_kind: NetworkKind::Ethernet,
            active_iface: Some("enp4s0".to_owned()),
            active_ssid: Some("Kylver-5G".to_owned()),
            signal_strength: 86,
            ethernet_speed_mbps: Some(1000),
            ipv4_address: Some("192.168.1.42".to_owned()),
            gateway: Some("192.168.1.1".to_owned()),

            devices: network_devices(),
            access_points: access_points(),
            vpns: vec![VpnConnection {
                uuid: "wg-work-0001".to_owned(),
                name: "Work WireGuard".to_owned(),
                vpn_type: "wireguard".to_owned(),
                active: false,
                state: 0,
                settings_path: Some("/org/freedesktop/NetworkManager/Settings/10".to_owned()),
                active_path: None,
            }],
            active_vpn: None,
            stats: None,
        },
        saved_profiles: vec![
            SavedNetworkProfile {
                uuid: "wifi-kylver-0001".to_owned(),
                name: "Kylver-5G".to_owned(),
                kind: "802-11-wireless".to_owned(),
                autoconnect: true,
            },
            SavedNetworkProfile {
                uuid: "eth-wired-0001".to_owned(),
                name: "Wired connection 1".to_owned(),
                kind: "802-3-ethernet".to_owned(),
                autoconnect: true,
            },
        ],
        dns_servers: vec!["1.1.1.1".to_owned(), "9.9.9.9".to_owned()],
        mac_address: Some("DC:A6:32:10:22:33".to_owned()),
    }
}

fn network_devices() -> Vec<NetworkDeviceInfo> {
    vec![
        NetworkDeviceInfo {
            object_path: "/org/freedesktop/NetworkManager/Devices/1".to_owned(),
            iface: "enp4s0".to_owned(),
            kind: NetworkKind::Ethernet,
            state: 100,
            connected: true,
            ipv4_address: Some("192.168.1.42".to_owned()),
            gateway: Some("192.168.1.1".to_owned()),
            speed_mbps: Some(1000),
            carrier: Some(true),
        },
        NetworkDeviceInfo {
            object_path: "/org/freedesktop/NetworkManager/Devices/2".to_owned(),
            iface: "wlan0".to_owned(),
            kind: NetworkKind::Wifi,
            state: 100,
            connected: true,
            ipv4_address: Some("192.168.1.43".to_owned()),
            gateway: Some("192.168.1.1".to_owned()),
            speed_mbps: None,
            carrier: None,
        },
    ]
}

fn access_points() -> Vec<WifiAccessPoint> {
    vec![
        WifiAccessPoint {
            ssid: "Kylver-5G".to_owned(),
            bssid: "AA:BB:CC:11:22:33".to_owned(),
            strength: 86,
            frequency_mhz: 5180,
            band: "5ghz".to_owned(),
            secured: true,
            active: true,
        },
        WifiAccessPoint {
            ssid: "Studio-Guest".to_owned(),
            bssid: "AA:BB:CC:11:22:44".to_owned(),
            strength: 64,
            frequency_mhz: 2437,
            band: "2.4ghz".to_owned(),
            secured: true,
            active: false,
        },
        WifiAccessPoint {
            ssid: "Cafe-Open".to_owned(),
            bssid: "AA:BB:CC:11:22:55".to_owned(),
            strength: 42,
            frequency_mhz: 2412,
            band: "2.4ghz".to_owned(),
            secured: false,
            active: false,
        },
    ]
}

pub(super) fn bluetooth() -> BluetoothSnapshot {
    BluetoothSnapshot {
        available: true,
        adapters: vec![BluetoothAdapter {
            path: "/org/bluez/hci0".to_owned(),
            alias: "kylver-laptop".to_owned(),
            powered: true,
            discovering: false,
            discoverable: false,
        }],
        devices: vec![
            BluetoothDevice {
                path: "/org/bluez/hci0/dev_11_22_33_44_55_01".to_owned(),
                address: "11:22:33:44:55:01".to_owned(),
                name: "WH-1000XM5".to_owned(),
                alias: "Sony WH-1000XM5".to_owned(),
                icon: Some("audio-headphones".to_owned()),
                paired: true,
                trusted: true,
                connected: true,
                blocked: false,
                rssi: Some(-48),
                battery_pct: Some(85),
            },
            BluetoothDevice {
                path: "/org/bluez/hci0/dev_11_22_33_44_55_02".to_owned(),
                address: "11:22:33:44:55:02".to_owned(),
                name: "MX Master 3S".to_owned(),
                alias: "MX Master 3S".to_owned(),
                icon: Some("input-mouse".to_owned()),
                paired: true,
                trusted: true,
                connected: false,
                blocked: false,
                rssi: Some(-55),
                battery_pct: Some(70),
            },
            BluetoothDevice {
                path: "/org/bluez/hci0/dev_11_22_33_44_55_03".to_owned(),
                address: "11:22:33:44:55:03".to_owned(),
                name: "Keychron Q1 Pro".to_owned(),
                alias: "Keychron Q1 Pro".to_owned(),
                icon: Some("input-keyboard".to_owned()),
                paired: false,
                trusted: false,
                connected: false,
                blocked: false,
                rssi: Some(-62),
                battery_pct: None,
            },
        ],
    }
}
