// SPDX-License-Identifier: MIT

use super::*;

fn assert_slide_order(visible: &[ReconciledWindow], outgoing: WindowId, incoming: WindowId) {
    assert_eq!(visible.len(), 2);
    assert_slot(&visible[0], outgoing, true);
    assert_slot(&visible[1], incoming, false);
}

fn assert_slot(window: &ReconciledWindow, id: WindowId, outgoing: bool) {
    assert_eq!(window.id, id);
    assert_eq!(window.outgoing, outgoing);
}

fn assert_snapped_entry(pose: &WindowPose, expected_y: f32) {
    assert_eq!(pose.scale, 1.0);
    assert_eq!(pose.opacity, 1.0);
    assert!((pose.rect.y - expected_y).abs() < 1e-3);
}

#[test]
fn workspace_slide_direction_single_stride_and_incoming_snap() {
    let mut state = CompositorState::new(Size::new(1000, 600));
    let w1 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    let w2 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
    let _ = reduce(&mut state, Action::SwitchWorkspace(5));
    let w5 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w5 });
    let _ = reduce(&mut state, Action::SwitchWorkspace(1));

    let cfg = SpringConfig::default();
    let stride = 600.0 + cfg.workspace_slide_gap;
    let mut reconciler = SpringReconciler::new(cfg);
    settle(&mut reconciler, &state);
    assert!(!reconciler.is_workspace_sliding());

    let w1_base_y = state.window(w1).expect("w1").desired_pose.rect.y;
    let w2_base_y = state.window(w2).expect("w2").desired_pose.rect.y;

    // 1 -> 2: WS 1 slides UP (0 -> -stride), WS 2 enters from BOTTOM (+stride -> 0) snapped!
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    assert!(reconciler.reconcile(&state, 0.0));
    assert!(reconciler.is_workspace_sliding());

    let vis_t0 = reconciler.visible_windows(&state);
    assert_slide_order(&vis_t0, w1, w2);
    // Incoming workspace windows spawn SNAPPED at full scale & opacity!
    assert_snapped_entry(&vis_t0[1].pose, w2_base_y + stride);

    // Advance one frame: w1 moves UP (< w1_base_y), w2 moves UP (< w2_base_y + stride).
    assert!(reconciler.reconcile(&state, 1.0 / 60.0));
    let p1_mid = reconciler.visual_pose(w1).expect("w1 mid");
    let p2_mid = reconciler.visual_pose(w2).expect("w2 mid");
    assert!(p1_mid.rect.y < w1_base_y);
    assert!(p2_mid.rect.y < w2_base_y + stride && p2_mid.rect.y > w2_base_y);

    // Settle completely -> outgoing WS 1 pruned, idle resumed.
    settle(&mut reconciler, &state);
    assert!(!reconciler.is_workspace_sliding());
    assert!(!reconciler.is_animating());
    assert!(reconciler.visual_pose(w1).is_none());
    let vis_done = reconciler.visible_windows(&state);
    assert_eq!(vis_done.len(), 1);
    assert_eq!(vis_done[0].id, w2);
    assert_eq!(vis_done[0].pose.rect.y, w2_base_y);

    // 2 -> 1: WS 2 slides DOWN (0 -> +stride), WS 1 enters from TOP (-stride -> 0).
    let _ = reduce(&mut state, Action::SwitchWorkspace(1));
    assert!(reconciler.reconcile(&state, 1.0 / 60.0));
    assert!(reconciler.visual_pose(w2).expect("w2 down").rect.y > w2_base_y);
    assert!(reconciler.visual_pose(w1).expect("w1 from top").rect.y < w1_base_y);
    settle(&mut reconciler, &state);

    // Direct jump 1 -> 5 uses a single viewport stride (NOT 4 * stride)!
    let w5_base_y = state.window(w5).expect("w5").desired_pose.rect.y;
    let _ = reduce(&mut state, Action::SwitchWorkspace(5));
    assert!(reconciler.reconcile(&state, 0.0));
    let w5_t0 = reconciler.visual_pose(w5).expect("w5 t0");
    assert!(
        (w5_t0.rect.y - (w5_base_y + stride)).abs() < 1e-3,
        "direct jump 1->5 must start exactly 1 stride away, got {}",
        w5_t0.rect.y - w5_base_y
    );
}

