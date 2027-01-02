// SPDX-License-Identifier: MIT

use super::*;

fn active_snapshot() -> CompositorSnapshot {
    CompositorSnapshot {
        wayland_display: "wayland-1".to_owned(),
        xwayland_display: Some(":0".to_owned()),
        available_layouts: vec!["master".to_owned(), "dwindle".to_owned()],
        focused_window_id: Some(1001),
        shell_connected: true,
        theme_name: "kylver-dark".to_owned(),
        roundness_percent: 120,
        workspace_count: 5,
        workspace_switching: WorkspaceSwitchingMode::Independent,
        wallpaper_mode: WallpaperMode::Same,
        windows: vec![stashed_terminal()],
        outputs: vec![focused_output()],
        panels: vec![PanelSummary {
            panel_id: "bar:DP-1".to_owned(),
            role: "bar".to_owned(),
            layer: "bar".to_owned(),
            output_name: Some("DP-1".to_owned()),
            visible: true,
            width: 2560,
            height: 30,
        }],
        layer_surfaces: vec![LayerSurfaceSummary {
            id: 7,
            namespace: "waybar".to_owned(),
            layer: "top".to_owned(),
            output_name: "DP-1".to_owned(),
            mapped: true,
            x: 0,
            y: 0,
            width: 2560,
            height: 32,
            exclusive_zone: 32,
            keyboard_interactivity: "none".to_owned(),
        }],
        capture: CaptureStatusSnapshot::default(),
        overview: Some(filtered_overview()),
        night_light: Some(NightLightSnapshot {
            enabled: true,
            active: true,
            mode: "auto-solar".to_owned(),
            effective_kelvin: 4100,
            target_night_kelvin: 4000,
            hardware_ctm_active: true,
            yielded_outputs: vec!["HDMI-A-1".to_owned()],
            next_transition_unix: Some(1_742_500_000),
        }),
        compositor_fps: 144,
        compositor_cpu_tenths: 34,
        shell_ownership_mode: Some("compositor-owned".to_owned()),
        shell_disable_reason: Some("config".to_owned()),
        shell_supervisor_state: Some("running".to_owned()),
        shell_restart_count: Some(1),
        xwayland_restart_count: Some(0),
        locked: true,
        dpms_on: false,
        input: configured_input(),
        wayland_inhibitors: vec!["Game".to_owned()],
        keyboard_locks: KeyboardLockState {
            caps_lock: true,
            num_lock: false,
        },
        ..CompositorSnapshot::default()
    }
}

fn stashed_terminal() -> WindowSummary {
    WindowSummary {
        id: 1001,
        app_id: "foot".to_owned(),
        title: "Terminal".to_owned(),
        workspace_id: 2,
        focused: true,
        floating: false,
        fullscreen: false,
        maximized: true,
        urgent: true,
        geometry: [12, 42, 1260, 1386],
        stashed: true,
        suspend_state: "wayland_suspended".to_owned(),
        ..WindowSummary::default()
    }
}

fn focused_output() -> OutputSummary {
    OutputSummary {
        name: "DP-1".to_owned(),
        width: 2560,
        height: 1440,
        refresh_mhz: 240_000,
        scale_120: 120,
        focused: true,
        serial: "SN-4242".to_owned(),
        active_workspace: 2,
        gamma_controlled: false,
        available_modes: vec![OutputModeSummary {
            width: 2560,
            height: 1440,
            refresh_mhz: 240_000,
        }],
        ..OutputSummary::default()
    }
}

fn filtered_overview() -> OverviewSnapshot {
    OverviewSnapshot {
        active: true,
        workspace: 2,
        selected_window_id: Some(1001),
        window_ids: vec![1001, 1002],
        filter_query: "term".to_owned(),
        total_window_count: 5,
        ghost_app_ids: vec!["org.gimp.GIMP".to_owned()],
        selected_ghost_app_id: None,
        scroll_x: -48.0,
        scroll_y: 120.0,
        stashed_window_count: 2,
        stash_only: false,
    }
}

