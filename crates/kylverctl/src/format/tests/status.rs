// SPDX-License-Identifier: MIT

use kylver_protocol::ipc::{
    CaptureStatusSnapshot, CompositorSnapshot, OutputSummary, OverviewAction, PanelSummary,
    WindowSummary, WorkspaceSnapshot,
};

use super::{ControlRequest, ControlResponse, assert_contains, format_response};

fn sample_snapshot() -> CompositorSnapshot {
    CompositorSnapshot {
        wayland_display: "wayland-1".to_owned(),
        xwayland_display: None,
        available_layouts: vec!["master".to_owned(), "dwindle".to_owned()],
        focused_window_id: Some(1001),
        shell_connected: true,
        theme_name: "kylver-dark".to_owned(),
        roundness_percent: 120,
        windows: vec![WindowSummary {
            id: 1001,
            app_id: "foot".to_owned(),
            title: "Terminal".to_owned(),
            workspace_id: 2,
            focused: true,
            floating: false,
            fullscreen: false,
            maximized: false,
            urgent: false,
            geometry: [12, 42, 1260, 1386],
            ..WindowSummary::default()
        }],
        outputs: vec![OutputSummary {
            name: "DP-1".to_owned(),
            width: 2560,
            height: 1440,
            refresh_mhz: 240_000,
            scale_120: 120,
            focused: true,
            active_workspace: 2,
            active_layout: "master".to_owned(),
            workspaces: vec![
                WorkspaceSnapshot {
                    id: 1,
                    name: "1".to_owned(),
                    layout_id: "master".to_owned(),
                    window_count: 0,
                    active: false,
                    urgent: false,
                },
                WorkspaceSnapshot {
                    id: 2,
                    name: "2".to_owned(),
                    layout_id: "master".to_owned(),
                    window_count: 1,
                    active: true,
                    urgent: false,
                },
            ],
            ..OutputSummary::default()
        }],
        panels: vec![PanelSummary {
            panel_id: "bar:DP-1".to_owned(),
            role: "bar".to_owned(),
            layer: "bar".to_owned(),
            output_name: Some("DP-1".to_owned()),
            visible: true,
            width: 2560,
            height: 30,
        }],
        capture: CaptureStatusSnapshot::default(),
        overview: None,
        compositor_fps: 240,
        compositor_cpu_tenths: 45,
        ..CompositorSnapshot::default()
    }
}

#[test]
fn formats_status_snapshot_for_humans_and_json() {
    let snapshot = sample_snapshot();
    let resp = ControlResponse::ok_data(
        "status",
        serde_json::to_value(&snapshot).expect("serialize snapshot"),
    );

    let human = format_response(&ControlRequest::Status, &resp, false).expect("human status");
    assert_contains(
        &human,
        &[
            "Display:    wayland-1",
            "Workspace:  2 (layout: master)",
            "Layouts:    master, dwindle",
            "Focused:    1001 (foot - Terminal)",
            "Shell:      connected (1 panel)",
            "Theme:      kylver-dark (roundness: 120%)",
            "DP-1",
            "2560x1440 @ 240.00Hz",
            "bar:DP-1",
        ],
    );

    let json_out = format_response(&ControlRequest::Status, &resp, true).expect("json status");
    let decoded: ControlResponse =
        serde_json::from_str(&json_out).expect("round-trip JSON response");
    assert_eq!(decoded, resp);
}

#[test]
fn formats_overview_status_and_layout_command_confirmations() {
    let mut snapshot = sample_snapshot();
    check_overview_selection(&mut snapshot);
    check_overview_filters(&mut snapshot);
    let empty_ok = ControlResponse::Ok {
        message: None,
        data: None,
    };
    check_overview_actions(&empty_ok);
    check_layout_and_settings(&empty_ok);
    check_shell_actions(&empty_ok);
}

