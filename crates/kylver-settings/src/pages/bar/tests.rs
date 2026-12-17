// SPDX-License-Identifier: MIT

use std::sync::Arc;

use kylver_protocol::ipc::OutputSummary;
use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_services::BarDisplayMode;
use kylver_shell_core::CpuPanelRuntime;
use rune::FontSmoothing;

use super::*;
use crate::host::{InMemorySettingsHost, KylverSettingsHost};
use crate::state::{SettingsPage, SettingsState};
use crate::{APP_ID, SETTINGS_HEIGHT, SETTINGS_WIDTH, view};

#[test]
fn bar_display_mode_controls_update_and_persist_shell_config() {
    let host = Arc::new(InMemorySettingsHost::new());
    let trait_host: Arc<dyn KylverSettingsHost> = Arc::clone(&host) as Arc<dyn KylverSettingsHost>;
    let mut state = SettingsState::new(trait_host, SettingsPage::Bar);

    // Seed two connected monitors with eDP-1 as primary at (0, 0).
    state.displays.outputs = vec![
        OutputSummary {
            name: "eDP-1".to_owned(),
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            enabled: true,
            ..OutputSummary::default()
        },
        OutputSummary {
            name: "HDMI-A-1".to_owned(),
            x: 1920,
            y: 0,
            width: 2560,
            height: 1440,
            enabled: true,
            ..OutputSummary::default()
        },
    ];

    assert_eq!(state.shell_config.bar.display_mode, BarDisplayMode::All);
    assert_eq!(state.shell_config.bar.display_output, None);

    // Switch to Primary mode.
    state.set_bar_display_mode(BarDisplayMode::Primary);
    assert_eq!(state.shell_config.bar.display_mode, BarDisplayMode::Primary);
    assert_eq!(
        host.shell_config().bar.display_mode,
        BarDisplayMode::Primary
    );

    // Switch to Specific mode with no prior connector -> auto-seeds primary connected output.
    state.set_bar_display_mode(BarDisplayMode::Output);
    assert_eq!(state.shell_config.bar.display_mode, BarDisplayMode::Output);
    assert_eq!(
        state.shell_config.bar.display_output.as_deref(),
        Some("eDP-1")
    );
    assert_eq!(
        host.shell_config().bar.display_output.as_deref(),
        Some("eDP-1")
    );

    // Select a specific external connector -> updates both display_mode and display_output.
    state.set_bar_display_output("  HDMI-A-1  ");
    assert_eq!(state.shell_config.bar.display_mode, BarDisplayMode::Output);
    assert_eq!(
        state.shell_config.bar.display_output.as_deref(),
        Some("HDMI-A-1")
    );
    assert_eq!(
        host.shell_config().bar.display_output.as_deref(),
        Some("HDMI-A-1")
    );

    // Switching to All preserves the saved output choice if the user toggles back later.
    state.set_bar_display_mode(BarDisplayMode::All);
    assert_eq!(state.shell_config.bar.display_mode, BarDisplayMode::All);
    assert_eq!(host.shell_config().bar.display_mode, BarDisplayMode::All);

    // Search keywords & connector names match and render cleanly.
    for word in ["monitors", "primary", "specific", "hdmi-a-1", "target"] {
        assert!(matches_search(&state, word), "must match `{word}`");
        state.search_query.replace_text(word.to_owned());
        let mut menu_layer = Vec::new();
        assert!(!build(&state, &mut menu_layer).is_empty());
    }
}

#[test]
fn headless_cpu_panel_runtime_renders_bar_page_across_display_modes() {
    for (mode, output, with_displays) in [
        (BarDisplayMode::All, None, true),
        (BarDisplayMode::Primary, None, true),
        (BarDisplayMode::Output, Some("HDMI-A-1"), true),
        (BarDisplayMode::Output, Some("DP-9"), true),
        (BarDisplayMode::Output, Some("DP-9"), false),
    ] {
        let host = Arc::new(InMemorySettingsHost::new());
        let trait_host: Arc<dyn KylverSettingsHost> =
            Arc::clone(&host) as Arc<dyn KylverSettingsHost>;
        let mut state = SettingsState::new(trait_host, SettingsPage::Bar);
        if !with_displays {
            state.displays.outputs.clear();
        }
        state.update_shell_config(|cfg| {
            cfg.bar.display_mode = mode;
            cfg.bar.display_output = output.map(str::to_owned);
        });

        let mut rt =
            CpuPanelRuntime::new(APP_ID, state, view, (SETTINGS_WIDTH, SETTINGS_HEIGHT), 1.0)
                .expect("create CpuPanelRuntime for Bar");
        assert_eq!(rt.font_smoothing(), FontSmoothing::Off);

        let commit = rt
            .step_frame(0.0, PanelGlassSpec::default())
            .expect("step Bar page frame")
            .expect("Bar page frame commit");
        assert!(commit.instance_count > 10);
        rt.on_frame_done(commit.slot_idx, commit.frame_seq);
    }
}

