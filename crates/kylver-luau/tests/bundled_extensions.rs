//! Integration tests validating all 22 bundled `--!strict` `.luau` shell extensions under
//! `extensions/` against a realistic Kylver mock [`HostBridge`].

use std::{
    collections::BTreeMap,
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use kylver_luau::{
    ExtensionKind, ExtensionManager, ExtensionStatus, HostBridge, HostError, HostResult,
    ManifestSource, ModalCtx, MonitorCtx, OverlayCtx, PanelCtx, ServiceDomain, UiCommand, ViewNode,
    XdgPaths,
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
    vpns: Vec<Value>,
    active_profile: String,
    charge_limit_supported: bool,
    charge_limit_writable: bool,
    charge_limit_enabled: bool,
    charge_limit_percent: u32,
    top_up_active: bool,
    dnd: bool,
    unread_count: u32,
    history: Vec<Value>,
    // Bluetooth state
    bt_powered: bool,
    bt_discovering: bool,
    bt_devices: Vec<Value>,
    // Media (MPRIS2) state
    media_active_key: String,
    media_players: Vec<Value>,
    // Clipboard history state
    clipboard_entries: Vec<Value>,
    // Fcitx5 state
    fcitx5_available: bool,
    fcitx5_active_im: String,
    // Idle / stay-awake state
    stay_awake: bool,
    // Theme catalog & preview state
    themes: Vec<Value>,
    active_theme: String,
    preview_theme: Option<String>,
    // Compositor Night Light, brightness, XKB, Caps Lock
    night_light_enabled: bool,
    night_light_kelvin: u32,
    brightness_dp1: u32,
    brightness_edp1: u32,
    xkb_active_index: u32,
    caps_lock: bool,
    // World clock timezone offsets & virtual filesystem
    tz_offsets: BTreeMap<String, i32>,
    virtual_files: BTreeMap<String, String>,
    configs: BTreeMap<String, Value>,
    service_calls: Vec<(String, ServiceDomain, String, Value)>,
    ui_commands: Vec<(String, UiCommand)>,
    notification_calls: Vec<(String, String)>,
}

impl Default for MockHostState {
    fn default() -> Self {
        let mut tz_offsets = BTreeMap::new();
        tz_offsets.insert("UTC".to_owned(), 0);
        tz_offsets.insert("Asia/Tokyo".to_owned(), 9 * 3600);
        tz_offsets.insert("America/New_York".to_owned(), -5 * 3600);
        tz_offsets.insert("Europe/Berlin".to_owned(), 3600);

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
            vpns: vec![
                json!({
                    "uuid": "wg-office",
                    "name": "Office WireGuard",
                    "vpn_type": "wireguard",
                    "active": true,
                    "state": 2,
                    "settings_path": "/org/freedesktop/NetworkManager/Settings/10",
                    "active_path": "/org/freedesktop/NetworkManager/ActiveConnection/10"
                }),
                json!({
                    "uuid": "ovpn-home",
                    "name": "Home OpenVPN",
                    "vpn_type": "vpn",
                    "active": false,
                    "state": 0,
                    "settings_path": "/org/freedesktop/NetworkManager/Settings/11",
                    "active_path": null
                }),
            ],
            active_profile: "balanced".to_owned(),
            charge_limit_supported: true,
            charge_limit_writable: true,
            charge_limit_enabled: true,
            charge_limit_percent: 80,
            top_up_active: false,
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
            bt_powered: true,
            bt_discovering: false,
            bt_devices: vec![
                json!({
                    "path": "/org/bluez/hci0/dev_AA_BB_CC_11_22_33",
                    "address": "AA:BB:CC:11:22:33",
                    "name": "Sony WH-1000XM5",
                    "alias": "Sony WH-1000XM5",
                    "icon": "audio-headphones",
                    "paired": true,
                    "trusted": true,
                    "connected": true,
                    "blocked": false,
                    "rssi": -46,
                    "battery_pct": 85
                }),
                json!({
                    "path": "/org/bluez/hci0/dev_AA_BB_CC_11_22_44",
                    "address": "AA:BB:CC:11:22:44",
                    "name": "Keychron K3",
                    "alias": "Keychron K3",
                    "icon": "input-keyboard",
                    "paired": true,
                    "trusted": true,
                    "connected": false,
                    "blocked": false,
                    "rssi": -54,
                    "battery_pct": null
                }),
                json!({
                    "path": "/org/bluez/hci0/dev_AA_BB_CC_11_22_55",
                    "address": "AA:BB:CC:11:22:55",
                    "name": "JBL Flip 6",
                    "alias": "JBL Flip 6",
                    "icon": "audio-card",
                    "paired": false,
                    "trusted": false,
                    "connected": false,
                    "blocked": false,
                    "rssi": -58,
                    "battery_pct": null
                }),
            ],
            media_active_key: "spotify".to_owned(),
            media_players: vec![
                json!({
                    "bus_name": "org.mpris.MediaPlayer2.spotify",
                    "key": "spotify",
                    "identity": "Spotify",
                    "playback_status": "Playing",
                    "title": "Midnight City",
                    "artist": "M83",
                    "album": "Hurry Up, We're Dreaming",
                    "art_url": "file:///tmp/cover-spotify.jpg",
                    "track_id": "/com/spotify/track/1",
                    "length_us": 243_000_000_u64,
                    "position_us": 64_000_000_u64,
                    "position_updated_at_ms": 1_765_359_735_000_u64,
                    "can_play": true,
                    "can_pause": true,
                    "can_go_next": true,
                    "can_go_previous": true,
                    "can_seek": true,
                    "can_control": true,
                    "is_proxy": false,
                    "has_active_audio_stream": true
                }),
                json!({
                    "bus_name": "org.mpris.MediaPlayer2.firefox.instance_1",
                    "key": "firefox",
                    "identity": "Firefox",
                    "playback_status": "Paused",
                    "title": "Kylver Architecture Walkthrough",
                    "artist": "Kylver Dev",
                    "album": "",
                    "art_url": null,
                    "track_id": "/org/mozilla/firefox/track/2",
                    "length_us": 600_000_000_u64,
                    "position_us": 120_000_000_u64,
                    "position_updated_at_ms": 1_765_359_735_000_u64,
                    "can_play": true,
                    "can_pause": true,
                    "can_go_next": false,
                    "can_go_previous": false,
                    "can_seek": true,
                    "can_control": true,
                    "is_proxy": false,
                    "has_active_audio_stream": false
                }),
            ],
            clipboard_entries: vec![
                json!({
                    "id": "clip-pin-1",
                    "type": "text",
                    "text": "cargo test --workspace",
                    "mime": "text/plain",
                    "capturedAt": "Thu 09:30",
                    "pinned": true
                }),
                json!({
                    "id": "clip-txt-2",
                    "type": "text",
                    "text": "https://kylver.dev/docs/extensions",
                    "mime": "text/plain",
                    "capturedAt": "Thu 09:38",
                    "pinned": false
                }),
                json!({
                    "id": "clip-img-3",
                    "type": "image",
                    "path": "/tmp/clip-screenshot.png",
                    "mime": "image/png",
                    "width": 1920,
                    "height": 1080,
                    "size_bytes": 245_760_u64,
                    "capturedAt": "Thu 09:41",
                    "pinned": false
                }),
            ],
            fcitx5_available: true,
            fcitx5_active_im: "keyboard-us".to_owned(),
            stay_awake: false,
            themes: vec![
                json!({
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
                }),
                json!({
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
                }),
                json!({
                    "slug": "my-neon",
                    "name": "My Neon",
                    "dir": "/mock/config/kylver/themes/my-neon",
                    "is_user": true,
                    "is_stock": false,
                    "deletable": true,
                    "is_active": false,
                    "is_light": false,
                    "preview_path": null,
                    "preview_file_size": null,
                    "thumbnail_path": null,
                    "background_count": 0,
                    "palette": {
                        "background": "#12101a",
                        "lighter_background": "#1d192b",
                        "foreground": "#f0e8ff",
                        "accent": "#ff4fd8",
                        "red": "#ff5370",
                        "orange": "#f78c6c",
                        "yellow": "#ffcb6b",
                        "green": "#c3e88d",
                        "blue": "#82aaff",
                        "magenta": "#c792ea"
                    }
                }),
            ],
            active_theme: "tokyo-night".to_owned(),
            preview_theme: None,
            night_light_enabled: false,
            night_light_kelvin: 4000,
            brightness_dp1: 75,
            brightness_edp1: 82,
            xkb_active_index: 0,
            caps_lock: false,
            tz_offsets,
            virtual_files: BTreeMap::new(),
            configs: BTreeMap::new(),
            service_calls: Vec::new(),
            ui_commands: Vec::new(),
            notification_calls: Vec::new(),
        }
    }
}

impl MockHostState {
    fn input_snapshot(&self) -> Value {
        let layouts = [
            (0u32, "us", "", "English (US)", "US"),
            (1u32, "de", "", "German", "DE"),
        ];
        let active = layouts
            .get(self.xkb_active_index as usize)
            .copied()
            .unwrap_or(layouts[0]);
        json!({
            "keyboard": {
                "active_index": active.0,
                "active_name": active.3,
                "active_short_code": active.4,
                "layouts": layouts.iter().map(|(idx, code, variant, name, short)| {
                    json!({
                        "index": idx,
                        "code": code,
                        "variant": variant,
                        "name": name,
                        "short_code": short
                    })
                }).collect::<Vec<_>>(),
                "model": "",
                "options": "grp:win_space_toggle",
                "repeat_delay": 300,
                "repeat_rate": 35
            },
            "cursor": { "theme": "default", "size": 24 },
            "devices": []
        })
    }

    fn night_light_snapshot(&self) -> Value {
        json!({
            "enabled": self.night_light_enabled,
            "active": self.night_light_enabled,
            "mode": if self.night_light_enabled { "manual" } else { "off" },
            "effective_kelvin": if self.night_light_enabled { self.night_light_kelvin } else { 6500 },
            "target_night_kelvin": self.night_light_kelvin,
            "hardware_ctm_active": self.night_light_enabled,
            "yielded_outputs": []
        })
    }

    fn compositor_snapshot(&self) -> Value {
        json!({
            "wayland_display": "wayland-test",
            "active_workspace": self.active_workspace,
            "active_layout": self.active_layout,
            "available_layouts": self.available_layouts,
            "focused_window_id": 1,
            "shell_connected": true,
            "theme_name": self.active_theme,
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
            "brightness_by_connector": {
                "DP-1": {
                    "connector": "DP-1",
                    "available": true,
                    "percent": self.brightness_dp1,
                    "backend": { "kind": "ddc-ci", "bus": 7 }
                },
                "eDP-1": {
                    "connector": "eDP-1",
                    "available": true,
                    "percent": self.brightness_edp1,
                    "backend": { "kind": "sysfs", "device": "intel_backlight" }
                }
            },
            "night_light": self.night_light_snapshot(),
            "input": self.input_snapshot(),
            "keyboard_locks": {
                "caps_lock": self.caps_lock,
                "num_lock": false
            },
            "panels": [],
            "compositor_fps": 144,
            "compositor_cpu_tenths": 34
        })
    }