fn check_overview_selection(snapshot: &mut CompositorSnapshot) {
    snapshot.overview = Some(kylver_protocol::ipc::OverviewSnapshot {
        active: true,
        workspace: 2,
        selected_window_id: Some(1001),
        window_ids: vec![1001, 1002],
        filter_query: String::new(),
        total_window_count: 2,
        ..kylver_protocol::ipc::OverviewSnapshot::default()
    });
    let resp = ControlResponse::ok_data(
        "status",
        serde_json::to_value(&*snapshot).expect("serialize snapshot"),
    );
    let human = format_response(&ControlRequest::Status, &resp, false).expect("human status");
    assert!(human.contains("Overview:   active (workspace 2, 2 windows, selected: 1001)"));
    assert!(!human.contains("filter:"));

    // Filtered overview status includes filter query and match/total counts.
    snapshot.overview = Some(kylver_protocol::ipc::OverviewSnapshot {
        active: true,
        workspace: 2,
        selected_window_id: Some(1001),
        window_ids: vec![1001, 1002],
        filter_query: "fire".to_owned(),
        total_window_count: 7,
        ..kylver_protocol::ipc::OverviewSnapshot::default()
    });
    let filtered_resp = ControlResponse::ok_data(
        "status",
        serde_json::to_value(&*snapshot).expect("serialize filtered snapshot"),
    );
    let filtered_human = format_response(&ControlRequest::Status, &filtered_resp, false)
        .expect("filtered human status");
    assert!(filtered_human.contains(
        "Overview:   active (workspace 2, 2 windows, selected: 1001, filter: \"fire\" (2/7))"
    ));

    // Zero-match filtered overview status shows 0/N and selected: none.
    snapshot.overview = Some(kylver_protocol::ipc::OverviewSnapshot {
        active: true,
        workspace: 2,
        selected_window_id: None,
        window_ids: Vec::new(),
        filter_query: "zzz".to_owned(),
        total_window_count: 7,
        ..kylver_protocol::ipc::OverviewSnapshot::default()
    });
    let zero_match_resp = ControlResponse::ok_data(
        "status",
        serde_json::to_value(&*snapshot).expect("serialize zero-match snapshot"),
    );
    let zero_match_human = format_response(&ControlRequest::Status, &zero_match_resp, false)
        .expect("zero-match human status");
    assert!(zero_match_human.contains(
        "Overview:   active (workspace 2, 0 windows, selected: none, filter: \"zzz\" (0/7))"
    ));
}

fn check_overview_filters(snapshot: &mut CompositorSnapshot) {
    // Legacy filtered snapshot with omitted/zero total_window_count clamps denominator to matched count.
    snapshot.overview = Some(kylver_protocol::ipc::OverviewSnapshot {
        active: true,
        workspace: 2,
        selected_window_id: Some(1001),
        window_ids: vec![1001, 1002],
        filter_query: "code oss".to_owned(),
        total_window_count: 0,
        ..kylver_protocol::ipc::OverviewSnapshot::default()
    });
    let legacy_total_resp = ControlResponse::ok_data(
        "status",
        serde_json::to_value(&*snapshot).expect("serialize legacy-total snapshot"),
    );
    let legacy_total_human = format_response(&ControlRequest::Status, &legacy_total_resp, false)
        .expect("legacy-total human status");
    assert!(legacy_total_human.contains(
        "Overview:   active (workspace 2, 2 windows, selected: 1001, filter: \"code oss\" (2/2))"
    ));

    // Embedded quotes, spaces, and newlines in filter_query are safely escaped.
    snapshot.overview = Some(kylver_protocol::ipc::OverviewSnapshot {
        active: true,
        workspace: 2,
        selected_window_id: Some(1001),
        window_ids: vec![1001],
        filter_query: "my \"app\"\nline2".to_owned(),
        total_window_count: 4,
        ..kylver_protocol::ipc::OverviewSnapshot::default()
    });
    let escaped_resp = ControlResponse::ok_data(
        "status",
        serde_json::to_value(&*snapshot).expect("serialize escaped filter snapshot"),
    );
    let escaped_human = format_response(&ControlRequest::Status, &escaped_resp, false)
        .expect("escaped filter human status");
    assert!(escaped_human.contains(
        "Overview:   active (workspace 2, 1 windows, selected: 1001, filter: \"my \\\"app\\\"\\nline2\" (1/4))"
    ));
}

