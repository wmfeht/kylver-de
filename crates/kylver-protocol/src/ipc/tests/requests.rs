// SPDX-License-Identifier: MIT

use serde_json::json;

use super::*;

#[test]
fn workspace_and_layout_requests_round_trip() {
    for req in [
        ControlRequest::Ping,
        ControlRequest::Status,
        ControlRequest::SwitchWorkspace {
            id: 3,
            output: None,
        },
        ControlRequest::LayoutList,
        ControlRequest::LayoutReload,
        ControlRequest::LayoutGet { output: None },
        ControlRequest::LayoutSet {
            id: "dwindle".to_owned(),
            output: None,
        },
        ControlRequest::LayoutCycle { output: None },
        ControlRequest::LayoutCommand {
            command: "maximize_column".to_owned(),
            args: BTreeMap::new(),
            output: None,
        },
        ControlRequest::LayoutCommand {
            command: "set_column_width".to_owned(),
            args: BTreeMap::from([
                ("spec".to_owned(), json!("+10%")),
                ("animate".to_owned(), json!(true)),
                ("count".to_owned(), json!(2)),
            ]),
            output: Some("DP-1".to_owned()),
        },
    ] {
        assert_round_trip(&req);
    }
}

#[test]
fn overview_requests_round_trip() {
    for action in [
        OverviewAction::Toggle,
        OverviewAction::Open,
        OverviewAction::Close { confirm: true },
        OverviewAction::Close { confirm: false },
        OverviewAction::SetFilter {
            query: "firefox".to_owned(),
        },
        OverviewAction::SetFilter {
            query: String::new(),
        },
    ] {
        assert_round_trip(&ControlRequest::Overview { action });
    }
}

#[test]
fn window_and_launcher_requests_round_trip() {
    for req in [
        ControlRequest::WindowList,
        ControlRequest::WindowFocus { id: 42 },
        ControlRequest::WindowClose { id: None },
        ControlRequest::WindowClose { id: Some(99) },
        ControlRequest::WindowToggleFloat { id: None },
        ControlRequest::WindowToggleFloat { id: Some(7) },
        ControlRequest::Launcher {
            action: LauncherAction::Show,
            route: Some("apps".to_owned()),
            item_id: None,
        },
        ControlRequest::Launcher {
            action: LauncherAction::Pin,
            route: None,
            item_id: Some("org.mozilla.firefox".to_owned()),
        },
        ControlRequest::Bar {
            action: BarAction::Toggle,
        },
    ] {
        assert_round_trip(&req);
    }
}

#[test]
fn theme_requests_round_trip() {
    for command in [
        ThemeCommand::Get,
        ThemeCommand::Reload,
        ThemeCommand::Set {
            name: "nord".to_owned(),
        },
        ThemeCommand::Roundness { percent: 150 },
    ] {
        assert_round_trip(&ControlRequest::Theme { command });
    }
}

#[test]
fn monitor_requests_round_trip() {
    for command in [
        MonitorCommand::List,
        MonitorCommand::Get {
            name: Some("DP-1".to_owned()),
        },
        MonitorCommand::Set {
            name: "DP-1".to_owned(),
            width: Some(2560),
            height: Some(1440),
            refresh_mhz: Some(144_000),
            scale_120: Some(150),
            transform: Some(1),
            x: Some(0),
            y: Some(0),
            mirror_of: None,
            enabled: Some(true),
            vrr: Some(VrrMode::FullscreenOnly),
            tearing: Some(TearingPolicy::Fullscreen),
            hdr: Some(true),
            confirm: true,
            suppress_confirm_popover: false,
        },
        MonitorCommand::Confirm {
            name: "DP-1".to_owned(),
        },
        MonitorCommand::Revert {
            name: "DP-1".to_owned(),
        },
        MonitorCommand::ApplyLayout {
            outputs: vec![crate::ipc::MonitorLayoutEntry {
                name: "eDP-1".to_owned(),
                width: Some(1920),
                height: Some(1080),
                refresh_mhz: Some(60_000),
                scale_120: Some(120),
                transform: Some(1),
                x: Some(0),
                y: Some(0),
                mirror_of: Some(String::new()),
                enabled: Some(true),
                vrr: Some(VrrMode::Off),
                tearing: Some(TearingPolicy::Off),
                hdr: Some(false),
                confirm: false,
                suppress_confirm_popover: true,
            }],
        },
    ] {
        assert_round_trip(&ControlRequest::Monitor { command });
    }
}

