// SPDX-License-Identifier: MIT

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
        &["wallpaper"],
        ControlRequest::Wallpaper {
            command: WallpaperCommand::Get,
        },
    );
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
                output: None,
                mode: None,
            },
        },
    );
    assert_request(
        &[
            "wallpaper",
            "set",
            "/tmp/wall.png",
            "--output",
            "DP-1",
            "--mode",
            "per-monitor",
            "--fit",
            "cover",
        ],
        ControlRequest::Wallpaper {
            command: WallpaperCommand::Set {
                path: "/tmp/wall.png".to_owned(),
                fit: Some("cover".to_owned()),
                output: Some("DP-1".to_owned()),
                mode: Some("per-monitor".to_owned()),
            },
        },
    );
    assert_request(
        &["wallpaper", "mode", "span"],
        ControlRequest::Wallpaper {
            command: WallpaperCommand::Mode {
                mode: "span".to_owned(),
            },
        },
    );
    assert_request(
        &["wallpaper", "clear", "--output", "DP-1"],
        ControlRequest::Wallpaper {
            command: WallpaperCommand::Clear {
                output: Some("DP-1".to_owned()),
            },
        },
    );
    assert_request(
        &["wallpaper", "next"],
        ControlRequest::Wallpaper {
            command: WallpaperCommand::Next { output: None },
        },
    );
    assert_request(
        &["wallpaper", "prev", "--output", "DP-2"],
        ControlRequest::Wallpaper {
            command: WallpaperCommand::Prev {
                output: Some("DP-2".to_owned()),
            },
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

#[test]
fn monitor_hdr_confirm_and_revert_commands() {
    assert_request(
        &["monitor", "set", "DP-1", "--hdr", "on"],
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
                vrr: None,
                tearing: None,
                hdr: Some(true),
                confirm: false,
                suppress_confirm_popover: false,
            },
        },
    );
    assert_request(
        &["monitor", "set", "DP-1", "--hdr", "off", "--confirm"],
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
                vrr: None,
                tearing: None,
                hdr: Some(false),
                confirm: true,
                suppress_confirm_popover: false,
            },
        },
    );
    assert_request(
        &["monitor", "confirm", "DP-1"],
        ControlRequest::Monitor {
            command: MonitorCommand::Confirm {
                name: "DP-1".to_owned(),
            },
        },
    );
    assert_request(
        &["monitor", "revert", "DP-1"],
        ControlRequest::Monitor {
            command: MonitorCommand::Revert {
                name: "DP-1".to_owned(),
            },
        },
    );
    assert_rejected(&[
        &["monitor", "set", "DP-1", "--hdr", "maybe"],
        &["monitor", "confirm"],
        &["monitor", "revert", "  "],
    ]);
}

#[test]
fn hdr_status_reload_simulate_popover_and_presets() {
    use kylver_protocol::ipc::{HdrCommand, HdrPopoverAction, HdrPresetTarget};

    assert_request(
        &["hdr", "status", "--json"],
        ControlRequest::Hdr {
            command: HdrCommand::Status,
        },
    );
    assert!(
        parse(&["hdr", "status", "--json"])
            .expect("parse --json")
            .json
    );
    assert_request(
        &["hdr", "reload"],
        ControlRequest::Hdr {
            command: HdrCommand::Reload,
        },
    );
    assert_request(
        &["hdr", "simulate-nested", "on"],
        ControlRequest::Hdr {
            command: HdrCommand::SimulateNested { enabled: true },
        },
    );
    assert_request(
        &["hdr", "simulate-nested", "off"],
        ControlRequest::Hdr {
            command: HdrCommand::SimulateNested { enabled: false },
        },
    );
    assert_request(
        &["hdr", "popover"],
        ControlRequest::Hdr {
            command: HdrCommand::Popover {
                action: HdrPopoverAction::Toggle,
                window_id: None,
            },
        },
    );
    assert_request(
        &["hdr", "popover", "open", "--window", "42"],
        ControlRequest::Hdr {
            command: HdrCommand::Popover {
                action: HdrPopoverAction::Open,
                window_id: Some(42),
            },
        },
    );
    assert_request(
        &["hdr", "presets", "list"],
        ControlRequest::Hdr {
            command: HdrCommand::PresetList,
        },
    );
    assert_request(
        &["hdr", "presets", "apply", "cinema", "--window", "7"],
        ControlRequest::Hdr {
            command: HdrCommand::PresetApply {
                target: HdrPresetTarget::Window { window_id: 7 },
                slug: "cinema".to_owned(),
            },
        },
    );
    assert_request(
        &["hdr", "presets", "apply", "vivid", "--output", "DP-1"],
        ControlRequest::Hdr {
            command: HdrCommand::PresetApply {
                target: HdrPresetTarget::Output {
                    name: "DP-1".to_owned(),
                },
                slug: "vivid".to_owned(),
            },
        },
    );
    assert_request(
        &["hdr", "presets", "apply", "default", "--defaults"],
        ControlRequest::Hdr {
            command: HdrCommand::PresetApply {
                target: HdrPresetTarget::Defaults,
                slug: "default".to_owned(),
            },
        },
    );
}

