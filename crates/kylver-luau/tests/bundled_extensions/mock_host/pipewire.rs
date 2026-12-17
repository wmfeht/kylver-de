// SPDX-License-Identifier: MIT

use serde_json::{Value, json};

use super::MockHostState;

impl MockHostState {
    pub(super) fn pipewire(&mut self, method: &str, params: &Value) -> Value {
        match method {
            "toggle_mute" => {
                self.sink_muted = !self.sink_muted;
            }
            "set_volume" => {
                if let Some(arr) = params.as_array()
                    && let Some(vol) = arr.get(1).and_then(Value::as_f64)
                {
                    self.sink_volume = vol.clamp(0.0, 1.5);
                }
            }
            "set_default_sink" => {
                if let Some(id) = params.as_u64() {
                    self.default_sink_id = id as u32;
                }
            }
            _ => {}
        }
        self.pipewire_snapshot()
    }

    pub(crate) fn pipewire_snapshot(&self) -> Value {
        let pct = (self.sink_volume * 100.0).round() as u32;
        json!({
            "available": true,
            "nodes": [],
            "active_playback_apps": ["Firefox"],
            "mic_peak": {
                "active": false,
                "dbfs": -96.0,
                "normalized": 0.0
            },
            "default_sink_id": self.default_sink_id,
            "default_source_id": 88,
            "sinks": [
                {
                    "id": 42,
                    "name": "alsa_output.pci.analog-stereo",
                    "description": "Built-in Speakers",
                    "volume": self.sink_volume,
                    "volume_pct": pct,
                    "muted": self.sink_muted,
                    "is_default": self.default_sink_id == 42,
                    "active_port": "Speaker",
                    "state": "running"
                },
                {
                    "id": 43,
                    "name": "bluez_output.headphones",
                    "description": "Studio Headphones",
                    "volume": 0.80,
                    "volume_pct": 80,
                    "muted": false,
                    "is_default": self.default_sink_id == 43,
                    "active_port": "Headphones",
                    "state": "idle"
                }
            ],
            "sources": [
                {
                    "id": 88,
                    "name": "alsa_input.pci.analog-stereo",
                    "description": "Internal Microphone",
                    "volume": 0.75,
                    "volume_pct": 75,
                    "muted": false,
                    "is_default": true,
                    "active_port": "Internal Mic",
                    "state": "idle"
                }
            ],
            "streams": [
                {
                    "id": 201,
                    "name": "firefox-audio",
                    "description": "YouTube Music",
                    "app_name": "Firefox",
                    "direction": "playback",
                    "volume": 0.90,
                    "volume_pct": 90,
                    "muted": false,
                    "state": "running"
                }
            ]
        })
    }
}
