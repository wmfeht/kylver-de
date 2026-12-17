// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn overview_transition_uses_unified_overview_omega_without_curved_wobble() {
    let mut state = CompositorState::new(Size::new(1600, 900));
    let (w1, _w2) = add_pair(&mut state);

    // Choose distinct geometry_omega and visual_omega so unified overview_omega is verifiable.
    let cfg = SpringConfig {
        geometry_omega: 16.0,
        visual_omega: 48.0,
        overview_omega: 30.0,
        ..SpringConfig::default()
    };
    let mut reconciler = SpringReconciler::new(cfg);
    settle_with_limit(&mut reconciler, &state, 200);
    assert!(!reconciler.is_animating());

    let start_pose = reconciler.visual_pose(w1).expect("w1");
    let _ = reduce(&mut state, Action::OpenOverview);
    let target_pose = state.window(w1).expect("w1").desired_pose.clone();

    // Advance one frame: x, y, and scale must all cover the exact same normalized progress!
    assert!(reconciler.reconcile(&state, 1.0 / 60.0));
    let mid_pose = reconciler.visual_pose(w1).expect("w1");

    let dx = target_pose.rect.x - start_pose.rect.x;
    let ds = target_pose.scale - start_pose.scale;
    assert!(dx.abs() > 1.0 && ds.abs() > 0.05);
    let progress_x = (mid_pose.rect.x - start_pose.rect.x) / dx;
    let progress_s = (mid_pose.scale - start_pose.scale) / ds;
    assert!(
        (progress_x - progress_s).abs() < 1e-4,
        "x progress ({progress_x}) and scale progress ({progress_s}) must match under unified overview_omega"
    );
}

#[test]
fn global_overview_scroll_and_cross_workspace_exit_slide() {
    let (mut state, w1, w2) = two_workspaces(Size::new(1600, 900));

    let mut reconciler = SpringReconciler::new(SpringConfig::default());
    settle(&mut reconciler, &state);

    // Open overview on WS 1: BOTH w1 (WS 1) and w2 (WS 2) are visible simultaneously in global
    // overview, with scroll snapped to center WS 1!
    let _ = reduce(&mut state, Action::OpenOverview);
    assert!(reconciler.reconcile(&state, 1.0 / 60.0));
    let (_, scroll_y_ws1) = reconciler.overview_scroll_offset();
    assert!((scroll_y_ws1 - state.overview().camera_y).abs() < 1e-3);
    let vis_open = reconciler.visible_windows(&state);
    assert_eq!(vis_open.len(), 2);
    assert!(vis_open.iter().all(|w| !w.outgoing && w.in_overview));
    settle(&mut reconciler, &state);

    // Jump selection to WS 2 section: `overview_scroll_y` glides smoothly downward toward
    // WS 2's centered camera target (without starting a workspace slide inside overview).
    let _ = reduce(&mut state, Action::OverviewJumpSection(1));
    assert_eq!(state.overview().selected, Some(w2));
    let target_y_ws2 = state.overview().camera_y;
    assert!(target_y_ws2 > scroll_y_ws1 + 50.0);
    assert!(reconciler.reconcile(&state, 1.0 / 60.0));
    assert!(!reconciler.is_workspace_sliding());
    let (_, mid_scroll_y) = reconciler.overview_scroll_offset();
    assert!(mid_scroll_y > scroll_y_ws1 && mid_scroll_y < target_y_ws2);
    settle(&mut reconciler, &state);
    assert!((reconciler.overview_scroll_offset().1 - target_y_ws2).abs() < 1e-3);

    // Confirm w2 (on WS 2 while origin was WS 1) -> exits overview with a workspace slide from
    // WS 1 (`in_overview = true`) to WS 2 (`in_overview = false`, full scale `1.0`)!
    let _ = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        },
    );
    assert!(reconciler.reconcile(&state, 1.0 / 60.0));
    assert!(reconciler.is_workspace_sliding());
    let vis_confirm = reconciler.visible_windows(&state);
    assert_eq!(vis_confirm.len(), 2);
    assert_eq!(vis_confirm[0].id, w1);
    assert!(vis_confirm[0].outgoing && vis_confirm[0].in_overview);
    assert_incoming_desktop(&vis_confirm[1], w2);
}

fn assert_incoming_desktop(window: &ReconciledWindow, w2: WindowId) {
    assert_eq!(window.id, w2);
    assert!(!window.outgoing && !window.in_overview);
    assert_eq!(window.pose.scale, 1.0);
}