#[test]
fn workspace_slide_mid_flight_continuation_reversal_and_slot_cap() {
    let mut state = CompositorState::new(Size::new(1000, 600));
    let mut ids = Vec::new();
    for ws in 1..=5u32 {
        let _ = reduce(&mut state, Action::SwitchWorkspace(ws));
        let id = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id });
        ids.push(id);
    }
    let _ = reduce(&mut state, Action::SwitchWorkspace(1));

    let mut reconciler = SpringReconciler::new(SpringConfig::default());
    settle(&mut reconciler, &state);

    // Mid-flight continuation: 1 -> 2, advance 3 frames, then 2 -> 3 preserves momentum!
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    for _ in 0..3 {
        reconciler.reconcile(&state, 1.0 / 60.0);
    }
    let cam_before = reconciler
        .workspace_slide
        .as_ref()
        .expect("sliding")
        .camera_y;
    assert!(cam_before.value > 0.0 && cam_before.velocity > 0.0);

    let _ = reduce(&mut state, Action::SwitchWorkspace(3));
    reconciler.reconcile(&state, 0.0);
    let cam_after = reconciler
        .workspace_slide
        .as_ref()
        .expect("still sliding")
        .camera_y;
    assert_eq!(cam_after.value, cam_before.value);
    assert_eq!(cam_after.velocity, cam_before.velocity);

    // Mid-flight reversal: 3 -> 2 while still sliding retargets slot 1 smoothly.
    reconciler.reconcile(&state, 1.0 / 60.0);
    let cam_pre_rev = reconciler.workspace_slide.as_ref().expect("slide").camera_y;
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    reconciler.reconcile(&state, 0.0);
    let cam_post_rev = reconciler.workspace_slide.as_ref().expect("slide").camera_y;
    assert_eq!(cam_post_rev.value, cam_pre_rev.value);
    assert_eq!(cam_post_rev.velocity, cam_pre_rev.velocity);
    settle(&mut reconciler, &state);
    assert!(!reconciler.is_workspace_sliding());
    assert_eq!(reconciler.visible_windows(&state)[0].id, ids[1]);

    // Rapid burst across 5 workspaces enforces max 4 transition slots and settles cleanly.
    for ws in [1, 2, 3, 4, 5] {
        let _ = reduce(&mut state, Action::SwitchWorkspace(ws));
        reconciler.reconcile(&state, 1.0 / 60.0);
        if let Some(slide) = &reconciler.workspace_slide {
            assert!(
                slide.slots.len() <= MAX_TRANSITION_SLOTS,
                "slot count {} exceeded cap {}",
                slide.slots.len(),
                MAX_TRANSITION_SLOTS
            );
        }
    }
    settle(&mut reconciler, &state);
    assert!(!reconciler.is_workspace_sliding());
    assert_eq!(reconciler.visible_windows(&state).len(), 1);
    assert_eq!(reconciler.visible_windows(&state)[0].id, ids[4]);
}