fn seed_drag_geometry(state: &mut SettingsState) {
    let layout = state.effective_bar_layout();
    state.bar_widget_drag.clear_geometry();
    state
        .bar_widget_drag
        .set_viewport_rect([250.0, 56.0, 710.0, 1400.0]);

    let mut y = 100.0_f32;
    for zone in BarZone::ALL {
        let entries = layout.zone(zone);
        let header_h = 44.0_f32;
        let row_h = 48.0_f32;
        let body_h = if entries.is_empty() {
            40.0
        } else {
            entries.len() as f32 * row_h
        };
        let card_h = header_h + body_h;
        state
            .bar_widget_drag
            .record_zone_rect(zone, [282.0, y, 646.0, card_h]);
        for (idx, widget_id) in entries.iter().enumerate() {
            let ry = y + header_h + idx as f32 * row_h;
            state
                .bar_widget_drag
                .record_row_rect(zone, widget_id, [282.0, ry, 646.0, row_h]);
        }
        y += card_h + 12.0;
    }
}

#[test]
fn bar_widget_drag_intra_zone_reorders_and_ignores_noop_slots() {
    let host = Arc::new(InMemorySettingsHost::new());
    let trait_host: Arc<dyn KylverSettingsHost> = Arc::clone(&host) as Arc<dyn KylverSettingsHost>;
    let mut state = SettingsState::new(trait_host, SettingsPage::Bar);
    state.update_shell_config(|cfg| {
        cfg.bar.layout = Some(BarLayoutConfig {
            left: vec![
                "kylver.workspaces".to_owned(),
                "kylver.media".to_owned(),
                "kylver.clock".to_owned(),
                "kylver.power".to_owned(),
            ],
            center_begin: Vec::new(),
            center: Vec::new(),
            center_end: Vec::new(),
            right: Vec::new(),
        });
    });
    seed_drag_geometry(&mut state);

    let media_rect = state
        .bar_widget_drag
        .row_rect(BarZone::Left, "kylver.media")
        .expect("media rect");
    let start = [media_rect[0] + 40.0, media_rect[1] + 24.0];

    // 1. Sub-threshold jitter (< 4px) does not activate drag or mutate layout.
    check_jitter(&mut state, start);
    check_own_slot(&mut state, start, media_rect);
    move_media_after_clock(&mut state, start, &host);
    move_power_before_workspaces(&mut state);
}

fn begin_media_drag(state: &mut SettingsState, start: [f32; 2]) {
    state.begin_bar_widget_drag(
        BarZone::Left,
        1,
        "kylver.media".to_owned(),
        "Media".to_owned(),
        start,
        [20.0, 12.0],
        300.0,
    );
}

fn check_jitter(state: &mut SettingsState, start: [f32; 2]) {
    begin_media_drag(state, start);
    assert!(state.bar_widget_drag.is_active());
    assert!(!state.bar_widget_drag.is_dragging());
    let _ = state.update_bar_widget_drag([start[0] + 2.0, start[1] + 1.0]);
    assert!(!state.bar_widget_drag.is_dragging());
    assert!(!state.finish_bar_widget_drag([start[0] + 2.0, start[1] + 1.0], false));
    assert!(!state.bar_widget_drag.is_active());
}

// 2. Drop on own slot (slot 1) or immediately following slot (slot 2) is a no-op and
//    is_effective_drop() suppresses the insertion indicator.
fn check_own_slot(state: &mut SettingsState, start: [f32; 2], media_rect: [f32; 4]) {
    begin_media_drag(state, start);
    let own_upper = [media_rect[0] + 50.0, media_rect[1] + 10.0];
    assert!(state.update_bar_widget_drag(own_upper));
    assert_own_slot(state);
    assert!(!state.finish_bar_widget_drag(own_upper, false));
    assert_eq!(
        state.effective_bar_layout().zone(BarZone::Left),
        &[
            "kylver.workspaces".to_owned(),
            "kylver.media".to_owned(),
            "kylver.clock".to_owned(),
            "kylver.power".to_owned(),
        ]
    );
}