#[test]
fn stashed_window_pruned_from_desktop_and_reconciled_in_overview() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let mut reconciler = SpringReconciler::default();

    let (_w1, w2) = add_pair(&mut state);
    let _ = reconciler.reconcile_with_animations(&state, 0.0, false);

    let w2_rect = state.window(w2).expect("w2").desired_pose.rect;
    let w2_cx = w2_rect.x + w2_rect.width * 0.5;
    let w2_cy = w2_rect.y + w2_rect.height * 0.5;
    assert_eq!(
        reconciler.window_at(w2_cx, w2_cy).map(|(id, _, _)| id),
        Some(w2)
    );
    assert!(is_visible(&reconciler, &state, w2));

    // Stash w2: immediately excluded from visible_windows and pruned from window_at on the
    // very next reconcile (both non-slide and mid-workspace-slide!).
    let _ = reduce(&mut state, Action::StashWindow(w2));
    assert!(
        !is_visible(&reconciler, &state, w2),
        "stashed window must never appear in desktop visible_windows"
    );
    let _ = reconciler.reconcile(&state, 1.0 / 60.0);
    assert!(!is_visible(&reconciler, &state, w2));
    assert_ne!(
        reconciler.window_at(w2_cx, w2_cy).map(|(id, _, _)| id),
        Some(w2),
        "stashed window must never hit-test on normal desktop"
    );

    // Trigger a workspace slide (ws 1 -> ws 2) and ensure stashed w2 never leaks into slides.
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    let _ = reconciler.reconcile(&state, 1.0 / 60.0);
    assert!(reconciler.is_workspace_sliding());
    assert!(
        !is_visible(&reconciler, &state, w2),
        "stashed window must never appear during workspace slides"
    );

    // Open overview: stashed w2 MUST reconcile into visible_windows with its overview pose
    // and hit-test cleanly at its overview card center!
    let _ = reduce(&mut state, Action::SwitchWorkspace(1));
    let _ = reconciler.reconcile_with_animations(&state, 0.0, false);
    let _ = reduce(&mut state, Action::OpenOverview);
    settle_with_limit(&mut reconciler, &state, 120);
    let (card_cx, card_cy) = check_stashed_card(&reconciler, &state, w2);
    // Cancel overview -> stashed w2 is immediately pruned from desktop again.
    let _ = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Cancel,
        },
    );
    let _ = reconciler.reconcile(&state, 1.0 / 60.0);
    assert!(!is_visible(&reconciler, &state, w2));
    assert_ne!(
        reconciler.window_at(card_cx, card_cy).map(|(id, _, _)| id),
        Some(w2)
    );
}

fn check_stashed_card(
    reconciler: &SpringReconciler,
    state: &CompositorState,
    w2: WindowId,
) -> (f32, f32) {
    let ov_visible = reconciler.visible_windows(state);
    let w2_ov = ov_visible
        .iter()
        .find(|w| w.id == w2)
        .expect("stashed window must appear in overview visible_windows");
    assert!(w2_ov.in_overview);
    assert!(w2_ov.pose.opacity > 0.5);
    let (scroll_x, scroll_y) = reconciler.overview_scroll_offset();
    let w2_target = &state.window(w2).expect("w2").desired_pose;
    assert!((w2_ov.pose.rect.x - (w2_target.rect.x - scroll_x)).abs() < 1.0);
    assert!((w2_ov.pose.rect.y - (w2_target.rect.y - scroll_y)).abs() < 1.0);
    let card = state
        .overview()
        .cards
        .iter()
        .find(|c| c.window_id() == Some(w2))
        .expect("w2 overview card");
    let card_cx = card.visual_rect.x + card.visual_rect.width * 0.5 - scroll_x;
    let card_cy = card.visual_rect.y + card.visual_rect.height * 0.5 - scroll_y;
    assert_eq!(
        reconciler.window_at(card_cx, card_cy).map(|(id, _, _)| id),
        Some(w2),
        "stashed window must hit-test at its scrolled overview card center while overview is active"
    );
    (card_cx, card_cy)
}

fn add_terminal(state: &mut CompositorState, title: &str) -> WindowId {
    let id = state.allocate_window_id();
    let _ = reduce(state, Action::WindowAdded { id });
    let _ = reduce(
        state,
        Action::WindowMetadataChanged {
            id,
            app_id: "foot".to_owned(),
            title: title.to_owned(),
        },
    );
    id
}

