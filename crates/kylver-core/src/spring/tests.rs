// SPDX-License-Identifier: MIT

use super::*;
use crate::{Action, CloseOverviewMode, Size, reduce};

mod hits;
mod overview;
mod revision;
mod slides;

fn add_pair(state: &mut CompositorState) -> (WindowId, WindowId) {
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let _ = reduce(state, Action::WindowAdded { id: w1 });
    let _ = reduce(state, Action::WindowAdded { id: w2 });
    (w1, w2)
}

fn two_workspaces(size: Size) -> (CompositorState, WindowId, WindowId) {
    let mut state = CompositorState::new(size);
    let w1 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    let w2 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
    let _ = reduce(&mut state, Action::SwitchWorkspace(1));
    (state, w1, w2)
}

fn settle_with_limit(reconciler: &mut SpringReconciler, state: &CompositorState, limit: usize) {
    for _ in 0..limit {
        if !reconciler.reconcile(state, 1.0 / 60.0) {
            break;
        }
    }
}

fn settle(reconciler: &mut SpringReconciler, state: &CompositorState) {
    settle_with_limit(reconciler, state, 240);
}

#[test]
fn critically_damped_spring_converges_monotonically_without_overshoot() {
    let mut spring = SpringScalar::new(0.0);
    let target = 200.0;
    let cfg = SpringConfig::default();

    let mut prev = spring.value;
    for _ in 0..120 {
        let still_going = spring.step(
            target,
            cfg.geometry_omega,
            1.0 / 120.0,
            cfg.position_epsilon,
            cfg.velocity_epsilon,
        );
        assert!(
            spring.value >= prev - 1e-4,
            "spring moved backward: {} -> {}",
            prev,
            spring.value
        );
        assert!(
            spring.value <= target + 1e-3,
            "critically damped spring overshot target: {}",
            spring.value
        );
        prev = spring.value;
        if !still_going {
            break;
        }
    }
    assert_eq!(spring.value, target);
    assert_eq!(spring.velocity, 0.0);
}

#[test]
fn keyboard_resize_springs_smoothly_and_settles_to_idle() {
    let mut state = CompositorState::new(Size::new(1000, 600));
    let (w1, _w2) = add_pair(&mut state);

    let mut reconciler = SpringReconciler::new(SpringConfig::default());
    // Settle initial spawn pop-in.
    settle_with_limit(&mut reconciler, &state, 100);
    assert!(!reconciler.is_animating());
    let before_w = reconciler.visual_pose(w1).expect("w1").rect.width;

    // Keyboard resize (+100px) should spring smoothly rather than teleporting on frame 1.
    let _ = reduce(&mut state, Action::ResizeFocused { dx: 100.0, dy: 0.0 });
    let target_w = state.window(w1).expect("w1").desired_pose.rect.width;

    assert!(reconciler.reconcile(&state, 1.0 / 60.0));
    let mid_w = reconciler.visual_pose(w1).expect("w1").rect.width;
    assert!(mid_w > before_w && mid_w < target_w);

    // Advances cleanly to settled idle state.
    settle_with_limit(&mut reconciler, &state, 120);
    assert!(!reconciler.is_animating());
    assert_eq!(reconciler.visual_pose(w1).expect("w1").rect.width, target_w);
}

#[test]
fn direct_drag_snaps_one_to_one_then_springs_into_swapped_slot_on_drop() {
    let mut state = CompositorState::new(Size::new(1000, 600));
    let (_w1, w2) = add_pair(&mut state);

    let mut reconciler = SpringReconciler::new(SpringConfig::default());
    for _ in 0..100 {
        reconciler.reconcile(&state, 1.0 / 60.0);
    }

    // Start dragging w2 onto w1: w2 snaps 1:1 with zero spring lag!
    let _ = reduce(
        &mut state,
        Action::BeginMove {
            window: w2,
            pointer: (700.0, 300.0),
        },
    );
    let _ = reduce(
        &mut state,
        Action::UpdateGrab {
            pointer: (200.0, 300.0),
        },
    );
    reconciler.reconcile(&state, 1.0 / 60.0);
    let desired_drag = state.window(w2).expect("w2").desired_pose.rect;
    let visual_drag = reconciler.visual_pose(w2).expect("w2").rect;
    assert_eq!(visual_drag, desired_drag);

    // Release drag to swap w2 <-> w1: both windows now spring smoothly to swapped slots!
    let _ = reduce(&mut state, Action::EndGrab);
    let active = reconciler.reconcile(&state, 1.0 / 60.0);
    assert!(active);
    let visual_after_drop = reconciler.visual_pose(w2).expect("w2").rect;
    let desired_after_drop = state.window(w2).expect("w2").desired_pose.rect;
    assert_ne!(visual_after_drop.x, desired_after_drop.x);

    settle_with_limit(&mut reconciler, &state, 120);
    assert!(!reconciler.is_animating());
    assert_eq!(
        reconciler.visual_pose(w2).expect("w2").rect,
        desired_after_drop
    );
}