#[test]
fn workspace_slide_excludes_outgoing_from_hit_test_and_handles_reduced_motion_and_resize() {
    let (mut state, w1, w2) = two_workspaces(Size::new(1000, 600));

    let mut reconciler = SpringReconciler::new(SpringConfig::default());
    settle(&mut reconciler, &state);

    // Switch 1 -> 2 and advance slightly so w1 occupies top half and w2 occupies bottom half.
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    reconciler.reconcile(&state, 1.0 / 60.0);
    reconciler.reconcile(&state, 1.0 / 60.0);

    let p1 = reconciler.visual_pose(w1).expect("w1");
    let p2 = reconciler.visual_pose(w2).expect("w2");

    // Clicking inside outgoing w1 (above w2) must NEVER hit w1!
    let probe_w1_y = (p1.rect.y + 40.0).max(5.0);
    if probe_w1_y < p2.rect.y {
        assert_ne!(
            reconciler.window_at(500.0, probe_w1_y).map(|(id, _, _)| id),
            Some(w1),
            "outgoing workspace window must never be hit-testable"
        );
    }
    // Clicking inside incoming active w2 hits w2 at its live composed coordinates!
    let probe_w2_y = p2.rect.y + 40.0;
    assert_eq!(
        reconciler.window_at(500.0, probe_w2_y).map(|(id, _, _)| id),
        Some(w2)
    );

    // Removing an outgoing window mid-slide prunes it immediately on next reconcile.
    let _ = reduce(&mut state, Action::WindowRemoved { id: w1 });
    reconciler.reconcile(&state, 1.0 / 60.0);
    assert!(reconciler.visual_pose(w1).is_none());
    assert!(
        reconciler
            .visible_windows(&state)
            .iter()
            .all(|w| w.id != w1)
    );

    // Output height change mid-slide snaps cleanly.
    assert!(reconciler.is_workspace_sliding());
    let _ = reduce(&mut state, Action::OutputResized(Size::new(1000, 720)));
    reconciler.reconcile(&state, 1.0 / 60.0);
    assert!(!reconciler.is_workspace_sliding());

    // Reduced motion (`animations_enabled = false`) snaps workspace switch immediately.
    let _ = reduce(&mut state, Action::SwitchWorkspace(1));
    let w3 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w3 });
    let animating = reconciler.reconcile_with_animations(&state, 1.0 / 60.0, false);
    assert!(!animating);
    assert!(!reconciler.is_workspace_sliding());
    assert_only_visible(&reconciler, &state, w3);
}

fn assert_only_visible(reconciler: &SpringReconciler, state: &CompositorState, w3: WindowId) {
    assert_eq!(reconciler.visible_windows(state).len(), 1);
    assert_eq!(reconciler.visible_windows(state)[0].id, w3);
}

#[test]
fn workspace_slide_mid_flight_direction_reversal_never_evicts_visible_slot() {
    let mut state = CompositorState::new(Size::new(1000, 600));
    let mut ids = Vec::new();
    for ws in 1..=4u32 {
        let _ = reduce(&mut state, Action::SwitchWorkspace(ws));
        let id = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id });
        ids.push(id);
    }
    let _ = reduce(&mut state, Action::SwitchWorkspace(1));

    let cfg = SpringConfig::default();
    let stride = 600.0 + cfg.workspace_slide_gap;
    let mut reconciler = SpringReconciler::new(cfg);
    settle(&mut reconciler, &state);

    // Case A: `1 -> 2 -> 3` until `camera_y > stride` (WS 1 is off-screen, WS 2 is visible),
    // then `3 -> 1` (reversal): visible WS 2 must NOT be evicted and WS 1 starts off-screen!
    slide_via_second_workspace(&mut reconciler, &mut state, 3, |y| y > stride + 20.0);
    let cam_y_a = reconciler
        .workspace_slide
        .as_ref()
        .expect("sliding in case A")
        .camera_y
        .value;
    assert!(
        cam_y_a > stride && cam_y_a < 2.0 * stride,
        "expected camera_y in (stride, 2*stride), got {cam_y_a}"
    );
    reverse_above_visible_slot(&mut reconciler, &mut state, 1, stride);

    // Case B: `1 -> 2 -> 4` until `0.5 * stride < camera_y < stride` (WS 2 visible),
    // then `4 -> 3` (new workspace entering from above): visible WS 2 must NOT be evicted
    // and WS 3 must start strictly off-screen (`offset_y <= -stride`)!
    slide_via_second_workspace(&mut reconciler, &mut state, 4, |y| {
        y > 0.6 * stride && y < stride
    });
    let cam_y_b = reconciler
        .workspace_slide
        .as_ref()
        .expect("sliding in case B")
        .camera_y
        .value;
    assert!(
        cam_y_b > 0.5 * stride && cam_y_b < stride,
        "expected camera_y in (0.5*stride, stride), got {cam_y_b}"
    );
    reverse_above_visible_slot(&mut reconciler, &mut state, 3, stride);
    assert_eq!(reconciler.visible_windows(&state)[0].id, ids[2]);
}