    fn bluetooth_snapshot(&self) -> Value {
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

    fn media_active_player(&self) -> Value {
        self.media_players
            .iter()
            .find(|p| p.get("key").and_then(Value::as_str) == Some(self.media_active_key.as_str()))
            .or_else(|| self.media_players.first())
            .cloned()
            .unwrap_or(Value::Null)
    }

    fn media_snapshot(&self) -> Value {
        let active = self.media_active_player();
        json!({
            "available": true,
            "active_key": if active.is_null() { Value::Null } else { Value::String(self.media_active_key.clone()) },
            "active": active,
            "players": self.media_players
        })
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

    fn idle_snapshot(&self) -> Value {
        json!({
            "stay_awake": self.stay_awake,
            "active_inhibitors": if self.stay_awake { 1 } else { 0 },
            "app_inhibitors": []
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
            "charge_limit": {
                "supported": self.charge_limit_supported,
                "writable": self.charge_limit_writable,
                "enabled": self.charge_limit_enabled,
                "percent": self.charge_limit_percent,
                "min_percent": 50,
                "max_percent": 95,
                "top_up_active": self.top_up_active,
                "device": if self.charge_limit_supported { Value::String("BAT0".to_owned()) } else { Value::Null }
            },
            "charge_limit_supported": self.charge_limit_supported,
            "charge_limit_enabled": self.charge_limit_enabled,
            "charge_limit_percent": self.charge_limit_percent,
            "top_up_active": self.top_up_active,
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

fn validate_mock_fs_path(path: &str) -> HostResult<()> {
    if path.trim().is_empty() {
        return Err(HostError::InvalidArgument("empty fs path".to_owned()));
    }
    if Path::new(path)
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(HostError::InvalidArgument(format!(
            "parent directory traversal '..' forbidden in fs path: {path}"
        )));
    }
    Ok(())
}

fn extract_id_param(params: &Value, keys: &[&str]) -> Option<String> {
    if let Some(s) = params.as_str() {
        return Some(s.to_owned());
    }
    if let Some(arr) = params.as_array()
        && let Some(first) = arr.first().and_then(Value::as_str)
    {
        return Some(first.to_owned());
    }
    for key in keys {
        if let Some(s) = params.get(*key).and_then(Value::as_str) {
            return Some(s.to_owned());
        }
    }
    None
}

#[derive(Default)]
struct RealisticMockHostBridge {
    state: Mutex<MockHostState>,
    fail_timers: std::sync::atomic::AtomicBool,
}

impl RealisticMockHostBridge {
    fn lock_state(&self) -> std::sync::MutexGuard<'_, MockHostState> {
        self.state.lock().expect("lock mock host state")
    }
}

impl HostBridge for RealisticMockHostBridge {
    fn timer_schedule(&self, _ext_id: &str, _spec: kylver_luau::TimerSpec) -> HostResult<String> {
        if self.fail_timers.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(HostError::OperationFailed(
                "timer quota exhausted".to_owned(),
            ));
        }
        Err(HostError::Unsupported("timer_schedule".to_owned()))
    }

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

    fn tz_query(&self, _ext_id: &str, action: &str, params: Value) -> HostResult<Value> {
        let s = self.lock_state();
        match action {
            "offset" | "offset_secs" => {
                let zone = params
                    .as_object()
                    .and_then(|obj| {
                        obj.get("zone")
                            .or_else(|| obj.get("iana"))
                            .or_else(|| obj.get("tz"))
                    })
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        HostError::InvalidArgument("tz.offset requires `zone`".to_owned())
                    })?;
                let offset = s.tz_offsets.get(zone).copied().ok_or_else(|| {
                    HostError::InvalidArgument(format!("unknown timezone `{zone}`"))
                })?;
                Ok(json!(offset))
            }
            other => Err(HostError::Unsupported(format!("tz_query({other})"))),
        }
    }

    fn fs_exists(&self, _ext_id: &str, path: &str) -> HostResult<bool> {
        validate_mock_fs_path(path)?;
        let s = self.lock_state();
        if s.virtual_files.contains_key(path) {
            return Ok(true);
        }
        Ok(Path::new(path).exists())
    }

    fn fs_read(&self, _ext_id: &str, path: &str) -> HostResult<String> {
        validate_mock_fs_path(path)?;
        {
            let s = self.lock_state();
            if let Some(content) = s.virtual_files.get(path) {
                return Ok(content.clone());
            }
        }
        std::fs::read_to_string(path).map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                HostError::NotFound(path.to_owned())
            } else {
                HostError::OperationFailed(err.to_string())
            }
        })
    }

    fn fs_write_atomic(&self, _ext_id: &str, path: &str, data: &[u8]) -> HostResult<()> {
        validate_mock_fs_path(path)?;
        let content = String::from_utf8_lossy(data).into_owned();
        self.lock_state()
            .virtual_files
            .insert(path.to_owned(), content);
        Ok(())
    }

    fn xdg_paths(&self) -> HostResult<XdgPaths> {
        Ok(XdgPaths {
            home: "/mock/home".to_owned(),
            config_home: "/mock/config".to_owned(),
            state_home: "/mock/state".to_owned(),
            cache_home: "/mock/cache".to_owned(),
            data_home: "/mock/data".to_owned(),
            runtime_dir: Some("/mock/run".to_owned()),
        })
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
            // ── Compositor ────────────────────────────────────────────────────
            (ServiceDomain::Compositor, "snapshot") => Ok(s.compositor_snapshot()),
            (ServiceDomain::Compositor, "input_snapshot") => Ok(s.input_snapshot()),
            (ServiceDomain::Compositor, "outputs") => {
                Ok(s.compositor_snapshot()["outputs"].clone())
            }
            (ServiceDomain::Compositor, "set_monitor") => Ok(json!({ "ok": true })),
            (ServiceDomain::Compositor, "brightness_get") => {
                let output = extract_id_param(&params, &["output", "connector"]);
                let pct = match output.as_deref() {
                    Some("eDP-1") => s.brightness_edp1,
                    _ => s.brightness_dp1,
                };
                Ok(json!({ "available": true, "percent": pct, "device": "intel_backlight" }))
            }
            (ServiceDomain::Compositor, "brightness_set") => {
                let (pct, output) = if let Some(arr) = params.as_array() {
                    (
                        arr.first().and_then(Value::as_u64).unwrap_or(80) as u32,
                        arr.get(1).and_then(Value::as_str).map(str::to_owned),
                    )
                } else {
                    (
                        params.get("percent").and_then(Value::as_u64).unwrap_or(80) as u32,
                        extract_id_param(&params, &["output", "connector"]),
                    )
                };
                let clamped = pct.clamp(1, 100);
                if output.as_deref() == Some("eDP-1") {
                    s.brightness_edp1 = clamped;
                } else {
                    s.brightness_dp1 = clamped;
                }
                Ok(json!({ "available": true, "percent": clamped, "device": "intel_backlight" }))
            }
            (ServiceDomain::Compositor, "brightness_adjust") => {
                let delta = params.get("delta").and_then(Value::as_i64).unwrap_or(5);
                let next = (i64::from(s.brightness_dp1) + delta).clamp(1, 100) as u32;
                s.brightness_dp1 = next;
                Ok(json!({ "available": true, "percent": next, "device": "intel_backlight" }))
            }
            (ServiceDomain::Compositor, "brightness_list") => {
                Ok(s.compositor_snapshot()["brightness_by_connector"].clone())
            }
            (ServiceDomain::Compositor, "night_light_get") => Ok(s.night_light_snapshot()),
            (ServiceDomain::Compositor, "night_light_set") => {
                if let Some(enabled) = params
                    .get("enabled")
                    .and_then(Value::as_bool)
                    .or_else(|| params.as_bool())
                {
                    s.night_light_enabled = enabled;
                }
                if let Some(kelvin) = params.get("temperature_k").and_then(Value::as_u64) {
                    s.night_light_kelvin = (kelvin as u32).clamp(1700, 6500);
                }
                Ok(s.night_light_snapshot())
            }
            (ServiceDomain::Compositor, "toggle_night_light") => {
                s.night_light_enabled = !s.night_light_enabled;
                Ok(s.night_light_snapshot())
            }
            (ServiceDomain::Compositor, "switch_keyboard_layout") => {
                let delta = params
                    .get("delta")
                    .and_then(Value::as_i64)
                    .or_else(|| params.as_i64())
                    .unwrap_or(1);
                s.xkb_active_index = (i64::from(s.xkb_active_index) + delta).rem_euclid(2) as u32;
                Ok(s.input_snapshot())
            }
            (ServiceDomain::Compositor, "set_keyboard_layout") => {
                if let Some(idx) = params
                    .get("index")
                    .and_then(Value::as_u64)
                    .or_else(|| params.as_u64())
                {
                    s.xkb_active_index = (idx as u32).min(1);
                }
                Ok(s.input_snapshot())
            }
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

            // ── Bluetooth ─────────────────────────────────────────────────────
            (ServiceDomain::Bluetooth, "status") => Ok(s.bluetooth_snapshot()),
            (ServiceDomain::Bluetooth, "set_powered") => {
                let desired = params
                    .as_bool()
                    .or_else(|| params.get("powered").and_then(Value::as_bool))
                    .unwrap_or(!s.bt_powered);
                s.bt_powered = desired;
                if !desired {
                    s.bt_discovering = false;
                }
                Ok(s.bluetooth_snapshot())
            }
            (ServiceDomain::Bluetooth, "set_discovery") => {
                let desired = params
                    .as_bool()
                    .or_else(|| params.get("discovering").and_then(Value::as_bool))
                    .unwrap_or(false);
                s.bt_discovering = desired && s.bt_powered;
                Ok(s.bluetooth_snapshot())
            }
            (ServiceDomain::Bluetooth, "connect") => {
                if let Some(addr) = extract_id_param(&params, &["address"]) {
                    for dev in &mut s.bt_devices {
                        if dev.get("address").and_then(Value::as_str) == Some(addr.as_str())
                            && let Some(obj) = dev.as_object_mut()
                        {
                            obj.insert("connected".to_owned(), Value::Bool(true));
                            obj.insert("paired".to_owned(), Value::Bool(true));
                        }
                    }
                }
                Ok(s.bluetooth_snapshot())
            }
            (ServiceDomain::Bluetooth, "disconnect") => {
                if let Some(addr) = extract_id_param(&params, &["address"]) {
                    for dev in &mut s.bt_devices {
                        if dev.get("address").and_then(Value::as_str) == Some(addr.as_str())
                            && let Some(obj) = dev.as_object_mut()
                        {
                            obj.insert("connected".to_owned(), Value::Bool(false));
                        }
                    }
                }
                Ok(s.bluetooth_snapshot())
            }
            (ServiceDomain::Bluetooth, "pair") => {
                if let Some(addr) = extract_id_param(&params, &["address"]) {
                    for dev in &mut s.bt_devices {
                        if dev.get("address").and_then(Value::as_str) == Some(addr.as_str())
                            && let Some(obj) = dev.as_object_mut()
                        {
                            obj.insert("paired".to_owned(), Value::Bool(true));
                        }
                    }
                }
                Ok(s.bluetooth_snapshot())
            }
            (ServiceDomain::Bluetooth, "set_trusted") => {
                let (addr, trusted) = if let Some(arr) = params.as_array() {
                    (
                        arr.first().and_then(Value::as_str).map(str::to_owned),
                        arr.get(1).and_then(Value::as_bool).unwrap_or(true),
                    )
                } else {
                    (
                        extract_id_param(&params, &["address"]),
                        params
                            .get("trusted")
                            .and_then(Value::as_bool)
                            .unwrap_or(true),
                    )
                };
                if let Some(addr) = addr {
                    for dev in &mut s.bt_devices {
                        if dev.get("address").and_then(Value::as_str) == Some(addr.as_str())
                            && let Some(obj) = dev.as_object_mut()
                        {
                            obj.insert("trusted".to_owned(), Value::Bool(trusted));
                        }
                    }
                }
                Ok(s.bluetooth_snapshot())
            }
            (ServiceDomain::Bluetooth, "remove") => {
                if let Some(addr) = extract_id_param(&params, &["address"]) {
                    s.bt_devices.retain(|d| {
                        d.get("address").and_then(Value::as_str) != Some(addr.as_str())
                    });
                }
                Ok(s.bluetooth_snapshot())
            }

            // ── Media (MPRIS2) ────────────────────────────────────────────────
            (ServiceDomain::Media, "players") => Ok(Value::Array(s.media_players.clone())),
            (ServiceDomain::Media, "active") => Ok(s.media_active_player()),
            (ServiceDomain::Media, "select") => {
                if let Some(key) = extract_id_param(&params, &["key"])
                    && s.media_players
                        .iter()
                        .any(|p| p.get("key").and_then(Value::as_str) == Some(key.as_str()))
                {
                    s.media_active_key = key;
                }
                Ok(s.media_active_player())
            }
            (ServiceDomain::Media, "play_pause") => {
                let active_key = s.media_active_key.clone();
                if let Some(player) = s
                    .media_players
                    .iter_mut()
                    .find(|p| p.get("key").and_then(Value::as_str) == Some(active_key.as_str()))
                    && let Some(obj) = player.as_object_mut()
                {
                    let playing = obj
                        .get("playback_status")
                        .and_then(Value::as_str)
                        .is_some_and(|st| st.eq_ignore_ascii_case("playing"));
                    obj.insert(
                        "playback_status".to_owned(),
                        Value::String(if playing { "Paused" } else { "Playing" }.to_owned()),
                    );
                }
                Ok(s.media_snapshot())
            }
            (ServiceDomain::Media, "play") => {
                let active_key = s.media_active_key.clone();
                if let Some(player) = s
                    .media_players
                    .iter_mut()
                    .find(|p| p.get("key").and_then(Value::as_str) == Some(active_key.as_str()))
                    && let Some(obj) = player.as_object_mut()
                {
                    obj.insert(
                        "playback_status".to_owned(),
                        Value::String("Playing".to_owned()),
                    );
                }
                Ok(s.media_snapshot())
            }
            (ServiceDomain::Media, "pause") => {
                let active_key = s.media_active_key.clone();
                if let Some(player) = s
                    .media_players
                    .iter_mut()
                    .find(|p| p.get("key").and_then(Value::as_str) == Some(active_key.as_str()))
                    && let Some(obj) = player.as_object_mut()
                {
                    obj.insert(
                        "playback_status".to_owned(),
                        Value::String("Paused".to_owned()),
                    );
                }
                Ok(s.media_snapshot())
            }
            (ServiceDomain::Media, "next") => {
                let active_key = s.media_active_key.clone();
                if let Some(player) = s
                    .media_players
                    .iter_mut()
                    .find(|p| p.get("key").and_then(Value::as_str) == Some(active_key.as_str()))
                    && let Some(obj) = player.as_object_mut()
                {
                    obj.insert("title".to_owned(), Value::String("Wait".to_owned()));
                    obj.insert("position_us".to_owned(), json!(0_u64));
                }
                Ok(s.media_snapshot())
            }
            (ServiceDomain::Media, "previous") => {
                let active_key = s.media_active_key.clone();
                if let Some(player) = s
                    .media_players
                    .iter_mut()
                    .find(|p| p.get("key").and_then(Value::as_str) == Some(active_key.as_str()))
                    && let Some(obj) = player.as_object_mut()
                {
                    obj.insert("title".to_owned(), Value::String("Intro".to_owned()));
                    obj.insert("position_us".to_owned(), json!(0_u64));
                }
                Ok(s.media_snapshot())
            }
            (ServiceDomain::Media, "seek") => {
                let offset_us = params.get("offset_us").and_then(Value::as_i64).unwrap_or(0);
                let active_key = s.media_active_key.clone();
                if let Some(player) = s
                    .media_players
                    .iter_mut()
                    .find(|p| p.get("key").and_then(Value::as_str) == Some(active_key.as_str()))
                    && let Some(obj) = player.as_object_mut()
                {
                    let cur = obj.get("position_us").and_then(Value::as_u64).unwrap_or(0) as i64;
                    let len = obj
                        .get("length_us")
                        .and_then(Value::as_u64)
                        .unwrap_or(u64::MAX) as i64;
                    let next = (cur + offset_us).clamp(0, len) as u64;
                    obj.insert("position_us".to_owned(), json!(next));
                }
                Ok(s.media_snapshot())
            }
            (ServiceDomain::Media, "set_position") => {
                let target_us = params
                    .get("position_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let active_key = s.media_active_key.clone();
                if let Some(player) = s
                    .media_players
                    .iter_mut()
                    .find(|p| p.get("key").and_then(Value::as_str) == Some(active_key.as_str()))
                    && let Some(obj) = player.as_object_mut()
                {
                    let len = obj
                        .get("length_us")
                        .and_then(Value::as_u64)
                        .unwrap_or(u64::MAX);
                    obj.insert("position_us".to_owned(), json!(target_us.min(len)));
                }
                Ok(s.media_snapshot())
            }
            (ServiceDomain::Media, "refresh_position") => Ok(s.media_active_player()),

            // ── Clipboard ─────────────────────────────────────────────────────
            (ServiceDomain::Clipboard, "list") => Ok(Value::Array(s.clipboard_entries.clone())),
            (ServiceDomain::Clipboard, "copy" | "select") => Ok(json!({ "ok": true })),
            (ServiceDomain::Clipboard, "pin") => {
                if let Some(id) = extract_id_param(&params, &["id", "entry_id"]) {
                    for entry in &mut s.clipboard_entries {
                        if entry.get("id").and_then(Value::as_str) == Some(id.as_str())
                            && let Some(obj) = entry.as_object_mut()
                        {
                            obj.insert("pinned".to_owned(), Value::Bool(true));
                        }
                    }
                }
                Ok(json!({ "ok": true, "pinned": true }))
            }
            (ServiceDomain::Clipboard, "unpin") => {
                if let Some(id) = extract_id_param(&params, &["id", "entry_id"]) {
                    for entry in &mut s.clipboard_entries {
                        if entry.get("id").and_then(Value::as_str) == Some(id.as_str())
                            && let Some(obj) = entry.as_object_mut()
                        {
                            obj.insert("pinned".to_owned(), Value::Bool(false));
                        }
                    }
                }
                Ok(json!({ "ok": true, "pinned": false }))
            }
            (ServiceDomain::Clipboard, "toggle_pin") => {
                let mut now_pinned = false;
                if let Some(id) = extract_id_param(&params, &["id", "entry_id"]) {
                    for entry in &mut s.clipboard_entries {
                        if entry.get("id").and_then(Value::as_str) == Some(id.as_str())
                            && let Some(obj) = entry.as_object_mut()
                        {
                            let was = obj.get("pinned").and_then(Value::as_bool).unwrap_or(false);
                            now_pinned = !was;
                            obj.insert("pinned".to_owned(), Value::Bool(now_pinned));
                        }
                    }
                }
                Ok(json!({ "ok": true, "pinned": now_pinned }))
            }
            (ServiceDomain::Clipboard, "delete" | "remove") => {
                if let Some(id) = extract_id_param(&params, &["id", "entry_id"]) {
                    s.clipboard_entries
                        .retain(|e| e.get("id").and_then(Value::as_str) != Some(id.as_str()));
                }
                Ok(json!({ "ok": true }))
            }
            (ServiceDomain::Clipboard, "clear") => {
                let include_pinned = params
                    .get("include_pinned")
                    .and_then(Value::as_bool)
                    .or_else(|| params.as_bool())
                    .unwrap_or(false);
                if include_pinned {
                    s.clipboard_entries.clear();
                } else {
                    s.clipboard_entries
                        .retain(|e| e.get("pinned").and_then(Value::as_bool).unwrap_or(false));
                }
                Ok(json!({ "ok": true, "include_pinned": include_pinned }))
            }

            // ── Fcitx5 ────────────────────────────────────────────────────────
            (ServiceDomain::Fcitx5, "status" | "state") => Ok(s.fcitx5_snapshot()),
            (ServiceDomain::Fcitx5, "set_current_im" | "activate_im") => {
                if let Some(name) = extract_id_param(&params, &["name", "im"]) {
                    s.fcitx5_active_im = name;
                }
                Ok(s.fcitx5_snapshot())
            }
            (ServiceDomain::Fcitx5, "cycle" | "toggle") => {
                s.fcitx5_active_im = if s.fcitx5_active_im == "keyboard-us" {
                    "mozc".to_owned()
                } else {
                    "keyboard-us".to_owned()
                };
                Ok(s.fcitx5_snapshot())
            }

            // ── Idle ──────────────────────────────────────────────────────────
            (ServiceDomain::Idle, "status") => Ok(s.idle_snapshot()),
            (ServiceDomain::Idle, "is_inhibited") => Ok(Value::Bool(s.stay_awake)),
            (ServiceDomain::Idle, "set_inhibited" | "set_stay_awake") => {
                if let Some(enabled) = params
                    .as_bool()
                    .or_else(|| params.get("enabled").and_then(Value::as_bool))
                {
                    s.stay_awake = enabled;
                }
                Ok(s.idle_snapshot())
            }
            (ServiceDomain::Idle, "toggle" | "toggle_stay_awake") => {
                s.stay_awake = !s.stay_awake;
                Ok(s.idle_snapshot())
            }

            // ── Clock ─────────────────────────────────────────────────────────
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

            // ── Tray ──────────────────────────────────────────────────────────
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

            // ── PipeWire ──────────────────────────────────────────────────────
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

            // ── Network ───────────────────────────────────────────────────────
            (ServiceDomain::Network, "status") => Ok(s.network_snapshot()),
            (ServiceDomain::Network, "wifi_list") => {
                Ok(s.network_snapshot()["access_points"].clone())
            }
            (ServiceDomain::Network, "vpn_list") => Ok(Value::Array(s.vpns.clone())),
            (ServiceDomain::Network, "vpn_connect" | "vpn_up") => {
                if let Some(uuid) = extract_id_param(&params, &["uuid", "name"]) {
                    for vpn in &mut s.vpns {
                        if (vpn.get("uuid").and_then(Value::as_str) == Some(uuid.as_str())
                            || vpn.get("name").and_then(Value::as_str) == Some(uuid.as_str()))
                            && let Some(obj) = vpn.as_object_mut()
                        {
                            obj.insert("active".to_owned(), Value::Bool(true));
                            obj.insert("state".to_owned(), json!(2));
                        }
                    }
                }
                Ok(s.network_snapshot())
            }
            (ServiceDomain::Network, "vpn_disconnect" | "vpn_down") => {
                if let Some(uuid) = extract_id_param(&params, &["uuid", "name"]) {
                    for vpn in &mut s.vpns {
                        if (vpn.get("uuid").and_then(Value::as_str) == Some(uuid.as_str())
                            || vpn.get("name").and_then(Value::as_str) == Some(uuid.as_str()))
                            && let Some(obj) = vpn.as_object_mut()
                        {
                            obj.insert("active".to_owned(), Value::Bool(false));
                            obj.insert("state".to_owned(), json!(0));
                        }
                    }
                }
                Ok(s.network_snapshot())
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

            // ── Power ─────────────────────────────────────────────────────────
            (ServiceDomain::Power, "state") => Ok(s.power_snapshot()),
            (ServiceDomain::Power, "capabilities") => Ok(json!({
                "can_lock": true,
                "can_suspend": true,
                "can_hibernate": false,
                "can_reboot": true,
                "can_poweroff": true,
                "can_logout": true
            })),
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
                } else if let Some(obj) = params.as_object() {
                    if let Some(enabled) = obj.get("enabled").and_then(Value::as_bool) {
                        s.charge_limit_enabled = enabled;
                    }
                    if let Some(pct) = obj.get("percent").and_then(Value::as_u64) {
                        s.charge_limit_percent = pct as u32;
                    }
                }
                Ok(s.power_snapshot())
            }
            (ServiceDomain::Power, "top_up_once") => {
                s.top_up_active = true;
                Ok(s.power_snapshot())
            }
            (ServiceDomain::Power, "cancel_top_up") => {
                s.top_up_active = false;
                Ok(s.power_snapshot())
            }
            (ServiceDomain::Power, "session_action") => Ok(json!({ "ok": true })),

            // ── Capture ───────────────────────────────────────────────────────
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

            // ── Theme ─────────────────────────────────────────────────────────
            (ServiceDomain::Theme, "text_size") => Ok(json!(13.0)),
            (ServiceDomain::Theme, "set_text_size") => Ok(json!({ "ok": true, "base_size": 14.0 })),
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
            (ServiceDomain::Theme, "list") => {
                let active = s.active_theme.clone();
                let list: Vec<Value> = s
                    .themes
                    .iter()
                    .cloned()
                    .map(|mut item| {
                        if let Some(obj) = item.as_object_mut() {
                            let is_active = obj
                                .get("slug")
                                .and_then(Value::as_str)
                                .is_some_and(|slug| slug == active);
                            obj.insert("is_active".to_owned(), Value::Bool(is_active));
                        }
                        item
                    })
                    .collect();
                Ok(Value::Array(list))
            }
            (ServiceDomain::Theme, "current") => Ok(Value::String(s.active_theme.clone())),
            (ServiceDomain::Theme, "apply") => {
                if let Some(slug) = extract_id_param(&params, &["slug", "name"]) {
                    s.active_theme = slug;
                    s.preview_theme = None;
                }
                Ok(json!({ "ok": true, "active": s.active_theme }))
            }
            (ServiceDomain::Theme, "preview_colors" | "preview") => {
                s.preview_theme = extract_id_param(&params, &["slug", "name"]);
                Ok(json!({ "ok": true, "preview": s.preview_theme }))
            }
            (ServiceDomain::Theme, "revert_preview") => {
                s.preview_theme = None;
                Ok(json!({ "ok": true }))
            }
            (ServiceDomain::Theme, "remove") => {
                if let Some(slug) = extract_id_param(&params, &["slug", "name"]) {
                    let deletable = s
                        .themes
                        .iter()
                        .find(|t| t.get("slug").and_then(Value::as_str) == Some(slug.as_str()))
                        .and_then(|t| t.get("deletable").and_then(Value::as_bool))
                        .unwrap_or(false);
                    if !deletable {
                        return Err(HostError::InvalidArgument(format!(
                            "cannot remove stock theme `{slug}`"
                        )));
                    }
                    s.themes
                        .retain(|t| t.get("slug").and_then(Value::as_str) != Some(slug.as_str()));
                }
                Ok(json!({ "ok": true }))
            }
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
        ViewNode::Text { text, .. } | ViewNode::Marquee { text, .. } => out.push(text.as_str()),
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
fn wallpaper_picker_timer_failure_activates_immediate_direct_fallback() {
    fn collect_image_sources<'a>(node: &'a ViewNode, out: &mut Vec<&'a str>) {
        match node {
            ViewNode::Image { source, .. } => out.push(source.as_str()),
            ViewNode::Box { children, .. }
            | ViewNode::Row { children, .. }
            | ViewNode::Col { children, .. }
            | ViewNode::Stack { children, .. }
            | ViewNode::Scroll { children, .. } => {
                for child in children {
                    collect_image_sources(child, out);
                }
            }
            _ => {}
        }
    }

    let bridge = Arc::new(RealisticMockHostBridge::default());
    bridge
        .fail_timers
        .store(true, std::sync::atomic::Ordering::Relaxed);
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

    // Must not throw `attempt to call a nil value` when `shell.timer.after_ms` fails on open,
    // and must immediately enable direct image fallback for the >1 MiB unthumbnailed wallpaper.
    let open = mgr
        .on_modal_open("kylver.wallpaper-picker", json!({}), &modal_ctx)
        .expect("wallpaper picker on_open must succeed even when timer scheduling fails");
    assert!(!open.cancel);

    let modal_tree = mgr
        .render_modal("kylver.wallpaper-picker", &modal_ctx)
        .expect("wallpaper picker render_modal");
    let mut sources = Vec::new();
    collect_image_sources(&modal_tree, &mut sources);
    assert!(
        sources.contains(&"/home/tester/.config/kylver/wallpapers/02-ridge.webp"),
        "timer-failure fallback must immediately render >1 MiB wallpaper directly, got sources={sources:?}"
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

fn default_test_monitor_ctx(panel_open: bool) -> MonitorCtx {
    MonitorCtx {
        monitor_name: "DP-1".to_owned(),
        width: 1920,
        height: 1080,
        scale: 1.0,
        bar_position: "top".to_owned(),
        bar_thickness: 30.0,
        font_scale: 1.0,
        vertical: false,
        panel_open,
        fullscreen: false,
        reduce_motion: false,
    }
}

fn default_test_panel_ctx(panel_id: &str) -> PanelCtx {
    PanelCtx {
        panel_id: Some(panel_id.to_owned()),
        monitor_name: "DP-1".to_owned(),
        width: 360.0,
        max_height: 540.0,
        font_scale: 1.0,
        reduce_motion: false,
    }
}

fn default_test_modal_ctx() -> ModalCtx {
    ModalCtx {
        monitor_name: "DP-1".to_owned(),
        monitor_width: 1920,
        monitor_height: 1080,
        scale: 1.0,
        font_scale: 1.0,
        corner_radius: 10.0,
        reduce_motion: false,
        is_light: false,
        args: json!({}),
        open_generation: 1,
    }
}

#[test]
fn bluetooth_extension_lifecycle_bar_panel_actions_events_ipc_and_destroy() {
    let bridge = Arc::new(RealisticMockHostBridge::default());
    let mut mgr = ExtensionManager::with_dirs(
        Arc::clone(&bridge) as Arc<dyn HostBridge>,
        Some(bundled_extensions_dir()),
        None,
    );
    assert!(mgr.discover_and_load().is_empty());

    let mon_ctx = default_test_monitor_ctx(false);
    let panel_ctx = default_test_panel_ctx("kylver.bluetooth");

    let bar_node = mgr
        .render_bar("kylver.bluetooth", &mon_ctx)
        .expect("kylver.bluetooth must render bar widget");
    assert_not_error_badge("kylver.bluetooth", &bar_node);
    let mut bar_texts = Vec::new();
    collect_texts(&bar_node, &mut bar_texts);
    assert!(
        bar_texts.contains(&"85%"),
        "expected connected headphones 85% battery badge, got {bar_texts:?}"
    );

    let panel_node = mgr
        .render_panel("kylver.bluetooth", &panel_ctx)
        .expect("kylver.bluetooth must render panel");
    assert_not_error_badge("kylver.bluetooth", &panel_node);
    let initial_nodes = count_nodes(&panel_node);
    assert!(initial_nodes >= 8);
    // Repeated render without state changes must produce identical deterministic node counts.
    let panel_node_again = mgr
        .render_panel("kylver.bluetooth", &panel_ctx)
        .expect("kylver.bluetooth deterministic rerender");
    assert_eq!(count_nodes(&panel_node_again), initial_nodes);

    let mut panel_texts = Vec::new();
    collect_texts(&panel_node, &mut panel_texts);
    for expected in ["Sony WH-1000XM5", "Keychron K3", "JBL Flip 6"] {
        assert!(
            panel_texts.iter().any(|t| t.contains(expected)),
            "expected '{expected}' in bluetooth panel, got {panel_texts:?}"
        );
    }

    // Actions: scan, connect paired keyboard, disconnect headphones, pair & remove speaker, power toggle.
    mgr.dispatch_action("kylver.bluetooth", "toggle_scan", Value::Null)
        .expect("toggle_scan");
    assert!(bridge.lock_state().bt_discovering);

    mgr.dispatch_action(
        "kylver.bluetooth",
        "connect_device",
        json!({ "address": "AA:BB:CC:11:22:44" }),
    )
    .expect("connect_device");
    mgr.dispatch_action(
        "kylver.bluetooth",
        "disconnect_device",
        json!({ "address": "AA:BB:CC:11:22:33" }),
    )
    .expect("disconnect_device");
    mgr.dispatch_action(
        "kylver.bluetooth",
        "pair_device",
        json!({ "address": "AA:BB:CC:11:22:55" }),
    )
    .expect("pair_device");
    mgr.dispatch_action(
        "kylver.bluetooth",
        "remove_device",
        json!({ "address": "AA:BB:CC:11:22:55" }),
    )
    .expect("remove_device");
    assert_eq!(bridge.lock_state().bt_devices.len(), 2);

    // Event + IPC + panel key + destroy lifecycle: push a changed battery snapshot via event.
    if let Some(obj) = bridge.lock_state().bt_devices[0].as_object_mut() {
        obj.insert("battery_pct".to_owned(), json!(72));
    }
    let updated_snap = bridge.lock_state().bluetooth_snapshot();
    let notified = mgr.deliver_event("bluetooth.changed", updated_snap);
    assert!(notified.iter().any(|id| id == "kylver.bluetooth"));

    let ipc_status = mgr
        .on_ipc("kylver.bluetooth", "status", Vec::new())
        .expect("bluetooth ipc status");
    assert!(ipc_status.is_object());

    mgr.dispatch_action("kylver.bluetooth", "panel_key", json!({ "key": "Escape" }))
        .expect("bluetooth panel_key Escape");

    mgr.dispatch_action(
        "kylver.bluetooth",
        "toggle_power",
        json!({ "checked": false }),
    )
    .expect("toggle_power off");
    assert!(!bridge.lock_state().bt_powered);

    assert_eq!(
        mgr.diagnostics("kylver.bluetooth").expect("bt diag").errors,
        0
    );
    mgr.set_enabled("kylver.bluetooth", false)
        .expect("destroy kylver.bluetooth");
    assert_eq!(
        mgr.extension_status("kylver.bluetooth"),
        Some(&ExtensionStatus::Disabled)
    );
}

#[test]
fn media_extension_lifecycle_bar_panel_seek_player_switch_timer_hygiene_and_ipc() {
    let bridge = Arc::new(RealisticMockHostBridge::default());
    let mut mgr = ExtensionManager::with_dirs(
        Arc::clone(&bridge) as Arc<dyn HostBridge>,
        Some(bundled_extensions_dir()),
        None,
    );
    assert!(mgr.discover_and_load().is_empty());

    let mon_closed = default_test_monitor_ctx(false);
    let mon_open = default_test_monitor_ctx(true);
    let panel_ctx = default_test_panel_ctx("kylver.media");

    let bar_node = mgr
        .render_bar("kylver.media", &mon_closed)
        .expect("kylver.media must render bar marquee when playing");
    assert_not_error_badge("kylver.media", &bar_node);
    let bar_count = count_nodes(&bar_node);
    assert_eq!(
        count_nodes(
            &mgr.render_bar("kylver.media", &mon_closed)
                .expect("media bar rerender")
        ),
        bar_count
    );
    let mut bar_texts = Vec::new();
    collect_texts(&bar_node, &mut bar_texts);
    assert!(
        bar_texts.iter().any(|t| t.contains("Midnight City")),
        "expected Midnight City in media bar, got {bar_texts:?}"
    );

    // Opening panel renders album metadata, player selector, and starts 1s seek interpolation timer.
    let _ = mgr
        .render_bar("kylver.media", &mon_open)
        .expect("media bar open");
    let panel_node = mgr
        .render_panel("kylver.media", &panel_ctx)
        .expect("kylver.media must render panel");
    assert_not_error_badge("kylver.media", &panel_node);
    let mut panel_texts = Vec::new();
    collect_texts(&panel_node, &mut panel_texts);
    assert!(
        panel_texts.iter().any(|t| t.contains("Midnight City"))
            && panel_texts.iter().any(|t| t.contains("M83")),
        "expected track title & artist in media panel, got {panel_texts:?}"
    );

    let fired_while_open = mgr.tick_timers(Instant::now() + Duration::from_millis(1_500));
    assert!(
        fired_while_open.iter().any(|id| id == "kylver.media"),
        "media seek interpolation timer must fire while playing with panel open"
    );

    // Player switch, transport controls, seek commit, event & IPC.
    mgr.dispatch_action("kylver.media", "select_source", json!({ "key": "firefox" }))
        .expect("select firefox player");
    assert_eq!(bridge.lock_state().media_active_key, "firefox");

    mgr.dispatch_action("kylver.media", "select_source", json!({ "key": "spotify" }))
        .expect("select spotify player");
    mgr.dispatch_action("kylver.media", "seek_commit", json!({ "value": 120 }))
        .expect("seek_commit");
    mgr.dispatch_action("kylver.media", "next", Value::Null)
        .expect("next track");
    mgr.dispatch_action("kylver.media", "previous", Value::Null)
        .expect("previous track");
    mgr.dispatch_action("kylver.media", "play_pause", Value::Null)
        .expect("play_pause");

    if let Some(obj) = bridge.lock_state().media_players[0].as_object_mut() {
        obj.insert("title".to_owned(), Value::String("Outro".to_owned()));
    }
    let snap = bridge.lock_state().media_snapshot();
    let notified = mgr.deliver_event("media.changed", snap);
    assert!(notified.iter().any(|id| id == "kylver.media"));

    let ipc_res = mgr
        .on_ipc("kylver.media", "status", Vec::new())
        .expect("media ipc status");
    assert!(ipc_res.is_object());

    // Closing panel cancels the media seek timer completely.
    let _ = mgr
        .render_bar("kylver.media", &mon_closed)
        .expect("media bar closed");
    let fired_after_close = mgr.tick_timers(Instant::now() + Duration::from_millis(4_000));
    assert!(
        !fired_after_close.iter().any(|id| id == "kylver.media"),
        "media seek timer must be cancelled when panel closes"
    );

    assert_eq!(
        mgr.diagnostics("kylver.media").expect("media diag").errors,
        0
    );
}

#[test]
fn clipboard_modal_lifecycle_search_pin_delete_clear_keys_and_ipc() {
    let bridge = Arc::new(RealisticMockHostBridge::default());
    let mut mgr = ExtensionManager::with_dirs(
        Arc::clone(&bridge) as Arc<dyn HostBridge>,
        Some(bundled_extensions_dir()),
        None,
    );
    assert!(mgr.discover_and_load().is_empty());

    assert_eq!(
        mgr.resolve_modal_id("clipboard").as_deref(),
        Some("kylver.clipboard")
    );

    let modal_ctx = default_test_modal_ctx();
    let open = mgr
        .on_modal_open("kylver.clipboard", json!({}), &modal_ctx)
        .expect("clipboard on_modal_open");
    assert!(!open.cancel);

    let modal_tree = mgr
        .render_modal("kylver.clipboard", &modal_ctx)
        .expect("clipboard render_modal");
    assert_not_error_badge("kylver.clipboard", &modal_tree);
    let mut texts = Vec::new();
    collect_texts(&modal_tree, &mut texts);
    assert!(
        texts.iter().any(|t| t.contains("cargo test --workspace"))
            && texts
                .iter()
                .any(|t| t.contains("https://kylver.dev/docs/extensions")),
        "expected pinned and unpinned text entries in clipboard modal, got {texts:?}"
    );
    assert!(
        texts.iter().any(|t| t.contains("1920")),
        "expected PNG image dimensions in clipboard modal, got {texts:?}"
    );

    // Keyboard navigation + pin toggle + copy-and-close via Enter.
    assert!(mgr.on_modal_key("kylver.clipboard", json!({ "key": "ArrowDown" })));
    mgr.dispatch_action(
        "kylver.clipboard",
        "toggle_pin",
        json!({ "id": "clip-txt-2" }),
    )
    .expect("toggle_pin");
    mgr.dispatch_action(
        "kylver.clipboard",
        "delete_entry",
        json!({ "id": "clip-img-3" }),
    )
    .expect("delete_entry");
    assert_eq!(bridge.lock_state().clipboard_entries.len(), 2);

    assert!(mgr.on_modal_key("kylver.clipboard", json!({ "key": "Enter" })));
    assert!(
        bridge
            .lock_state()
            .service_calls
            .iter()
            .any(|(ext, dom, m, _)| {
                ext == "kylver.clipboard" && *dom == ServiceDomain::Clipboard && m == "copy"
            }),
        "Enter in clipboard modal must copy selected entry"
    );

    // Clear unpinned via IPC / event sync and close cleanly.
    let ipc_res = mgr
        .on_ipc("kylver.clipboard", "status", Vec::new())
        .expect("clipboard ipc status");
    assert!(ipc_res.is_object());

    let entries = Value::Array(bridge.lock_state().clipboard_entries.clone());
    let _ = mgr.deliver_event("clipboard.changed", entries);
    mgr.on_modal_close("kylver.clipboard", "applied");
    assert_eq!(
        mgr.diagnostics("kylver.clipboard")
            .expect("clipboard diag")
            .errors,
        0
    );
}

#[test]
fn clock_calendar_panel_world_clocks_navigation_and_ipc() {
    let bridge = Arc::new(RealisticMockHostBridge::default());
    bridge.lock_state().configs.insert(
        "kylver.clock".to_owned(),
        json!({
            "world_clocks": ["UTC", "Asia/Tokyo", "America/New_York"],
            "show_iso_weeks": true,
            "show_year_progress": true
        }),
    );

    let mut mgr = ExtensionManager::with_dirs(
        Arc::clone(&bridge) as Arc<dyn HostBridge>,
        Some(bundled_extensions_dir()),
        None,
    );
    assert!(mgr.discover_and_load().is_empty());

    let panel_ctx = default_test_panel_ctx("kylver.clock");
    let panel = mgr
        .render_panel("kylver.clock", &panel_ctx)
        .expect("kylver.clock must render calendar panel");
    assert_not_error_badge("kylver.clock", &panel);
    let mut texts = Vec::new();
    collect_texts(&panel, &mut texts);
    assert!(
        texts.iter().any(|t| t.contains("December"))
            && texts.iter().any(|t| t.contains("Tokyo"))
            && texts.iter().any(|t| t.contains("New York")),
        "expected calendar month + world clocks in clock panel, got {texts:?}"
    );

    mgr.dispatch_action("kylver.clock", "next_month", Value::Null)
        .expect("next_month");
    mgr.dispatch_action("kylver.clock", "prev_month", Value::Null)
        .expect("prev_month");
    mgr.dispatch_action("kylver.clock", "toggle_week_start", Value::Null)
        .expect("toggle_week_start");
    mgr.dispatch_action("kylver.clock", "jump_today", Value::Null)
        .expect("jump_today");
    mgr.dispatch_action("kylver.clock", "panel_key", json!({ "key": "ArrowRight" }))
        .expect("panel_key");

    let ipc_res = mgr
        .on_ipc("kylver.clock", "status", Vec::new())
        .expect("clock ipc status");
    assert!(ipc_res.is_object());
    assert_eq!(
        mgr.diagnostics("kylver.clock").expect("clock diag").errors,
        0
    );
}

#[test]
fn keyboard_layout_and_indicators_lifecycle_xkb_fcitx5_stay_awake_night_light_caps_lock() {
    let bridge = Arc::new(RealisticMockHostBridge::default());
    let mut mgr = ExtensionManager::with_dirs(
        Arc::clone(&bridge) as Arc<dyn HostBridge>,
        Some(bundled_extensions_dir()),
        None,
    );
    assert!(mgr.discover_and_load().is_empty());

    let mon_ctx = default_test_monitor_ctx(false);
    let kbd_panel_ctx = default_test_panel_ctx("kylver.keyboard-layout");

    // 1. kylver.keyboard-layout: bar renders active layout code, panel lists XKB + Fcitx5 IMs.
    let kbd_bar = mgr
        .render_bar("kylver.keyboard-layout", &mon_ctx)
        .expect("kylver.keyboard-layout must render when >= 2 layouts exist");
    assert_not_error_badge("kylver.keyboard-layout", &kbd_bar);
    let mut kbd_bar_texts = Vec::new();
    collect_texts(&kbd_bar, &mut kbd_bar_texts);
    assert!(
        kbd_bar_texts.contains(&"US"),
        "expected US layout badge, got {kbd_bar_texts:?}"
    );

    let kbd_panel = mgr
        .render_panel("kylver.keyboard-layout", &kbd_panel_ctx)
        .expect("kylver.keyboard-layout panel");
    assert_not_error_badge("kylver.keyboard-layout", &kbd_panel);
    let mut kbd_panel_texts = Vec::new();
    collect_texts(&kbd_panel, &mut kbd_panel_texts);
    assert!(
        kbd_panel_texts.iter().any(|t| t.contains("English (US)"))
            && kbd_panel_texts.iter().any(|t| t.contains("German")),
        "expected XKB layouts in keyboard-layout panel, got {kbd_panel_texts:?}"
    );

    mgr.dispatch_action(
        "kylver.keyboard-layout",
        "select_xkb_layout",
        json!({ "index": 1 }),
    )
    .expect("select_xkb_layout DE");
    assert_eq!(bridge.lock_state().xkb_active_index, 1);

    mgr.dispatch_action(
        "kylver.keyboard-layout",
        "select_fcitx5_im",
        json!({ "name": "mozc" }),
    )
    .expect("select_fcitx5_im mozc");
    assert_eq!(bridge.lock_state().fcitx5_active_im, "mozc");

    let kbd_ipc = mgr
        .on_ipc("kylver.keyboard-layout", "status", Vec::new())
        .expect("keyboard-layout ipc status");
    assert!(kbd_ipc.is_object());

    // 2. kylver.indicators: idle returns None (zero bar width when nothing is active).
    assert!(
        mgr.render_bar("kylver.indicators", &mon_ctx).is_none(),
        "kylver.indicators must auto-hide when all indicators are inactive"
    );

    // Activate Stay Awake, Night Light, DND, and Caps Lock via events -> pills render cleanly.
    {
        let mut s = bridge.lock_state();
        s.stay_awake = true;
        s.night_light_enabled = true;
        s.caps_lock = true;
        s.dnd = true;
    }
    let idle_snap = bridge.lock_state().idle_snapshot();
    let comp_snap = bridge.lock_state().compositor_snapshot();
    let _ = mgr.deliver_event("idle.changed", idle_snap);
    let _ = mgr.deliver_event("compositor.changed", comp_snap);
    let _ = mgr.deliver_event("notifications.changed", json!({ "dnd": true }));

    let ind_bar = mgr
        .render_bar("kylver.indicators", &mon_ctx)
        .expect("kylver.indicators must render active indicator pills");
    assert_not_error_badge("kylver.indicators", &ind_bar);
    assert!(count_nodes(&ind_bar) >= 5);

    mgr.dispatch_action(
        "kylver.indicators",
        "indicator_click",
        json!({ "id": "stay_awake" }),
    )
    .expect("indicator_click stay_awake");
    assert!(!bridge.lock_state().stay_awake);

    let ind_ipc = mgr
        .on_ipc("kylver.indicators", "status", Vec::new())
        .expect("indicators ipc status");
    assert!(ind_ipc.is_object());

    assert_eq!(
        mgr.diagnostics("kylver.keyboard-layout")
            .expect("kbd diag")
            .errors,
        0
    );
    assert_eq!(
        mgr.diagnostics("kylver.indicators")
            .expect("ind diag")
            .errors,
        0
    );
}

#[test]
fn theme_picker_and_emojis_modals_lifecycle_preview_revert_delete_and_recents() {
    let bridge = Arc::new(RealisticMockHostBridge::default());
    let mut mgr = ExtensionManager::with_dirs(
        Arc::clone(&bridge) as Arc<dyn HostBridge>,
        Some(bundled_extensions_dir()),
        None,
    );
    assert!(mgr.discover_and_load().is_empty());

    let modal_ctx = default_test_modal_ctx();

    // 1. kylver.theme-picker: open, live preview on navigate, Escape reverts without applying,
    //    reopen + Enter applies, custom theme removal works.
    assert_eq!(
        mgr.resolve_modal_id("picker.theme").as_deref(),
        Some("kylver.theme-picker")
    );
    let tp_open = mgr
        .on_modal_open("kylver.theme-picker", json!({}), &modal_ctx)
        .expect("theme-picker on_open");
    assert!(!tp_open.cancel);

    let tp_tree = mgr
        .render_modal("kylver.theme-picker", &modal_ctx)
        .expect("theme-picker render_modal");
    assert_not_error_badge("kylver.theme-picker", &tp_tree);
    let mut tp_texts = Vec::new();
    collect_texts(&tp_tree, &mut tp_texts);
    assert!(
        tp_texts.iter().any(|t| t.contains("Tokyo Night")),
        "expected Tokyo Night in theme-picker modal, got {tp_texts:?}"
    );

    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "ArrowRight" })));
    assert_eq!(
        bridge.lock_state().preview_theme.as_deref(),
        Some("everforest-light")
    );

    // Escape cancels and reverts preview back to active theme without mutating active_theme.
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "Escape" })));
    mgr.on_modal_close("kylver.theme-picker", "escape");
    assert_eq!(bridge.lock_state().preview_theme, None);
    assert_eq!(bridge.lock_state().active_theme, "tokyo-night");

    // Reopen, move to Everforest Light, press Enter to apply permanently.
    let _ = mgr
        .on_modal_open("kylver.theme-picker", json!({}), &modal_ctx)
        .expect("theme-picker reopen");
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "ArrowRight" })));
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "Enter" })));
    mgr.on_modal_close("kylver.theme-picker", "apply");
    assert_eq!(bridge.lock_state().active_theme, "everforest-light");

    // Reopen, move to custom deletable theme `my-neon`, confirm delete removes it.
    let _ = mgr
        .on_modal_open("kylver.theme-picker", json!({}), &modal_ctx)
        .expect("theme-picker reopen for delete");
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "ArrowRight" })));
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "Delete" })));
    mgr.dispatch_action("kylver.theme-picker", "confirm_delete_apply", Value::Null)
        .expect("confirm_delete_apply");
    assert!(
        !bridge
            .lock_state()
            .themes
            .iter()
            .any(|t| t.get("slug").and_then(Value::as_str) == Some("my-neon")),
        "custom theme my-neon must be removed after confirm_delete_apply"
    );
    mgr.on_modal_close("kylver.theme-picker", "closed");

    // 2. kylver.emojis: loads real data/emojis/emojis.json via fs_exists/fs_read, filters by typing,
    //    copies selected emoji and persists recents via fs_write_atomic.
    assert_eq!(
        mgr.resolve_modal_id("emojis").as_deref(),
        Some("kylver.emojis")
    );
    let em_open = mgr
        .on_modal_open("kylver.emojis", json!({}), &modal_ctx)
        .expect("emojis on_open");
    assert!(!em_open.cancel);

    let em_tree = mgr
        .render_modal("kylver.emojis", &modal_ctx)
        .expect("emojis render_modal");
    assert_not_error_badge("kylver.emojis", &em_tree);
    assert!(count_nodes(&em_tree) >= 10);

    for ch in ["r", "o", "c", "k", "e", "t"] {
        assert!(mgr.on_modal_key("kylver.emojis", json!({ "key": ch, "text": ch })));
    }
    let filtered_tree = mgr
        .render_modal("kylver.emojis", &modal_ctx)
        .expect("emojis filtered render_modal");
    let mut em_texts = Vec::new();
    collect_texts(&filtered_tree, &mut em_texts);
    assert!(
        em_texts.iter().any(|t| t.contains("🚀")),
        "expected rocket emoji 🚀 after filtering for 'rocket', got {em_texts:?}"
    );

    assert!(mgr.on_modal_key("kylver.emojis", json!({ "key": "Enter" })));
    mgr.on_modal_close("kylver.emojis", "selected");
    {
        let s = bridge.lock_state();
        assert!(
            s.ui_commands.iter().any(|(ext, cmd)| {
                ext == "kylver.emojis"
                    && matches!(cmd, UiCommand::ClipboardCopy { text } if text.contains('🚀'))
            }),
            "Enter on rocket emoji must copy 🚀 to clipboard"
        );
        assert!(
            s.virtual_files
                .iter()
                .any(|(path, body)| path.contains("emoji") && body.contains('🚀')),
            "selecting an emoji must persist recents via fs_write_atomic: {:?}",
            s.virtual_files
        );
    }

    assert_eq!(
        mgr.diagnostics("kylver.theme-picker")
            .expect("theme-picker diag")
            .errors,
        0
    );
    assert_eq!(
        mgr.diagnostics("kylver.emojis")
            .expect("emojis diag")
            .errors,
        0
    );
}

