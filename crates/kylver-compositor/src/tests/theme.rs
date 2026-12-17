// SPDX-License-Identifier: MIT

use std::path::Path;

use kylver_core::{Action, ReconciledWindow, Rect, Size, WindowId};
use kylver_tokens::ThemeStore;
use smithay::reexports::wayland_server::Display;

use super::settle;
use crate::state::KylverState;

fn themed_state(
    name: &str,
    theme_path: &Path,
) -> anyhow::Result<(Display<KylverState>, KylverState)> {
    let display = Display::new().expect("create Wayland display");
    let state = KylverState::new_with_theme_store(
        display.handle(),
        name.to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
        ThemeStore::load_from_paths(None, Some(theme_path.to_owned())),
    )?;
    Ok((display, state))
}

fn visible_window<'a>(
    windows: &'a [ReconciledWindow],
    id: WindowId,
    label: &str,
) -> &'a ReconciledWindow {
    windows.iter().find(|window| window.id == id).expect(label)
}

#[test]
fn workspace_slide_visible_windows_motion_gap_and_reduced_motion() {
    let tmp = std::env::temp_dir().join(format!("kylver-ws-slide-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).expect("create temp theme dir");
    let theme_path = tmp.join("theme.toml");
    std::fs::write(
        &theme_path,
        "[motion]\nanimations_enabled = true\nworkspace_slide_gap = 48.0\n",
    )
    .expect("write initial theme.toml");

    let (_display, mut state) = themed_state("kylver-ws-slide-test", &theme_path)
        .expect("init KylverState with custom theme");
    assert!(
        (state.reconciler.config().workspace_slide_gap - 48.0).abs() < 1e-4,
        "initial motion.workspace_slide_gap must sync into SpringConfig"
    );

    let (w1, w2) = populate_workspaces(&mut state);
    slide_to_second_workspace(&mut state, w1, w2);
    jump_to_first_section(&mut state, w1, w2);
    confirm_first_workspace(&mut state, w1, w2);
    state.dispatch(Action::SwitchWorkspace(2));
    reload_reduced_motion(&mut state, &theme_path, w1);

    let _ = std::fs::remove_dir_all(&tmp);
}

fn populate_workspaces(state: &mut KylverState) -> (WindowId, WindowId) {
    let w1 = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: w1 });
    settle(state, 80);

    // Switch to WS 2, add w2, settle, then switch back to WS 1 and settle.
    state.dispatch(Action::SwitchWorkspace(2));
    let w2 = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: w2 });
    settle(state, 100);
    state.dispatch(Action::SwitchWorkspace(1));
    settle(state, 100);
    assert!(!state.reconciler.is_workspace_sliding());
    (w1, w2)
}

fn slide_to_second_workspace(state: &mut KylverState, w1: WindowId, w2: WindowId) {
    let w1_rest_y = state.visual_pose(w1).expect("w1 rest pose").rect.y;
    let w2_desired_y = state.core.window(w2).expect("w2").desired_pose.rect.y;

    // Vertical slide WS 1 -> WS 2 with custom stride = 720 + 48 = 768.
    state.dispatch(Action::SwitchWorkspace(2));
    assert!(state.reconciler.is_workspace_sliding());
    let initial_vis = state.reconciler.visible_windows(&state.core);
    let vis_w1 = visible_window(&initial_vis, w1, "w1 outgoing");
    let vis_w2 = visible_window(&initial_vis, w2, "w2 incoming");
    assert!(vis_w1.outgoing && !vis_w1.in_overview);
    assert!(!vis_w2.outgoing && !vis_w2.in_overview);
    assert!(
        (vis_w2.pose.rect.y - (w2_desired_y + 768.0)).abs() < 1.0,
        "incoming workspace must start at +stride (720 + 48 = 768), got {}",
        vis_w2.pose.rect.y - w2_desired_y
    );

    // Step mid-flight and run update_window_decorations across both slots.
    let animating = state
        .reconciler
        .reconcile_with_animations(&state.core, 0.04, true);
    assert!(animating);
    let _ = state.update_window_decorations(0.04);
    let mid_vis = state.reconciler.visible_windows(&state.core);
    let mid_w1 = visible_window(&mid_vis, w1, "mid w1");
    let mid_w2 = visible_window(&mid_vis, w2, "mid w2");
    assert!(
        mid_w1.pose.rect.y < w1_rest_y,
        "outgoing WS 1 slides UP (-Y)"
    );
    assert!(
        mid_w2.pose.rect.y > w2_desired_y && mid_w2.pose.rect.y < w2_desired_y + 768.0,
        "incoming WS 2 slides UP toward target y"
    );

    // Settle to idle.
    settle(state, 120);
    assert!(!state.reconciler.is_workspace_sliding());
    let settled = state.reconciler.visible_windows(&state.core);
    assert_eq!(settled.len(), 1);
    assert_eq!(settled[0].id, w2);
}

