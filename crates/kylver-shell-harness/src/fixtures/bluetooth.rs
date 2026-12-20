// SPDX-License-Identifier: MIT

use super::FixtureProfile;
use kylver_services::{BluetoothAdapter, BluetoothDevice, BluetoothSnapshot};

pub(super) fn build_bluetooth_snapshot(profile: FixtureProfile) -> BluetoothSnapshot {
    let adapter = BluetoothAdapter {
        path: "/org/bluez/hci0".to_owned(),
        alias: "Kylver Workstation".to_owned(),
        powered: true,
        discovering: matches!(profile, FixtureProfile::Stress),
        discoverable: false,
    };

    let devices = match profile {
        FixtureProfile::Minimal => Vec::new(),
        FixtureProfile::Rich | FixtureProfile::Recording => {
            vec![
                connected("33", "Sony WH-1000XM5", "audio-headphones", (-44, 85)),
                keyboard(-52),
                speaker(-59),
            ]
        }
        FixtureProfile::Stress => vec![
            connected(
                "33",
                "Sony WH-1000XM5 Studio Edition",
                "audio-headphones",
                (-42, 18),
            ),
            connected("34", "MX Master 3S", "input-mouse", (-48, 64)),
            keyboard(-55),
            speaker(-61),
            device("66", "Xbox Wireless Controller", "input-gaming", -70),
        ],
    };

    BluetoothSnapshot {
        available: true,
        adapters: vec![adapter],
        devices,
    }
}

fn device(suffix: &str, name: &str, icon: &str, rssi: i16) -> BluetoothDevice {
    BluetoothDevice {
        path: format!("/org/bluez/hci0/dev_AA_BB_CC_11_22_{suffix}"),
        address: format!("AA:BB:CC:11:22:{suffix}"),
        name: name.to_owned(),
        alias: name.to_owned(),
        icon: Some(icon.to_owned()),
        paired: false,
        trusted: false,
        connected: false,
        blocked: false,
        rssi: Some(rssi),
        battery_pct: None,
    }
}

fn connected(suffix: &str, name: &str, icon: &str, (rssi, battery): (i16, u8)) -> BluetoothDevice {
    BluetoothDevice {
        paired: true,
        trusted: true,
        connected: true,
        battery_pct: Some(battery),
        ..device(suffix, name, icon, rssi)
    }
}

fn keyboard(rssi: i16) -> BluetoothDevice {
    BluetoothDevice {
        paired: true,
        trusted: true,
        ..device("44", "Keychron K3", "input-keyboard", rssi)
    }
}

fn speaker(rssi: i16) -> BluetoothDevice {
    device("55", "JBL Flip 6", "audio-card", rssi)
}