fn assert_own_slot(state: &SettingsState) {
    let active = state.bar_widget_drag.active.as_ref().expect("active drag");
    assert!(active.dragging);
    assert_eq!(
        active.drop_target,
        Some(BarDropTarget {
            zone: BarZone::Left,
            slot: 1,
        })
    );
    assert!(
        !active.is_effective_drop(),
        "own slot must not show misleading drop indicator"
    );
}

// 3. Move earlier -> later: drag `kylver.media` (idx 1) below `kylver.clock` (idx 2).
fn move_media_after_clock(state: &mut SettingsState, start: [f32; 2], host: &InMemorySettingsHost) {
    let clock_rect = state
        .bar_widget_drag
        .row_rect(BarZone::Left, "kylver.clock")
        .expect("clock rect");
    let after_clock = [clock_rect[0] + 40.0, clock_rect[1] + clock_rect[3] - 4.0];
    begin_media_drag(state, start);
    assert!(state.update_bar_widget_drag(after_clock));
    assert_after_clock_target(state);
    assert!(state.finish_bar_widget_drag(after_clock, false));
    assert_eq!(
        state.effective_bar_layout().zone(BarZone::Left),
        &[
            "kylver.workspaces".to_owned(),
            "kylver.clock".to_owned(),
            "kylver.media".to_owned(),
            "kylver.power".to_owned(),
        ]
    );
    assert_eq!(
        host.shell_config()
            .bar
            .layout
            .expect("persisted layout")
            .zone(BarZone::Left),
        state.effective_bar_layout().zone(BarZone::Left)
    );
}

fn assert_after_clock_target(state: &SettingsState) {
    let active = state.bar_widget_drag.active.as_ref().expect("active drag");
    assert!(active.is_effective_drop());
    assert_eq!(
        active.drop_target,
        Some(BarDropTarget {
            zone: BarZone::Left,
            slot: 3,
        })
    );
}

// 4. Move later -> earlier: drag `kylver.power` (idx 3) above `kylver.workspaces` (idx 0).
fn move_power_before_workspaces(state: &mut SettingsState) {
    seed_drag_geometry(state);
    let power_rect = state
        .bar_widget_drag
        .row_rect(BarZone::Left, "kylver.power")
        .expect("power rect");
    let ws_rect = state
        .bar_widget_drag
        .row_rect(BarZone::Left, "kylver.workspaces")
        .expect("workspaces rect");
    let before_ws = [ws_rect[0] + 40.0, ws_rect[1] + 6.0];
    state.begin_bar_widget_drag(
        BarZone::Left,
        3,
        "kylver.power".to_owned(),
        "Power".to_owned(),
        [power_rect[0] + 40.0, power_rect[1] + 24.0],
        [20.0, 12.0],
        300.0,
    );
    assert!(state.update_bar_widget_drag(before_ws));
    assert!(state.finish_bar_widget_drag(before_ws, false));
    assert_eq!(
        state.effective_bar_layout().zone(BarZone::Left),
        &[
            "kylver.power".to_owned(),
            "kylver.workspaces".to_owned(),
            "kylver.clock".to_owned(),
            "kylver.media".to_owned(),
        ]
    );
}