#[test]
fn night_light_requests_round_trip() {
    for command in [
        NightLightCommand::Get,
        NightLightCommand::On,
        NightLightCommand::Off,
        NightLightCommand::Toggle,
        NightLightCommand::Set {
            temperature_k: Some(3800),
            mode: Some("auto-solar".to_owned()),
            start_minute: Some(21 * 60),
            end_minute: Some(7 * 60),
            latitude_deg: Some(51.5074),
            longitude_deg: Some(-0.1278),
            transition_mins: Some(30),
        },
    ] {
        assert_round_trip(&ControlRequest::NightLight { command });
    }
}

#[test]
fn lock_requests_round_trip_with_wire_names() {
    for (action, name) in [
        (LockAction::Lock, "lock"),
        (LockAction::Status, "status"),
        (LockAction::Wake, "wake"),
    ] {
        assert_eq!(action.as_str(), name);
        assert_round_trip(&ControlRequest::Lock { action });
    }
}

#[test]
fn dpms_requests_round_trip_with_wire_names() {
    for (action, name, output) in [
        (DpmsAction::On, "on", None),
        (DpmsAction::Off, "off", Some("DP-1")),
        (DpmsAction::Toggle, "toggle", None),
        (DpmsAction::Status, "status", Some("eDP-1")),
    ] {
        assert_eq!(action.as_str(), name);
        assert_round_trip(&ControlRequest::Dpms {
            action,
            output: output.map(str::to_owned),
        });
    }
}

#[test]
fn shell_requests_round_trip() {
    for req in [
        ControlRequest::ShellList,
        ControlRequest::ShellShow {
            id: "bar:DP-1".to_owned(),
        },
        ControlRequest::ShellHide {
            id: "bar:DP-1".to_owned(),
        },
        ControlRequest::ShellToggle {
            id: "launcher".to_owned(),
        },
        ControlRequest::ShellDispatch {
            target: "launcher".to_owned(),
            action: "toggle".to_owned(),
            args: vec!["apps".to_owned()],
        },
        ControlRequest::ShellReload,
        ControlRequest::ShellRestart { wait: true },
        ControlRequest::ShellRestart { wait: false },
        ControlRequest::Settings { page: None },
        ControlRequest::Settings {
            page: Some("notifications".to_owned()),
        },
        ControlRequest::WorkflowReload,
        ControlRequest::Quit,
    ] {
        assert_round_trip(&req);
    }
}

#[test]
fn input_requests_round_trip() {
    for command in [
        InputCommand::Status,
        InputCommand::Devices,
        InputCommand::Reload,
        InputCommand::LayoutGet,
        InputCommand::LayoutNext,
        InputCommand::LayoutPrev,
        InputCommand::LayoutSet {
            target: "de".to_owned(),
        },
        InputCommand::KeyboardSet {
            layout: Some("us,de,jp".to_owned()),
            variant: Some(",nodeadkeys,".to_owned()),
            model: Some("pc105".to_owned()),
            options: Some("grp:win_space_toggle".to_owned()),
            repeat_delay: Some(250),
            repeat_rate: Some(40),
        },
        InputCommand::TouchpadSet {
            tap: Some(true),
            tap_button_map: Some(TapButtonMap::Lmr),
            natural_scroll: Some(true),
            click_method: Some(ClickMethod::Clickfinger),
            scroll_method: Some(ScrollMethod::TwoFinger),
            dwt: Some(true),
            accel_speed: Some(0.25),
            accel_profile: Some(AccelProfile::Adaptive),
            middle_emulation: Some(false),
            left_handed: Some(false),
            scroll_factor: Some(1.2),
        },
        InputCommand::PointerSet {
            accel_speed: Some(-0.2),
            accel_profile: Some(AccelProfile::Flat),
            natural_scroll: Some(false),
            left_handed: Some(false),
            middle_emulation: Some(true),
            scroll_factor: Some(1.5),
        },
        InputCommand::CursorSet {
            theme: Some("Adwaita".to_owned()),
            size: Some(32),
        },
    ] {
        assert_round_trip(&ControlRequest::Input { command });
    }
}

