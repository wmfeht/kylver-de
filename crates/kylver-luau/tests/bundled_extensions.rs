//! Integration tests validating all 8 bundled `--!strict` `.luau` shell extensions under
//! `extensions/` against a realistic Kylver mock [`HostBridge`].

use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use kylver_luau::{
    ExtensionKind, ExtensionManager, ExtensionStatus, HostBridge, HostResult, ManifestSource,
    ModalCtx, MonitorCtx, OverlayCtx, PanelCtx, ServiceDomain, UiCommand, ViewNode,
};
use serde_json::{Value, json};

const BUNDLED_EXTENSION_IDS: &[&str] = &[
    "kylver.audio",
    "kylver.bluetooth",
    "kylver.capture",
    "kylver.clipboard",
    "kylver.clock",
    "kylver.emojis",
    "kylver.indicators",
    "kylver.keyboard-layout",
    "kylver.media",
    "kylver.menu-dialog",
    "kylver.monitor",
    "kylver.network",
    "kylver.notifications",
    "kylver.osd",
    "kylver.perf",
    "kylver.polkit",
    "kylver.portal-picker",
    "kylver.power",
    "kylver.theme-picker",
    "kylver.tray",
    "kylver.wallpaper-picker",
    "kylver.workspaces",
];

#[derive(Debug)]
struct MockHostState {
    active_workspace: u32,
    active_layout: String,
    available_layouts: Vec<String>,
    clock_time_short: String,
    clock_time_seconds: String,
    clock_date_short: String,
    clock_date_iso: String,
    sink_volume: f64,
    sink_muted: bool,
    default_sink_id: u32,
    wireless_enabled: bool,
    active_profile: String,
    charge_limit_enabled: bool,
    charge_limit_percent: u32,
    dnd: bool,
    unread_count: u32,
    history: Vec<Value>,
    configs: BTreeMap<String, Value>,
    service_calls: Vec<(String, ServiceDomain, String, Value)>,
    ui_commands: Vec<(String, UiCommand)>,
    notification_calls: Vec<(String, String)>,
}

impl Default for MockHostState {
    fn default() -> Self {
        Self {
            active_workspace: 1,
            active_layout: "master".to_owned(),
            available_layouts: vec![
                "master".to_owned(),
                "dwindle".to_owned(),
                "scroll".to_owned(),
                "floating".to_owned(),
            ],
            clock_time_short: "09:42".to_owned(),
            clock_time_seconds: "09:42:15".to_owned(),
            clock_date_short: "Thu Dec 10".to_owned(),
            clock_date_iso: "2026-12-10".to_owned(),
            sink_volume: 0.65,
            sink_muted: false,
            default_sink_id: 42,
            wireless_enabled: true,
            active_profile: "balanced".to_owned(),
            charge_limit_enabled: true,
            charge_limit_percent: 80,
            dnd: false,
            unread_count: 2,
            history: vec![
                json!({
                    "id": 101,
                    "app_name": "Kylver Mail",
                    "summary": "Build succeeded",
                    "body_plain": "All workspace crates compiled cleanly.",
                    "urgency": "normal",
                    "actions": [
                        { "key": "open", "label": "Open" },
                        { "key": "reply", "label": "Reply" }
                    ],
                    "created_at_ms": 1_765_350_000_000_u64,
                    "silenced": false,
                    "read": false,
                    "is_active": true
                }),
                json!({
                    "id": 102,
                    "app_name": "System",
                    "summary": "Low disk space",
                    "body_plain": "/home has less than 10% free space.",
                    "urgency": "critical",
                    "actions": [],
                    "created_at_ms": 1_765_349_500_000_u64,
                    "silenced": false,
                    "read": false,
                    "is_active": false
                }),
            ],
            configs: BTreeMap::new(),
            service_calls: Vec::new(),
            ui_commands: Vec::new(),
            notification_calls: Vec::new(),
        }
    }
}

impl MockHostState {
    fn compositor_snapshot(&self) -> Value {
        json!({
            "wayland_display": "wayland-test",
            "active_workspace": self.active_workspace,
            "active_layout": self.active_layout,
            "available_layouts": self.available_layouts,
            "focused_window_id": 1,
            "shell_connected": true,
            "theme_name": "kylver-dark",
            "roundness_percent": 100,
            "workspaces": [
                {
                    "id": 1,
                    "name": "1",
                    "layout_id": if self.active_workspace == 1 { self.active_layout.as_str() } else { "master" },
                    "window_count": 2,
                    "active": self.active_workspace == 1,
                    "urgent": false
                },
                {
                    "id": 2,
                    "name": "2",
                    "layout_id": if self.active_workspace == 2 { self.active_layout.as_str() } else { "dwindle" },
                    "window_count": 1,
                    "active": self.active_workspace == 2,
                    "urgent": false
                },
                {
                    "id": 6,
                    "name": "6",
                    "layout_id": "scroll",
                    "window_count": 1,
                    "active": self.active_workspace == 6,
                    "urgent": true
                }
            ],
            "windows": [
                {
                    "id": 1,
                    "app_id": "foot",
                    "title": "Terminal",
                    "workspace_id": self.active_workspace,
                    "focused": true,
                    "floating": false,
                    "fullscreen": false
                }
            ],
            "outputs": [
                {
                    "name": "DP-1",
                    "width": 2560,
                    "height": 1440,
                    "refresh_mhz": 144_000,
                    "scale_120": 120,
                    "focused": true,
                    "x": 0,
                    "y": 0,
                    "transform": 0,
                    "physical_width_mm": 600,
                    "physical_height_mm": 340,
                    "internal": false,
                    "description": "Studio Display DP-1",
                    "available_modes": [
                        { "width": 2560, "height": 1440, "refresh_mhz": 144_000 },
                        { "width": 2560, "height": 1440, "refresh_mhz": 60_000 },
                        { "width": 1920, "height": 1080, "refresh_mhz": 144_000 }
                    ]
                }
            ],
            "panels": [],
            "compositor_fps": 144,
            "compositor_cpu_tenths": 34
        })
    }

    fn pipewire_snapshot(&self) -> Value {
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
            "stats": {
                "iface": "wlan0",
                "rx_bytes": 12_582_912,
                "tx_bytes": 3_145_728,
                "rx_bytes_per_sec": 245_760.0,
                "tx_bytes_per_sec": 65_536.0
            }
        })
    }

    fn power_snapshot(&self) -> Value {
        json!({
            "available": true,
            "on_battery": true,
            "battery": {
                "is_present": true,
                "percentage": 78.0,
                "state": "discharging",
                "time_to_empty": 14_400,
                "time_to_full": 0,
                "energy": 46.8,
                "energy_rate": 11.7,
                "energy_full": 60.0,
                "energy_full_design": 62.5,
                "capacity": 96.0
            },
            "power_profiles": {
                "available": true,
                "active_profile": self.active_profile,
                "profiles": ["power-saver", "balanced", "performance"]
            },
            "charge_limit_enabled": self.charge_limit_enabled,
            "charge_limit_percent": self.charge_limit_percent,
            "usage_24h": [
                {
                    "hour_epoch": 1_765_340_400,
                    "avg_percentage": 92.0,
                    "min_percentage": 90.0,
                    "max_percentage": 95.0,
                    "charging": true,
                    "sample_count": 4
                },
                {
                    "hour_epoch": 1_765_344_000,
                    "avg_percentage": 85.0,
                    "min_percentage": 82.0,
                    "max_percentage": 89.0,
                    "charging": false,
                    "sample_count": 6
                },
                {
                    "hour_epoch": 1_765_347_600,
                    "avg_percentage": 78.0,
                    "min_percentage": 76.0,
                    "max_percentage": 81.0,
                    "charging": false,
                    "sample_count": 5
                }
            ]
        })
    }
}

#[derive(Default)]
struct RealisticMockHostBridge {
    state: Mutex<MockHostState>,
}

impl RealisticMockHostBridge {
    fn lock_state(&self) -> std::sync::MutexGuard<'_, MockHostState> {
        self.state.lock().expect("lock mock host state")
    }
}

impl HostBridge for RealisticMockHostBridge {
    fn config_get(&self, ext_id: &str) -> HostResult<Value> {
        let s = self.lock_state();
        Ok(s.configs.get(ext_id).cloned().unwrap_or_else(|| json!({})))
    }