#[test]
fn bar_widget_drag_cross_zone_across_all_five_zones_and_empty_zone() {
    let host = Arc::new(InMemorySettingsHost::new());
    let trait_host: Arc<dyn KylverSettingsHost> = Arc::clone(&host) as Arc<dyn KylverSettingsHost>;
    let mut state = SettingsState::new(trait_host, SettingsPage::Bar);
    state.update_shell_config(|cfg| {
        cfg.bar.layout = Some(BarLayoutConfig {
            left: vec!["kylver.workspaces".to_owned()],
            center_begin: Vec::new(),
            center: vec!["kylver.clock".to_owned()],
            center_end: Vec::new(),
            right: vec!["kylver.tray".to_owned(), "kylver.power".to_owned()],
        });
    });

    // Walk `kylver.workspaces` across all 5 zones:
    // Left -> CenterBegin (empty) -> Center (slot 0) -> CenterEnd (empty) -> Right (slot 1) -> Left (empty).
    let tour: &[(BarZone, Option<usize>)] = &[
        (BarZone::CenterBegin, Some(0)),
        (BarZone::Center, Some(0)),
        (BarZone::CenterEnd, Some(0)),
        (BarZone::Right, Some(1)),
        (BarZone::Left, Some(0)),
    ];

    for &(dest_zone, expected_idx) in tour {
        seed_drag_geometry(&mut state);
        let src_zone = state
            .effective_bar_layout()
            .contains("kylver.workspaces")
            .expect("workspaces placed");
        let src_idx = state
            .effective_bar_layout()
            .zone(src_zone)
            .iter()
            .position(|id| id == "kylver.workspaces")
            .expect("workspaces index");
        let src_rect = state
            .bar_widget_drag
            .row_rect(src_zone, "kylver.workspaces")
            .expect("source row rect");
        let drop_pt = tour_drop_point(&state, dest_zone, expected_idx);
        state.begin_bar_widget_drag(
            src_zone,
            src_idx,
            "kylver.workspaces".to_owned(),
            "Workspaces".to_owned(),
            [src_rect[0] + 30.0, src_rect[1] + 20.0],
            [16.0, 12.0],
            280.0,
        );
        assert!(state.update_bar_widget_drag(drop_pt));
        let active = state.bar_widget_drag.active.as_ref().expect("active drag");
        assert!(active.is_effective_drop());
        assert_eq!(active.drop_target.map(|t| t.zone), Some(dest_zone));

        assert_drag_overlay(&state);
        assert!(state.finish_bar_widget_drag(drop_pt, false));
        assert!(!state.bar_widget_drag.is_active());
        let persisted = host.shell_config().bar.layout.expect("persisted layout");
        assert_eq!(persisted.contains("kylver.workspaces"), Some(dest_zone));
        if let Some(idx) = expected_idx {
            assert_eq!(persisted.zone(dest_zone)[idx], "kylver.workspaces");
        }
    }
}

fn tour_drop_point(
    state: &SettingsState,
    dest_zone: BarZone,
    expected_idx: Option<usize>,
) -> [f32; 2] {
    let dest_card = state.bar_widget_drag.zone_rects[BarWidgetDragState::zone_index(dest_zone)]
        .expect("dest zone card rect");

    match (dest_zone, expected_idx) {
        (BarZone::Center, Some(0)) => {
            let clock_rect = state
                .bar_widget_drag
                .row_rect(BarZone::Center, "kylver.clock")
                .expect("clock rect");
            [clock_rect[0] + 40.0, clock_rect[1] + 6.0]
        }
        (BarZone::Right, Some(1)) => {
            let tray_rect = state
                .bar_widget_drag
                .row_rect(BarZone::Right, "kylver.tray")
                .expect("tray rect");
            [tray_rect[0] + 40.0, tray_rect[1] + tray_rect[3] - 4.0]
        }
        _ => [dest_card[0] + 80.0, dest_card[1] + dest_card[3] * 0.5],
    }
}

fn assert_drag_overlay(state: &SettingsState) {
    // Headless build during active cross-zone drag produces ghost overlay cleanly.
    let mut menu_layer = Vec::new();
    let sections = build(state, &mut menu_layer);
    assert!(!sections.is_empty());
    assert!(
        menu_layer
            .iter()
            .any(|el| el.key_ref() == Some("bar-widget-drag-ghost")),
        "active drag must render floating ghost overlay"
    );
}