fn configured_input() -> InputSnapshot {
    InputSnapshot {
        keyboard: KeyboardLayoutSnapshot {
            active_index: 1,
            active_name: "German".to_owned(),
            active_short_code: "DE".to_owned(),
            layouts: vec![
                XkbLayoutEntry {
                    index: 0,
                    code: "us".to_owned(),
                    variant: String::new(),
                    name: "English (US)".to_owned(),
                    short_code: "US".to_owned(),
                },
                XkbLayoutEntry {
                    index: 1,
                    code: "de".to_owned(),
                    variant: "nodeadkeys".to_owned(),
                    name: "German".to_owned(),
                    short_code: "DE".to_owned(),
                },
            ],
            model: "pc105".to_owned(),
            options: "grp:win_space_toggle".to_owned(),
            repeat_delay: 250,
            repeat_rate: 35,
        },
        cursor: CursorSnapshot {
            theme: "Adwaita".to_owned(),
            size: 24,
        },
        devices: vec![InputDeviceSummary {
            sysname: "event3".to_owned(),
            name: "Logitech MX Master 3S".to_owned(),
            kind: "pointer".to_owned(),
            vendor_id: 0x046d,
            product_id: 0x4082,
            tap_supported: false,
            natural_scroll_supported: true,
            mapped_output: Some("DP-1".to_owned()),
        }],
    }
}

#[test]
fn compositor_snapshot_serde_round_trip() {
    let snapshot = active_snapshot();
    assert_round_trip(&snapshot);

    let inactive = CompositorSnapshot {
        layer_surfaces: Vec::new(),
        wayland_inhibitors: Vec::new(),
        overview: None,
        night_light: None,
        shell_ownership_mode: None,
        shell_disable_reason: None,
        shell_supervisor_state: None,
        shell_restart_count: None,
        xwayland_restart_count: None,
        ..snapshot
    };
    let inactive_json = serde_json::to_string(&inactive).expect("serialize inactive snapshot");
    assert!(
        !inactive_json.contains("\"overview\""),
        "inactive overview must be omitted from JSON"
    );
    for omitted_key in [
        "\"layer_surfaces\"",
        "\"wayland_inhibitors\"",
        "\"night_light\"",
        "\"shell_ownership_mode\"",
        "\"shell_disable_reason\"",
        "\"shell_supervisor_state\"",
        "\"shell_restart_count\"",
        "\"xwayland_restart_count\"",
    ] {
        assert!(
            !inactive_json.contains(omitted_key),
            "optional telemetry field {omitted_key} must be omitted when None"
        );
    }
    let parsed_inactive: CompositorSnapshot =
        serde_json::from_str(&inactive_json).expect("deserialize inactive snapshot");
    assert_eq!(parsed_inactive, inactive);
}

fn legacy_snapshot() -> CompositorSnapshot {
    let legacy_json = r#"{
            "wayland_display": "wayland-1",
            "active_workspace": 1,
            "active_layout": "master",
            "shell_connected": true,
            "theme_name": "kylver-dark",
            "roundness_percent": 100,
            "outputs": [{
                "name": "DP-1",
                "width": 1920,
                "height": 1080
            }]
        }"#;
    serde_json::from_str(legacy_json).expect("deserialize legacy snapshot")
}

#[test]
fn legacy_snapshot_preserves_display_and_defaults_workspace_count() {
    let legacy = legacy_snapshot();
    assert_eq!(legacy.wayland_display, "wayland-1");
    assert_eq!(legacy.workspace_count, 5);
    assert_eq!(
        legacy.workspace_switching,
        WorkspaceSwitchingMode::Independent
    );
}

#[test]
fn legacy_snapshot_has_no_shell_supervisor_telemetry() {
    let legacy = legacy_snapshot();
    assert!(legacy.shell_connected);
    assert_eq!(legacy.shell_ownership_mode, None);
    assert_eq!(legacy.shell_supervisor_state, None);
}

#[test]
fn legacy_snapshot_has_no_restart_counts() {
    let legacy = legacy_snapshot();
    assert_eq!(legacy.shell_restart_count, None);
    assert_eq!(legacy.xwayland_restart_count, None);
}

#[test]
fn legacy_snapshot_defaults_session_state() {
    let legacy = legacy_snapshot();
    assert_eq!(legacy.night_light, None);
    assert!(!legacy.locked);
    assert!(legacy.dpms_on);
}

#[test]
fn legacy_snapshot_defaults_input_devices_and_cursor() {
    let legacy = legacy_snapshot();
    assert_eq!(legacy.input, InputSnapshot::default());
    assert_eq!(legacy.input.cursor.size, DEFAULT_CURSOR_SIZE);
    assert!(legacy.input.devices.is_empty());
}