#[test]
fn hdr_output_capture_and_defaults_flags() {
    use kylver_protocol::ipc::HdrCommand;
    use kylver_tokens::hdr::{
        CaptureHdrPatch, ClearableF32, HdrContentPatch, HdrMetadataMode, HdrPatchField, OutputBpc,
        OutputHdrPatch, OutputPatchField, RecordingColorMode, ScreenshotColorMode, SdrEotfMode,
        SdrPatchField, SdrToHdrPatch,
    };

    assert_request(
        &["hdr", "output", "get", "DP-1"],
        ControlRequest::Hdr {
            command: HdrCommand::OutputGet {
                output: "DP-1".to_owned(),
            },
        },
    );
    assert_request(
        &[
            "hdr",
            "output",
            "set",
            "DP-1",
            "--peak-nits",
            "auto",
            "--max-fall",
            "320",
            "--min-nits",
            "0.0001",
            "--metadata-mode",
            "manual",
            "--bpc",
            "10",
            "--brightness-scale",
            "0.65",
            "--peak-cap",
            "off",
            "--desktop-white-nits",
            "180",
            "--link-desktop",
            "false",
            "--force-capable",
            "true",
            "--sdr-black-level",
            "-0.01",
            "--exposure-ev",
            "-0.5",
            "--clear",
            "peak-nits,sdr-white",
            "--clear",
            "tone-map",
        ],
        ControlRequest::Hdr {
            command: HdrCommand::OutputSet {
                output: "DP-1".to_owned(),
                patch: OutputHdrPatch {
                    peak_luminance_nits: Some(ClearableF32::Auto),
                    max_frame_avg_luminance_nits: Some(ClearableF32::Value(320.0)),
                    min_luminance_nits: Some(ClearableF32::Value(0.0001)),
                    output_max_nits_clamp: Some(ClearableF32::Auto),
                    hdr_metadata_mode: Some(HdrMetadataMode::Manual),
                    output_bpc: Some(OutputBpc::Bpc10),
                    global_hdr_luminance_scale: Some(0.65),
                    desktop_sdr_white_nits: Some(180.0),
                    link_desktop_to_sdr_default: Some(false),
                    force_hdr_capable: Some(true),
                    sdr_defaults: Some(SdrToHdrPatch {
                        black_level_offset: Some(-0.01),
                        clear_fields: vec![SdrPatchField::SdrWhiteNits],
                        ..SdrToHdrPatch::default()
                    }),
                    hdr_defaults: Some(HdrContentPatch {
                        exposure_ev: Some(-0.5),
                        clear_fields: vec![HdrPatchField::ToneMap],
                        ..HdrContentPatch::default()
                    }),
                    clear_fields: vec![OutputPatchField::PeakLuminanceNits],
                },
            },
        },
    );
    assert_request(
        &["hdr", "capture", "get"],
        ControlRequest::Hdr {
            command: HdrCommand::CaptureGet,
        },
    );
    assert_request(
        &[
            "hdr",
            "capture",
            "set",
            "--screenshot-mode",
            "hdr-only",
            "--recording-mode",
            "hdr10",
            "--sdr-tonemap-white",
            "auto",
            "--bypass-sdr-window",
            "false",
        ],
        ControlRequest::Hdr {
            command: HdrCommand::CaptureSet {
                patch: CaptureHdrPatch {
                    screenshot_mode: Some(ScreenshotColorMode::HdrOnly),
                    recording_color_mode: Some(RecordingColorMode::Hdr10),
                    sdr_tonemap_white_nits: Some(ClearableF32::Auto),
                    bypass_sdr_to_hdr_on_window_capture: Some(false),
                },
            },
        },
    );
    assert_request(
        &[
            "hdr",
            "defaults",
            "set",
            "--eotf",
            "custom:2.3",
            "--clear",
            "hdr-black-level",
        ],
        ControlRequest::Hdr {
            command: HdrCommand::DefaultsSet {
                sdr: Some(SdrToHdrPatch {
                    eotf: Some(SdrEotfMode::Custom { gamma: 2.3 }),
                    ..SdrToHdrPatch::default()
                }),
                hdr: Some(HdrContentPatch {
                    clear_fields: vec![HdrPatchField::BlackLevelOffset],
                    ..HdrContentPatch::default()
                }),
            },
        },
    );
}

