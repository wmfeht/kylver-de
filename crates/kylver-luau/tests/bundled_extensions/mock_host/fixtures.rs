// SPDX-License-Identifier: MIT

use super::MockHostState;
use serde_json::{Value, json};
use std::collections::BTreeMap;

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
            vpns: vpns(),
            active_profile: "balanced".to_owned(),
            charge_limit_supported: true,
            charge_limit_writable: true,
            charge_limit_enabled: true,
            charge_limit_percent: 80,
            top_up_active: false,
            dnd: false,
            unread_count: 2,
            history: history(),
            bt_powered: true,
            bt_discovering: false,
            bt_devices: bt_devices(),
            media_active_key: "spotify".to_owned(),
            media_players: media_players(),
            clipboard_entries: clipboard_entries(),
            fcitx5_available: true,
            fcitx5_active_im: "keyboard-us".to_owned(),
            stay_awake: false,
            themes: themes(),
            active_theme: "tokyo-night".to_owned(),
            preview_theme: None,
            wallpapers: None,
            wallpaper_dirs_info: None,
            wallpaper_mode: None,
            wallpaper_outputs_info: None,
            fail_wallpaper_outputs: false,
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

fn vpns() -> Vec<Value> {
    vec![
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
    ]
}

fn history() -> Vec<Value> {
    vec![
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
    ]
}

fn bt_devices() -> Vec<Value> {
    vec![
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
    ]
}

fn media_players() -> Vec<Value> {
    vec![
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
    ]
}

fn clipboard_entries() -> Vec<Value> {
    vec![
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
    ]
}

fn themes() -> Vec<Value> {
    let mut tokyo = theme(
        "tokyo-night",
        "Tokyo Night",
        "",
        json!({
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
        }),
    );
    tokyo["is_active"] = json!(true);
    tokyo["preview_path"] = json!("/usr/share/kylver/themes/tokyo-night/bg.png");
    tokyo["preview_file_size"] = json!(450_000);
    tokyo["thumbnail_path"] = json!("/cache/thumbs/tokyo-night.jpg");
    tokyo["background_count"] = json!(1);

    let mut everforest = theme(
        "everforest-light",
        "Everforest Light",
        "",
        json!({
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
        }),
    );
    everforest["is_light"] = json!(true);

    let neon = theme(
        "my-neon",
        "My Neon",
        "/mock/config/kylver/themes/my-neon",
        json!({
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
        }),
    );
    vec![tokyo, everforest, neon]
}

fn theme(slug: &str, name: &str, dir: &str, palette: Value) -> Value {
    let is_user = !dir.is_empty();
    json!({
        "slug": slug,
        "name": name,
        "dir": dir,
        "is_user": is_user,
        "is_stock": !is_user,
        "deletable": is_user,
        "is_active": false,
        "is_light": false,
        "preview_path": null,
        "preview_file_size": null,
        "thumbnail_path": null,
        "background_count": 0,
        "palette": palette
    })
}