fn check_overview_actions(empty_ok: &ControlResponse) {
    assert_eq!(
        format_response(
            &ControlRequest::Overview {
                action: OverviewAction::Toggle,
            },
            empty_ok,
            false
        )
        .expect("overview toggle"),
        "Toggled overview"
    );
    assert_eq!(
        format_response(
            &ControlRequest::Overview {
                action: OverviewAction::Close { confirm: false },
            },
            empty_ok,
            false
        )
        .expect("overview cancel"),
        "Overview cancelled"
    );
    assert_eq!(
        format_response(
            &ControlRequest::Overview {
                action: OverviewAction::SetFilter {
                    query: "firefox".to_owned(),
                },
            },
            empty_ok,
            false
        )
        .expect("overview set filter"),
        "Overview filter set to \"firefox\""
    );
    assert_eq!(
        format_response(
            &ControlRequest::Overview {
                action: OverviewAction::SetFilter {
                    query: "my \"app\"\nline2".to_owned(),
                },
            },
            empty_ok,
            false
        )
        .expect("overview set filter escaped"),
        "Overview filter set to \"my \\\"app\\\"\\nline2\""
    );
    assert_eq!(
        format_response(
            &ControlRequest::Overview {
                action: OverviewAction::SetFilter {
                    query: String::new(),
                },
            },
            empty_ok,
            false
        )
        .expect("overview clear filter"),
        "Cleared overview filter"
    );
}

fn check_layout_and_settings(empty_ok: &ControlResponse) {
    assert_eq!(
        format_response(
            &ControlRequest::LayoutCommand {
                command: "center_column".to_owned(),
                args: std::collections::BTreeMap::new(),
                output: None,
            },
            empty_ok,
            false
        )
        .expect("layout command"),
        "Dispatched layout command center_column"
    );
    assert_eq!(
        format_response(&ControlRequest::Settings { page: None }, empty_ok, false)
            .expect("settings bare"),
        "Opened settings"
    );
    assert_eq!(
        format_response(
            &ControlRequest::Settings {
                page: Some("notifications".to_owned()),
            },
            empty_ok,
            false
        )
        .expect("settings notifications"),
        "Opened settings (notifications)"
    );
}

fn check_shell_actions(empty_ok: &ControlResponse) {
    assert_eq!(
        format_response(&ControlRequest::LayoutReload, empty_ok, false).expect("layout reload"),
        "Layouts reloaded"
    );
    assert_eq!(
        format_response(&ControlRequest::WorkflowReload, empty_ok, false).expect("workflow reload"),
        "Workflows reloaded"
    );
    assert_eq!(
        format_response(
            &ControlRequest::ShellRestart { wait: true },
            empty_ok,
            false
        )
        .expect("shell restart default"),
        "Shell restarted"
    );
    assert_eq!(
        format_response(
            &ControlRequest::ShellRestart { wait: false },
            empty_ok,
            false
        )
        .expect("shell restart no-wait default"),
        "Shell restart requested"
    );
    assert_eq!(
        format_response(
            &ControlRequest::ShellRestart { wait: true },
            &ControlResponse::ok_data(
                "kylver-shell restarted",
                serde_json::json!({ "status": "ready" }),
            ),
            false
        )
        .expect("shell restart server message"),
        "kylver-shell restarted"
    );
    assert_eq!(
        format_response(
            &ControlRequest::ShellRestart { wait: false },
            &ControlResponse::ok_data(
                "kylver-shell restart requested",
                serde_json::json!({ "status": "queued" })
            ),
            false
        )
        .expect("shell restart queued message"),
        "kylver-shell restart requested"
    );
}