#[test]
fn hdr_window_and_rules_commands() {
    use kylver_protocol::ipc::{HdrCommand, HdrSaveScope};
    use kylver_tokens::hdr::{
        ClearableF32, HdrContentPatch, HdrPatchField, InverseToneMapMode, MatchPattern,
        SdrEotfMode, SdrGamutMapping, SdrPatchField, SdrToHdrPatch, SurfaceColorOverride,
        ToneMapOperator, WindowHdrMatcher, WindowHdrRule,
    };

    assert_request(
        &[
            "hdr",
            "window",
            "set",
            "--window",
            "99",
            "--sdr-white",
            "240",
            "--eotf",
            "gamma24",
            "--sdr-black-level",
            "-0.01",
            "--sdr-contrast",
            "1.1",
            "--sdr-saturation",
            "1.05",
            "--gamut",
            "p3",
            "--gamut-expansion",
            "0.7",
            "--itm",
            "autohdr",
            "--itm-peak",
            "600",
            "--itm-knee",
            "0.72",
            "--itm-strength",
            "0.8",
            "--exposure-ev",
            "-0.5",
            "--target-peak",
            "auto",
            "--tone-map",
            "spline",
            "--rolloff-knee",
            "0.8",
            "--midtone-gamma",
            "1.15",
            "--hdr-black-level",
            "-0.005",
            "--hdr-saturation",
            "1.2",
            "--source-max-nits",
            "1000",
            "--color-override",
            "pq",
            "--clear",
            "sdr-white",
            "--clear",
            "exposure-ev",
        ],
        ControlRequest::Hdr {
            command: HdrCommand::WindowSet {
                window_id: Some(99),
                sdr: Some(SdrToHdrPatch {
                    sdr_white_nits: Some(240.0),
                    eotf: Some(SdrEotfMode::Gamma24),
                    black_level_offset: Some(-0.01),
                    contrast: Some(1.1),
                    saturation: Some(1.05),
                    gamut_mapping: Some(SdrGamutMapping::ExpandedP3),
                    gamut_expansion: Some(0.7),
                    inverse_tone_map: Some(InverseToneMapMode::AutoHdr),
                    itm_peak_nits: Some(600.0),
                    itm_knee: Some(0.72),
                    itm_strength: Some(0.8),
                    clear_fields: vec![SdrPatchField::SdrWhiteNits],
                }),
                hdr: Some(HdrContentPatch {
                    exposure_ev: Some(-0.5),
                    target_peak_nits: Some(ClearableF32::Auto),
                    tone_map: Some(ToneMapOperator::SplineRolloff),
                    rolloff_knee: Some(0.8),
                    midtone_gamma: Some(1.15),
                    black_level_offset: Some(-0.005),
                    saturation: Some(1.2),
                    source_max_nits_override: Some(ClearableF32::Value(1000.0)),
                    color_override: Some(SurfaceColorOverride::ForceHdrPqBt2020),
                    clear_fields: vec![HdrPatchField::ExposureEv],
                }),
            },
        },
    );
    assert_request(
        &[
            "hdr",
            "window",
            "save",
            "--window",
            "99",
            "--scope",
            "window",
            "--label",
            "My Game",
            "--output-scoped",
        ],
        ControlRequest::Hdr {
            command: HdrCommand::WindowSave {
                window_id: Some(99),
                scope: HdrSaveScope::Window,
                label: Some("My Game".to_owned()),
                output_scoped: true,
            },
        },
    );
    assert_request(
        &["hdr", "window", "reset", "--window", "99", "--delete-saved"],
        ControlRequest::Hdr {
            command: HdrCommand::WindowReset {
                window_id: Some(99),
                delete_saved: true,
            },
        },
    );
    assert_request(
        &[
            "hdr",
            "rules",
            "upsert",
            "--id",
            "app:mpv",
            "--app-id",
            "mpv",
            "--title-glob",
            "*HDR*",
            "--exposure-ev",
            "-0.25",
        ],
        ControlRequest::Hdr {
            command: HdrCommand::RuleUpsert {
                rule: WindowHdrRule {
                    id: "app:mpv".to_owned(),
                    label: String::new(),
                    enabled: true,
                    matcher: WindowHdrMatcher {
                        app_id: MatchPattern::Exact("mpv".to_owned()),
                        title: Some(MatchPattern::Glob("*HDR*".to_owned())),
                        output_name: None,
                        output_serial: None,
                    },
                    sdr: SdrToHdrPatch::default(),
                    hdr: HdrContentPatch {
                        exposure_ev: Some(-0.25),
                        ..HdrContentPatch::default()
                    },
                    session_gen: 0,
                },
            },
        },
    );
    let rule_json = r#"{"id":"json:1","matcher":{"app_id":{"mode":"exact","value":"mpv"}},"hdr":{"exposure_ev":-0.5}}"#;
    assert_request(
        &["hdr", "rules", "upsert", "--rule-json", rule_json],
        ControlRequest::Hdr {
            command: HdrCommand::RuleUpsert {
                rule: WindowHdrRule {
                    id: "json:1".to_owned(),
                    label: String::new(),
                    enabled: true,
                    matcher: WindowHdrMatcher {
                        app_id: MatchPattern::Exact("mpv".to_owned()),
                        title: None,
                        output_name: None,
                        output_serial: None,
                    },
                    sdr: SdrToHdrPatch::default(),
                    hdr: HdrContentPatch {
                        exposure_ev: Some(-0.5),
                        ..HdrContentPatch::default()
                    },
                    session_gen: 0,
                },
            },
        },
    );
    let tmp_file = tempfile::NamedTempFile::new().expect("temp rule file");
    std::fs::write(tmp_file.path(), rule_json).expect("write rule json");
    assert_request(
        &[
            "hdr",
            "rules",
            "upsert",
            "--file",
            tmp_file.path().to_str().expect("utf8 path"),
        ],
        ControlRequest::Hdr {
            command: HdrCommand::RuleUpsert {
                rule: WindowHdrRule {
                    id: "json:1".to_owned(),
                    label: String::new(),
                    enabled: true,
                    matcher: WindowHdrMatcher {
                        app_id: MatchPattern::Exact("mpv".to_owned()),
                        title: None,
                        output_name: None,
                        output_serial: None,
                    },
                    sdr: SdrToHdrPatch::default(),
                    hdr: HdrContentPatch {
                        exposure_ev: Some(-0.5),
                        ..HdrContentPatch::default()
                    },
                    session_gen: 0,
                },
            },
        },
    );
    assert_request(
        &["hdr", "rules", "delete", "app:mpv"],
        ControlRequest::Hdr {
            command: HdrCommand::RuleDelete {
                id: "app:mpv".to_owned(),
            },
        },
    );
    assert_rejected(&[
        &["hdr", "output", "set", "DP-1", "--brightness-scale", "0.24"],
        &["hdr", "output", "set", "DP-1", "--brightness-scale", "1.1"],
        &["hdr", "window", "set", "--exposure-ev", "-2.5"],
        &["hdr", "window", "set", "--sdr-black-level", "-0.03"],
        &["hdr", "window", "set", "--eotf", "custom:1.2"],
        &["hdr", "window", "set", "--clear", "black-level"],
        &["hdr", "window", "set", "--clear", "peak-nits"],
        &[
            "hdr",
            "rules",
            "upsert",
            "--rule-json",
            rule_json,
            "--sdr-white",
            "300",
        ],
        &[
            "hdr", "presets", "apply", "vivid", "--window", "1", "--output", "DP-1",
        ],
    ]);
}