#[test]
fn legacy_snapshot_uses_default_keyboard_repeat() {
    let keyboard = legacy_snapshot().input.keyboard;
    assert_eq!(keyboard.repeat_delay, DEFAULT_REPEAT_DELAY_MS);
    assert_eq!(keyboard.repeat_rate, DEFAULT_REPEAT_RATE);
}

#[test]
fn legacy_output_is_enabled_without_a_serial() {
    let legacy = legacy_snapshot();
    assert_eq!(legacy.outputs.len(), 1);
    assert!(legacy.outputs[0].enabled);
    assert_eq!(legacy.outputs[0].serial, "");
}

#[test]
fn legacy_output_defaults_workspace_and_gamma_control() {
    let legacy = legacy_snapshot();
    assert_eq!(legacy.outputs[0].active_workspace, 0);
    assert!(!legacy.outputs[0].gamma_controlled);
}

#[test]
fn legacy_output_defaults_vrr_to_off() {
    let legacy = legacy_snapshot();
    assert_eq!(legacy.outputs[0].vrr, VrrMode::Off);
    assert!(!legacy.outputs[0].vrr_capable);
    assert!(!legacy.outputs[0].vrr_active);
}

#[test]
fn legacy_output_defaults_tearing_to_off() {
    let legacy = legacy_snapshot();
    assert_eq!(legacy.outputs[0].tearing, TearingPolicy::Off);
    assert!(!legacy.outputs[0].async_flip_capable);
}

#[test]
fn explicit_workspace_count_round_trips() {
    let with_ws_count = CompositorSnapshot {
        workspace_count: 8,
        ..CompositorSnapshot::default()
    };
    let encoded_ws =
        serde_json::to_string(&with_ws_count).expect("serialize snapshot with workspace_count");
    let decoded_ws: CompositorSnapshot =
        serde_json::from_str(&encoded_ws).expect("deserialize snapshot with workspace_count");
    assert_eq!(decoded_ws.workspace_count, 8);
}

#[test]
fn legacy_overview_defaults_new_fields_and_omits_empty_filter() {
    let legacy_overview: OverviewSnapshot = serde_json::from_str(
        r#"{"active":true,"workspace":2,"selected_window_id":1001,"window_ids":[1001,1002]}"#,
    )
    .expect("legacy overview snapshot");
    assert_eq!(
        legacy_overview,
        OverviewSnapshot {
            active: true,
            workspace: 2,
            selected_window_id: Some(1001),
            window_ids: vec![1001, 1002],
            filter_query: String::new(),
            total_window_count: 0,
            ghost_app_ids: Vec::new(),
            selected_ghost_app_id: None,
            scroll_x: 0.0,
            scroll_y: 0.0,
            stashed_window_count: 0,
            stash_only: false,
        }
    );

    let unfiltered_json =
        serde_json::to_string(&legacy_overview).expect("serialize unfiltered overview");
    assert!(
        !unfiltered_json.contains("\"filter_query\""),
        "empty filter_query must be omitted from JSON"
    );
}

#[test]
fn app_catalog_entry_round_trips() {
    let wire_entry = AppCatalogWireEntry {
        desktop_id: "org.gimp.GIMP".to_owned(),
        name: "GIMP".to_owned(),
        generic_name: "Image Editor".to_owned(),
        app_id: "gimp".to_owned(),
        keywords: vec!["photo".to_owned(), "draw".to_owned()],
        exec_basename: "gimp".to_owned(),
        icon_name: "gimp".to_owned(),
        icon_path: Some("/usr/share/icons/hicolor/128x128/apps/gimp.png".to_owned()),
        pinned: true,
        recent_rank: 5,
        exec_argv: vec!["gimp".to_owned(), "--new-instance".to_owned()],
        terminal: false,
    };
    assert_round_trip(&wire_entry);
}