#[test]
fn direct_tiled_resize_snaps_one_to_one_without_lag() {
    let mut state = CompositorState::new(Size::new(1000, 600));
    let (w1, w2) = add_pair(&mut state);

    let mut reconciler = SpringReconciler::new(SpringConfig::default());
    for _ in 0..100 {
        reconciler.reconcile(&state, 1.0 / 60.0);
    }

    let _ = reduce(
        &mut state,
        Action::BeginResize {
            window: w1,
            pointer: (400.0, 300.0),
            edges: None,
        },
    );
    let _ = reduce(
        &mut state,
        Action::UpdateGrab {
            pointer: (520.0, 300.0),
        },
    );
    reconciler.reconcile(&state, 1.0 / 60.0);

    assert_eq!(
        reconciler.visual_pose(w1).expect("w1").rect,
        state.window(w1).expect("w1").desired_pose.rect
    );
    assert_eq!(
        reconciler.visual_pose(w2).expect("w2").rect,
        state.window(w2).expect("w2").desired_pose.rect
    );
}

#[test]
fn visual_scale_and_is_scale_animating_track_scale_and_settling_frame() {
    let mut state = CompositorState::new(Size::new(1600, 900));
    let (w1, _w2) = add_pair(&mut state);

    let mut reconciler = SpringReconciler::new(SpringConfig::default());
    assert_eq!(reconciler.visual_scale(w1), None);
    assert!(!reconciler.is_scale_animating());

    assert_scale_frame(&mut reconciler, &state, w1, 0.0);
    check_spawn_settling(&mut reconciler, &state, w1);

    // Pure geometry resize must animate pose WITHOUT marking scale as animating.
    let _ = reduce(&mut state, Action::ResizeFocused { dx: 120.0, dy: 0.0 });
    assert!(reconciler.reconcile(&state, 1.0 / 60.0));
    assert!(reconciler.is_animating());
    assert!(!reconciler.is_scale_animating());

    // Overview zoom-in animates scale and transitions cleanly through its settling frame.
    let _ = reduce(&mut state, Action::OpenOverview);
    let overview_target_scale = state.window(w1).expect("w1").desired_pose.scale;
    assert!(overview_target_scale < 0.95);
    assert_scale_frame(&mut reconciler, &state, w1, 1.0 / 60.0);

    let mut settled_overview = false;
    for _ in 0..200 {
        let was_scale_anim = reconciler.is_scale_animating();
        reconciler.reconcile(&state, 1.0 / 60.0);
        if was_scale_anim && !reconciler.is_scale_animating() {
            settled_overview = true;
            assert_eq!(reconciler.visual_scale(w1), Some(overview_target_scale));
            break;
        }
    }
    assert!(settled_overview);
    assert!(!reconciler.is_scale_animating());
}

fn assert_scale_frame(
    reconciler: &mut SpringReconciler,
    state: &CompositorState,
    w1: WindowId,
    dt: f32,
) {
    assert!(reconciler.reconcile(state, dt));
    assert!(reconciler.is_scale_animating());
    assert_eq!(
        reconciler.visual_scale(w1),
        reconciler.visual_pose(w1).map(|p| p.scale)
    );
}

fn check_spawn_settling(reconciler: &mut SpringReconciler, state: &CompositorState, w1: WindowId) {
    // Advance until settled.
    let mut saw_settling_transition = false;
    for _ in 0..200 {
        let was_scale_anim = reconciler.is_scale_animating();
        let active = reconciler.reconcile(state, 1.0 / 60.0);
        if was_scale_anim && !reconciler.is_scale_animating() {
            saw_settling_transition = true;
            assert_eq!(reconciler.visual_scale(w1), Some(1.0));
        }
        if !active {
            break;
        }
    }
    assert!(saw_settling_transition);
    assert!(!reconciler.is_scale_animating());
    assert_eq!(reconciler.visual_scale(w1), Some(1.0));
}