    fn config_update_self(&self, ext_id: &str, patch: Value) -> HostResult<Value> {
        let mut s = self.lock_state();
        let entry = s
            .configs
            .entry(ext_id.to_owned())
            .or_insert_with(|| json!({}));
        if let (Some(base_obj), Some(patch_obj)) = (entry.as_object_mut(), patch.as_object()) {
            for (k, v) in patch_obj {
                base_obj.insert(k.clone(), v.clone());
            }
        }
        Ok(entry.clone())
    }

    fn ui_command(&self, ext_id: &str, command: UiCommand) -> HostResult<Value> {
        self.lock_state()
            .ui_commands
            .push((ext_id.to_owned(), command));
        Ok(json!({ "ok": true }))
    }

    fn service_call(
        &self,
        ext_id: &str,
        domain: ServiceDomain,
        method: &str,
        params: Value,
    ) -> HostResult<Value> {
        let mut s = self.lock_state();
        s.service_calls
            .push((ext_id.to_owned(), domain, method.to_owned(), params.clone()));

        match (domain, method) {
            (ServiceDomain::Compositor, "snapshot") => Ok(s.compositor_snapshot()),
            (ServiceDomain::Compositor, "outputs") => {
                Ok(s.compositor_snapshot()["outputs"].clone())
            }
            (ServiceDomain::Compositor, "set_monitor") => Ok(json!({ "ok": true })),
            (ServiceDomain::Compositor, "brightness_get") => {
                Ok(json!({ "available": true, "percent": 75, "device": "intel_backlight" }))
            }
            (ServiceDomain::Compositor, "brightness_set" | "brightness_adjust") => {
                Ok(json!({ "available": true, "percent": 80, "device": "intel_backlight" }))
            }
            (ServiceDomain::Compositor, "night_light_get") => Ok(json!({
                "enabled": false,
                "active": false,
                "mode": "off",
                "effective_kelvin": 6500,
                "target_night_kelvin": 4000,
                "hardware_ctm_active": false,
                "yielded_outputs": []
            })),
            (ServiceDomain::Compositor, "night_light_set") => Ok(json!({ "ok": true })),
            (ServiceDomain::Theme, "text_size") => Ok(json!(13.0)),
            (ServiceDomain::Theme, "set_text_size") => Ok(json!({ "ok": true, "base_size": 14.0 })),
            (ServiceDomain::Compositor, "workspaces") => {
                Ok(s.compositor_snapshot()["workspaces"].clone())
            }
            (ServiceDomain::Compositor, "active_layout") => {
                Ok(Value::String(s.active_layout.clone()))
            }
            (ServiceDomain::Compositor, "switch_workspace") => {
                if let Some(id) = params.as_u64() {
                    s.active_workspace = id as u32;
                }
                Ok(s.compositor_snapshot())
            }
            (ServiceDomain::Compositor, "cycle_layout") => {
                let idx = s
                    .available_layouts
                    .iter()
                    .position(|l| l == &s.active_layout)
                    .unwrap_or(0);
                let next = (idx + 1) % s.available_layouts.len();
                s.active_layout = s.available_layouts[next].clone();
                Ok(s.compositor_snapshot())
            }
            (ServiceDomain::Compositor, "set_layout") => {
                if let Some(layout) = params.as_str() {
                    s.active_layout = layout.to_owned();
                }
                Ok(s.compositor_snapshot())
            }

            (ServiceDomain::Clock, "now") => Ok(json!({
                "time_short": s.clock_time_short,
                "time_seconds": s.clock_time_seconds,
                "date_short": s.clock_date_short,
                "date_iso": s.clock_date_iso,
                "unix_seconds": 1_765_359_735_i64
            })),
            (ServiceDomain::Clock, "format") => Ok(Value::String(format!(
                "{} {}",
                s.clock_date_short, s.clock_time_short
            ))),

            (ServiceDomain::Tray, "items") => Ok(json!([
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
            ])),
            (ServiceDomain::Tray, "open_dbusmenu") => Ok(json!({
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
            })),
            (
                ServiceDomain::Tray,
                "activate"
                | "secondary_activate"
                | "scroll"
                | "click_menu_item"
                | "context_menu_fallback",
            ) => Ok(json!({ "ok": true })),

            (ServiceDomain::PipeWire, "audio_status" | "snapshot" | "state") => {
                Ok(s.pipewire_snapshot())
            }
            (ServiceDomain::PipeWire, "toggle_mute") => {
                s.sink_muted = !s.sink_muted;
                Ok(s.pipewire_snapshot())
            }
            (ServiceDomain::PipeWire, "set_volume") => {
                if let Some(arr) = params.as_array()
                    && let Some(vol) = arr.get(1).and_then(Value::as_f64)
                {
                    s.sink_volume = vol.clamp(0.0, 1.5);
                }
                Ok(s.pipewire_snapshot())
            }
            (ServiceDomain::PipeWire, "set_default_sink") => {
                if let Some(id) = params.as_u64() {
                    s.default_sink_id = id as u32;
                }
                Ok(s.pipewire_snapshot())
            }
            (ServiceDomain::PipeWire, _) => Ok(s.pipewire_snapshot()),

            (ServiceDomain::Network, "status") => Ok(s.network_snapshot()),
            (ServiceDomain::Network, "wifi_list") => {
                Ok(s.network_snapshot()["access_points"].clone())
            }
            (ServiceDomain::Network, "stats") => Ok(s.network_snapshot()["stats"].clone()),
            (ServiceDomain::Network, "set_radio") => {
                if let Some(enabled) = params.as_bool() {
                    s.wireless_enabled = enabled;
                }
                Ok(s.network_snapshot())
            }
            (ServiceDomain::Network, "scan" | "connect" | "disconnect" | "forget") => {
                Ok(json!({ "ok": true }))
            }

            (ServiceDomain::Power, "state") => Ok(s.power_snapshot()),
            (ServiceDomain::Power, "profiles") => {
                Ok(json!(["power-saver", "balanced", "performance"]))
            }
            (ServiceDomain::Power, "active_profile") => Ok(Value::String(s.active_profile.clone())),
            (ServiceDomain::Power, "set_profile") => {
                if let Some(prof) = params.as_str() {
                    s.active_profile = prof.to_owned();
                }
                Ok(json!({ "ok": true, "active_profile": s.active_profile }))
            }
            (ServiceDomain::Power, "set_charge_limit") => {
                if let Some(arr) = params.as_array() {
                    if let Some(enabled) = arr.first().and_then(Value::as_bool) {
                        s.charge_limit_enabled = enabled;
                    }
                    if let Some(pct) = arr.get(1).and_then(Value::as_u64) {
                        s.charge_limit_percent = pct as u32;
                    }
                }
                Ok(json!({ "ok": true }))
            }
            (ServiceDomain::Capture, "status") => Ok(json!({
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
            })),
            (ServiceDomain::Capture, _) => Ok(json!({ "ok": true })),
            (ServiceDomain::Power, "top_up_once") => Ok(json!({ "ok": true })),
            (ServiceDomain::Theme, "backgrounds") => Ok(json!([
                {
                    "path": "/home/tester/.config/kylver/wallpapers/everforest/01-forest.png",
                    "filename": "01-forest.png",
                    "label": "Forest",
                    "theme_slug": "everforest",
                    "is_user": true,
                    "is_video": false,
                    "is_active": true,
                    "thumbnail_path": "/cache/thumbs/forest.jpg",
                    "width": 1920,
                    "height": 1080,
                    "file_size": 500_000
                },
                {
                    "path": "/home/tester/.config/kylver/wallpapers/02-ridge.webp",
                    "filename": "02-ridge.webp",
                    "label": "Ridge",
                    "theme_slug": "",
                    "is_user": true,
                    "is_video": false,
                    "is_active": false,
                    "thumbnail_path": null,
                    "width": 2560,
                    "height": 1440,
                    "file_size": 2_000_000
                }
            ])),
            (ServiceDomain::Theme, "list") => Ok(json!([
                {
                    "slug": "tokyo-night",
                    "name": "Tokyo Night",
                    "dir": "",
                    "is_user": false,
                    "is_stock": true,
                    "deletable": false,
                    "is_active": true,
                    "is_light": false,
                    "preview_path": "/usr/share/kylver/themes/tokyo-night/bg.png",
                    "preview_file_size": 450_000,
                    "thumbnail_path": "/cache/thumbs/tokyo-night.jpg",
                    "background_count": 1,
                    "palette": {
                        "background": "#1a1b26",
                        "lighter_background": "#24283b",
                        "foreground": "#c0caf5",
                        "accent": "#7aa2f7",
                        "red": "#f7768e",
                        "orange": "#ff9e64",
                        "yellow": "#e0af68",
                        "green": "#9ece6a",
                        "blue": "#7aa2f7",
                        "magenta": "#bb9af7"
                    }
                },
                {
                    "slug": "everforest-light",
                    "name": "Everforest Light",
                    "dir": "",
                    "is_user": false,
                    "is_stock": true,
                    "deletable": false,
                    "is_active": false,
                    "is_light": true,
                    "preview_path": null,
                    "preview_file_size": null,
                    "thumbnail_path": null,
                    "background_count": 0,
                    "palette": {
                        "background": "#fdf6e3",
                        "lighter_background": "#f4f0d9",
                        "foreground": "#5c6a72",
                        "accent": "#8da101",
                        "red": "#f85552",
                        "orange": "#f57d26",
                        "yellow": "#dfa000",
                        "green": "#8da101",
                        "blue": "#3a94c5",
                        "magenta": "#df69ba"
                    }
                }
            ])),
            (ServiceDomain::Theme, "set_background") => Ok(json!({ "ok": true })),
            (ServiceDomain::Theme, "prefetch_thumbnails") => Ok(json!({ "ok": true, "queued": 2 })),

            _ => Ok(json!({ "ok": true })),
        }
    }

