// SPDX-License-Identifier: MIT

use serde_json::{Value, json};

use super::{MockHostState, extract_id_param};

impl MockHostState {
    pub(super) fn bluetooth(&mut self, method: &str, params: &Value) -> Value {
        match method {
            "status" => {}
            "set_powered" => {
                let desired = params
                    .as_bool()
                    .or_else(|| params.get("powered").and_then(Value::as_bool))
                    .unwrap_or(!self.bt_powered);
                self.bt_powered = desired;
                if !desired {
                    self.bt_discovering = false;
                }
            }
            "set_discovery" => {
                let desired = params
                    .as_bool()
                    .or_else(|| params.get("discovering").and_then(Value::as_bool))
                    .unwrap_or(false);
                self.bt_discovering = desired && self.bt_powered;
            }
            "connect" => self.update_devices(params, |dev| {
                dev["connected"] = json!(true);
                dev["paired"] = json!(true);
            }),
            "disconnect" => self.update_devices(params, |dev| dev["connected"] = json!(false)),
            "pair" => self.update_devices(params, |dev| dev["paired"] = json!(true)),
            "set_trusted" => {
                let trusted = params
                    .get(1)
                    .or_else(|| params.get("trusted"))
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                self.update_devices(params, |dev| dev["trusted"] = json!(trusted));
            }
            "remove" => {
                if let Some(addr) = extract_id_param(params, &["address"]) {
                    self.bt_devices.retain(|d| {
                        d.get("address").and_then(Value::as_str) != Some(addr.as_str())
                    });
                }
            }
            _ => return super::ok(),
        }
        self.bluetooth_snapshot()
    }

    fn update_devices(&mut self, params: &Value, update: impl Fn(&mut Value)) {
        let Some(addr) = extract_id_param(params, &["address"]) else {
            return;
        };
        for dev in &mut self.bt_devices {
            if dev.get("address").and_then(Value::as_str) == Some(addr.as_str()) {
                update(dev);
            }
        }
    }

    pub(crate) fn bluetooth_snapshot(&self) -> Value {
        json!({
            "available": true,
            "adapters": [
                {
                    "path": "/org/bluez/hci0",
                    "alias": "Kylver Laptop",
                    "powered": self.bt_powered,
                    "discovering": self.bt_discovering,
                    "discoverable": false
                }
            ],
            "devices": self.bt_devices
        })
    }
}
