// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn fractional_scale_resolution_picks_max_entered_output_and_ceil_buffer_scale() {
    for (scale, expected) in [
        (60, 1),
        (120, 1),
        (150, 2),
        (180, 2),
        (240, 2),
        (300, 3),
        (480, 4),
    ] {
        assert_eq!(ceil_scale_from_120(scale), expected, "scale {scale}");
    }
    for (turns, expected) in [
        (0, wl_output::Transform::Normal),
        (1, wl_output::Transform::_90),
        (2, wl_output::Transform::_180),
        (3, wl_output::Transform::_270),
    ] {
        assert_eq!(wl_output_transform_from_quarter_turns(turns), expected);
    }

    let def_state = SurfaceOutputState::default();
    assert!(def_state.entered.is_empty());
    assert_eq!(def_state.last_scale_120, 0);
    assert_eq!(def_state.last_transform, u8::MAX);

    let (_display, mut state) = test_state("kylver-fractional-unit", Size::new(1920, 1080));
    let out1 = state.primary_output().expect("primary output").id;
    let out2 = state.add_output(OutputSummary {
        name: "DP-2".to_owned(),
        width: 3840,
        height: 2160,
        refresh_mhz: 60_000,
        scale_120: 180,
        transform: 1,
        x: 1920,
        y: 0,
        enabled: true,
        ..OutputSummary::default()
    });

    // Empty entered list falls back to focused output (out1 @ 1.0x, Normal).
    assert_eq!(state.resolve_preferred_scale_and_transform(&[]), (120, 0));
    // Entering only out2 returns 1.5x (180) and Rotate90 (1).
    assert_eq!(
        state.resolve_preferred_scale_and_transform(&[out2]),
        (180, 1)
    );
    // Straddling out1 (1.0x) and out2 (1.5x) picks max scale_120 (180) and its transform (1).
    assert_eq!(
        state.resolve_preferred_scale_and_transform(&[out1, out2]),
        (180, 1)
    );
}

#[test]
fn snapshot_exposes_live_urgency_and_maximized_window_state() {
    let (_display, mut state) = test_state("kylver-urgency-snap", Size::new(1920, 1080));

    let w1 = state.core.allocate_window_id();
    let w2 = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: w1 });
    state.dispatch(Action::WindowAdded { id: w2 });
    state.dispatch(Action::SetMaximized {
        id: w2,
        maximized: true,
    });
    state.dispatch(Action::SetUrgent {
        id: w1,
        urgent: true,
    });

    let snap = state.compositor_snapshot();
    let ws1 = snap.outputs[0]
        .workspaces
        .iter()
        .find(|w| w.id == 1)
        .expect("workspace 1 present");
    assert!(ws1.urgent, "workspace 1 should report live urgency");

    let sum1 = snap
        .windows
        .iter()
        .find(|w| w.id == w1.0)
        .expect("w1 summary");
    assert!(sum1.urgent);
    assert!(!sum1.maximized);

    let sum2 = snap
        .windows
        .iter()
        .find(|w| w.id == w2.0)
        .expect("w2 summary");
    assert!(!sum2.urgent);
    assert!(sum2.maximized);

    // Focusing w1 clears urgency from both window summary and workspace snapshot.
    state.dispatch(Action::FocusWindow { id: w1 });
    let cleared = state.compositor_snapshot();
    assert!(
        !cleared.outputs[0]
            .workspaces
            .iter()
            .find(|w| w.id == 1)
            .expect("ws1")
            .urgent
    );
    assert!(
        !cleared
            .windows
            .iter()
            .find(|w| w.id == w1.0)
            .expect("w1")
            .urgent
    );
}

fn reload_count(state: &mut KylverState, shell_toml: &PathBuf, count: u32) {
    std::fs::write(shell_toml, format!("workspace_count = {count}\n")).expect("write shell.toml");
    state.reload_shell_toml_from_paths(std::slice::from_ref(shell_toml));
}

fn assert_workspaces(state: &KylverState, count: u32, ids: &[u32]) {
    assert_eq!(state.workspace_count(), count);
    let snapshot = state.compositor_snapshot();
    assert_eq!(snapshot.workspace_count, count);
    assert_eq!(
        snapshot.outputs[0]
            .workspaces
            .iter()
            .map(|ws| ws.id)
            .collect::<Vec<_>>(),
        ids
    );
}