    fn notifications_status(&self, ext_id: &str) -> HostResult<Value> {
        let mut s = self.lock_state();
        s.notification_calls
            .push((ext_id.to_owned(), "status".to_owned()));
        Ok(json!({
            "owned_dbus": true,
            "dnd": s.dnd,
            "active_count": 1,
            "history_count": s.history.len(),
            "unread_count": s.unread_count,
            "muted_apps": []
        }))
    }

    fn notifications_list_active(&self, ext_id: &str) -> HostResult<Value> {
        let mut s = self.lock_state();
        s.notification_calls
            .push((ext_id.to_owned(), "list_active".to_owned()));
        let active: Vec<Value> = s
            .history
            .iter()
            .filter(|item| item["is_active"].as_bool().unwrap_or(false))
            .cloned()
            .collect();
        Ok(Value::Array(active))
    }

    fn notifications_list_history(&self, ext_id: &str, _limit: Option<usize>) -> HostResult<Value> {
        let mut s = self.lock_state();
        s.notification_calls
            .push((ext_id.to_owned(), "list_history".to_owned()));
        Ok(Value::Array(s.history.clone()))
    }

    fn notifications_is_dnd(&self, ext_id: &str) -> HostResult<bool> {
        let mut s = self.lock_state();
        s.notification_calls
            .push((ext_id.to_owned(), "is_dnd".to_owned()));
        Ok(s.dnd)
    }

    fn notifications_set_dnd(&self, ext_id: &str, enabled: bool) -> HostResult<bool> {
        let mut s = self.lock_state();
        s.notification_calls
            .push((ext_id.to_owned(), "set_dnd".to_owned()));
        s.dnd = enabled;
        Ok(s.dnd)
    }

    fn notifications_toggle_dnd(&self, ext_id: &str) -> HostResult<bool> {
        let mut s = self.lock_state();
        s.notification_calls
            .push((ext_id.to_owned(), "toggle_dnd".to_owned()));
        s.dnd = !s.dnd;
        Ok(s.dnd)
    }

    fn notifications_mark_all_read(&self, ext_id: &str) -> HostResult<()> {
        let mut s = self.lock_state();
        s.notification_calls
            .push((ext_id.to_owned(), "mark_all_read".to_owned()));
        s.unread_count = 0;
        for item in &mut s.history {
            if let Some(obj) = item.as_object_mut() {
                obj.insert("read".to_owned(), Value::Bool(true));
            }
        }
        Ok(())
    }

    fn notifications_remove_history(&self, ext_id: &str, id: u32) -> HostResult<bool> {
        let mut s = self.lock_state();
        s.notification_calls
            .push((ext_id.to_owned(), format!("remove_history:{id}")));
        let before = s.history.len();
        s.history
            .retain(|item| item["id"].as_u64() != Some(u64::from(id)));
        Ok(s.history.len() != before)
    }

    fn notifications_clear_history(&self, ext_id: &str) -> HostResult<()> {
        let mut s = self.lock_state();
        s.notification_calls
            .push((ext_id.to_owned(), "clear_history".to_owned()));
        s.history.clear();
        s.unread_count = 0;
        Ok(())
    }

    fn notifications_set_app_muted(
        &self,
        ext_id: &str,
        app_name: &str,
        muted: bool,
    ) -> HostResult<()> {
        self.lock_state().notification_calls.push((
            ext_id.to_owned(),
            format!("set_app_muted:{app_name}:{muted}"),
        ));
        Ok(())
    }

    fn notifications_invoke(&self, ext_id: &str, id: Option<u32>) -> HostResult<bool> {
        self.lock_state()
            .notification_calls
            .push((ext_id.to_owned(), format!("invoke:{id:?}")));
        Ok(true)
    }

    fn notifications_invoke_action(&self, ext_id: &str, id: u32, key: &str) -> HostResult<bool> {
        self.lock_state()
            .notification_calls
            .push((ext_id.to_owned(), format!("invoke_action:{id}:{key}")));
        Ok(true)
    }

    fn notifications_send_test(&self, ext_id: &str) -> HostResult<u32> {
        self.lock_state()
            .notification_calls
            .push((ext_id.to_owned(), "send_test".to_owned()));
        Ok(999)
    }
}

fn bundled_extensions_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions")
}

fn assert_not_error_badge(ext_id: &str, node: &ViewNode) {
    if let ViewNode::BarIconButton { props, .. } = node
        && let Some(key) = &props.events.key
    {
        assert!(
            !key.starts_with("error:"),
            "extension '{ext_id}' rendered an isolated error badge: {node:?}"
        );
    }
}

fn count_nodes(node: &ViewNode) -> usize {
    match node {
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. }
        | ViewNode::Box { children, .. } => 1 + children.iter().map(count_nodes).sum::<usize>(),
        ViewNode::PanelHero { trailing, .. } | ViewNode::SectionHeader { trailing, .. } => {
            1 + trailing.as_deref().map_or(0, count_nodes)
        }
        _ => 1,
    }
}

fn collect_texts<'a>(node: &'a ViewNode, out: &mut Vec<&'a str>) {
    match node {
        ViewNode::Text { text, .. } => out.push(text.as_str()),
        ViewNode::BarIconButton {
            label: Some(lbl), ..
        } => {
            out.push(lbl.as_str());
        }
        ViewNode::Button { label, .. } => out.push(label.as_str()),
        ViewNode::Toggle {
            label, description, ..
        } => {
            out.push(label.as_str());
            if let Some(desc) = description {
                out.push(desc.as_str());
            }
        }
        ViewNode::Segmented { options, .. } => {
            for opt in options {
                out.push(opt.label.as_str());
            }
        }
        ViewNode::PanelHero {
            title,
            subtitle,
            trailing,
            ..
        } => {
            out.push(title.as_str());
            if let Some(sub) = subtitle {
                out.push(sub.as_str());
            }
            if let Some(tr) = trailing {
                collect_texts(tr, out);
            }
        }
        ViewNode::SectionHeader {
            title, trailing, ..
        } => {
            out.push(title.as_str());
            if let Some(tr) = trailing {
                collect_texts(tr, out);
            }
        }
        ViewNode::MenuRow { label, .. } => out.push(label.as_str()),
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. }
        | ViewNode::Box { children, .. } => {
            for child in children {
                collect_texts(child, out);
            }
        }
        _ => {}
    }
}