fn partial_catalog_entry() -> AppCatalogWireEntry {
    serde_json::from_str(r#"{"desktop_id":"foot","name":"Foot"}"#)
        .expect("partial wire entry defaults")
}

#[test]
fn partial_catalog_entry_preserves_identity_and_defaults_keywords() {
    let partial_entry = partial_catalog_entry();
    assert_eq!(partial_entry.desktop_id, "foot");
    assert_eq!(partial_entry.name, "Foot");
    assert!(partial_entry.keywords.is_empty());
}

#[test]
fn partial_catalog_entry_defaults_launch_metadata() {
    let partial_entry = partial_catalog_entry();
    assert!(partial_entry.exec_argv.is_empty());
    assert_eq!(partial_entry.icon_path, None);
}

#[test]
fn partial_catalog_entry_is_unpinned_and_unranked() {
    let partial_entry = partial_catalog_entry();
    assert!(!partial_entry.pinned);
    assert_eq!(partial_entry.recent_rank, 0);
}

#[test]
fn legacy_window_summary_json_defaults_maximized_and_urgent_to_false() {
    let legacy: WindowSummary = serde_json::from_str(
        r#"{"id":7,"app_id":"foot","title":"sh","workspace_id":1,"focused":true,"floating":false,"fullscreen":false,"geometry":[0,0,800,600]}"#,
    )
    .expect("deserialize legacy WindowSummary");
    assert!(!legacy.maximized);
    assert!(!legacy.urgent);
}

#[test]
fn compositor_snapshot_keyboard_locks_defaults_and_round_trips() {
    let legacy: CompositorSnapshot =
        serde_json::from_str(r#"{"wayland_display":"wayland-1","active_workspace":1}"#)
            .expect("legacy CompositorSnapshot without keyboard_locks");
    assert_eq!(legacy.keyboard_locks, KeyboardLockState::default());
    assert!(!legacy.keyboard_locks.caps_lock);
    assert!(!legacy.keyboard_locks.num_lock);

    let snap = CompositorSnapshot {
        wayland_display: "wayland-1".to_owned(),
        keyboard_locks: KeyboardLockState {
            caps_lock: true,
            num_lock: false,
        },
        ..CompositorSnapshot::default()
    };
    let encoded = serde_json::to_string(&snap).expect("serialize snapshot");
    let decoded: CompositorSnapshot = serde_json::from_str(&encoded).expect("deserialize snapshot");
    assert_eq!(decoded.keyboard_locks, snap.keyboard_locks);
    assert!(decoded.keyboard_locks.caps_lock);
    assert!(!decoded.keyboard_locks.num_lock);
}

#[test]
fn legacy_snapshot_defaults_layer_surfaces_and_shell_disable_reason() {
    let legacy = legacy_snapshot();
    assert!(legacy.layer_surfaces.is_empty());
    assert_eq!(legacy.shell_disable_reason, None);
}

#[test]
fn layer_surface_summary_and_scene_target_serde_round_trip() {
    let summary = LayerSurfaceSummary {
        id: 42,
        namespace: "fuzzel".to_owned(),
        layer: "overlay".to_owned(),
        output_name: "eDP-1".to_owned(),
        mapped: true,
        x: 640,
        y: 360,
        width: 640,
        height: 360,
        exclusive_zone: -1,
        keyboard_interactivity: "exclusive".to_owned(),
    };
    assert_round_trip(&summary);

    let target = SceneTarget::LayerSurface {
        namespace: "waybar".to_owned(),
    };
    assert_eq!(
        serde_json::to_string(&target).expect("serialize layer scene target"),
        r#"{"kind":"layer_surface","namespace":"waybar"}"#
    );
    assert_round_trip(&target);
}

#[test]
fn layers_and_shell_status_requests_round_trip() {
    assert_eq!(
        serde_json::to_string(&ControlRequest::Layers).expect("serialize layers request"),
        r#"{"cmd":"layers"}"#
    );
    assert_round_trip(&ControlRequest::Layers);

    assert_eq!(
        serde_json::to_string(&ControlRequest::ShellStatus)
            .expect("serialize shell-status request"),
        r#"{"cmd":"shell-status"}"#
    );
    assert_round_trip(&ControlRequest::ShellStatus);
}

#[test]
fn window_minimized_defaults_to_false_for_older_snapshots() {
    let mut legacy = serde_json::to_value(stashed_terminal()).expect("serialize");
    legacy.as_object_mut().expect("window").remove("minimized");
    let window: WindowSummary = serde_json::from_value(legacy).expect("legacy window");
    assert!(window.stashed && !window.minimized);
}