#[test]
fn global_overview_reconciler_fades_in_off_workspace_and_stash_and_tracks_dual_scroll_springs() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let w1 = add_terminal(&mut state, "Term 1");
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    let w2 = add_terminal(&mut state, "Term 2");
    let w_stash = add_terminal(&mut state, "Term Stash");
    let _ = reduce(&mut state, Action::StashWindow(w_stash));

    // Settle desktop on origin WS 2 (w2 live at desktop pose, w1/w_stash not tracked).
    let mut reconciler = SpringReconciler::new(SpringConfig::default());
    settle(&mut reconciler, &state);
    let w2_desktop_before = reconciler.visual_pose(w2).expect("w2 desktop");
    assert!(reconciler.visual_pose(w1).is_none());
    assert!(reconciler.visual_pose(w_stash).is_none());

    // Open overview on WS 2: scroll_y snaps immediately to WS 2's camera_y (non-zero!),
    // w2 starts continuously at its desktop screen position (zero frame-0 jump!), while
    // off-workspace w1 and stashed w_stash spawn ALREADY at target (rect, scale) fading in!
    let _ = reduce(&mut state, Action::OpenOverview);
    let initial_cam_y = state.overview().camera_y;
    assert!(initial_cam_y.abs() > 10.0);
    assert!(reconciler.reconcile(&state, 0.0));
    assert_eq!(reconciler.overview_scroll_offset(), (0.0, initial_cam_y));

    let w2_t0 = reconciler.visual_pose(w2).expect("w2 t0");
    assert!(
        (w2_t0.rect.x - w2_desktop_before.rect.x).abs() < 1e-3
            && (w2_t0.rect.y - w2_desktop_before.rect.y).abs() < 1e-3
            && (w2_t0.scale - 1.0).abs() < 1e-3,
        "origin_workspace window must start continuously from desktop pose without jump"
    );

    check_fade_in(&reconciler, &state, w1, w_stash);
    // Settle overview: all 3 windows visible across WS 1, WS 2, and STASH.
    settle(&mut reconciler, &state);
    assert_eq!(reconciler.visible_windows(&state).len(), 3);
    assert!(reconciler.visual_pose(w1).expect("w1").opacity > 0.9);
    assert!(reconciler.visual_pose(w_stash).expect("ws").opacity > 0.9);

    check_filter_scroll(&mut reconciler, &mut state);
    // PullToCurrent on w1 (from WS 1 into origin WS 2) keeps w1 springing smoothly from its
    // overview screen position into WS 2 slot 0 (no teleport!).
    let _ = reduce(&mut state, Action::OverviewSelectWindow(w1));
    let w1_ov_screen = reconciler.visual_pose(w1).expect("w1 ov screen");
    let _ = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::PullToCurrent,
        },
    );
    assert!(reconciler.reconcile(&state, 0.0));
    assert_eq!(reconciler.overview_scroll_offset(), (0.0, 0.0));
    let w1_exit_t0 = reconciler.visual_pose(w1).expect("w1 exit t0");
    assert!(
        (w1_exit_t0.rect.x - w1_ov_screen.rect.x).abs() < 1e-3
            && (w1_exit_t0.rect.y - w1_ov_screen.rect.y).abs() < 1e-3,
        "closing overview via PullToCurrent must keep pulled window continuous on frame 0"
    );
    settle(&mut reconciler, &state);
    assert_eq!(reconciler.visible_windows(&state).len(), 2);
}

fn check_fade_in(
    reconciler: &SpringReconciler,
    state: &CompositorState,
    w1: WindowId,
    w_stash: WindowId,
) {
    let initial_cam_y = state.overview().camera_y;
    let w1_target = &state.window(w1).expect("w1").desired_pose;
    let w1_t0 = reconciler.visual_pose(w1).expect("w1 t0");
    assert!(
        (w1_t0.rect.x - w1_target.rect.x).abs() < 1e-3
            && (w1_t0.rect.y - (w1_target.rect.y - initial_cam_y)).abs() < 1e-3
            && (w1_t0.scale - w1_target.scale).abs() < 1e-4,
        "off-workspace window must spawn directly at its target square (rect, scale)"
    );
    assert_eq!(w1_t0.opacity, 0.0);

    let ws_target = &state.window(w_stash).expect("w_stash").desired_pose;
    let ws_t0 = reconciler.visual_pose(w_stash).expect("w_stash t0");
    assert!((ws_t0.scale - ws_target.scale).abs() < 1e-4);
    assert_eq!(ws_t0.opacity, 0.0);
}

fn check_filter_scroll(reconciler: &mut SpringReconciler, state: &mut CompositorState) {
    // Filter to "foot": camera_x changes (centered row) and camera_y -> 0.0; both scroll
    // springs glide smoothly when animations_enabled == true!
    let _ = reduce(state, Action::OverviewSetFilter("foot".to_owned()));
    let target_fx = state.overview().camera_x;
    let prev_sx = reconciler.overview_scroll_offset().0;
    let prev_sy = reconciler.overview_scroll_offset().1;
    assert!(reconciler.reconcile(state, 1.0 / 60.0));
    let (mid_sx, mid_sy) = reconciler.overview_scroll_offset();
    assert!(
        (mid_sx - prev_sx).abs() > 1.0 && (mid_sx - target_fx).abs() > 1.0,
        "overview_scroll_x must spring smoothly toward filtered camera_x"
    );
    assert!(
        (mid_sy - prev_sy).abs() > 1.0 && mid_sy.abs() > 1.0,
        "overview_scroll_y must spring smoothly back toward 0.0"
    );

    check_scroll_snap(reconciler, state, target_fx);
}

