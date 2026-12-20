// SPDX-License-Identifier: MIT

//! Display ordering and night-light schedules.

use kylver_protocol::ipc::{MonitorCommand, NightLightCommand, OutputSummary, VrrMode};
use kylver_services::ServicePaths;
use std::fs;
use std::path::Path;

use super::KylverSettingsHost;
use crate::host::{
    InMemorySettingsHost, LiveSettingsHost, NightLightSettings, build_night_light_commands,
    order_display_layout_commands,
};

#[test]
fn build_night_light_commands_separates_schedule_and_solar_and_clamps_transition() {
    let base = NightLightSettings {
        enabled: true,
        active: true,
        effective_kelvin: 3800,
        target_night_kelvin: 3800,
        mode: "manual".to_owned(),
        start_minute: 1320,
        end_minute: 420,
        latitude_deg: Some(48.1351),
        longitude_deg: Some(11.5820),
        transition_mins: 900,
        ..NightLightSettings::default()
    };

    // Manual mode: omits both schedule and solar args, clamps transition_mins to 720, no On.
    let manual = build_night_light_commands(&base);
    assert_eq!(manual.len(), 1);
    assert_eq!(
        manual[0],
        NightLightCommand::Set {
            temperature_k: Some(3800),
            mode: Some("manual".to_owned()),
            start_minute: None,
            end_minute: None,
            latitude_deg: None,
            longitude_deg: None,
            transition_mins: Some(720),
        }
    );

    check_scheduled_and_solar_modes(&base);
    // Off mode: single Set { mode: Some("off") } with no redundant trailing Off.
    let off = build_night_light_commands(&NightLightSettings {
        enabled: false,
        mode: "off".to_owned(),
        transition_mins: 30,
        ..base.clone()
    });
    assert_eq!(off.len(), 1);
    assert_eq!(
        off[0],
        NightLightCommand::Set {
            temperature_k: Some(3800),
            mode: Some("off".to_owned()),
            start_minute: None,
            end_minute: None,
            latitude_deg: None,
            longitude_deg: None,
            transition_mins: Some(30),
        }
    );

    // Disabled while preserving a schedule mode: Set followed by a single Off.
    let disabled_sched = build_night_light_commands(&NightLightSettings {
        enabled: false,
        mode: "schedule".to_owned(),
        transition_mins: 30,
        ..base
    });
    assert_eq!(disabled_sched.len(), 2);
    assert_eq!(disabled_sched[1], NightLightCommand::Off);
}