#[test]
fn formats_stashed_windows_overview_ghost_status_and_stash_confirmations() {
    check_stashed_windows();
    check_ghost_overview();
    check_stash_actions();
}

fn check_stashed_windows() {
    let windows = vec![
        WindowSummary {
            id: 9,
            minimized: true,
            ..WindowSummary::default()
        },
        WindowSummary {
            id: 10,
            app_id: "firefox".to_owned(),
            title: "Docs".to_owned(),
            workspace_id: 1,
            focused: false,
            floating: false,
            fullscreen: false,
            maximized: false,
            urgent: false,
            geometry: [0, 0, 800, 600],
            stashed: true,
            suspend_state: "process_frozen".to_owned(),
            ..WindowSummary::default()
        },
        WindowSummary {
            id: 11,
            app_id: "foot".to_owned(),
            title: "Build".to_owned(),
            workspace_id: 1,
            focused: false,
            floating: false,
            fullscreen: false,
            maximized: false,
            urgent: false,
            geometry: [0, 0, 800, 600],
            stashed: true,
            suspend_state: "wayland_suspended".to_owned(),
            ..WindowSummary::default()
        },
        WindowSummary {
            id: 12,
            app_id: "spotify".to_owned(),
            title: "Music".to_owned(),
            workspace_id: 2,
            focused: false,
            floating: false,
            fullscreen: false,
            maximized: false,
            urgent: false,
            geometry: [0, 0, 800, 600],
            stashed: true,
            suspend_state: "stashed_exempt".to_owned(),
            ..WindowSummary::default()
        },
    ];
    let win_resp = ControlResponse::ok_data(
        "windows",
        serde_json::to_value(&windows).expect("serialize stashed windows"),
    );
    let table =
        format_response(&ControlRequest::WindowList, &win_resp, false).expect("stashed table");
    assert_contains(
        &table,
        &[
            "[minimized]",
            "[stashed: frozen]",
            "[stashed: suspended]",
            "[stashed: active]",
        ],
    );
}

fn check_ghost_overview() {
    // Status with active overview showing ghost apps and stashed count.
    let mut snapshot = sample_snapshot();
    snapshot.overview = Some(kylver_protocol::ipc::OverviewSnapshot {
        active: true,
        workspace: 2,
        selected_window_id: None,
        window_ids: Vec::new(),
        filter_query: "gimp".to_owned(),
        total_window_count: 3,
        ghost_app_ids: vec![
            "org.gimp.GIMP".to_owned(),
            "org.inkscape.Inkscape".to_owned(),
        ],
        selected_ghost_app_id: Some("org.gimp.GIMP".to_owned()),
        scroll_x: 0.0,
        scroll_y: 0.0,
        stashed_window_count: 2,
        stash_only: false,
    });
    let status_resp = ControlResponse::ok_data(
        "status",
        serde_json::to_value(&snapshot).expect("serialize ghost overview snapshot"),
    );
    let status_human =
        format_response(&ControlRequest::Status, &status_resp, false).expect("ghost status");
    assert!(status_human.contains("2 ghosts"));
    assert!(status_human.contains("2 stashed"));
    assert!(status_human.contains("selected: ghost:org.gimp.GIMP"));
}