#[test]
fn workspace_count_hot_reload_updates_snapshot_and_preserves_occupied_workspaces() {
    let (_display, mut state) = test_state("wayland-ws-count", Size::new(1920, 1080));
    assert_workspaces(&state, 5, &[1, 2, 3, 4, 5]);
    let dir = tempfile::tempdir().expect("tempdir");
    let shell_toml = dir.path().join("shell.toml");

    reload_count(&mut state, &shell_toml, 10);
    assert_workspaces(&state, 10, &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);

    // Open a window on workspace 9, return to workspace 1, then lower workspace_count to 4.
    state.dispatch(Action::SwitchWorkspace(9));
    let win_id = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: win_id });
    state.dispatch(Action::SwitchWorkspace(1));

    reload_count(&mut state, &shell_toml, 4);
    assert_workspaces(&state, 4, &[1, 2, 3, 4, 9]);
    let snap4 = state.compositor_snapshot();
    assert_eq!(
        snap4.outputs[0]
            .workspaces
            .iter()
            .find(|ws| ws.id == 9)
            .expect("ws 9")
            .window_count,
        1
    );

    // Out-of-range values clamp to 1..=10.
    reload_count(&mut state, &shell_toml, 0);
    assert_eq!(state.workspace_count(), 1);
    reload_count(&mut state, &shell_toml, 25);
    assert_eq!(state.workspace_count(), 10);
}

#[test]
fn terminal_cmd_hot_reload_updates_live_and_clears_back_to_detected() {
    if std::env::var_os(kylver_core::KYLVER_DEV_TERMINAL_ENV).is_some_and(|v| !v.is_empty()) {
        return;
    }
    let (_display, mut state) = test_state("wayland-terminal-reload", Size::new(1920, 1080));
    let detected = kylver_core::detect_terminal_spec();
    let dir = tempfile::tempdir().expect("tempdir");
    let shell_toml = dir.path().join("shell.toml");

    std::fs::write(
        &shell_toml,
        "[general]\nterminal = \"  ghostty --gtk-single-instance=false  \"\n",
    )
    .expect("write shell.toml");
    state.reload_shell_toml_from_paths(std::slice::from_ref(&shell_toml));
    assert_eq!(state.terminal_cmd, "ghostty --gtk-single-instance=false");

    std::fs::write(&shell_toml, "[general]\nterminal = \"kitty\"\n").expect("update shell.toml");
    state.reload_shell_toml_from_paths(std::slice::from_ref(&shell_toml));
    assert_eq!(state.terminal_cmd, "kitty");

    std::fs::write(&shell_toml, "").expect("clear shell.toml");
    state.reload_shell_toml_from_paths(std::slice::from_ref(&shell_toml));
    assert_eq!(state.terminal_cmd, detected);
}

#[test]
fn snapshot_reports_independent_per_output_workspaces_and_layouts() {
    let (_display, mut state) = test_state("kylver-snap-multi-out", Size::new(1920, 1080));
    let out1 = state.primary_output().expect("primary").id;
    let out2 = state.add_output(OutputSummary {
        name: "DP-2".to_owned(),
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
        scale_120: 120,
        x: 1920,
        y: 0,
        enabled: true,
        ..OutputSummary::default()
    });
    state.dispatch(Action::SetAvailableLayouts {
        layouts: vec![
            "kylver.master".to_owned(),
            "kylver.dwindle".to_owned(),
            "kylver.scroll".to_owned(),
        ],
        default_layout: "kylver.master".to_owned(),
    });
    state.dispatch(Action::SwitchWorkspaceOnOutput {
        output: out1,
        workspace: 2,
    });
    state.dispatch(Action::SwitchWorkspaceOnOutput {
        output: out2,
        workspace: 4,
    });
    let _ = state
        .set_layout_on_output(out1, "dwindle")
        .expect("dwindle");
    let _ = state.set_layout_on_output(out2, "scroll").expect("scroll");

    let snap = state.compositor_snapshot();
    assert_eq!(snap.outputs.len(), 2);
    let s1 = snap
        .outputs
        .iter()
        .find(|o| o.name == "kylver-0")
        .expect("out1 snapshot");
    let s2 = snap
        .outputs
        .iter()
        .find(|o| o.name == "DP-2")
        .expect("out2 snapshot");
    assert_eq!(s1.active_workspace, 2);
    assert_eq!(s1.active_layout, "kylver.dwindle");
    assert_eq!(s2.active_workspace, 4);
    assert_eq!(s2.active_layout, "kylver.scroll");
    assert!(
        s1.workspaces
            .iter()
            .find(|w| w.id == 2)
            .expect("ws2")
            .active
    );
    assert!(
        !s1.workspaces
            .iter()
            .find(|w| w.id == 4)
            .expect("ws4")
            .active
    );
    assert!(
        s2.workspaces
            .iter()
            .find(|w| w.id == 4)
            .expect("ws4")
            .active
    );
    assert!(
        !s2.workspaces
            .iter()
            .find(|w| w.id == 2)
            .expect("ws2")
            .active
    );
}

