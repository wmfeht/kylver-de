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