#[test]
fn all_bundled_extensions_discover_load_render_and_handle_actions_cleanly() {
    let host = Arc::new(RealisticMockHostBridge::default());
    let mut mgr = ExtensionManager::with_dirs(host.clone(), Some(bundled_extensions_dir()), None);

    let load_errors = mgr.discover_and_load();
    assert!(
        load_errors.is_empty(),
        "expected ZERO load errors across all bundled extensions, got: {load_errors:?}"
    );

    let summaries = mgr.list_extensions();
    let loaded_ids: Vec<&str> = summaries.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(loaded_ids, BUNDLED_EXTENSION_IDS);

    for summary in &summaries {
        assert_eq!(summary.source, ManifestSource::Bundled);
        assert_eq!(
            summary.status,
            ExtensionStatus::Active,
            "extension '{}' failed to activate",
            summary.id
        );
    }

    let monitor_ctx = MonitorCtx {
        monitor_name: "DP-1".to_owned(),
        ..MonitorCtx::default()
    };
    let panel_ctx = PanelCtx {
        monitor_name: "DP-1".to_owned(),
        ..PanelCtx::default()
    };
    let overlay_ctx = OverlayCtx {
        monitor_name: "DP-1".to_owned(),
        ..OverlayCtx::default()
    };

    // -------------------------------------------------------------------------
    // 1. kylver.workspaces (bar)
    // -------------------------------------------------------------------------
    assert!(
        mgr.extension_manifest("kylver.workspaces")
            .expect("workspaces manifest")
            .has_kind(ExtensionKind::Bar)
    );
    let ws_bar = mgr
        .render_bar("kylver.workspaces", &monitor_ctx)
        .expect("kylver.workspaces must render bar ViewNode");
    assert_not_error_badge("kylver.workspaces", &ws_bar);
    assert!(
        count_nodes(&ws_bar) >= 7,
        "expected >= 5 slots + occupied ws 6 + layout badge"
    );
    let mut ws_texts = Vec::new();
    collect_texts(&ws_bar, &mut ws_texts);
    assert!(
        ws_texts.contains(&"Master"),
        "expected Master badge, got {ws_texts:?}"
    );

    mgr.dispatch_action("kylver.workspaces", "switch_workspace", json!({ "id": 2 }))
        .expect("switch_workspace action");
    mgr.dispatch_action("kylver.workspaces", "cycle_layout", Value::Null)
        .expect("cycle_layout action");
    let ws_bar_after = mgr
        .render_bar("kylver.workspaces", &monitor_ctx)
        .expect("workspaces rerender");
    assert_not_error_badge("kylver.workspaces", &ws_bar_after);
    let mut ws_texts_after = Vec::new();
    collect_texts(&ws_bar_after, &mut ws_texts_after);
    assert!(
        ws_texts_after.contains(&"Dwindle"),
        "expected cycled Dwindle badge, got {ws_texts_after:?}"
    );
    assert_eq!(host.lock_state().active_workspace, 2);
    assert_eq!(host.lock_state().active_layout, "dwindle");

    // -------------------------------------------------------------------------
    // 2. kylver.clock (bar)
    // -------------------------------------------------------------------------
    let clock_bar = mgr
        .render_bar("kylver.clock", &monitor_ctx)
        .expect("kylver.clock must render bar ViewNode");
    assert_not_error_badge("kylver.clock", &clock_bar);
    let mut clock_texts = Vec::new();
    collect_texts(&clock_bar, &mut clock_texts);
    assert!(
        clock_texts.iter().any(|t| t.contains("09:42")),
        "expected formatted clock time, got {clock_texts:?}"
    );

    mgr.dispatch_action("kylver.clock", "toggle_seconds", Value::Null)
        .expect("toggle_seconds action");
    mgr.dispatch_action("kylver.clock", "cycle_mode", Value::Null)
        .expect("cycle_mode action");
    let clock_bar_after = mgr
        .render_bar("kylver.clock", &monitor_ctx)
        .expect("clock rerender");
    let mut clock_texts_after = Vec::new();
    collect_texts(&clock_bar_after, &mut clock_texts_after);
    assert!(
        clock_texts_after.iter().any(|t| t.contains("09:42:15")),
        "expected seconds after toggle_seconds, got {clock_texts_after:?}"
    );

    // -------------------------------------------------------------------------
    // 3. kylver.tray (bar + panel)
    // -------------------------------------------------------------------------
    let tray_bar = mgr
        .render_bar("kylver.tray", &monitor_ctx)
        .expect("kylver.tray must render bar ViewNode");
    assert_not_error_badge("kylver.tray", &tray_bar);
    assert!(count_nodes(&tray_bar) >= 3);

    let tray_manage = mgr
        .render_panel("kylver.tray", &panel_ctx)
        .expect("kylver.tray must render manage panel ViewNode");
    assert_not_error_badge("kylver.tray", &tray_manage);
    let mut tray_texts = Vec::new();
    collect_texts(&tray_manage, &mut tray_texts);
    assert!(
        tray_texts.contains(&"Discord"),
        "expected Discord tray item in Manage Tray panel, got {tray_texts:?}"
    );
    assert!(
        !tray_texts.contains(&"NetworkManager"),
        "shell-owned nm-applet should be filtered out by default"
    );

    mgr.dispatch_action(
        "kylver.tray",
        "manage_toggle_pin",
        json!({ "id": "discord" }),
    )
    .expect("manage_toggle_pin");
    mgr.dispatch_action(
        "kylver.tray",
        "item_context_menu",
        json!({
            "id": ":1.42/StatusNotifierItem",
            "item_id": "discord",
            "title": "Discord",
            "has_menu": true
        }),
    )
    .expect("item_context_menu");
    let tray_menu = mgr
        .render_panel("kylver.tray", &panel_ctx)
        .expect("kylver.tray must render DBusMenu ViewNode");
    assert_not_error_badge("kylver.tray", &tray_menu);
    let mut menu_texts = Vec::new();
    collect_texts(&tray_menu, &mut menu_texts);
    assert!(
        menu_texts.contains(&"Open Discord") && menu_texts.contains(&"Quit"),
        "expected cleaned DBusMenu entries, got {menu_texts:?}"
    );
    mgr.dispatch_action("kylver.tray", "menu_click_item", json!({ "menu_id": 1 }))
        .expect("menu_click_item");

    // -------------------------------------------------------------------------
    // 4. kylver.audio (bar + panel)
    // -------------------------------------------------------------------------
    let audio_bar = mgr
        .render_bar("kylver.audio", &monitor_ctx)
        .expect("kylver.audio must render bar ViewNode");
    assert_not_error_badge("kylver.audio", &audio_bar);

    let audio_panel = mgr
        .render_panel("kylver.audio", &panel_ctx)
        .expect("kylver.audio must render panel ViewNode");
    assert_not_error_badge("kylver.audio", &audio_panel);
    let mut audio_texts = Vec::new();
    collect_texts(&audio_panel, &mut audio_texts);
    assert!(
        audio_texts.contains(&"Built-in Speakers")
            && audio_texts.contains(&"Studio Headphones")
            && audio_texts.contains(&"Firefox"),
        "expected sinks and app stream in audio panel, got {audio_texts:?}"
    );

    mgr.dispatch_action("kylver.audio", "toggle_output_mute", Value::Null)
        .expect("toggle_output_mute");
    assert!(host.lock_state().sink_muted);
    mgr.dispatch_action(
        "kylver.audio",
        "output_volume_change",
        json!({ "value": 85 }),
    )
    .expect("output_volume_change");
    assert!((host.lock_state().sink_volume - 0.85).abs() < 1e-6);
    mgr.dispatch_action("kylver.audio", "set_default_sink", json!({ "id": 43 }))
        .expect("set_default_sink");
    assert_eq!(host.lock_state().default_sink_id, 43);

    // -------------------------------------------------------------------------
    // 5. kylver.network (bar + panel)
    // -------------------------------------------------------------------------
    let net_bar = mgr
        .render_bar("kylver.network", &monitor_ctx)
        .expect("kylver.network must render bar ViewNode");
    assert_not_error_badge("kylver.network", &net_bar);

    let net_panel = mgr
        .render_panel("kylver.network", &panel_ctx)
        .expect("kylver.network must render panel ViewNode");
    assert_not_error_badge("kylver.network", &net_panel);
    let mut net_texts = Vec::new();
    collect_texts(&net_panel, &mut net_texts);
    assert!(
        net_texts.contains(&"KylverLab-5G") && net_texts.contains(&"CoffeeShop-Guest"),
        "expected Wi-Fi SSIDs in network panel, got {net_texts:?}"
    );

    mgr.dispatch_action(
        "kylver.network",
        "select_ap",
        json!({
            "ssid": "CoffeeShop-Guest",
            "bssid": "AA:BB:CC:DD:EE:02",
            "secured": true,
            "known": false
        }),
    )
    .expect("select_ap opens passphrase prompt");
    let net_panel_prompt = mgr
        .render_panel("kylver.network", &panel_ctx)
        .expect("network panel with prompt");
    let mut prompt_texts = Vec::new();
    collect_texts(&net_panel_prompt, &mut prompt_texts);
    assert!(
        prompt_texts.contains(&"Connect to CoffeeShop-Guest"),
        "expected inline passphrase prompt, got {prompt_texts:?}"
    );
    mgr.dispatch_action(
        "kylver.network",
        "password_submit",
        json!({ "value": "secret-pass" }),
    )
    .expect("password_submit");
    mgr.dispatch_action(
        "kylver.network",
        "toggle_radio",
        json!({ "checked": false }),
    )
    .expect("toggle_radio");
    assert!(!host.lock_state().wireless_enabled);

    // -------------------------------------------------------------------------
    // 6. kylver.power (bar + panel)
    // -------------------------------------------------------------------------
    let power_bar = mgr
        .render_bar("kylver.power", &monitor_ctx)
        .expect("kylver.power must render bar ViewNode");
    assert_not_error_badge("kylver.power", &power_bar);
    let mut power_bar_texts = Vec::new();
    collect_texts(&power_bar, &mut power_bar_texts);
    assert!(
        power_bar_texts.contains(&"78%"),
        "expected battery percentage label, got {power_bar_texts:?}"
    );

    let power_panel = mgr
        .render_panel("kylver.power", &panel_ctx)
        .expect("kylver.power must render panel ViewNode");
    assert_not_error_badge("kylver.power", &power_panel);
    assert!(count_nodes(&power_panel) >= 12);

    mgr.dispatch_action(
        "kylver.power",
        "set_power_profile",
        json!({ "value": "performance" }),
    )
    .expect("set_power_profile");
    assert_eq!(host.lock_state().active_profile, "performance");
    mgr.dispatch_action(
        "kylver.power",
        "toggle_charge_limit",
        json!({ "checked": false }),
    )
    .expect("toggle_charge_limit");
    assert!(!host.lock_state().charge_limit_enabled);

    // -------------------------------------------------------------------------
    // 7. kylver.notifications (bar + panel)
    // -------------------------------------------------------------------------
    let notif_bar = mgr
        .render_bar("kylver.notifications", &monitor_ctx)
        .expect("kylver.notifications must render bar ViewNode");
    assert_not_error_badge("kylver.notifications", &notif_bar);
    let mut notif_bar_texts = Vec::new();
    collect_texts(&notif_bar, &mut notif_bar_texts);
    assert!(
        notif_bar_texts.contains(&"2"),
        "expected unread badge '2', got {notif_bar_texts:?}"
    );

    let notif_panel = mgr
        .render_panel("kylver.notifications", &panel_ctx)
        .expect("kylver.notifications must render panel ViewNode");
    assert_not_error_badge("kylver.notifications", &notif_panel);
    let mut notif_panel_texts = Vec::new();
    collect_texts(&notif_panel, &mut notif_panel_texts);
    assert!(
        notif_panel_texts.contains(&"Build succeeded")
            && notif_panel_texts.contains(&"Low disk space"),
        "expected notification entries in panel, got {notif_panel_texts:?}"
    );

    mgr.dispatch_action("kylver.notifications", "toggle_dnd", Value::Null)
        .expect("toggle_dnd");
    assert!(host.lock_state().dnd);
    mgr.dispatch_action("kylver.notifications", "clear_history", Value::Null)
        .expect("clear_history");
    assert!(host.lock_state().history.is_empty());

    // -------------------------------------------------------------------------
    // 8. kylver.osd (hud)
    // -------------------------------------------------------------------------
    assert!(
        mgr.extension_manifest("kylver.osd")
            .expect("osd manifest")
            .has_kind(ExtensionKind::Hud)
    );
    assert!(
        mgr.render_hud("kylver.osd", &overlay_ctx).is_none(),
        "kylver.osd must return None when inactive for zero idle HUD overhead"
    );

    let notified_brightness = mgr.deliver_event(
        "osd.brightness",
        json!({ "label": "Brightness", "percent": 72, "timeout_ms": 200 }),
    );
    assert!(
        notified_brightness.iter().any(|id| id == "kylver.osd"),
        "kylver.osd must subscribe to osd.brightness"
    );
    let osd_hud = mgr
        .render_hud("kylver.osd", &overlay_ctx)
        .expect("kylver.osd must render HUD pill after osd.brightness event");
    assert_not_error_badge("kylver.osd", &osd_hud);
    let mut osd_texts = Vec::new();
    collect_texts(&osd_hud, &mut osd_texts);
    assert!(
        osd_texts.contains(&"Brightness") && osd_texts.contains(&"72%"),
        "expected Brightness 72% OSD pill, got {osd_texts:?}"
    );

    // Auto-dismiss timer hides OSD pill cleanly.
    let fired = mgr.tick_timers(Instant::now() + Duration::from_millis(500));
    assert!(
        fired.iter().any(|id| id == "kylver.osd"),
        "expected OSD dismiss timer to fire"
    );
    assert!(
        mgr.render_hud("kylver.osd", &overlay_ctx).is_none(),
        "OSD pill should hide after dismiss timer fires"
    );

    // Reactive PipeWire volume change also triggers the OSD pill.
    let updated_pw = host.lock_state().pipewire_snapshot();
    let notified_pw = mgr.deliver_event("pipewire.changed", updated_pw);
    assert!(notified_pw.iter().any(|id| id == "kylver.osd"));
    let vol_hud = mgr
        .render_hud("kylver.osd", &overlay_ctx)
        .expect("kylver.osd must render volume HUD pill after pipewire.changed");
    assert_not_error_badge("kylver.osd", &vol_hud);

    // -------------------------------------------------------------------------
    // Final invariant: ZERO extensions entered Error status during full run.
    // -------------------------------------------------------------------------
    for id in BUNDLED_EXTENSION_IDS {
        assert_eq!(
            mgr.extension_status(id),
            Some(&ExtensionStatus::Active),
            "extension '{id}' entered non-Active status"
        );
        let diag = mgr.diagnostics(id).expect("extension diagnostics");
        assert_eq!(
            diag.errors, 0,
            "extension '{id}' recorded runtime errors: {diag:?}"
        );
    }
}