fn check_scroll_snap(reconciler: &mut SpringReconciler, state: &CompositorState, target_fx: f32) {
    // Reduced motion snaps both scroll springs immediately.
    assert!(!reconciler.reconcile_with_animations(state, 1.0 / 60.0, false));
    assert_eq!(reconciler.overview_scroll_offset(), (target_fx, 0.0));
}

#[test]
fn overview_visual_pose_ref_mid_slide_entry_and_mid_scroll_exit_velocity_continuity() {
    let (mut state, _w1, w2) = two_workspaces(Size::new(1280, 720));

    let mut reconciler = SpringReconciler::new(SpringConfig::default());
    settle(&mut reconciler, &state);

    // 1. Mid-WorkspaceSlide entry into overview must fold `slot_offset_y(origin_ws)` so w2 has
    //    zero 1-frame position jump on overview open!
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    reconciler.reconcile(&state, 1.0 / 60.0);
    reconciler.reconcile(&state, 1.0 / 60.0);
    assert!(reconciler.is_workspace_sliding());
    let pre_slide_offset = reconciler.active_workspace_offset_y();
    assert!(pre_slide_offset > 50.0);
    let w2_pre_open = reconciler.visual_pose(w2).expect("w2 mid-slide");

    let _ = reduce(&mut state, Action::OpenOverview);
    reconciler.reconcile(&state, 0.0);
    assert!(!reconciler.is_workspace_sliding());
    let w2_post_open = reconciler.visual_pose(w2).expect("w2 open frame 0");
    assert!(
        (w2_post_open.rect.x - w2_pre_open.rect.x).abs() < 1e-3
            && (w2_post_open.rect.y - w2_pre_open.rect.y).abs() < 1e-3,
        "opening overview mid-WorkspaceSlide must preserve exact frame-0 screen position ({:?} vs {:?})",
        w2_pre_open.rect,
        w2_post_open.rect
    );

    // 2. `visual_pose_ref` returns `(-overview_scroll_x, -overview_scroll_y)` matching
    //    `visual_pose` identically!
    settle(&mut reconciler, &state);
    let (sx, sy) = reconciler.overview_scroll_offset();
    assert!(sy.abs() > 10.0);
    let (w2_ref, off_x, off_y) = reconciler.visual_pose_ref(w2).expect("w2 ref in ov");
    let w2_owned = reconciler.visual_pose(w2).expect("w2 owned in ov");
    assert_eq!((off_x, off_y), (-sx, -sy));
    assert!((w2_ref.rect.x + off_x - w2_owned.rect.x).abs() < 1e-4);
    assert!((w2_ref.rect.y + off_y - w2_owned.rect.y).abs() < 1e-4);

    // 3. C¹ velocity continuity when exiting overview mid-scroll: subtracting
    //    `overview_scroll_{x,y}.velocity` preserves screen-space velocity on frame 0 of exit!
    let _ = reduce(&mut state, Action::OverviewJumpSection(-1));
    reconciler.reconcile(&state, 1.0 / 60.0);
    reconciler.reconcile(&state, 1.0 / 60.0);
    let scroll_vy = reconciler.overview_scroll_y.velocity;
    assert!(
        scroll_vy.abs() > 100.0,
        "expected substantial scroll velocity mid-glide, got {scroll_vy}"
    );
    let w2_anim_vy_before = reconciler.windows.get(&w2).expect("w2 anim").y.velocity;
    let expected_screen_vy = w2_anim_vy_before - scroll_vy;

    let _ = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Cancel,
        },
    );
    reconciler.reconcile(&state, 0.0);
    let w2_anim_vy_after = reconciler
        .windows
        .get(&w2)
        .expect("w2 anim after")
        .y
        .velocity;
    assert!(
        (w2_anim_vy_after - expected_screen_vy).abs() < 1e-3,
        "exiting overview mid-scroll must preserve C¹ screen velocity ({w2_anim_vy_after} vs {expected_screen_vy})"
    );
}

fn is_visible(reconciler: &SpringReconciler, state: &CompositorState, id: WindowId) -> bool {
    reconciler.visible_windows(state).iter().any(|w| w.id == id)
}