#[test]
fn shell_restart_wire_format() {
    assert_eq!(
        serde_json::to_string(&ControlRequest::ShellRestart { wait: true })
            .expect("serialize shell-restart"),
        r#"{"cmd":"shell-restart"}"#
    );
    assert_eq!(
        serde_json::from_str::<ControlRequest>(r#"{"cmd":"shell-restart"}"#)
            .expect("deserialize shell-restart"),
        ControlRequest::ShellRestart { wait: true }
    );
    assert_eq!(
        serde_json::to_string(&ControlRequest::ShellRestart { wait: false })
            .expect("serialize shell-restart no-wait"),
        r#"{"cmd":"shell-restart","wait":false}"#
    );
    assert_eq!(
        serde_json::from_str::<ControlRequest>(r#"{"cmd":"shell-restart","wait":false}"#)
            .expect("deserialize shell-restart no-wait"),
        ControlRequest::ShellRestart { wait: false }
    );
}

#[test]
fn control_responses_round_trip() {
    for resp in [
        ControlResponse::ok("pong"),
        ControlResponse::ok_data("status", json!({ "active_workspace": 2 })),
        ControlResponse::err("unknown layout"),
    ] {
        assert_round_trip(&resp);
    }
}

#[test]
fn vrr_mode_serde_and_parse_round_trip() {
    for (mode, name) in [
        (VrrMode::Off, "off"),
        (VrrMode::FullscreenOnly, "fullscreen_only"),
        (VrrMode::On, "on"),
    ] {
        assert_wire_string(mode, name);
        assert_eq!(VrrMode::parse(mode.as_str()), Some(mode));
        assert_eq!(mode.to_string(), mode.as_str());
    }
}

#[test]
fn vrr_mode_parses_aliases_and_rejects_invalid_names() {
    for (name, expected) in [
        ("fullscreen-only", VrrMode::FullscreenOnly),
        ("fullscreen", VrrMode::FullscreenOnly),
        ("always", VrrMode::On),
    ] {
        assert_eq!(VrrMode::parse(name), Some(expected));
    }
    assert_eq!(VrrMode::parse("invalid"), None);
}

#[test]
fn legacy_monitor_set_defaults_vrr_and_tearing_to_none() {
    let legacy_set: ControlRequest = serde_json::from_str(
        r#"{"cmd":"monitor","command":{"op":"set","name":"DP-1","width":2560,"height":1440}}"#,
    )
    .expect("deserialize legacy MonitorCommand::Set");
    assert_eq!(
        legacy_set,
        ControlRequest::Monitor {
            command: MonitorCommand::Set {
                name: "DP-1".to_owned(),
                width: Some(2560),
                height: Some(1440),
                refresh_mhz: None,
                scale_120: None,
                transform: None,
                x: None,
                y: None,
                mirror_of: None,
                enabled: None,
                vrr: None,
                tearing: None,
                hdr: None,
                confirm: false,
                suppress_confirm_popover: false,
            },
        }
    );
}

#[test]
fn tearing_policy_serde_and_parse_round_trip() {
    for (raw, expected) in [
        ("off", TearingPolicy::Off),
        ("fullscreen", TearingPolicy::Fullscreen),
        ("always", TearingPolicy::Always),
    ] {
        assert_eq!(
            raw.parse::<TearingPolicy>().expect("parse tearing"),
            expected
        );
        assert_eq!(expected.as_str(), raw);
        assert_wire_string(expected, raw);
    }
    assert!("invalid".parse::<TearingPolicy>().is_err());
}

#[test]
fn overview_close_confirms_by_default_and_accepts_cancel() {
    let close_default: OverviewAction =
        serde_json::from_str(r#"{"op":"close"}"#).expect("close defaults confirm=true");
    assert_eq!(close_default, OverviewAction::Close { confirm: true });

    let close_cancel: OverviewAction =
        serde_json::from_str(r#"{"op":"close","confirm":false}"#).expect("close cancel");
    assert_eq!(close_cancel, OverviewAction::Close { confirm: false });
}

#[test]
fn layout_command_defaults_to_empty_args() {
    let cmd_no_args: ControlRequest =
        serde_json::from_str(r#"{"cmd":"layout-command","command":"center_column"}"#)
            .expect("layout-command without args");
    assert_eq!(
        cmd_no_args,
        ControlRequest::LayoutCommand {
            command: "center_column".to_owned(),
            args: BTreeMap::new(),
            output: None,
        }
    );
}

#[test]
fn overview_toggle_and_filter_requests_deserialize() {
    let overview_req: ControlRequest =
        serde_json::from_str(r#"{"cmd":"overview","action":{"op":"toggle"}}"#)
            .expect("overview toggle request");
    assert_eq!(
        overview_req,
        ControlRequest::Overview {
            action: OverviewAction::Toggle,
        }
    );

    let set_filter_default: OverviewAction =
        serde_json::from_str(r#"{"op":"set-filter"}"#).expect("set-filter defaults query");
    assert_eq!(
        set_filter_default,
        OverviewAction::SetFilter {
            query: String::new(),
        }
    );

    let set_filter_req: ControlRequest = serde_json::from_str(
        r#"{"cmd":"overview","action":{"op":"set-filter","query":"firefox"}}"#,
    )
    .expect("overview set-filter request");
    assert_eq!(
        set_filter_req,
        ControlRequest::Overview {
            action: OverviewAction::SetFilter {
                query: "firefox".to_owned(),
            },
        }
    );
}

#[test]
fn overview_navigation_and_stash_requests_round_trip() {
    for req in [
        ControlRequest::Overview {
            action: OverviewAction::ConfirmPull,
        },
        ControlRequest::Overview {
            action: OverviewAction::MoveSelection {
                direction: Direction::Down,
            },
        },
        ControlRequest::Overview {
            action: OverviewAction::JumpSection { delta: -1 },
        },
        ControlRequest::Overview {
            action: OverviewAction::Scroll { delta_y: 120.5 },
        },
        ControlRequest::MinimizeWindow { id: None },
        ControlRequest::MinimizeWindow { id: Some(42) },
        ControlRequest::RestoreWindow { id: None },
        ControlRequest::RestoreWindow { id: Some(42) },
        ControlRequest::StashWindow { id: None },
        ControlRequest::StashWindow { id: Some(42) },
        ControlRequest::UnstashWindow { id: None },
        ControlRequest::UnstashWindow { id: Some(42) },
    ] {
        assert_round_trip(&req);
    }
}

#[test]
fn settings_and_workflow_reload_serde_wire_format() {
    let bare = ControlRequest::Settings { page: None };
    let bare_json = serde_json::to_string(&bare).expect("serialize bare settings");
    assert_eq!(bare_json, r#"{"cmd":"settings"}"#);
    assert_eq!(
        serde_json::from_str::<ControlRequest>(&bare_json).expect("decode bare settings"),
        bare
    );

    let paged = ControlRequest::Settings {
        page: Some("keybinds".to_owned()),
    };
    let paged_json = serde_json::to_string(&paged).expect("serialize paged settings");
    assert_eq!(paged_json, r#"{"cmd":"settings","page":"keybinds"}"#);
    assert_eq!(
        serde_json::from_str::<ControlRequest>(&paged_json).expect("decode paged settings"),
        paged
    );

    let reload = ControlRequest::WorkflowReload;
    let reload_json = serde_json::to_string(&reload).expect("serialize workflow reload");
    assert_eq!(reload_json, r#"{"cmd":"workflow-reload"}"#);
    assert_eq!(
        serde_json::from_str::<ControlRequest>(&reload_json).expect("decode workflow reload"),
        reload
    );
}

#[test]
fn action_as_str_matches_wire_names() {
    for (action, name) in [
        (LauncherAction::Toggle, "toggle"),
        (LauncherAction::Show, "show"),
        (LauncherAction::Close, "close"),
        (LauncherAction::Refresh, "refresh"),
        (LauncherAction::Pin, "pin"),
        (LauncherAction::Unpin, "unpin"),
    ] {
        assert_eq!(action.as_str(), name);
    }
    for (action, name) in [
        (BarAction::Show, "show"),
        (BarAction::Hide, "hide"),
        (BarAction::Toggle, "toggle"),
    ] {
        assert_eq!(action.as_str(), name);
    }
}