#[test]
fn multi_monitor_render_bar_preserves_open_panel_state_and_timers() {
    let host = Arc::new(RealisticMockHostBridge::default());
    let mut mgr = ExtensionManager::with_dirs(host.clone(), Some(bundled_extensions_dir()), None);
    let load_errors = mgr.discover_and_load();
    assert!(load_errors.is_empty(), "load errors: {load_errors:?}");

    let dp1_open = MonitorCtx {
        monitor_name: "DP-1".to_owned(),
        panel_open: true,
        ..MonitorCtx::default()
    };
    let dp1_closed = MonitorCtx {
        monitor_name: "DP-1".to_owned(),
        panel_open: false,
        ..MonitorCtx::default()
    };
    let dp2_closed = MonitorCtx {
        monitor_name: "DP-2".to_owned(),
        panel_open: false,
        ..MonitorCtx::default()
    };
    let panel_ctx = PanelCtx {
        monitor_name: "DP-1".to_owned(),
        ..PanelCtx::default()
    };

    // --- 1. kylver.tray: rendering DP-2 (panel_open = false) must NOT wipe DP-1's open DBusMenu ---
    mgr.dispatch_action(
        "kylver.tray",
        "item_context_menu",
        json!({
            "id": ":1.42/StatusNotifierItem",
            "item_id": "discord",
            "title": "Discord",
            "has_menu": true
        }),
    )
    .expect("open tray dbusmenu");
    let _ = mgr
        .render_bar("kylver.tray", &dp1_open)
        .expect("tray bar DP-1 open");
    let _ = mgr
        .render_bar("kylver.tray", &dp2_closed)
        .expect("tray bar DP-2 closed");

    let tray_panel_while_dp1_open = mgr
        .render_panel("kylver.tray", &panel_ctx)
        .expect("tray dbusmenu preserved across DP-2 render");
    assert_not_error_badge("kylver.tray", &tray_panel_while_dp1_open);
    let mut menu_texts = Vec::new();
    collect_texts(&tray_panel_while_dp1_open, &mut menu_texts);
    assert!(
        menu_texts.contains(&"Open Discord") && menu_texts.contains(&"Quit"),
        "expected DBusMenu to remain open after DP-2 render_bar, got {menu_texts:?}"
    );

    // Once DP-1 also closes, menu state clears cleanly back to Manage Tray.
    let _ = mgr
        .render_bar("kylver.tray", &dp1_closed)
        .expect("tray bar DP-1 closed");
    let tray_panel_after_close = mgr
        .render_panel("kylver.tray", &panel_ctx)
        .expect("tray manage fallback after close");
    let mut manage_texts = Vec::new();
    collect_texts(&tray_panel_after_close, &mut manage_texts);
    assert!(
        manage_texts.contains(&"System Tray"),
        "expected cleared menu to fall back to System Tray manager, got {manage_texts:?}"
    );

    // --- 2. kylver.network: rendering DP-2 (panel_open = false) must NOT cancel DP-1's live stats timer ---
    let _ = mgr
        .render_bar("kylver.network", &dp1_open)
        .expect("network bar DP-1 open");
    let _ = mgr
        .render_bar("kylver.network", &dp2_closed)
        .expect("network bar DP-2 closed");

    let stats_calls_before = host
        .lock_state()
        .service_calls
        .iter()
        .filter(|(ext, dom, method, _)| {
            ext == "kylver.network" && *dom == ServiceDomain::Network && method == "stats"
        })
        .count();

    let fired = mgr.tick_timers(Instant::now() + Duration::from_millis(2_000));
    assert!(
        fired.iter().any(|id| id == "kylver.network"),
        "expected network.stats_tick timer to survive DP-2 render_bar"
    );

    let stats_calls_after = host
        .lock_state()
        .service_calls
        .iter()
        .filter(|(ext, dom, method, _)| {
            ext == "kylver.network" && *dom == ServiceDomain::Network && method == "stats"
        })
        .count();
    assert!(
        stats_calls_after > stats_calls_before,
        "expected live stats query on timer tick while DP-1 panel is open"
    );

    // Closing DP-1 cancels the stats timer so idle network extension stops polling.
    let _ = mgr
        .render_bar("kylver.network", &dp1_closed)
        .expect("network bar DP-1 closed");
    let fired_after_close = mgr.tick_timers(Instant::now() + Duration::from_millis(5_000));
    assert!(
        !fired_after_close.iter().any(|id| id == "kylver.network"),
        "network stats timer must be cancelled once all monitors close the panel"
    );

    // --- 3. kylver.power: per-monitor panel_open tracking preserves open state across monitors ---
    let power_dp1 = mgr
        .render_bar("kylver.power", &dp1_open)
        .expect("power bar DP-1 open");
    assert!(matches!(
        power_dp1,
        ViewNode::BarIconButton { active: true, .. }
    ));
    let power_dp2 = mgr
        .render_bar("kylver.power", &dp2_closed)
        .expect("power bar DP-2 closed");
    assert!(matches!(
        power_dp2,
        ViewNode::BarIconButton { active: false, .. }
    ));
    // Toggling via IPC while DP-1 is open closes the panel (proving DP-2 didn't clobber panel_open to false).
    let toggle_res = mgr
        .on_ipc("kylver.power", "toggle", Vec::new())
        .expect("power ipc toggle");
    assert_eq!(toggle_res["open"], Value::Bool(false));
}