#[test]
fn network_vpn_and_power_charge_limit_profiles_lifecycle() {
    let bridge = Arc::new(RealisticMockHostBridge::default());
    let mut mgr = ExtensionManager::with_dirs(
        Arc::clone(&bridge) as Arc<dyn HostBridge>,
        Some(bundled_extensions_dir()),
        None,
    );
    assert!(mgr.discover_and_load().is_empty());

    // 1. Network VPN rendering + connect/disconnect mutations.
    let net_panel = mgr
        .render_panel("kylver.network", &default_test_panel_ctx("kylver.network"))
        .expect("network panel with VPNs");
    assert_not_error_badge("kylver.network", &net_panel);
    let mut net_texts = Vec::new();
    collect_texts(&net_panel, &mut net_texts);
    assert!(
        net_texts.iter().any(|t| t.contains("Office WireGuard"))
            && net_texts.iter().any(|t| t.contains("Home OpenVPN")),
        "expected WireGuard and OpenVPN rows in network panel, got {net_texts:?}"
    );

    mgr.dispatch_action(
        "kylver.network",
        "vpn_connect",
        json!({ "uuid": "ovpn-home" }),
    )
    .expect("vpn_connect ovpn-home");
    mgr.dispatch_action(
        "kylver.network",
        "vpn_disconnect",
        json!({ "uuid": "wg-office" }),
    )
    .expect("vpn_disconnect wg-office");
    {
        let s = bridge.lock_state();
        let wg_active = s
            .vpns
            .iter()
            .find(|v| v["uuid"] == "wg-office")
            .and_then(|v| v["active"].as_bool());
        let ovpn_active = s
            .vpns
            .iter()
            .find(|v| v["uuid"] == "ovpn-home")
            .and_then(|v| v["active"].as_bool());
        assert_eq!(wg_active, Some(false));
        assert_eq!(ovpn_active, Some(true));
    }

    // 2. Power charge_limit supported profile + session_action dispatch.
    let power_panel_supported = mgr
        .render_panel("kylver.power", &default_test_panel_ctx("kylver.power"))
        .expect("power panel supported charge limit");
    assert_not_error_badge("kylver.power", &power_panel_supported);
    let mut supported_texts = Vec::new();
    collect_texts(&power_panel_supported, &mut supported_texts);
    assert!(
        supported_texts
            .iter()
            .any(|t| t.contains("Battery Saver") || t.contains("Charge Limit")),
        "expected Battery Saver / Charge Limit controls when supported, got {supported_texts:?}"
    );

    mgr.dispatch_action(
        "kylver.power",
        "session_action",
        json!({ "action": "lock" }),
    )
    .expect("power session_action lock");
    assert!(
        bridge
            .lock_state()
            .service_calls
            .iter()
            .any(|(ext, dom, m, _)| {
                ext == "kylver.power" && *dom == ServiceDomain::Power && m == "session_action"
            }),
        "session_action must forward to shell.power.session_action"
    );

    // 3. Power charge_limit unsupported profile hides Battery Saver controls cleanly.
    bridge.lock_state().charge_limit_supported = false;
    let unsupported_snap = bridge.lock_state().power_snapshot();
    let _ = mgr.deliver_event("power.changed", unsupported_snap);
    let power_panel_unsupported = mgr
        .render_panel("kylver.power", &default_test_panel_ctx("kylver.power"))
        .expect("power panel unsupported charge limit");
    assert_not_error_badge("kylver.power", &power_panel_unsupported);
    let mut unsupported_texts = Vec::new();
    collect_texts(&power_panel_unsupported, &mut unsupported_texts);
    assert!(
        !unsupported_texts.iter().any(|t| t.contains("Charge Limit")),
        "unsupported hardware must hide Charge Limit section cleanly, got {unsupported_texts:?}"
    );
}