fn check_stash_actions() {
    // Default confirmations for StashWindow, UnstashWindow, and OverviewAction::ConfirmPull.
    let empty_ok = ControlResponse::Ok {
        message: None,
        data: None,
    };
    assert_eq!(
        format_response(&ControlRequest::StashWindow { id: None }, &empty_ok, false)
            .expect("stash focused"),
        "Stashed focused window"
    );
    assert_eq!(
        format_response(
            &ControlRequest::StashWindow { id: Some(42) },
            &empty_ok,
            false
        )
        .expect("stash id"),
        "Stashed window 42"
    );
    assert_eq!(
        format_response(
            &ControlRequest::UnstashWindow { id: None },
            &empty_ok,
            false
        )
        .expect("unstash recent"),
        "Unstashed most recent window"
    );
    assert_eq!(
        format_response(
            &ControlRequest::Overview {
                action: OverviewAction::ConfirmPull,
            },
            &empty_ok,
            false
        )
        .expect("confirm pull"),
        "Overview confirmed and pulled"
    );
}

#[test]
fn formats_hdr_status_queries_and_confirmations() {
    use kylver_protocol::ipc::{
        HdrCommand, HdrPopoverAction, HdrPresetTarget, HdrSaveScope, MonitorCommand,
    };
    use kylver_tokens::hdr::{
        CaptureHdrConfig, ClearableF32, HdrPreset, MatchPattern, OutputHdrConfig,
        RecordingColorMode, ResolvedWindowHdr, ScreenshotColorMode, WindowHdrMatcher,
        WindowHdrRule,
    };

    let status_data = serde_json::json!({
        "simulate_nested": true,
        "capture": CaptureHdrConfig {
            screenshot_mode: ScreenshotColorMode::Both,
            recording_color_mode: RecordingColorMode::Hdr10,
            sdr_tonemap_white_nits: ClearableF32::Auto,
            bypass_sdr_to_hdr_on_window_capture: true,
        },
        "outputs": [{
            "name": "DP-1",
            "hdr_capable": true,
            "hdr_enabled": true,
            "hdr_active": true,
            "effective_peak_nits": 1000,
            "output_bpc": 10,
            "hdr_revert_remaining_secs": 12,
        }],
        "window_rules": [
            {
                "id": "app:mpv",
                "label": "mpv",
                "enabled": true,
                "matcher": { "app_id": { "mode": "exact", "value": "mpv" } }
            }
        ],
    });
    let status_resp = ControlResponse::ok_data("hdr status", status_data);
    let human = format_response(
        &ControlRequest::Hdr {
            command: HdrCommand::Status,
        },
        &status_resp,
        false,
    )
    .expect("hdr status human");
    assert_contains(
        &human,
        &[
            "Simulate:   on",
            "screenshots=both, recording=hdr10, tonemap-white=auto, bypass-sdr-window=true",
            "Rules:      1",
            "DP-1",
            "1000 nits",
            "10bpc",
            "12s",
        ],
    );
    let json_out = format_response(
        &ControlRequest::Hdr {
            command: HdrCommand::Status,
        },
        &status_resp,
        true,
    )
    .expect("hdr status json");
    assert_eq!(
        serde_json::from_str::<ControlResponse>(&json_out).expect("round-trip hdr status json"),
        status_resp
    );

    let out_human = format_response(
        &ControlRequest::Hdr {
            command: HdrCommand::OutputGet {
                output: "DP-1".to_owned(),
            },
        },
        &ControlResponse::ok_data(
            "output",
            serde_json::to_value(OutputHdrConfig {
                name: "DP-1".to_owned(),
                global_hdr_luminance_scale: 0.75,
                ..OutputHdrConfig::default()
            })
            .expect("serialize output hdr"),
        ),
        false,
    )
    .expect("output get human");
    assert_contains(
        &out_human,
        &["Output: DP-1", "brightness 75%", "force-capable no"],
    );

    let win_human = format_response(
        &ControlRequest::Hdr {
            command: HdrCommand::WindowGet { window_id: Some(7) },
        },
        &ControlResponse::ok_data(
            "window",
            serde_json::to_value(ResolvedWindowHdr::default()).expect("serialize resolved"),
        ),
        false,
    )
    .expect("window get human");
    assert_contains(
        &win_human,
        &["Source: output-default", "exposure: +0.00 EV"],
    );

    let snap_human = format_response(
        &ControlRequest::Hdr {
            command: HdrCommand::WindowGet { window_id: Some(7) },
        },
        &ControlResponse::ok_data(
            "window",
            serde_json::json!({
                "output_name": "DP-1",
                "output_config": { "name": "DP-1" },
                "resolved_window": {
                    "source": "saved-rule",
                    "matched_rule_id": "app:mpv",
                    "effective_peak_nits": 1000.0,
                    "ab_compare_bypass": true,
                    "sdr": { "sdr_white_nits": 160.0 },
                    "hdr": { "exposure_ev": 0.25 }
                }
            }),
        ),
        false,
    )
    .expect("window get snapshot human");
    assert_contains(
        &snap_human,
        &[
            "Source: saved-rule",
            "rule: app:mpv",
            "sdr-white: 160 nits",
            "exposure: +0.25 EV",
            "peak: 1000 nits",
            "ab-bypass: yes",
        ],
    );

    let rules_human = format_response(
        &ControlRequest::Hdr {
            command: HdrCommand::RuleList,
        },
        &ControlResponse::ok_data(
            "rules",
            serde_json::to_value(vec![WindowHdrRule {
                id: "app:mpv".to_owned(),
                label: "Cinema".to_owned(),
                enabled: true,
                matcher: WindowHdrMatcher {
                    app_id: MatchPattern::Exact("mpv".to_owned()),
                    title: None,
                    output_name: None,
                    output_serial: None,
                },
                sdr: Default::default(),
                hdr: Default::default(),
                session_gen: 0,
            }])
            .expect("serialize rules"),
        ),
        false,
    )
    .expect("rules list human");
    assert_contains(&rules_human, &["app:mpv", "mpv", "Cinema"]);

    let presets_human = format_response(
        &ControlRequest::Hdr {
            command: HdrCommand::PresetList,
        },
        &ControlResponse::ok_data(
            "presets",
            serde_json::to_value(vec![HdrPreset {
                slug: "cinema".to_owned(),
                label: "Cinema".to_owned(),
                description: "Dim room".to_owned(),
                sdr: Default::default(),
                hdr: Default::default(),
            }])
            .expect("serialize presets"),
        ),
        false,
    )
    .expect("presets list human");
    assert_contains(&presets_human, &["cinema", "Cinema", "Dim room"]);

    let empty_ok = ControlResponse::Ok {
        message: None,
        data: None,
    };
    assert_eq!(
        format_response(
            &ControlRequest::Monitor {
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
            &empty_ok,
            false
        )
        .expect("monitor hdr temp confirmation"),
        "HDR enabled temporarily on DP-1 — confirm within 15s (kylverctl monitor confirm DP-1)"
    );
    assert_eq!(
        format_response(
            &ControlRequest::Monitor {
                command: MonitorCommand::Confirm {
                    name: "DP-1".to_owned(),
                },
            },
            &empty_ok,
            false
        )
        .expect("monitor confirm"),
        "Confirmed HDR on monitor DP-1"
    );
    assert_eq!(
        format_response(
            &ControlRequest::Monitor {
                command: MonitorCommand::Revert {
                    name: "DP-1".to_owned(),
                },
            },
            &empty_ok,
            false
        )
        .expect("monitor revert"),
        "Reverted monitor DP-1 to SDR"
    );
    for (cmd, expected) in [
        (HdrCommand::Reload, "HDR configuration reloaded"),
        (
            HdrCommand::Popover {
                action: HdrPopoverAction::Open,
                window_id: None,
            },
            "HDR popover action 'open' dispatched",
        ),
        (
            HdrCommand::WindowSave {
                window_id: Some(5),
                scope: HdrSaveScope::App,
                label: None,
                output_scoped: false,
            },
            "Saved HDR app rule for window 5",
        ),
        (
            HdrCommand::WindowReset {
                window_id: None,
                delete_saved: true,
            },
            "Reset HDR override and deleted saved rule for focused window",
        ),
        (
            HdrCommand::PresetApply {
                target: HdrPresetTarget::Output {
                    name: "DP-1".to_owned(),
                },
                slug: "vivid".to_owned(),
            },
            "Applied HDR preset vivid to output DP-1",
        ),
        (
            HdrCommand::SimulateNested { enabled: true },
            "Nested simulated HDR preview enabled",
        ),
    ] {
        assert_eq!(
            format_response(&ControlRequest::Hdr { command: cmd }, &empty_ok, false)
                .expect("hdr confirmation"),
            expected
        );
    }
}

#[test]
fn formats_disabled_shell_layers_and_shell_status() {
    use kylver_protocol::ipc::LayerSurfaceSummary;

    let mut snapshot = sample_snapshot();
    snapshot.shell_connected = false;
    snapshot.shell_ownership_mode = Some("disabled".to_owned());
    snapshot.shell_disable_reason = Some("config".to_owned());
    snapshot.shell_supervisor_state = Some("disabled".to_owned());
    snapshot.panels.clear();
    snapshot.layer_surfaces = vec![
        LayerSurfaceSummary {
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
        },
        LayerSurfaceSummary {
            id: 8,
            namespace: "fuzzel".to_owned(),
            layer: "overlay".to_owned(),
            output_name: "DP-1".to_owned(),
            mapped: false,
            x: 640,
            y: 360,
            width: 600,
            height: 400,
            exclusive_zone: 0,
            keyboard_interactivity: "exclusive".to_owned(),
        },
    ];

    let resp = ControlResponse::ok_data(
        "status",
        serde_json::to_value(&snapshot).expect("serialize disabled snapshot"),
    );
    let human = format_response(&ControlRequest::Status, &resp, false).expect("disabled status");
    assert_contains(
        &human,
        &[
            "Shell:      disabled (config), 1 wlr-layer-shell surface active",
            "Layers:",
            "waybar",
            "fuzzel",
        ],
    );
    assert!(!human.contains("disconnected"));

    let layers_resp = ControlResponse::ok_data(
        "layers",
        serde_json::json!({ "layer_surfaces": snapshot.layer_surfaces }),
    );
    let layers_table =
        format_response(&ControlRequest::Layers, &layers_resp, false).expect("layers table");
    assert_contains(
        &layers_table,
        &[
            "ID",
            "NAMESPACE",
            "LAYER",
            "OUTPUT",
            "MAPPED",
            "GEOMETRY",
            "EXCLUSIVE",
            "KEYBOARD",
            "waybar",
            "0,0 2560x32",
            "32",
            "none",
            "fuzzel",
            "no",
            "exclusive",
        ],
    );
    let layers_empty = format_response(
        &ControlRequest::Layers,
        &ControlResponse::ok_data("layers", serde_json::json!({ "layer_surfaces": [] })),
        false,
    )
    .expect("empty layers");
    assert_eq!(layers_empty, "No layer surfaces registered.");

    let shell_status_human = format_response(
        &ControlRequest::ShellStatus,
        &ControlResponse::ok_data(
            "shell status",
            serde_json::json!({
                "source": "offline",
                "config_enabled": false,
                "ownership_mode": "disabled",
                "disable_reason": "config",
                "connected": false,
                "panel_count": 0,
                "layer_surface_count": 0,
                "systemd_enabled": "disabled",
                "systemd_active": "inactive"
            }),
        ),
        false,
    )
    .expect("shell status");
    assert_contains(
        &shell_status_human,
        &[
            "Source:     offline",
            "Config:     disabled",
            "Ownership:  disabled",
            "Reason:     config",
            "Connected:  no",
            "Panels:     0",
            "Layers:     0",
            "Systemd:    disabled (inactive)",
        ],
    );
}