#[test]
fn wallpaper_status_excludes_disabled_clamshell_and_mirrors_inherit_source_slice() {
    let (_display, mut state) = test_state("kylver-wp-clamshell-mirror", Size::new(1920, 1080));
    let _dp1 = state.add_output(OutputSummary {
        name: "DP-1".to_owned(),
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
        scale_120: 120,
        x: 0,
        y: 0,
        enabled: true,
        ..OutputSummary::default()
    });
    let dp2 = state.add_output(OutputSummary {
        name: "DP-2".to_owned(),
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
        scale_120: 120,
        x: 1920,
        y: 0,
        enabled: true,
        ..OutputSummary::default()
    });
    let mirror = state.add_output(OutputSummary {
        name: "HDMI-A-1".to_owned(),
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
        scale_120: 120,
        mirror_of: Some("DP-2".to_owned()),
        enabled: true,
        ..OutputSummary::default()
    });
    // Simulate clamshell disabling the primary internal panel (`kylver-0`).
    let primary = state.primary_output().expect("primary").id;
    state
        .outputs
        .get_mut(primary)
        .expect("primary mut")
        .info
        .enabled = false;

    let tmp = tempfile::tempdir().expect("tempdir");
    let wp = tmp.path().join("pano.png");
    let wp_override = tmp.path().join("override.png");
    std::fs::write(&wp, b"fake").expect("write wp");
    std::fs::write(&wp_override, b"fake").expect("write override");
    let wp_state_path = tmp.path().join("wallpapers.toml");
    state.theme_store = kylver_tokens::ThemeStore::load_from_paths_full(
        None,
        Some(tmp.path().join("theme.toml")),
        Vec::new(),
        Some(wp_state_path),
        Vec::new(),
    );

    let wp_path = wp.to_string_lossy().into_owned();
    let _ = state
        .set_wallpaper_targeted(
            &wp_path,
            None,
            None,
            Some(kylver_tokens::WallpaperMode::Span),
        )
        .expect("set span wallpaper");

    let dp2_wp = state.resolved_output_wallpaper(dp2);
    let mirror_wp = state.resolved_output_wallpaper(mirror);
    assert_eq!(dp2_wp.source, kylver_core::WallpaperSource::Span);
    assert_eq!(mirror_wp.source, kylver_core::WallpaperSource::Mirror);
    assert_eq!(mirror_wp.crop, dp2_wp.crop);
    assert_eq!(mirror_wp.path, dp2_wp.path);
    assert_eq!(
        dp2_wp.crop,
        Some(kylver_tokens::NormalizedRect::new(0.5, 0.0, 0.5, 1.0))
    );

    let snap = state.compositor_snapshot();
    assert_eq!(snap.wallpaper_mode, kylver_tokens::WallpaperMode::Span);
    let status = state.wallpaper_status_json();
    let outputs = status["outputs"].as_array().expect("outputs array");
    assert!(outputs.iter().all(|o| o["name"] != "kylver-0"));

    // Per-monitor override + clear reverts to fallback.
    let _ = state.set_wallpaper_mode(kylver_tokens::WallpaperMode::PerMonitor);
    let _ = state
        .set_wallpaper_targeted(&wp_path, None, Some("all"), None)
        .expect("set fallback");
    let ov_path = wp_override.to_string_lossy().into_owned();
    let _ = state
        .set_wallpaper_targeted(&ov_path, None, Some("DP-2"), None)
        .expect("set dp2 override");
    assert_eq!(
        state.resolved_output_wallpaper(dp2).source,
        kylver_core::WallpaperSource::Override
    );
    let _ = state
        .clear_wallpaper_targeted(Some("DP-2"))
        .expect("clear dp2 override");
    let reverted = state.resolved_output_wallpaper(dp2);
    assert_eq!(reverted.source, kylver_core::WallpaperSource::Fallback);
    assert_eq!(reverted.path.as_deref(), Some(wp_path.as_str()));

    // Conflicting --output + --mode span is rejected without writing a per-output entry.
    let err = state
        .set_wallpaper_targeted(
            &ov_path,
            None,
            Some("DP-2"),
            Some(kylver_tokens::WallpaperMode::Span),
        )
        .expect_err("output + span must fail");
    assert!(err.contains("span"));

    // Clearing an unknown output returns an error (matching set_wallpaper_targeted).
    let clear_err = state
        .clear_wallpaper_targeted(Some("MISSING-9"))
        .expect_err("unknown output clear must fail");
    assert!(clear_err.contains("MISSING-9"));
}