#[test]
fn all_22_bundled_extensions_idle_timer_hygiene_and_destroy_lifecycle() {
    let bridge = Arc::new(RealisticMockHostBridge::default());
    let mut mgr = ExtensionManager::with_dirs(
        Arc::clone(&bridge) as Arc<dyn HostBridge>,
        Some(bundled_extensions_dir()),
        None,
    );
    let load_errors = mgr.discover_and_load();
    assert!(
        load_errors.is_empty(),
        "expected zero load errors across all 22 bundled extensions: {load_errors:?}"
    );
    assert_eq!(BUNDLED_EXTENSION_IDS.len(), 22);

    let mon_closed = default_test_monitor_ctx(false);
    let overlay_ctx = OverlayCtx {
        monitor_name: "DP-1".to_owned(),
        ..OverlayCtx::default()
    };

    // Render all bar/hud surfaces in idle state and assert zero error badges + deterministic node counts.
    for id in BUNDLED_EXTENSION_IDS {
        let manifest = mgr.extension_manifest(id).expect("manifest").clone();
        if manifest.has_kind(ExtensionKind::Bar)
            && let Some(node1) = mgr.render_bar(id, &mon_closed)
        {
            assert_not_error_badge(id, &node1);
            let node2 = mgr
                .render_bar(id, &mon_closed)
                .expect("deterministic bar rerender");
            assert_not_error_badge(id, &node2);
            assert_eq!(
                count_nodes(&node1),
                count_nodes(&node2),
                "bar node count for '{id}' must be deterministic"
            );
        }
        if manifest.has_kind(ExtensionKind::Hud) {
            assert!(
                mgr.render_hud(id, &overlay_ctx).is_none(),
                "HUD extension '{id}' must stay hidden when idle"
            );
        }
    }

    // Idle timer hygiene budget: across ALL 22 bundled extensions with panels/modals closed,
    // at most 1 background timer may fire (ONLY `kylver.clock`).
    let mut fired_idle = mgr.tick_timers(Instant::now() + Duration::from_secs(120));
    fired_idle.sort();
    fired_idle.dedup();
    assert!(
        fired_idle.len() <= 1,
        "idle background timers across all 22 extensions must be <= 1 (kylver.clock only), fired: {fired_idle:?}"
    );
    for ext_id in &fired_idle {
        assert_eq!(
            ext_id, "kylver.clock",
            "only kylver.clock may maintain an idle background timer, got: {fired_idle:?}"
        );
    }

    // Verify zero runtime errors and clean destroy lifecycle across all 22 extensions.
    for id in BUNDLED_EXTENSION_IDS {
        let diag = mgr.diagnostics(id).expect("extension diagnostics");
        assert_eq!(diag.errors, 0, "extension '{id}' recorded errors: {diag:?}");
        mgr.set_enabled(id, false)
            .unwrap_or_else(|e| panic!("clean destroy of '{id}' failed: {e}"));
        assert_eq!(mgr.extension_status(id), Some(&ExtensionStatus::Disabled));
    }

    // After disabling all 22 extensions, ZERO timers may remain scheduled.
    let fired_after_destroy = mgr.tick_timers(Instant::now() + Duration::from_secs(300));
    assert!(
        fired_after_destroy.is_empty(),
        "no timers may survive extension destroy, got: {fired_after_destroy:?}"
    );
}