fn check_scheduled_and_solar_modes(base: &NightLightSettings) {
    // Schedule mode: populates start/end only (strips lat/lon even when populated), no On.
    let sched = build_night_light_commands(&NightLightSettings {
        mode: "schedule".to_owned(),
        transition_mins: 45,
        ..base.clone()
    });
    assert_eq!(sched.len(), 1);
    assert_eq!(
        sched[0],
        NightLightCommand::Set {
            temperature_k: Some(3800),
            mode: Some("schedule".to_owned()),
            start_minute: Some(1320),
            end_minute: Some(420),
            latitude_deg: None,
            longitude_deg: None,
            transition_mins: Some(45),
        }
    );

    // Auto-solar & solar modes: populates lat/lon only (strips start/end), no On.
    for solar_mode in ["auto-solar", "solar"] {
        let solar = build_night_light_commands(&NightLightSettings {
            mode: solar_mode.to_owned(),
            transition_mins: 30,
            ..base.clone()
        });
        assert_eq!(solar.len(), 1);
        assert_eq!(
            solar[0],
            NightLightCommand::Set {
                temperature_k: Some(3800),
                mode: Some(solar_mode.to_owned()),
                start_minute: None,
                end_minute: None,
                latitude_deg: Some(48.1351),
                longitude_deg: Some(11.5820),
                transition_mins: Some(30),
            }
        );
    }
}
fn make_out(name: &str, enabled: bool, mirror_of: Option<&str>) -> OutputSummary {
    OutputSummary {
        name: name.to_owned(),
        make: "Test".to_owned(),
        model: "Panel".to_owned(),
        serial: "SN-001".to_owned(),
        description: "Test Panel".to_owned(),
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
        scale_120: 120,
        transform: 0,
        physical_width_mm: 527,
        physical_height_mm: 296,
        internal: false,
        enabled,
        focused: false,
        mirror_of: mirror_of.map(str::to_owned),
        available_modes: Vec::new(),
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
#[test]
fn order_display_layout_commands_orders_safely_and_rejects_invalid_layouts() {
    // Swapping the active output: DP-1 (enabled independent) must be sent before eDP-1 (disabled),
    // and per-output tearing policy must be forwarded in MonitorCommand::Set.
    let mut dp1 = make_out("DP-1", true, None);
    dp1.tearing = kylver_protocol::ipc::TearingPolicy::Fullscreen;
    let swapped = order_display_layout_commands(&[make_out("eDP-1", false, None), dp1])
        .expect("valid active swap");
    let names: Vec<&str> = swapped
        .iter()
        .filter_map(|cmd| match cmd {
            MonitorCommand::Set { name, .. } => Some(name.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(names, vec!["DP-1", "eDP-1"]);
    assert!(matches!(
        &swapped[0],
        MonitorCommand::Set {
            tearing: Some(kylver_protocol::ipc::TearingPolicy::Fullscreen),
            ..
        }
    ));
    assert!(matches!(
        &swapped[1],
        MonitorCommand::Set {
            tearing: Some(kylver_protocol::ipc::TearingPolicy::Off),
            ..
        }
    ));

    // Swapping mirror roles + disabling third display:
    // independent -> mirrored -> disabled.
    let mirrored_swap = order_display_layout_commands(&[
        make_out("HDMI-A-1", false, None),
        make_out("eDP-1", true, Some("DP-1")),
        make_out("DP-1", true, None),
    ])
    .expect("valid mirror swap");
    let mirror_names: Vec<&str> = mirrored_swap
        .iter()
        .filter_map(|cmd| match cmd {
            MonitorCommand::Set { name, .. } => Some(name.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(mirror_names, vec!["DP-1", "eDP-1", "HDMI-A-1"]);

    check_invalid_layouts();
}
fn check_invalid_layouts() {
    // Reject empty, all-disabled, and all-mirrored layouts up front.
    assert!(order_display_layout_commands(&[]).is_err());
    assert!(
        order_display_layout_commands(&[
            make_out("eDP-1", false, None),
            make_out("DP-1", false, None),
        ])
        .is_err()
    );
    assert!(
        order_display_layout_commands(&[
            make_out("eDP-1", true, Some("DP-1")),
            make_out("DP-1", true, Some("eDP-1")),
        ])
        .is_err()
    );
}

#[test]
fn in_memory_set_stay_awake_and_integer_solar_toml_coordinates_stay_consistent() {
    let mem = InMemorySettingsHost::new();
    mem.set_stay_awake(true).expect("set_stay_awake");
    let power = mem.load_power_lock();
    assert!(power.stay_awake);
    assert!(power.idle_monitor.as_ref().is_some_and(|m| m.stay_awake));

    let tmp = tempfile::TempDir::new().expect("tempdir");
    let paths = ServicePaths::in_dir(tmp.path());
    let nl_path = paths
        .shell_config
        .as_deref()
        .and_then(Path::parent)
        .expect("config dir")
        .join("night_light.toml");
    fs::create_dir_all(nl_path.parent().expect("parent")).expect("mkdir");
    fs::write(
            &nl_path,
            "enabled = true\nnight_temp_k = 4100\ntransition_mins = 999\n[mode]\nkind = \"auto-solar\"\nlatitude_deg = 52\nlongitude_deg = 13\n",
        )
        .expect("write night_light.toml");

    let live = LiveSettingsHost::with_service_paths(
        paths,
        Some(tmp.path().join("config/keybinds.toml")),
        tmp.path().join("missing.sock"),
        None,
    );
    let displays = live.load_displays();
    assert_eq!(displays.night_light.mode, "auto-solar");
    assert_eq!(displays.night_light.latitude_deg, Some(52.0));
    assert_eq!(displays.night_light.longitude_deg, Some(13.0));

    let transition = displays.night_light.transition_mins;
    assert_eq!(transition, 720);
}
