// SPDX-License-Identifier: MIT

use kylver_protocol::ipc::{InputDeviceSummary, OutputModeSummary, OutputSummary, VrrMode};
use kylver_services::{
    AppInhibitor, AutostartEntry, AutostartSource, BacklightStatus, BatterySnapshot, BatteryState,
    ChargeLimitSnapshot, IdleMonitorStatus, MAX_CHARGE_LIMIT_PERCENT, MIN_CHARGE_LIMIT_PERCENT,
    PowerProfileSnapshot, PowerSnapshot,
};
use kylver_tokens::InputConfig;
use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::host::{DisplaysSnapshot, InputConfigSnapshot, NightLightSettings, PowerLockSnapshot};

pub(super) fn input_config() -> InputConfigSnapshot {
    let mut cfg = InputConfig::default();
    cfg.keyboard.layout = "us,de".to_owned();
    cfg.keyboard.variant = ",".to_owned();
    cfg.keyboard.options = "grp:win_space_toggle".to_owned();
    cfg.cursor.theme = Some("Adwaita".to_owned());
    cfg.cursor.size = Some(24);
    InputConfigSnapshot {
        config: cfg,
        available_cursor_themes: vec![
            "Adwaita".to_owned(),
            "Bibata-Modern-Classic".to_owned(),
            "Breeze_Snow".to_owned(),
        ],
        active_layout_index: 0,
        active_input_method: None,
        connected_devices: vec![
            InputDeviceSummary {
                sysname: "event0".to_owned(),
                name: "AT Translated Set 2 keyboard".to_owned(),
                kind: "keyboard".to_owned(),
                vendor_id: 0x0001,
                product_id: 0x0001,
                tap_supported: false,
                natural_scroll_supported: false,
                mapped_output: None,
            },
            InputDeviceSummary {
                sysname: "event4".to_owned(),
                name: "PNP0C50:00 06CB:CE78 Touchpad".to_owned(),
                kind: "touchpad".to_owned(),
                vendor_id: 0x06cb,
                product_id: 0xce78,
                tap_supported: true,
                natural_scroll_supported: true,
                mapped_output: None,
            },
            InputDeviceSummary {
                sysname: "event7".to_owned(),
                name: "Logitech MX Master 3S".to_owned(),
                kind: "pointer".to_owned(),
                vendor_id: 0x046d,
                product_id: 0xb034,
                tap_supported: false,
                natural_scroll_supported: true,
                mapped_output: None,
            },
        ],
    }
}

pub(super) fn displays() -> DisplaysSnapshot {
    let edp = internal_panel();
    let dp = external_display();
    let mut ddc_brightness = BTreeMap::new();
    ddc_brightness.insert("DP-1".to_owned(), 80);

    DisplaysSnapshot {
        outputs: vec![edp, dp],
        night_light: NightLightSettings {
            enabled: true,
            active: true,
            mode: "schedule".to_owned(),
            effective_kelvin: 4200,
            target_night_kelvin: 4000,
            start_minute: 21 * 60,
            end_minute: 7 * 60,
            latitude_deg: None,
            longitude_deg: None,
            transition_mins: 30,
            hardware_ctm_active: true,
            yielded_outputs: Vec::new(),
        },
        backlight: BacklightStatus {
            available: true,
            percent: 72,
            device: Some("amdgpu_bl0".to_owned()),
        },
        ddc_brightness,
        gpus: Vec::new(),
        gpu_config: kylver_tokens::GpuConfig::default(),
    }
}

fn internal_panel() -> OutputSummary {
    OutputSummary {
        name: "eDP-1".to_owned(),
        width: 2560,
        height: 1600,
        refresh_mhz: 120_000,
        scale_120: 180,
        focused: true,
        x: 0,
        y: 0,
        transform: 0,
        physical_width_mm: 302,
        physical_height_mm: 189,
        internal: true,
        make: "BOE".to_owned(),
        model: "NE140QDM-NX1".to_owned(),
        serial: "EDP-0001".to_owned(),
        description: "BOE Built-in 14\" Display".to_owned(),
        mirror_of: None,
        available_modes: vec![
            OutputModeSummary {
                width: 2560,
                height: 1600,
                refresh_mhz: 120_000,
            },
            OutputModeSummary {
                width: 2560,
                height: 1600,
                refresh_mhz: 60_000,
            },
            OutputModeSummary {
                width: 1920,
                height: 1200,
                refresh_mhz: 60_000,
            },
        ],
        enabled: true,
        active_workspace: 1,
        gamma_controlled: false,
        vrr: VrrMode::Off,
        vrr_capable: false,
        vrr_active: false,
        tearing: kylver_protocol::ipc::TearingPolicy::Off,
        async_flip_capable: false,
        ..OutputSummary::default()
    }
}