#[test]
fn kylver_tray_renders_svg_symbolic_and_pixmap_icons_in_bar_and_manage_panel() {
    use kylver_luau::ImageFit;

    let bridge = Arc::new(RealisticMockHostBridge::default());
    let mut mgr = ExtensionManager::with_dirs(
        Arc::clone(&bridge) as Arc<dyn HostBridge>,
        Some(bundled_extensions_dir()),
        None,
    );
    let errs = mgr.discover_and_load();
    assert!(errs.is_empty(), "load errors: {errs:?}");

    let tray_items = json!([
        {
            "service_key": ":1.42/StatusNotifierItem",
            "bus_name": ":1.42",
            "object_path": "/StatusNotifierItem",
            "id": "discord",
            "title": "Discord",
            "status": "active",
            "icon_name": "discord",
            "icon_path": "/usr/share/icons/hicolor/scalable/apps/discord.svg",
            "is_symbolic": false,
            "tooltip_title": "Discord"
        },
        {
            "service_key": ":1.43/StatusNotifierItem",
            "bus_name": ":1.43",
            "object_path": "/StatusNotifierItem",
            "id": "dropbox",
            "title": "Dropbox",
            "status": "active",
            "icon_name": "dropboxstatus-idle-symbolic",
            "icon_path": "/usr/share/icons/Papirus-Dark/symbolic/status/dropbox-symbolic.svg",
            "is_symbolic": true,
            "tooltip_title": "Dropbox"
        },
        {
            "service_key": ":1.44/StatusNotifierItem",
            "bus_name": ":1.44",
            "object_path": "/StatusNotifierItem",
            "id": "steam",
            "title": "Steam",
            "status": "active",
            "icon_path": "/home/user/.cache/kylver/tray-icons/0123456789abcdef.png",
            "is_symbolic": false,
            "tooltip_title": "Steam"
        }
    ]);

    mgr.deliver_event("tray.changed", json!({ "items": tray_items }));
    // Open the tray drawer via hover so all managed third-party icons render in the bar strip.
    mgr.dispatch_action("kylver.tray", "hover_change", json!({ "hovered": true }))
        .expect("hover_change");

    let monitor_ctx = MonitorCtx {
        bar_thickness: 30.0,
        ..default_test_monitor_ctx(false)
    };
    let bar_tree = mgr
        .render_bar("kylver.tray", &monitor_ctx)
        .expect("tray bar must render");
    assert_not_error_badge("kylver.tray", &bar_tree);

    let panel_ctx = PanelCtx {
        panel_id: Some("manage".to_owned()),
        width: 276.0,
        max_height: 400.0,
        ..PanelCtx::default()
    };
    let manage_tree = mgr
        .render_panel("kylver.tray", &panel_ctx)
        .expect("tray manage panel must render");
    assert_not_error_badge("kylver.tray", &manage_tree);

    type ImageSpec<'a> = (
        &'a str,
        bool,
        Option<&'a str>,
        ImageFit,
        Option<f32>,
        Option<f32>,
    );

    fn collect_image_specs<'a>(node: &'a ViewNode, out: &mut Vec<ImageSpec<'a>>) {
        match node {
            ViewNode::Image {
                props,
                source,
                width,
                height,
                symbolic_tint,
                fit,
                ..
            } => {
                out.push((
                    source.as_str(),
                    *symbolic_tint,
                    props.style.color.as_deref(),
                    *fit,
                    *width,
                    *height,
                ));
            }
            ViewNode::Box { children, .. }
            | ViewNode::Row { children, .. }
            | ViewNode::Col { children, .. }
            | ViewNode::Stack { children, .. }
            | ViewNode::Scroll { children, .. }
            | ViewNode::Grid { children, .. } => {
                for child in children {
                    collect_image_specs(child, out);
                }
            }
            _ => {}
        }
    }

    for (surface_name, tree, expected_size) in [
        ("bar", &bar_tree, 19.0_f32),
        ("manage", &manage_tree, 18.0_f32),
    ] {
        let mut imgs = Vec::new();
        collect_image_specs(tree, &mut imgs);
        assert_eq!(
            imgs.len(),
            3,
            "expected all 3 third-party tray icon images in {surface_name}, got {imgs:?}"
        );
        assert!(
            imgs.contains(&(
                "/usr/share/icons/hicolor/scalable/apps/discord.svg",
                false,
                None,
                ImageFit::Contain,
                Some(expected_size),
                Some(expected_size),
            )),
            "missing color .svg icon in {surface_name}: {imgs:?}"
        );
        assert!(
            imgs.contains(&(
                "/usr/share/icons/Papirus-Dark/symbolic/status/dropbox-symbolic.svg",
                true,
                Some("bar.fg"),
                ImageFit::Contain,
                Some(expected_size),
                Some(expected_size),
            )),
            "missing symbolic .svg icon with bar.fg tint in {surface_name}: {imgs:?}"
        );
        assert!(
            imgs.contains(&(
                "/home/user/.cache/kylver/tray-icons/0123456789abcdef.png",
                false,
                None,
                ImageFit::Contain,
                Some(expected_size),
                Some(expected_size),
            )),
            "missing IconPixmap cached .png icon in {surface_name}: {imgs:?}"
        );
    }
}