#[test]
fn is_window_geometry_animating_tracks_geometry_separately_from_opacity_and_rest() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let w1 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });

    let mut reconciler = SpringReconciler::new(SpringConfig::default());
    // First step spawns w1 with scale 0.94 -> 1.0, so geometry is animating.
    reconciler.reconcile(&state, 1.0 / 60.0);
    assert!(
        reconciler.is_window_geometry_animating(w1),
        "spawning window with scale spring must report geometry animating"
    );

    // Once settled, geometry_animating clears to false.
    settle(&mut reconciler, &state);
    assert!(
        !reconciler.is_window_geometry_animating(w1),
        "settled window must not report geometry animating"
    );

    // Adding a second window animates w1's geometry toward its new tiled slot while both settle.
    let w2 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
    reconciler.reconcile(&state, 1.0 / 60.0);
    assert!(reconciler.is_window_geometry_animating(w1));
    assert!(reconciler.is_window_geometry_animating(w2));

    // Direct pointer move snap clears geometry_animating on the dragged window immediately.
    let _ = reduce(
        &mut state,
        Action::BeginMove {
            window: w1,
            pointer: (100.0, 100.0),
        },
    );
    reconciler.reconcile(&state, 1.0 / 60.0);
    assert!(
        !reconciler.is_window_geometry_animating(w1),
        "snapped 1:1 grabbed window must not report spring geometry animation"
    );
    let _ = reduce(&mut state, Action::EndGrab);

    // Pure opacity change with stationary rect/scale/rotation must NOT set geometry_animating.
    settle(&mut reconciler, &state);
    assert!(!reconciler.is_window_geometry_animating(w1));
    if let Some(anim) = reconciler.windows.get_mut(&w1) {
        anim.opacity.snap(0.2);
        anim.pose.opacity = 0.2;
    }
    reconciler.reconcile(&state, 1.0 / 60.0);
    assert!(
        reconciler.is_animating(),
        "opacity fade must still keep global reconciler animating"
    );
    assert!(
        !reconciler.is_window_geometry_animating(w1),
        "pure opacity fade without motion must keep geometry_animating == false"
    );
}

#[test]
fn snap_window_rect_snaps_geometry_and_preserves_pop_in_transition() {
    let mut state = CompositorState::new(Size::new(1600, 900));
    let id = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id });
    let initial = Rect::new(480.0, 230.0, 640.0, 440.0);
    let _ = reduce(&mut state, Action::SetFloatingRect { id, rect: initial });

    let mut reconciler = SpringReconciler::new(SpringConfig::default());
    reconciler.reconcile(&state, 0.0);
    let spawn_scale = reconciler.visual_pose(id).expect("spawn pose").scale;
    let spawn_opacity = reconciler.visual_pose(id).expect("spawn pose").opacity;
    assert!(spawn_scale < 1.0);
    assert_eq!(spawn_opacity, 0.0);

    let target_rect = Rect::new(80.0, 120.0, 720.0, 500.0);
    let _ = reduce(
        &mut state,
        Action::SetFloatingRect {
            id,
            rect: target_rect,
        },
    );
    let target_pose = state.window(id).expect("target").desired_pose.clone();
    let rev_before = reconciler.geometry_revision();
    assert!(reconciler.snap_window_rect(id, &target_pose));
    assert!(reconciler.geometry_revision() > rev_before);

    let snapped = reconciler.visual_pose(id).expect("snapped pose");
    assert_eq!(snapped.rect, target_rect);
    assert_eq!(snapped.scale, spawn_scale);
    assert_eq!(snapped.opacity, spawn_opacity);
    assert!(!reconciler.snap_window_rect(id, &target_pose));

    for _ in 0..10 {
        reconciler.reconcile(&state, 1.0 / 60.0);
        assert_eq!(
            reconciler.visual_pose(id).expect("tick pose").rect,
            target_rect
        );
    }

    settle(&mut reconciler, &state);
    assert!(!reconciler.is_window_geometry_animating(id));
}
