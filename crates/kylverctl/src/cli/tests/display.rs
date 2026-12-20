use kylver_protocol::ipc::{MonitorCommand, NightLightCommand, TearingPolicy, VrrMode};

use super::*;

#[test]
fn theme_queries_and_selection() {
    for (verb, command) in [
        ("get", ThemeCommand::Get),
        ("list", ThemeCommand::List),
        ("reload", ThemeCommand::Reload),
    ] {
        assert_request(&["theme", verb], ControlRequest::Theme { command });
    }
    assert_request(
        &["theme", "set", "tokyo-night"],
        ControlRequest::Theme {
            command: ThemeCommand::Set {
                name: "tokyo-night".to_owned(),
            },
        },
    );
}

#[test]
fn roundness_percentages_and_multipliers() {
    for (raw, expected_percent, expected_mult) in [
        ("0", 0_u16, 0.0_f32),
        ("0%", 0, 0.0),
        ("75", 75, 0.75),
        ("100", 100, 1.0),
        ("150%", 150, 1.5),
        ("200", 200, 2.0),
        ("200%", 200, 2.0),
    ] {
        assert_request(
            &["theme", "roundness", raw],
            ControlRequest::Theme {
                command: ThemeCommand::Roundness {
                    percent: expected_percent,
                },
            },
        );
        assert!((roundness_percent_to_multiplier(expected_percent) - expected_mult).abs() < 1e-6);
    }
}

#[test]
fn rejects_invalid_roundness_values() {
    for invalid in [
        "-1", "-10", "201", "250", "99999", "abc", "12.5", "", "   ", "%", "100%%",
    ] {
        assert!(
            parse(&["theme", "roundness", invalid]).is_err(),
            "roundness `{invalid}` must be rejected"
        );
        assert!(
            parse_roundness_percent(invalid).is_err(),
            "parse_roundness_percent(`{invalid}`) must fail"
        );
    }
}

#[test]
fn wallpaper_queries() {
    assert_request(
        &["wallpaper", "get"],
        ControlRequest::Wallpaper {
            command: WallpaperCommand::Get,
        },
    );
    assert_request(
        &["wallpaper", "list", "--all"],
        ControlRequest::Wallpaper {
            command: WallpaperCommand::List { all: true },
        },
    );
}

#[test]
fn wallpaper_set_next_and_picker() {
    assert_request(
        &["wallpaper", "set", "/tmp/wall.png", "--fit", "contain"],
        ControlRequest::Wallpaper {
            command: WallpaperCommand::Set {
                path: "/tmp/wall.png".to_owned(),
                fit: Some("contain".to_owned()),
            },
        },
    );
    assert_request(
        &["wallpaper", "next"],
        ControlRequest::Wallpaper {
            command: WallpaperCommand::Next,
        },
    );
    assert_request(
        &["wallpaper", "picker"],
        ControlRequest::Wallpaper {
            command: WallpaperCommand::Picker,
        },
    );
}

#[test]
fn monitor_list_and_get() {
    assert_request(
        &["monitor", "list"],
        ControlRequest::Monitor {
            command: MonitorCommand::List,
        },
    );
    assert_request(
        &["monitor", "get", "DP-1"],
        ControlRequest::Monitor {
            command: MonitorCommand::Get {
                name: Some("DP-1".to_owned()),
            },
        },
    );
}

#[test]
fn monitor_geometry_scale_and_tearing() {
    assert_request(
        &[
            "monitor",
            "set",
            "DP-1",
            "--width",
            "2560",
            "--height",
            "1440",
            "--refresh",
            "144",
            "--scale",
            "1.25",
            "--rotate",
            "90",
            "--x",
            "0",
            "--y",
            "0",
            "--tearing",
            "fullscreen",
        ],
        ControlRequest::Monitor {
            command: MonitorCommand::Set {
                name: "DP-1".to_owned(),
                width: Some(2560),
                height: Some(1440),
                refresh_mhz: Some(144_000),
                scale_120: Some(150),
                transform: Some(1),
                x: Some(0),
                y: Some(0),
                mirror_of: None,
                enabled: None,
                vrr: None,
                tearing: Some(TearingPolicy::Fullscreen),
                hdr: None,
                confirm: false,
                suppress_confirm_popover: false,
            },
        },
    );
}