#[test]
fn kylver_tray_popup_lifecycle_closes_popups_on_fallback_activation_and_item_removal() {
    let host = Arc::new(RealisticMockHostBridge::default());
    let mut mgr = ExtensionManager::with_dirs(host.clone(), Some(bundled_extensions_dir()), None);
    let errors = mgr.discover_and_load();
    assert!(
        errors.is_empty(),
        "bundled extensions failed to load: {errors:?}"
    );

    let monitor_ctx = MonitorCtx {
        monitor_name: "DP-1".to_owned(),
        width: 1920,
        height: 1080,
        scale: 1.0,
        bar_position: "top".to_owned(),
        bar_thickness: 30.0,
        font_scale: 1.0,
        vertical: false,
        panel_open: false,
        fullscreen: false,
        reduce_motion: false,
    };

    // 1. Hovering the tray drawer on/off must emit zero popup commands.
    host.lock_state().ui_commands.clear();
    mgr.dispatch_action("kylver.tray", "hover_change", json!({ "hovered": true }))
        .expect("hover true");
    let _ = mgr
        .render_bar("kylver.tray", &monitor_ctx)
        .expect("render hovered tray");
    mgr.dispatch_action("kylver.tray", "hover_change", json!({ "hovered": false }))
        .expect("hover false");
    assert!(
        host.lock_state().ui_commands.is_empty(),
        "hovering tray drawer must never emit open/close popup commands"
    );

    // 2. toggle_manage opens with monitor, and toggling again closes cleanly.
    mgr.dispatch_action("kylver.tray", "toggle_manage", json!({ "monitor": "DP-1" }))
        .expect("open manage");
    assert_eq!(
        host.lock_state().ui_commands.last(),
        Some(&(
            "kylver.tray".to_owned(),
            UiCommand::OpenPopup {
                popup_id: Some("manage".to_owned()),
                monitor: Some("DP-1".to_owned()),
            }
        ))
    );
    mgr.dispatch_action("kylver.tray", "toggle_manage", json!({ "monitor": "DP-1" }))
        .expect("close manage");
    assert_eq!(
        host.lock_state().ui_commands.last(),
        Some(&(
            "kylver.tray".to_owned(),
            UiCommand::ClosePopup {
                popup_id: Some("manage".to_owned()),
            }
        ))
    );

    // 3. Fallback context menu (has_menu = false) while `manage` is open must close `manage`
    //    before invoking `context_menu_fallback`.
    mgr.dispatch_action("kylver.tray", "toggle_manage", json!({ "monitor": "DP-1" }))
        .expect("re-open manage");
    host.lock_state().ui_commands.clear();
    mgr.dispatch_action(
        "kylver.tray",
        "item_context_menu",
        json!({
            "id": ":1.99/StatusNotifierItem",
            "item_id": "steam",
            "title": "Steam",
            "has_menu": false,
            "monitor": "DP-1"
        }),
    )
    .expect("fallback context menu");
    assert_eq!(
        host.lock_state().ui_commands,
        vec![(
            "kylver.tray".to_owned(),
            UiCommand::ClosePopup {
                popup_id: Some("manage".to_owned()),
            }
        )],
        "fallback context menu must close any previously open tray popup"
    );

    // 4. Left-clicking an item (`item_activate` with only_menu=false) while `manage` is open
    //    must close `manage` before activating the application.
    mgr.dispatch_action("kylver.tray", "toggle_manage", json!({ "monitor": "DP-1" }))
        .expect("open manage before activate");
    host.lock_state().ui_commands.clear();
    mgr.dispatch_action(
        "kylver.tray",
        "item_activate",
        json!({
            "id": ":1.42/StatusNotifierItem",
            "item_id": "discord",
            "title": "Discord",
            "only_menu": false,
            "has_menu": true,
            "monitor": "DP-1"
        }),
    )
    .expect("activate tray item");
    assert_eq!(
        host.lock_state().ui_commands,
        vec![(
            "kylver.tray".to_owned(),
            UiCommand::ClosePopup {
                popup_id: Some("manage".to_owned()),
            }
        )],
        "activating a tray item must close any open tray popup"
    );

    // 5. DBusMenu opened for Discord must close automatically if Discord transitions to Passive
    //    or disappears from tray items.
    host.lock_state().ui_commands.clear();
    mgr.dispatch_action(
        "kylver.tray",
        "item_context_menu",
        json!({
            "id": ":1.42/StatusNotifierItem",
            "item_id": "discord",
            "title": "Discord",
            "has_menu": true,
            "monitor": "DP-1"
        }),
    )
    .expect("open discord dbusmenu");
    assert_eq!(
        host.lock_state().ui_commands.last(),
        Some(&(
            "kylver.tray".to_owned(),
            UiCommand::OpenPopup {
                popup_id: Some("dbusmenu".to_owned()),
                monitor: Some("DP-1".to_owned()),
            }
        ))
    );

    host.lock_state().ui_commands.clear();
    mgr.deliver_event(
        "tray.changed",
        json!({
            "items": [{
                "service_key": ":1.42/StatusNotifierItem",
                "id": "discord",
                "title": "Discord",
                "status": "Passive",
                "has_menu": true
            }]
        }),
    );
    assert_eq!(
        host.lock_state().ui_commands,
        vec![(
            "kylver.tray".to_owned(),
            UiCommand::ClosePopup {
                popup_id: Some("dbusmenu".to_owned()),
            }
        )],
        "item transitioning to Passive must close its open DBusMenu popup"
    );

    // Also verify complete removal closes an open DBusMenu popup.
    mgr.deliver_event(
        "tray.changed",
        json!({
            "items": [{
                "service_key": ":1.42/StatusNotifierItem",
                "id": "discord",
                "title": "Discord",
                "status": "Active",
                "has_menu": true
            }]
        }),
    );
    mgr.dispatch_action(
        "kylver.tray",
        "item_context_menu",
        json!({
            "id": ":1.42/StatusNotifierItem",
            "item_id": "discord",
            "title": "Discord",
            "has_menu": true,
            "monitor": "DP-1"
        }),
    )
    .expect("reopen discord dbusmenu");
    host.lock_state().ui_commands.clear();
    mgr.deliver_event("tray.changed", json!({ "items": [] }));
    assert_eq!(
        host.lock_state().ui_commands,
        vec![(
            "kylver.tray".to_owned(),
            UiCommand::ClosePopup {
                popup_id: Some("dbusmenu".to_owned()),
            }
        )],
        "item disappearing while DBusMenu is open must close its popup"
    );
}

