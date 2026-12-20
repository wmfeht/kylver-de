// SPDX-License-Identifier: MIT

use kylver_luau::{HostError, HostResult, ServiceDomain};
use serde_json::{Value, json};

use super::{MockHostState, extract_id_param};

impl MockHostState {
    pub(super) fn fcitx5(&mut self, method: &str, params: &Value) -> Value {
        match method {
            "status" | "state" => self.fcitx5_snapshot(),
            "set_current_im" | "activate_im" => {
                if let Some(name) = extract_id_param(params, &["name", "im"]) {
                    self.fcitx5_active_im = name;
                }
                self.fcitx5_snapshot()
            }
            "cycle" | "toggle" => {
                self.fcitx5_active_im = if self.fcitx5_active_im == "keyboard-us" {
                    "mozc".to_owned()
                } else {
                    "keyboard-us".to_owned()
                };
                self.fcitx5_snapshot()
            }
            _ => super::ok(),
        }
    }

    fn fcitx5_snapshot(&self) -> Value {
        let is_ime = self.fcitx5_active_im == "mozc";
        let short_label = if is_ime { "あ" } else { "US" };
        let items = json!([
            {
                "name": "keyboard-us",
                "layout": "us",
                "short_label": "US",
                "is_keyboard": true
            },
            {
                "name": "mozc",
                "layout": "",
                "short_label": "あ",
                "is_keyboard": false
            }
        ]);
        json!({
            "available": self.fcitx5_available,
            "active_im": self.fcitx5_active_im,
            "short_label": short_label,
            "is_ime_active": is_ime,
            "groups": [
                {
                    "name": "Default",
                    "default_layout": "us",
                    "default_im": "keyboard-us",
                    "items": items
                }
            ],
            "input_methods": items
        })
    }

    pub(super) fn idle(&mut self, method: &str, params: &Value) -> Value {
        match method {
            "status" => self.idle_snapshot(),
            "is_inhibited" => Value::Bool(self.stay_awake),
            "set_inhibited" | "set_stay_awake" => {
                if let Some(enabled) = params
                    .as_bool()
                    .or_else(|| params.get("enabled").and_then(Value::as_bool))
                {
                    self.stay_awake = enabled;
                }
                self.idle_snapshot()
            }
            "toggle" | "toggle_stay_awake" => {
                self.stay_awake = !self.stay_awake;
                self.idle_snapshot()
            }
            _ => super::ok(),
        }
    }

    pub(crate) fn idle_snapshot(&self) -> Value {
        json!({
            "stay_awake": self.stay_awake,
            "active_inhibitors": if self.stay_awake { 1 } else { 0 },
            "app_inhibitors": []
        })
    }

    pub(crate) fn timezone_offset(&self, params: &Value) -> HostResult<Value> {
        let zone = params
            .as_object()
            .and_then(|obj| {
                obj.get("zone")
                    .or_else(|| obj.get("iana"))
                    .or_else(|| obj.get("tz"))
            })
            .and_then(Value::as_str)
            .ok_or_else(|| HostError::InvalidArgument("tz.offset requires `zone`".to_owned()))?;
        let offset = self
            .tz_offsets
            .get(zone)
            .copied()
            .ok_or_else(|| HostError::InvalidArgument(format!("unknown timezone `{zone}`")))?;
        Ok(json!(offset))
    }

    pub(super) fn desktop_query(&self, domain: ServiceDomain, method: &str) -> Value {
        match (domain, method) {
            (ServiceDomain::Clock, "now") => json!({
                "time_short": self.clock_time_short,
                "time_seconds": self.clock_time_seconds,
                "date_short": self.clock_date_short,
                "date_iso": self.clock_date_iso,
                "unix_seconds": 1_765_359_735_i64
            }),
            (ServiceDomain::Clock, "format") => Value::String(format!(
                "{} {}",
                self.clock_date_short, self.clock_time_short
            )),
            (ServiceDomain::Tray, "items") => tray_items(),
            (ServiceDomain::Tray, "open_dbusmenu") => discord_menu(),
            (ServiceDomain::Capture, "status") => capture_status(),
            _ => super::ok(),
        }
    }
}

fn tray_items() -> Value {
    json!([
        {
            "service_key": ":1.42/StatusNotifierItem",
            "bus_name": ":1.42",
            "object_path": "/StatusNotifierItem",
            "id": "discord",
            "title": "Discord",
            "status": "active",
            "icon_name": "discord",
            "is_symbolic": false,
            "tooltip_title": "Discord",
            "item_is_menu": false,
            "menu_path": "/MenuBar"
        },
        {
            "service_key": ":1.99/StatusNotifierItem",
            "bus_name": ":1.99",
            "object_path": "/StatusNotifierItem",
            "id": "nm-applet",
            "title": "NetworkManager",
            "status": "active",
            "icon_name": "network-wireless-symbolic",
            "is_symbolic": true,
            "item_is_menu": false
        }
    ])
}

fn discord_menu() -> Value {
    json!({
        "id": 0,
        "children": [
            {
                "id": 1,
                "label": "_Open Discord",
                "enabled": true,
                "visible": true,
                "is_separator": false
            },
            {
                "id": 2,
                "label": "",
                "enabled": true,
                "visible": true,
                "is_separator": true
            },
            {
                "id": 3,
                "label": "_Quit",
                "enabled": true,
                "visible": true,
                "is_separator": false
            }
        ]
    })
}

fn capture_status() -> Value {
    json!({
        "status": {
            "recording": false,
            "audio": "none",
            "fps": 60,
            "include_cursor": true,
            "elapsed_ms": 0,
            "frames_written": 0
        },
        "recent": [
            {
                "kind": "screenshot",
                "path": "/tmp/kylver-2026-12-10-120000.png",
                "filename": "kylver-2026-12-10-120000.png",
                "width": 1920,
                "height": 1080
            }
        ]
    })
}