#[test]
fn capture_extension_idle_bar_recording_pill_timer_and_panel_work() {
    let host = Arc::new(RealisticMockHostBridge::default());
    let mut mgr = ExtensionManager::with_dirs(host.clone(), Some(bundled_extensions_dir()), None);
    let load_errors = mgr.discover_and_load();
    assert!(load_errors.is_empty(), "load errors: {load_errors:?}");
    let monitor_ctx = MonitorCtx {
        monitor_name: "DP-1".to_owned(),
        ..MonitorCtx::default()
    };

    // Idle bar renders both Screenshot and Record toggle buttons in a compact Row.
    let idle_bar = mgr
        .render_bar("kylver.capture", &monitor_ctx)
        .expect("capture idle bar");
    assert!(
        matches!(idle_bar, ViewNode::Row { ref children, .. } if children.len() == 2),
        "expected idle capture bar row with 2 toggles (screenshot + record), got {idle_bar:?}"
    );

    // Transitioning to active recording switches bar widget to the urgent REC pill and starts 1s timer.
    let touched = mgr.deliver_event(
        "capture.changed",
        json!({
            "status": {
                "recording": true,
                "audio": "mic",
                "fps": 60,
                "include_cursor": true,
                "encoder": "h264_nvenc",
                "region": [0, 0, 1920, 1080],
                "elapsed_ms": 5000,
                "frames_written": 300
            },
            "recent": []
        }),
    );
    assert!(touched.iter().any(|id| id == "kylver.capture"));

    // PipeWire mic peak update drives the live mic-level halo without errors.
    let _ = mgr.deliver_event(
        "pipewire.changed",
        json!({ "mic_peak": { "peak_db": -20.0 } }),
    );

    // 1-second timer tick advances elapsed timer from 00:05 -> 00:06.
    let fired = mgr.tick_timers(Instant::now() + Duration::from_millis(1_100));
    assert!(fired.iter().any(|id| id == "kylver.capture"));

    let rec_bar = mgr
        .render_bar("kylver.capture", &monitor_ctx)
        .expect("capture recording bar");
    let mut rec_texts = Vec::new();
    collect_texts(&rec_bar, &mut rec_texts);
    assert!(
        rec_texts.contains(&"REC 00:06"),
        "expected REC 00:06 pill text, got {rec_texts:?}"
    );

    // Clicking stop triggers shell.capture.record_stop.
    mgr.on_action("kylver.capture", "stop_recording", Value::Null)
        .expect("stop_recording action");
    assert!(
        host.lock_state()
            .service_calls
            .iter()
            .any(|(ext, dom, m, _)| {
                ext == "kylver.capture" && *dom == ServiceDomain::Capture && m == "record_stop"
            }),
        "expected shell.capture.record_stop call"
    );

    // Returning to idle cancels the 1s timer so idle capture uses zero background ticks.
    let _ = mgr.deliver_event(
        "capture.changed",
        json!({
            "status": {
                "recording": false,
                "audio": "none",
                "fps": 0,
                "include_cursor": false,
                "elapsed_ms": 0,
                "frames_written": 0
            },
            "recent": [
                {
                    "kind": "recording",
                    "path": "/tmp/kylver-rec.mp4",
                    "filename": "kylver-rec.mp4",
                    "width": 1920,
                    "height": 1080,
                    "duration_ms": 6000
                }
            ]
        }),
    );
    let fired_idle = mgr.tick_timers(Instant::now() + Duration::from_millis(3_000));
    assert!(
        !fired_idle.iter().any(|id| id == "kylver.capture"),
        "capture timer must be cancelled once recording stops"
    );

    // Panel renders Quick Capture controls and recent capture entry.
    let panel = mgr
        .render_panel(
            "kylver.capture",
            &PanelCtx {
                width: 340.0,
                monitor_name: "DP-1".to_owned(),
                ..PanelCtx::default()
            },
        )
        .expect("capture panel render");
    let mut panel_texts = Vec::new();
    collect_texts(&panel, &mut panel_texts);
    assert!(
        panel_texts.contains(&"Screen & Video Capture"),
        "expected panel header, got {panel_texts:?}; node={panel:?}"
    );
}

