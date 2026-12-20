// SPDX-License-Identifier: MIT

use serde_json::{Value, json};

use super::{MockHostState, extract_id_param};

impl MockHostState {
    pub(super) fn network(&mut self, method: &str, params: &Value) -> Value {
        match method {
            "status" => self.network_snapshot(),
            "wifi_list" => self.network_snapshot()["access_points"].clone(),
            "vpn_list" => Value::Array(self.vpns.clone()),
            "vpn_connect" | "vpn_up" => self.set_vpn(params, true),
            "vpn_disconnect" | "vpn_down" => self.set_vpn(params, false),
            "stats" => self.network_snapshot()["stats"].clone(),
            "set_radio" => {
                if let Some(enabled) = params.as_bool() {
                    self.wireless_enabled = enabled;
                }
                self.network_snapshot()
            }
            _ => super::ok(),
        }
    }

    fn set_vpn(&mut self, params: &Value, active: bool) -> Value {
        let Some(uuid) = extract_id_param(params, &["uuid", "name"]) else {
            return self.network_snapshot();
        };
        for vpn in &mut self.vpns {
            if vpn.get("uuid").and_then(Value::as_str) == Some(uuid.as_str())
                || vpn.get("name").and_then(Value::as_str) == Some(uuid.as_str())
            {
                vpn["active"] = Value::Bool(active);
                vpn["state"] = json!(if active { 2 } else { 0 });
            }
        }
        self.network_snapshot()
    }

    fn network_snapshot(&self) -> Value {
        json!({
            "available": true,
            "wireless_enabled": self.wireless_enabled,
            "connectivity": if self.wireless_enabled { "full" } else { "none" },
            "active_kind": if self.wireless_enabled { "wifi" } else { "disconnected" },
            "active_iface": if self.wireless_enabled { Value::String("wlan0".to_owned()) } else { Value::Null },
            "active_ssid": if self.wireless_enabled { Value::String("KylverLab-5G".to_owned()) } else { Value::Null },
            "signal_strength": if self.wireless_enabled { 84 } else { 0 },
            "ipv4_address": "192.168.1.42",
            "gateway": "192.168.1.1",
            "devices": [
                {
                    "object_path": "/org/freedesktop/NetworkManager/Devices/1",
                    "iface": "wlan0",
                    "kind": "wifi",
                    "state": if self.wireless_enabled { 100 } else { 20 },
                    "connected": self.wireless_enabled,
                    "ipv4_address": "192.168.1.42",
                    "gateway": "192.168.1.1"
                }
            ],
            "access_points": [
                {
                    "ssid": "KylverLab-5G",
                    "bssid": "AA:BB:CC:DD:EE:01",
                    "strength": 84,
                    "frequency_mhz": 5180,
                    "band": "5ghz",
                    "secured": true,
                    "active": self.wireless_enabled,
                    "known": true
                },
                {
                    "ssid": "CoffeeShop-Guest",
                    "bssid": "AA:BB:CC:DD:EE:02",
                    "strength": 62,
                    "frequency_mhz": 2437,
                    "band": "2.4ghz",
                    "secured": true,
                    "active": false,
                    "known": false
                }
            ],
            "vpns": self.vpns,
            "stats": {
                "iface": "wlan0",
                "rx_bytes": 12_582_912,
                "tx_bytes": 3_145_728,
                "rx_bytes_per_sec": 245_760.0,
                "tx_bytes_per_sec": 65_536.0
            }
        })
    }
}