fn slide_via_second_workspace(
    reconciler: &mut SpringReconciler,
    state: &mut CompositorState,
    destination: u32,
    reached: impl Fn(f32) -> bool,
) {
    let _ = reduce(state, Action::SwitchWorkspace(2));
    reconciler.reconcile(state, 1.0 / 60.0);
    let _ = reduce(state, Action::SwitchWorkspace(destination));
    for _ in 0..60 {
        reconciler.reconcile(state, 1.0 / 60.0);
        if reconciler
            .workspace_slide
            .as_ref()
            .is_some_and(|s| reached(s.camera_y.value))
        {
            break;
        }
    }
}

fn reverse_above_visible_slot(
    reconciler: &mut SpringReconciler,
    state: &mut CompositorState,
    destination: u32,
    stride: f32,
) {
    let _ = reduce(state, Action::SwitchWorkspace(destination));
    reconciler.reconcile(state, 0.0);
    let slide = reconciler
        .workspace_slide
        .as_ref()
        .expect("still sliding after reversal");
    assert!(
        slide.slots.iter().any(|s| s.workspace == 2),
        "visible WS 2 must NOT be evicted on reversal to WS {destination}"
    );
    let offset = reconciler.slot_offset_y(destination);
    assert!(
        offset <= -stride + 1e-3,
        "WS {destination} must start strictly off-screen above (<= -{stride}), got {offset}"
    );
    settle(reconciler, state);
}

#[test]
fn visual_pose_ref_and_active_offset_match_visual_pose_idle_and_sliding() {
    let (mut state, w1, w2) = two_workspaces(Size::new(1000, 600));

    let mut reconciler = SpringReconciler::new(SpringConfig::default());
    assert_eq!(reconciler.visual_pose_ref(w1), None);
    assert_eq!(reconciler.active_workspace_offset_y(), 0.0);

    // Idle on WS 1: offset is (0, 0) and borrowed pose matches owned pose exactly.
    settle(&mut reconciler, &state);
    assert_eq!(reconciler.active_workspace_offset_y(), 0.0);
    let (pose_ref_idle, off_x_idle, off_y_idle) = reconciler.visual_pose_ref(w1).expect("w1 ref");
    assert_eq!((off_x_idle, off_y_idle), (0.0, 0.0));
    assert_eq!(
        *pose_ref_idle,
        reconciler.visual_pose(w1).expect("w1 owned")
    );

    // Mid-slide 1 -> 2: both outgoing (w1) and active (w2) offsets match `visual_pose`.
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    reconciler.reconcile(&state, 1.0 / 60.0);
    reconciler.reconcile(&state, 1.0 / 60.0);
    assert!(reconciler.is_workspace_sliding());

    let active_off = reconciler.active_workspace_offset_y();
    assert!(active_off > 0.0);

    let (p2_ref, p2_off_x, p2_off_y) = reconciler.visual_pose_ref(w2).expect("w2 ref");
    let p2_owned = reconciler.visual_pose(w2).expect("w2 owned");
    assert_eq!((p2_off_x, p2_off_y), (0.0, active_off));
    let mut p2_composed = p2_ref.clone();
    p2_composed.rect.x += p2_off_x;
    p2_composed.rect.y += p2_off_y;
    assert_eq!(p2_composed, p2_owned);

    let (p1_ref, p1_off_x, p1_off_y) = reconciler.visual_pose_ref(w1).expect("w1 ref");
    let p1_owned = reconciler.visual_pose(w1).expect("w1 owned");
    assert_eq!(p1_off_x, 0.0);
    assert!(p1_off_y < 0.0);
    let mut p1_composed = p1_ref.clone();
    p1_composed.rect.x += p1_off_x;
    p1_composed.rect.y += p1_off_y;
    assert_eq!(p1_composed, p1_owned);

    // After settling: outgoing pruned, active offset back to 0.
    settle(&mut reconciler, &state);
    assert_eq!(reconciler.active_workspace_offset_y(), 0.0);
    assert_eq!(reconciler.visual_pose_ref(w1), None);
    let (p2_final_ref, p2_final_off_x, p2_final_off_y) =
        reconciler.visual_pose_ref(w2).expect("w2 final ref");
    assert_eq!((p2_final_off_x, p2_final_off_y), (0.0, 0.0));
    assert_eq!(
        *p2_final_ref,
        reconciler.visual_pose(w2).expect("w2 final owned")
    );
}