#[test]
fn kylver_workspaces_syncs_workspace_count_from_snapshot_and_config_live() {
    let host = Arc::new(RealisticMockHostBridge::default());
    let mut mgr = ExtensionManager::with_dirs(host, Some(bundled_extensions_dir()), None);
    let errors = mgr.discover_and_load();
    assert!(errors.is_empty(), "load errors: {errors:?}");

    let monitor_ctx = MonitorCtx {
        monitor_name: "DP-1".to_owned(),
        bar_thickness: 30.0,
        vertical: false,
        ..MonitorCtx::default()
    };

    let collect_ws_keys = |node: &ViewNode| -> Vec<String> {
        let mut keys = Vec::new();
        fn walk(node: &ViewNode, out: &mut Vec<String>) {
            match node {
                ViewNode::Row { children, .. }
                | ViewNode::Col { children, .. }
                | ViewNode::Scroll { children, .. } => {
                    for c in children {
                        walk(c, out);
                    }
                }
                ViewNode::BarIconButton { props, .. } => {
                    if let Some(key) = &props.events.key
                        && key.starts_with("ws-")
                        && key != "ws-layout-badge"
                    {
                        out.push(key.clone());
                    }
                }
                _ => {}
            }
        }
        walk(node, &mut keys);
        keys
    };

    // 1. Snapshot-driven workspace_count = 8 renders ws-1..ws-8 live.
    mgr.deliver_event(
        "compositor.changed",
        json!({
            "active_workspace": 1,
            "active_layout": "master",
            "workspace_count": 8,
            "workspaces": [
                { "id": 1, "name": "1", "layout_id": "master", "window_count": 1, "active": true, "urgent": false }
            ]
        }),
    );
    let bar8 = mgr
        .render_bar("kylver.workspaces", &monitor_ctx)
        .expect("render 8 workspaces");
    assert_eq!(
        collect_ws_keys(&bar8),
        (1..=8).map(|i| format!("ws-{i}")).collect::<Vec<_>>()
    );

    // 2. Unified config update (`on_config_changed` with `workspace_count = 3`) shrinks empty slots
    //    while preserving an occupied higher workspace (ws 9).
    mgr.deliver_event(
        "compositor.changed",
        json!({
            "active_workspace": 1,
            "active_layout": "master",
            "workspace_count": 3,
            "workspaces": [
                { "id": 1, "name": "1", "layout_id": "master", "window_count": 1, "active": true, "urgent": false },
                { "id": 9, "name": "9", "layout_id": "master", "window_count": 2, "active": false, "urgent": false }
            ]
        }),
    );
    mgr.on_config_changed("kylver.workspaces", json!({ "workspace_count": 3 }))
        .expect("config update workspace_count = 3");
    let bar3 = mgr
        .render_bar("kylver.workspaces", &monitor_ctx)
        .expect("render 3 + occupied 9");
    assert_eq!(collect_ws_keys(&bar3), vec!["ws-1", "ws-2", "ws-3", "ws-9"]);

    // 3. Out-of-range workspace_count values clamp cleanly into 1..=10.
    mgr.on_config_changed("kylver.workspaces", json!({ "workspace_count": 99 }))
        .expect("config update workspace_count = 99");
    let bar10 = mgr
        .render_bar("kylver.workspaces", &monitor_ctx)
        .expect("render clamped 10");
    assert_eq!(
        collect_ws_keys(&bar10),
        (1..=10).map(|i| format!("ws-{i}")).collect::<Vec<_>>()
    );
}