fn external_display() -> OutputSummary {
    OutputSummary {
        name: "DP-1".to_owned(),
        width: 3840,
        height: 2160,
        refresh_mhz: 240_000,
        scale_120: 180,
        focused: false,
        x: 1707,
        y: 0,
        transform: 0,
        physical_width_mm: 597,
        physical_height_mm: 336,
        internal: false,
        make: "LG Electronics".to_owned(),
        model: "27GN950".to_owned(),
        serial: "LG-950-0042".to_owned(),
        description: "LG UltraGear 27GN950".to_owned(),
        mirror_of: None,
        available_modes: vec![
            OutputModeSummary {
                width: 3840,
                height: 2160,
                refresh_mhz: 240_000,
            },
            OutputModeSummary {
                width: 3840,
                height: 2160,
                refresh_mhz: 144_000,
            },
            OutputModeSummary {
                width: 3840,
                height: 2160,
                refresh_mhz: 120_000,
            },
            OutputModeSummary {
                width: 3840,
                height: 2160,
                refresh_mhz: 60_000,
            },
            OutputModeSummary {
                width: 2560,
                height: 1440,
                refresh_mhz: 144_000,
            },
            OutputModeSummary {
                width: 2560,
                height: 1440,
                refresh_mhz: 60_000,
            },
        ],
        enabled: true,
        active_workspace: 2,
        active_layout: String::new(),
        workspaces: Vec::new(),
        wallpaper: None,
        wallpaper_fit: None,
        gamma_controlled: false,
        vrr: VrrMode::Off,
        vrr_capable: true,
        vrr_active: false,
        tearing: kylver_protocol::ipc::TearingPolicy::Off,
        async_flip_capable: true,
        hdr_capable: true,
        hdr_enabled: false,
        hdr_active: false,
        edid_max_luminance_nits: Some(1000),
        edid_max_fall_nits: Some(400),
        edid_min_luminance_10000th_nits: Some(1),
        effective_peak_nits: 1000,
        output_bpc: 10,
        hdr_revert_remaining_secs: None,
        ..OutputSummary::default()
    }
}
pub(super) fn power_lock() -> PowerLockSnapshot {
    let charge_limit = battery_limit();
    let mut power = PowerSnapshot {
        available: true,
        on_battery: true,
        battery: BatterySnapshot {
            is_present: true,
            percentage: 78.0,
            state: BatteryState::Discharging,
            time_to_empty: 14_400,
            time_to_full: 0,
            energy: 46.8,
            energy_rate: 11.7,
            energy_full: 60.0,
            energy_full_design: 65.2,
            capacity: 92.0,
        },
        power_profiles: PowerProfileSnapshot {
            available: true,
            active_profile: "balanced".to_owned(),
            profiles: vec![
                "power-saver".to_owned(),
                "balanced".to_owned(),
                "performance".to_owned(),
            ],
        },
        usage_24h: Vec::new(),
        ..PowerSnapshot::default()
    };
    power.set_charge_limit_snapshot(charge_limit);

    PowerLockSnapshot {
        power,
        charge_limit_supported: true,
        charge_limit_enabled: true,
        charge_limit_pct: 80,
        stay_awake: false,
        active_inhibitors: vec![AppInhibitor {
            app: "Firefox".to_owned(),
            reason: "Playing video".to_owned(),
        }],
        idle_monitor: Some(IdleMonitorStatus {
            enabled: false,
            stay_awake: false,
            stay_awake_state_loaded: true,
            stay_awake_state_path: "/virtual/state/kylver/indicators/stay-awake".to_owned(),
            app_inhibitors: vec![AppInhibitor {
                app: "Firefox".to_owned(),
                reason: "Playing video".to_owned(),
            }],
            screensaver: 150,
            dpms_secs: 300,
            lock: 300,
            suspend_secs: 900,
            dim_percent: 25,
            suspend_on_battery_only: true,
            on_battery: true,
            ..IdleMonitorStatus::default()
        }),
    }
}

pub(super) fn autostart() -> Vec<AutostartEntry> {
    vec![
        AutostartEntry {
            id: "polkit-agent".to_owned(),
            name: "Authentication Agent".to_owned(),
            comment: "PolicyKit authentication helper".to_owned(),
            exec: "/usr/lib/polkit-agent".to_owned(),
            icon: "dialog-password".to_owned(),
            enabled: true,
            terminal: false,
            source: AutostartSource::System,
            desktop_path: PathBuf::from("/etc/xdg/autostart/polkit-agent.desktop"),
            only_show_in: Vec::new(),
            not_show_in: Vec::new(),
        },
        AutostartEntry {
            id: "nm-applet".to_owned(),
            name: "NetworkManager Applet".to_owned(),
            comment: "Manage network connections".to_owned(),
            exec: "nm-applet --indicator".to_owned(),
            icon: "nm-device-wireless".to_owned(),
            enabled: false,
            terminal: false,
            source: AutostartSource::SystemOverridden,
            desktop_path: PathBuf::from("/virtual/config/autostart/nm-applet.desktop"),
            only_show_in: Vec::new(),
            not_show_in: Vec::new(),
        },
        AutostartEntry {
            id: "syncthing".to_owned(),
            name: "Syncthing".to_owned(),
            comment: "Continuous file synchronization".to_owned(),
            exec: "syncthing serve --no-browser".to_owned(),
            icon: "syncthing".to_owned(),
            enabled: true,
            terminal: false,
            source: AutostartSource::User,
            desktop_path: PathBuf::from("/virtual/config/autostart/syncthing.desktop"),
            only_show_in: Vec::new(),
            not_show_in: Vec::new(),
        },
    ]
}

fn battery_limit() -> ChargeLimitSnapshot {
    ChargeLimitSnapshot {
        supported: true,
        writable: true,
        enabled: true,
        percent: 80,
        min_percent: MIN_CHARGE_LIMIT_PERCENT,
        max_percent: MAX_CHARGE_LIMIT_PERCENT,
        top_up_active: false,
        device: Some("BAT0".to_owned()),
    }
}