#[test]
fn wallpaper_picker_modal_renders_carousel_and_applies_selection() {
    let bridge = Arc::new(RealisticMockHostBridge::default());
    let mut mgr = ExtensionManager::with_dirs(
        Arc::clone(&bridge) as Arc<dyn HostBridge>,
        Some(bundled_extensions_dir()),
        None,
    );
    let load_errors = mgr.discover_and_load();
    assert!(
        load_errors.is_empty(),
        "bundled extensions must load cleanly: {load_errors:?}"
    );

    assert_eq!(
        mgr.resolve_modal_id("picker.wallpaper").as_deref(),
        Some("kylver.wallpaper-picker")
    );

    let modal_ctx = ModalCtx {
        monitor_name: "DP-1".to_owned(),
        monitor_width: 1920,
        monitor_height: 1080,
        scale: 1.0,
        font_scale: 1.0,
        corner_radius: 8.0,
        reduce_motion: false,
        is_light: false,
        args: json!({}),
        open_generation: 1,
    };
    let open = mgr
        .on_modal_open("kylver.wallpaper-picker", json!({}), &modal_ctx)
        .expect("wallpaper picker on_open");
    assert!(!open.cancel);

    let modal_tree = mgr
        .render_modal("kylver.wallpaper-picker", &modal_ctx)
        .expect("wallpaper picker render_modal");
    assert!(count_nodes(&modal_tree) >= 4);

    // ArrowRight moves selection to the second wallpaper, Enter applies it & closes modal.
    assert!(mgr.on_modal_key("kylver.wallpaper-picker", json!({ "key": "ArrowRight" })));
    assert!(mgr.on_modal_key("kylver.wallpaper-picker", json!({ "key": "Enter" })));

    let state = bridge.lock_state();
    assert!(
        state.service_calls.iter().any(|(ext, dom, method, _)| {
            ext == "kylver.wallpaper-picker"
                && *dom == ServiceDomain::Theme
                && method == "set_background"
        }),
        "Enter must invoke shell.theme.set_background; calls={:?}",
        state.service_calls
    );
    assert!(
        state.ui_commands.iter().any(|(ext, cmd)| {
            ext == "kylver.wallpaper-picker"
                && matches!(cmd, UiCommand::CloseModal { modal_id, .. } if modal_id.as_deref() == Some("kylver.wallpaper-picker"))
        }),
        "Enter must close modal; ui_commands={:?}",
        state.ui_commands
    );
}

#[test]
fn perf_and_monitor_bundled_extensions_render_and_dispatch_actions() {
    let bridge = Arc::new(RealisticMockHostBridge::default());
    let mut mgr = ExtensionManager::with_dirs(
        Arc::clone(&bridge) as Arc<dyn HostBridge>,
        Some(bundled_extensions_dir()),
        None,
    );
    let load_errors = mgr.discover_and_load();
    assert!(
        load_errors.is_empty(),
        "bundled extensions must load cleanly: {load_errors:?}"
    );

    let mon_ctx = MonitorCtx {
        monitor_name: "DP-1".to_owned(),
        width: 2560,
        height: 1440,
        scale: 1.0,
        bar_position: "top".to_owned(),
        bar_thickness: 30.0,
        font_scale: 1.0,
        vertical: false,
        panel_open: false,
        fullscreen: false,
        reduce_motion: false,
    };

    // 1. kylver.perf renders FPS and CPU% from CompositorSnapshot.
    let perf_bar = mgr
        .render_bar("kylver.perf", &mon_ctx)
        .expect("kylver.perf bar node");
    let mut perf_texts = Vec::new();
    collect_texts(&perf_bar, &mut perf_texts);
    assert!(
        perf_texts.iter().any(|t| t.contains("144 FPS")),
        "expected FPS text, got {perf_texts:?}"
    );
    assert!(
        perf_texts.iter().any(|t| t.contains("3.4%")),
        "expected CPU% text, got {perf_texts:?}"
    );

    // 2. kylver.monitor renders bar icon + panel with Scale, Resolution, Refresh Rate, Arrangement.
    let monitor_bar = mgr
        .render_bar("kylver.monitor", &mon_ctx)
        .expect("kylver.monitor bar node");
    assert!(count_nodes(&monitor_bar) >= 1);

    let panel_ctx = PanelCtx {
        panel_id: Some("kylver.monitor".to_owned()),
        monitor_name: "DP-1".to_owned(),
        width: 340.0,
        max_height: 540.0,
        font_scale: 1.0,
        reduce_motion: false,
    };
    let monitor_panel = mgr
        .render_panel("kylver.monitor", &panel_ctx)
        .expect("kylver.monitor panel node");
    let mut panel_texts = Vec::new();
    collect_texts(&monitor_panel, &mut panel_texts);
    for expected in [
        "Studio Display DP-1",
        "Night Light",
        "Scale",
        "Resolution",
        "Refresh Rate",
        "Arrangement",
    ] {
        assert!(
            panel_texts.contains(&expected),
            "expected '{expected}' in kylver.monitor panel, got {panel_texts:?}"
        );
    }

    // 3. Actions forward cleanly to shell.compositor.set_monitor, night_light_set, brightness_set,
    //    and shell.theme.set_text_size.
    mgr.on_action(
        "kylver.monitor",
        "set_scale",
        json!({ "monitor": "DP-1", "scale": 1.25, "scale_120": 150 }),
    )
    .expect("set_scale action");
    mgr.on_action("kylver.monitor", "text_size_commit", json!({ "value": 5 }))
        .expect("text_size_commit action");
    mgr.on_action(
        "kylver.monitor",
        "brightness_commit",
        json!({ "value": 64 }),
    )
    .expect("brightness_commit action");
    mgr.on_action(
        "kylver.monitor",
        "night_light_toggle",
        json!({ "checked": true }),
    )
    .expect("night_light_toggle action");
    mgr.on_action(
        "kylver.monitor",
        "night_light_temp_commit",
        json!({ "value": 3400 }),
    )
    .expect("night_light_temp_commit action");

    let state = bridge.lock_state();
    assert!(state.service_calls.iter().any(|(ext, dom, method, _)| {
        ext == "kylver.monitor" && *dom == ServiceDomain::Compositor && method == "set_monitor"
    }));
    assert!(
        state
            .service_calls
            .iter()
            .any(|(ext, dom, method, params)| {
                ext == "kylver.monitor"
                    && *dom == ServiceDomain::Compositor
                    && method == "brightness_set"
                    && *params == json!([64, "DP-1"])
            })
    );
    assert!(
        state
            .service_calls
            .iter()
            .any(|(ext, dom, method, params)| {
                ext == "kylver.monitor"
                    && *dom == ServiceDomain::Compositor
                    && method == "night_light_set"
                    && params.get("enabled") == Some(&json!(true))
                    && params.get("temperature_k") == Some(&json!(3400))
            })
    );
    assert!(state.service_calls.iter().any(|(ext, dom, method, _)| {
        ext == "kylver.monitor" && *dom == ServiceDomain::Theme && method == "set_text_size"
    }));
}

#[test]
fn audio_and_monitor_wheel_actions_follow_positive_up_convention() {
    let bridge = Arc::new(RealisticMockHostBridge::default());
    let mut mgr = ExtensionManager::with_dirs(
        Arc::clone(&bridge) as Arc<dyn HostBridge>,
        Some(bundled_extensions_dir()),
        None,
    );
    assert!(mgr.discover_and_load().is_empty());

    // 1. Audio wheel UP (`steps_y = +1`, `direction = "up"`) increases volume; DOWN decreases it.
    let vol_before = bridge.lock_state().sink_volume;
    mgr.on_action(
        "kylver.audio",
        "wheel_volume",
        json!({ "dx": 0.0, "dy": 15.0, "delta_y": 15.0, "steps_y": 1, "step_y": 1, "direction": "up" }),
    )
    .expect("audio wheel up");
    let vol_after_up = bridge.lock_state().sink_volume;
    assert!(
        vol_after_up > vol_before + 0.01,
        "wheel UP must increase audio volume: before={vol_before}, after_up={vol_after_up}"
    );

    mgr.on_action(
        "kylver.audio",
        "wheel_volume",
        json!({ "dx": 0.0, "dy": -15.0, "delta_y": -15.0, "steps_y": -1, "step_y": -1, "direction": "down" }),
    )
    .expect("audio wheel down");
    let vol_after_down = bridge.lock_state().sink_volume;
    assert!(
        (vol_after_down - vol_before).abs() < 1e-3,
        "wheel DOWN must return audio volume to baseline: before={vol_before}, after_down={vol_after_down}"
    );

    // 2. Monitor brightness wheel UP (`steps_y = +1`) sends positive delta; DOWN sends negative delta.
    mgr.on_action(
        "kylver.monitor",
        "bar_wheel",
        json!({ "dx": 0.0, "dy": 15.0, "delta_y": 15.0, "steps_y": 1, "step_y": 1, "direction": "up" }),
    )
    .expect("monitor wheel up");
    mgr.on_action(
        "kylver.monitor",
        "bar_wheel",
        json!({ "dx": 0.0, "dy": -15.0, "delta_y": -15.0, "steps_y": -1, "step_y": -1, "direction": "down" }),
    )
    .expect("monitor wheel down");

    let state = bridge.lock_state();
    let deltas: Vec<i64> = state
        .service_calls
        .iter()
        .filter(|(ext, dom, method, _)| {
            ext == "kylver.monitor"
                && *dom == ServiceDomain::Compositor
                && method == "brightness_adjust"
        })
        .filter_map(|(_, _, _, params)| params.get("delta").and_then(serde_json::Value::as_i64))
        .collect();
    assert_eq!(
        deltas,
        vec![5, -5],
        "monitor bar_wheel UP must emit +5 and DOWN must emit -5, got {deltas:?}"
    );
}