fn jump_to_first_section(state: &mut KylverState, w1: WindowId, w2: WindowId) {
    state.dispatch(Action::OpenOverview);
    settle(state, 80);
    let scroll_y_ws2 = state.reconciler.overview_scroll_offset().1;
    state.dispatch(Action::OverviewJumpSection(-1));
    assert!(state.core.is_overview_active());
    assert_eq!(state.core.overview().selected, Some(w1));
    assert!(!state.reconciler.is_workspace_sliding());
    let _ = state
        .reconciler
        .reconcile_with_animations(&state.core, 0.04, true);
    let ov_vis = state.reconciler.visible_windows(&state.core);
    let ov_w2 = visible_window(&ov_vis, w2, "global ov w2");
    let ov_w1 = visible_window(&ov_vis, w1, "global ov w1");
    assert!(!ov_w2.outgoing && ov_w2.in_overview);
    assert!(!ov_w1.outgoing && ov_w1.in_overview);
    assert!(
        state.reconciler.overview_scroll_offset().1 < scroll_y_ws2,
        "jumping up to WS 1 must glide overview_scroll_y upward"
    );
}

fn confirm_first_workspace(state: &mut KylverState, w1: WindowId, w2: WindowId) {
    // Settle overview scroll on WS 1, then confirm w1 (WS 1) from origin WS 2 -> workspace slide!
    settle(state, 120);
    state.dispatch(Action::CloseOverview {
        mode: kylver_core::CloseOverviewMode::Confirm,
    });
    assert!(!state.core.is_overview_active());
    assert_eq!(state.core.active_workspace(), 1);
    assert!(state.reconciler.is_workspace_sliding());
    let confirm_vis = state.reconciler.visible_windows(&state.core);
    let confirm_w2 = visible_window(&confirm_vis, w2, "outgoing overview w2");
    let confirm_w1 = visible_window(&confirm_vis, w1, "incoming desktop w1");
    assert!(confirm_w2.outgoing && confirm_w2.in_overview);
    assert!(!confirm_w1.outgoing && !confirm_w1.in_overview);
    settle(state, 120);
}

fn reload_reduced_motion(state: &mut KylverState, theme_path: &Path, w1: WindowId) {
    std::fs::write(
        theme_path,
        "[motion]\nanimations_enabled = false\nworkspace_slide_gap = 96.0\n",
    )
    .expect("update theme.toml");
    let _ = state.reload_theme();
    assert!(
        (state.reconciler.config().workspace_slide_gap - 96.0).abs() < 1e-4,
        "reload_theme must sync updated motion.workspace_slide_gap into SpringConfig"
    );

    state.dispatch(Action::SwitchWorkspace(1));
    assert!(
        !state.reconciler.is_workspace_sliding(),
        "reduced-motion must snap workspace switch immediately without sliding"
    );
    let snapped = state.reconciler.visible_windows(&state.core);
    assert_eq!(snapped.len(), 1);
    assert_eq!(snapped[0].id, w1);
    assert!(!snapped[0].outgoing);
}

#[test]
fn window_gaps_startup_sync_and_live_theme_reload_reflows_tiled_windows() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let theme_path = tmp.path().join("theme.toml");
    std::fs::write(&theme_path, "[space]\ninner_gap = 4\nouter_gap = 8\n")
        .expect("write initial theme.toml");

    let (_display, mut state) = themed_state("kylver-window-gaps-test", &theme_path)
        .expect("init KylverState with custom window gaps");
    assert_eq!(state.core.inner_gap(), 4);
    assert_eq!(state.core.outer_gap(), 8);

    let w1 = state.core.allocate_window_id();
    let w2 = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: w1 });
    state.dispatch(Action::WindowAdded { id: w2 });

    let (left, right) = tiled_rects(&state, w1, w2);
    assert_left_tile(left, 8.0, 704.0);
    assert_eq!(right.x, left.x + left.width + 4.0);
    assert_eq!(right.x + right.width, 1272.0);

    reload_gapless_theme(&mut state, &theme_path);
    let (left, right) = tiled_rects(&state, w1, w2);
    assert_left_tile(left, 0.0, 720.0);
    assert_eq!(right.x, left.width);
    assert_eq!(left.width + right.width, 1280.0);

    // Out-of-bounds values clamp cleanly to 0..=64 and reflow live.
    std::fs::write(&theme_path, "[space]\ninner_gap = 200\nouter_gap = -10\n")
        .expect("write clamped theme.toml");
    let _ = state.reload_theme();
    assert_eq!(state.core.inner_gap(), 64);
    assert_eq!(state.core.outer_gap(), 0);
    let (left, right) = tiled_rects(&state, w1, w2);
    assert_eq!(left.x, 0.0);
    assert_eq!(right.x, left.width + 64.0);
    assert_eq!(right.x + right.width, 1280.0);
}

fn tiled_rects(state: &KylverState, w1: WindowId, w2: WindowId) -> (Rect, Rect) {
    let left = state.core.window(w1).expect("w1").desired_pose.rect;
    let right = state.core.window(w2).expect("w2").desired_pose.rect;
    (left, right)
}

fn assert_left_tile(left: Rect, margin: f32, height: f32) {
    assert_eq!(left.x, margin);
    assert_eq!(left.y, margin);
    assert_eq!(left.height, height);
}

fn reload_gapless_theme(state: &mut KylverState, theme_path: &Path) {
    // Live reload (same path as IPC ThemeCommand::Reload) to 0 px gapless tiling.
    state.needs_redraw = false;
    std::fs::write(theme_path, "[space]\ninner_gap = 0\nouter_gap = 0\n")
        .expect("write gapless theme.toml");
    let snap = state.reload_theme();
    assert_eq!(snap.tokens.space.inner_gap_px(), 0);
    assert_eq!(snap.tokens.space.outer_gap_px(), 0);
    assert_eq!(state.core.inner_gap(), 0);
    assert_eq!(state.core.outer_gap(), 0);
    assert!(state.needs_redraw);
}