#[test]
fn bar_widget_drag_cancels_on_escape_invalid_drop_focus_loss_and_navigation() {
    let host = Arc::new(InMemorySettingsHost::new());
    let trait_host: Arc<dyn KylverSettingsHost> = Arc::clone(&host) as Arc<dyn KylverSettingsHost>;
    let mut state = SettingsState::new(trait_host, SettingsPage::Bar);
    let original = state.effective_bar_layout();
    seed_drag_geometry(&mut state);

    let ws_rect = state
        .bar_widget_drag
        .row_rect(BarZone::Left, "kylver.workspaces")
        .expect("workspaces rect");
    let start = [ws_rect[0] + 24.0, ws_rect[1] + 20.0];
    let right_card = state.bar_widget_drag.zone_rects
        [BarWidgetDragState::zone_index(BarZone::Right)]
    .expect("right card");
    let valid_drop = [right_card[0] + 40.0, right_card[1] + 60.0];

    let begin_workspace_drag = |state: &mut SettingsState| {
        state.begin_bar_widget_drag(
            BarZone::Left,
            0,
            "kylver.workspaces".to_owned(),
            "Workspaces".to_owned(),
            start,
            [16.0, 12.0],
            280.0,
        );
    };

    // 1. Escape cancels active drag without closing Settings or mutating layout.
    begin_workspace_drag(&mut state);
    assert!(state.update_bar_widget_drag(valid_drop));
    assert!(state.bar_widget_drag.is_dragging());
    let mut tx = rune::Tx::default();
    let esc = rune::KeyEvent {
        key: rune::Key::Escape,
        mods: rune::Mods::default(),
    };
    assert!(state.handle_key(&esc, &mut tx));
    assert!(
        !state.should_close,
        "Escape must cancel drag, not close Settings"
    );
    assert_cancelled(&state, &original);

    // 2. Invalid drop outside viewport (over left rail at x = 80.0) cancels cleanly.
    begin_workspace_drag(&mut state);
    let outside_pt = [80.0, 200.0];
    assert!(state.update_bar_widget_drag(outside_pt));
    assert_eq!(
        state
            .bar_widget_drag
            .active
            .as_ref()
            .and_then(|a| a.drop_target),
        None
    );
    assert!(!state.finish_bar_widget_drag(outside_pt, false));
    assert_cancelled(&state, &original);

    // 3. Explicit cancelled=true on finish leaves layout untouched.
    begin_workspace_drag(&mut state);
    assert!(state.update_bar_widget_drag(valid_drop));
    assert!(!state.finish_bar_widget_drag(valid_drop, true));
    assert_cancelled(&state, &original);

    // 4. Window focus loss and page navigation clear active drag state.
    begin_workspace_drag(&mut state);
    state.set_window_active(false);
    assert!(!state.bar_widget_drag.is_active());
    state.set_window_active(true);

    begin_workspace_drag(&mut state);
    state.navigate_to(SettingsPage::Appearance);
    assert!(!state.bar_widget_drag.is_active());
}

fn assert_cancelled(state: &SettingsState, original: &BarLayoutConfig) {
    assert!(!state.bar_widget_drag.is_active());
    assert_eq!(state.effective_bar_layout(), *original);
}

#[test]
fn bar_widget_drag_persists_layout_to_shell_toml_on_drop() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let paths = kylver_services::ServicePaths::in_dir(tmp.path());
    let user_shell_toml = paths.shell_config.clone().expect("shell_config path");
    let host = Arc::new(crate::host::LiveSettingsHost::with_service_paths(
        paths,
        Some(tmp.path().join("config/keybinds.toml")),
        tmp.path().join("missing.sock"),
        None,
    ));
    let trait_host: Arc<dyn KylverSettingsHost> = Arc::clone(&host) as Arc<dyn KylverSettingsHost>;
    let mut state = SettingsState::new(trait_host, SettingsPage::Bar);
    seed_drag_geometry(&mut state);

    let clock_rect = state
        .bar_widget_drag
        .row_rect(BarZone::Center, "kylver.clock")
        .expect("clock rect");
    let left_rect = state.bar_widget_drag.zone_rects[BarWidgetDragState::zone_index(BarZone::Left)]
        .expect("left card");
    let drop_in_left = [left_rect[0] + 40.0, left_rect[1] + left_rect[3] - 4.0];

    state.begin_bar_widget_drag(
        BarZone::Center,
        0,
        "kylver.clock".to_owned(),
        "Clock".to_owned(),
        [clock_rect[0] + 24.0, clock_rect[1] + 20.0],
        [16.0, 12.0],
        280.0,
    );
    assert!(state.update_bar_widget_drag(drop_in_left));
    assert!(state.finish_bar_widget_drag(drop_in_left, false));

    // Verify shell.toml was atomically written on disk and reloads to the exact same layout.
    assert!(
        user_shell_toml.is_file(),
        "shell.toml must be written on drop"
    );
    let reloaded = kylver_services::ShellConfig::load_from_path(&user_shell_toml)
        .expect("reload shell.toml from disk");
    let persisted = reloaded
        .bar
        .layout
        .expect("[bar.layout] must be persisted in shell.toml");
    assert_eq!(
        persisted.zone(BarZone::Left),
        &["kylver.workspaces".to_owned(), "kylver.clock".to_owned()]
    );
    assert!(persisted.zone(BarZone::Center).is_empty());
}