#[test]
fn monitor_extension_multi_output_ddc_brightness_night_light_and_head_toggles() {
    let bridge = Arc::new(RealisticMockHostBridge::default());
    let mut mgr = ExtensionManager::with_dirs(
        Arc::clone(&bridge) as Arc<dyn HostBridge>,
        Some(bundled_extensions_dir()),
        None,
    );
    assert!(mgr.discover_and_load().is_empty());

    // Push a 3-output CompositorSnapshot with mixed sysfs, DDC/CI, and unavailable brightness,
    // plus active Auto Solar Night Light yielded on DP-1.
    let multi_snap = json!({
        "outputs": [
            {
                "name": "eDP-1",
                "description": "Built-in Laptop",
                "internal": true,
                "focused": true,
                "enabled": true,
                "width": 2880,
                "height": 1800,
                "refresh_mhz": 120000,
                "scale_120": 180,
                "x": 0,
                "y": 0,
                "transform": 0,
                "gamma_controlled": false
            },
            {
                "name": "DP-1",
                "description": "External 4K DDC",
                "internal": false,
                "focused": false,
                "enabled": true,
                "width": 3840,
                "height": 2160,
                "refresh_mhz": 144000,
                "scale_120": 150,
                "x": 1920,
                "y": 0,
                "transform": 0,
                "gamma_controlled": true
            },
            {
                "name": "HDMI-A-1",
                "description": "Projector No-DDC",
                "internal": false,
                "focused": false,
                "enabled": true,
                "width": 1920,
                "height": 1080,
                "refresh_mhz": 60000,
                "scale_120": 120,
                "x": 4480,
                "y": 0,
                "transform": 0,
                "gamma_controlled": false
            }
        ],
        "brightness_by_connector": {
            "eDP-1": { "connector": "eDP-1", "available": true, "percent": 82, "backend": { "kind": "sysfs", "device": "intel_backlight" } },
            "DP-1": { "connector": "DP-1", "available": true, "percent": 55, "backend": { "kind": "ddc-ci", "bus": 7 } },
            "HDMI-A-1": { "connector": "HDMI-A-1", "available": false, "percent": 100, "backend": { "kind": "unavailable" } }
        },
        "night_light": {
            "enabled": true,
            "active": true,
            "mode": "auto-solar",
            "effective_kelvin": 3600,
            "target_night_kelvin": 3600,
            "hardware_ctm_active": true,
            "yielded_outputs": ["DP-1"]
        }
    });
    let _ = mgr.deliver_event("compositor.changed", multi_snap.clone());

    let panel_ctx = PanelCtx {
        panel_id: Some("kylver.monitor".to_owned()),
        monitor_name: "eDP-1".to_owned(),
        width: 340.0,
        max_height: 760.0,
        font_scale: 1.0,
        reduce_motion: false,
    };

    // 1. Select eDP-1 (previous mock snapshot had DP-1 selected) and verify sysfs Brightness,
    //    Night Light Auto Solar, Display Enabled, and Mirror/Extend.
    mgr.on_action("kylver.monitor", "select_monitor", json!({ "index": 1 }))
        .expect("select eDP-1");
    let _ = mgr.deliver_event("compositor.changed", multi_snap.clone());
    let edp_panel = mgr
        .render_panel("kylver.monitor", &panel_ctx)
        .expect("eDP-1 panel");
    let mut edp_texts = Vec::new();
    collect_texts(&edp_panel, &mut edp_texts);
    assert!(
        edp_texts.contains(&"Brightness"),
        "eDP-1 panel must show sysfs Brightness, got {edp_texts:?}"
    );
    assert!(edp_texts.contains(&"82%"));
    assert!(edp_texts.contains(&"Warmth · Auto Solar"));
    assert!(edp_texts.contains(&"3600K"));
    assert!(edp_texts.contains(&"Display Enabled"));
    assert!(edp_texts.contains(&"Mirror"));
    assert!(edp_texts.contains(&"Extend"));

    // 2. Select DP-1 (re-push snapshot brightness so mock brightness_get doesn't clobber DDC/CI tag).
    mgr.on_action("kylver.monitor", "select_monitor", json!({ "index": 2 }))
        .expect("select DP-1");
    let _ = mgr.deliver_event("compositor.changed", multi_snap.clone());
    let dp_panel = mgr
        .render_panel("kylver.monitor", &panel_ctx)
        .expect("DP-1 panel");
    let mut dp_texts = Vec::new();
    collect_texts(&dp_panel, &mut dp_texts);
    assert!(
        dp_texts.contains(&"Brightness · DDC/CI"),
        "external DDC/CI monitor must display DDC/CI brightness header, got {dp_texts:?}"
    );
    assert!(
        dp_texts
            .iter()
            .any(|t| t.contains("Yielded to gamma client")),
        "gamma-controlled DP-1 must note yielded Night Light status, got {dp_texts:?}"
    );

    // Brightness slider on DP-1 targets connector DP-1 specifically.
    mgr.on_action(
        "kylver.monitor",
        "brightness_commit",
        json!({ "value": 42 }),
    )
    .expect("DP-1 brightness_commit");
    // Head enable toggle on DP-1 sends `enabled: false` via set_monitor.
    mgr.on_action(
        "kylver.monitor",
        "set_monitor_enabled",
        json!({ "checked": false }),
    )
    .expect("DP-1 disable");
    // Mirror mode sends `mirror_of` via set_monitor (restore 3-output snapshot after mock outputs() refresh).
    let _ = mgr.deliver_event("compositor.changed", multi_snap.clone());
    mgr.on_action(
        "kylver.monitor",
        "set_mirror_mode",
        json!({ "value": "mirror" }),
    )
    .expect("mirror mode");

    // 3. Restore 3-output snapshot, select HDMI-A-1 (unavailable brightness) -> slider is hidden cleanly.
    let _ = mgr.deliver_event("compositor.changed", multi_snap.clone());
    mgr.on_action("kylver.monitor", "select_monitor", json!({ "index": 3 }))
        .expect("select HDMI-A-1");
    let _ = mgr.deliver_event("compositor.changed", multi_snap);
    let hdmi_panel = mgr
        .render_panel("kylver.monitor", &panel_ctx)
        .expect("HDMI-A-1 panel");
    let mut hdmi_texts = Vec::new();
    collect_texts(&hdmi_panel, &mut hdmi_texts);
    assert!(
        !hdmi_texts.iter().any(|t| t.starts_with("Brightness")),
        "unavailable brightness output must hide Brightness slider, got {hdmi_texts:?}"
    );

    let state = bridge.lock_state();
    assert!(
        state
            .service_calls
            .iter()
            .any(|(ext, dom, method, params)| {
                ext == "kylver.monitor"
                    && *dom == ServiceDomain::Compositor
                    && method == "brightness_set"
                    && *params == json!([42, "DP-1"])
            })
    );
    assert!(
        state
            .service_calls
            .iter()
            .any(|(ext, dom, method, params)| {
                ext == "kylver.monitor"
                    && *dom == ServiceDomain::Compositor
                    && method == "set_monitor"
                    && params.get("name") == Some(&json!("DP-1"))
                    && params.get("enabled") == Some(&json!(false))
            })
    );
    assert!(
        state
            .service_calls
            .iter()
            .any(|(ext, dom, method, params)| {
                ext == "kylver.monitor"
                    && *dom == ServiceDomain::Compositor
                    && method == "set_monitor"
                    && params.get("mirror_of") == Some(&json!("eDP-1"))
            })
    );
}