#[test]
fn monitor_tearing_policies() {
    assert!(parse(&["monitor", "set", "DP-1", "--tearing", "always"]).is_ok());
    assert!(parse(&["monitor", "set", "DP-1", "--tearing", "off"]).is_ok());
    assert!(parse(&["monitor", "set", "DP-1", "--tearing", "bogus"]).is_err());
}

#[test]
fn monitor_vrr_modes() {
    for (raw, mode) in [
        ("fullscreen_only", VrrMode::FullscreenOnly),
        ("on", VrrMode::On),
    ] {
        assert_request(
            &["monitor", "set", "DP-1", "--vrr", raw],
            ControlRequest::Monitor {
                command: MonitorCommand::Set {
                    name: "DP-1".to_owned(),
                    width: None,
                    height: None,
                    refresh_mhz: None,
                    scale_120: None,
                    transform: None,
                    x: None,
                    y: None,
                    mirror_of: None,
                    enabled: None,
                    vrr: Some(mode),
                    tearing: None,
                    hdr: None,
                    confirm: false,
                    suppress_confirm_popover: false,
                },
            },
        );
    }
    assert!(parse(&["monitor", "set", "DP-1", "--vrr", "bogus"]).is_err());
}

#[test]
fn night_light_status_aliases_and_switching() {
    for (verb, command) in [
        ("status", NightLightCommand::Get),
        ("get", NightLightCommand::Get),
        ("on", NightLightCommand::On),
        ("off", NightLightCommand::Off),
        ("toggle", NightLightCommand::Toggle),
    ] {
        assert_request(
            &["night-light", verb],
            ControlRequest::NightLight { command },
        );
    }
}

#[test]
fn night_light_schedule_and_solar_modes() {
    assert_request(
        &[
            "night-light",
            "set",
            "--temp",
            "3400K",
            "--mode",
            "schedule",
            "--start",
            "21:30",
            "--end",
            "06:45",
            "--transition",
            "25",
        ],
        ControlRequest::NightLight {
            command: NightLightCommand::Set {
                temperature_k: Some(3400),
                mode: Some("schedule".to_owned()),
                start_minute: Some(21 * 60 + 30),
                end_minute: Some(6 * 60 + 45),
                latitude_deg: None,
                longitude_deg: None,
                transition_mins: Some(25),
            },
        },
    );

    assert_request(
        &[
            "night-light",
            "set",
            "--temp",
            "3200",
            "--mode",
            "solar",
            "--lat",
            "-33.8688",
            "--lon",
            "151.2093",
        ],
        ControlRequest::NightLight {
            command: NightLightCommand::Set {
                temperature_k: Some(3200),
                mode: Some("auto-solar".to_owned()),
                start_minute: None,
                end_minute: None,
                latitude_deg: Some(-33.8688),
                longitude_deg: Some(151.2093),
                transition_mins: None,
            },
        },
    );
}

#[test]
fn rejects_invalid_night_light_options() {
    assert_rejected(&[
        &["night-light"],
        &["night-light", "set"],
        &["night-light", "set", "--temp", "1699"],
        &["night-light", "set", "--temp", "6501"],
        &["night-light", "set", "--temp", "+3400"],
        &["night-light", "set", "--temp", "warm"],
        &["night-light", "set", "--mode", "bogus"],
        &["night-light", "set", "--start", "24:00"],
        &["night-light", "set", "--start", "21:60"],
        &["night-light", "set", "--start", "+9:30"],
        &["night-light", "set", "--end", "21:+5"],
        &["night-light", "set", "--end", "9:5"],
        &["night-light", "set", "--lat", "91.0"],
        &["night-light", "set", "--lon", "-181.0"],
        &["night-light", "set", "--transition", "999"],
    ]);
}

#[test]
fn rejects_missing_theme_arguments() {
    assert_rejected(&[
        &["theme"],
        &["theme", "set"],
        &["theme", "set", "  "],
        &["theme", "roundness"],
    ]);
}
