// SPDX-License-Identifier: MIT

use super::*;

use crate::{Anchor, LayoutEffects, LayoutEngine, LayoutEvent, LayoutInput, LayoutOutput};

struct HiddenAndSnapLayout {
    hidden_w2: bool,
    offset_x: f32,
}

impl LayoutEngine for HiddenAndSnapLayout {
    fn compute(&mut self, input: &LayoutInput) -> Result<LayoutOutput, String> {
        let mut out = LayoutOutput::new();
        for w in &input.windows {
            out.insert(
                w.id,
                WindowPose {
                    rect: Rect::new(self.offset_x, 0.0, 500.0, 500.0),
                    z_index: if w.id == WindowId(2) { 10 } else { 1 },
                    hidden: self.hidden_w2 && w.id == WindowId(2),
                    ..WindowPose::default()
                },
            );
        }
        Ok(out)
    }

    fn on_event(
        &mut self,
        _workspace: u32,
        event: &LayoutEvent,
        _input: &LayoutInput,
    ) -> Result<LayoutEffects, String> {
        if let LayoutEvent::GestureSwipe { dx, .. } = event {
            self.offset_x += dx;
            return Ok(LayoutEffects {
                handled: true,
                snap_springs: true,
                ..LayoutEffects::default()
            });
        }
        Ok(LayoutEffects::default())
    }
}

#[test]
fn reconciler_skips_hidden_windows_in_window_at_and_honors_snap_tiled_springs() {
    let mut state = CompositorState::new(Size::new(1000, 600));
    let mut engine = HiddenAndSnapLayout {
        hidden_w2: true,
        offset_x: 20.0,
    };
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let _ = crate::reduce_with_layout(
        &mut state,
        Action::WindowAdded { id: w1 },
        Some(&mut engine),
    );
    let _ = crate::reduce_with_layout(
        &mut state,
        Action::WindowAdded { id: w2 },
        Some(&mut engine),
    );

    let mut reconciler = SpringReconciler::new(SpringConfig::default());
    settle_with_limit(&mut reconciler, &state, 120);
    // w2 has higher z_index (10 > 1) but is hidden -> window_at must hit w1!
    assert_eq!(
        reconciler.window_at(100.0, 100.0).map(|(id, _, _)| id),
        Some(w1)
    );

    // Live gesture swipe requests snap_springs -> tiled window snaps 1:1 immediately.
    let _ = crate::reduce_with_layout(
        &mut state,
        Action::LayoutGesture {
            phase: crate::GesturePhase::Update,
            fingers: 3,
            dx: 140.0,
            dy: 0.0,
            vx: 0.0,
            vy: 0.0,
        },
        Some(&mut engine),
    );
    assert!(state.snap_tiled_springs());
    reconciler.reconcile(&state, 1.0 / 60.0);
    assert_eq!(reconciler.visual_pose(w1).expect("w1").rect.x, 160.0);
}

struct CustomPoseLayout {
    poses: BTreeMap<WindowId, WindowPose>,
}

impl LayoutEngine for CustomPoseLayout {
    fn compute(&mut self, input: &LayoutInput) -> Result<LayoutOutput, String> {
        let mut out = LayoutOutput::new();
        for w in &input.windows {
            if let Some(pose) = self.poses.get(&w.id) {
                out.insert(w.id, pose.clone());
            }
        }
        Ok(out)
    }
}

struct HitWindows {
    outgoing: WindowId,
    high: WindowId,
    tie_low: WindowId,
    tie_high: WindowId,
    hidden: WindowId,
    faded: WindowId,
    transformed: WindowId,
}

impl HitWindows {
    fn allocate(state: &mut CompositorState) -> Self {
        Self {
            outgoing: state.allocate_window_id(),
            high: state.allocate_window_id(),
            tie_low: state.allocate_window_id(),
            tie_high: state.allocate_window_id(),
            hidden: state.allocate_window_id(),
            faded: state.allocate_window_id(),
            transformed: state.allocate_window_id(),
        }
    }
    fn layout(&self) -> CustomPoseLayout {
        let mut poses = BTreeMap::new();
        poses.insert(
            self.outgoing,
            WindowPose {
                rect: Rect::new(0.0, 0.0, 1000.0, 600.0),
                z_index: 999,
                ..WindowPose::default()
            },
        );
        // Smaller high-z window with LOWER WindowId than the tie windows beneath it
        // (exercises skipping lower-key candidates once a higher-key hit is recorded).
        poses.insert(
            self.high,
            WindowPose {
                rect: Rect::new(100.0, 100.0, 100.0, 100.0),
                z_index: 20,
                ..WindowPose::default()
            },
        );
        // Two overlapping windows with identical z_index = 5: higher WindowId wins.
        poses.insert(
            self.tie_low,
            WindowPose {
                rect: Rect::new(50.0, 50.0, 300.0, 200.0),
                z_index: 5,
                ..WindowPose::default()
            },
        );
        poses.insert(
            self.tie_high,
            WindowPose {
                rect: Rect::new(150.0, 50.0, 200.0, 200.0),
                z_index: 5,
                ..WindowPose::default()
            },
        );
        self.add_overlays(&mut poses);
        CustomPoseLayout { poses }
    }
    fn add_overlays(&self, poses: &mut BTreeMap<WindowId, WindowPose>) {
        // Hidden window on top (z = 50): must be ignored.
        poses.insert(
            self.hidden,
            WindowPose {
                rect: Rect::new(0.0, 0.0, 500.0, 500.0),
                z_index: 50,
                hidden: true,
                ..WindowPose::default()
            },
        );
        // Faded-out window on top (z = 60, opacity = 0.01): must be ignored.
        poses.insert(
            self.faded,
            WindowPose {
                rect: Rect::new(0.0, 0.0, 500.0, 500.0),
                z_index: 60,
                opacity: 0.01,
                ..WindowPose::default()
            },
        );
        // Rotated, scaled, custom-anchored window in right half.
        poses.insert(
            self.transformed,
            WindowPose {
                rect: Rect::new(560.0, 120.0, 240.0, 160.0),
                scale: 0.85,
                anchor: Anchor { x: 0.25, y: 0.75 },
                rotation: 0.35,
                z_index: 10,
                ..WindowPose::default()
            },
        );
    }
    fn start_slide(&self, state: &mut CompositorState) -> SpringReconciler {
        let mut engine = self.layout();
        let _ = crate::reduce_with_layout(
            state,
            Action::WindowAdded { id: self.outgoing },
            Some(&mut engine),
        );
        let _ = crate::reduce_with_layout(state, Action::SwitchWorkspace(2), Some(&mut engine));
        for id in [
            self.high,
            self.tie_low,
            self.tie_high,
            self.hidden,
            self.faded,
            self.transformed,
        ] {
            let _ = crate::reduce_with_layout(state, Action::WindowAdded { id }, Some(&mut engine));
        }

        // Start settled on WS 1 so switching 1 -> 2 initiates a live slide.
        let _ = crate::reduce_with_layout(state, Action::SwitchWorkspace(1), Some(&mut engine));
        let mut reconciler = SpringReconciler::new(SpringConfig::default());
        settle(&mut reconciler, state);

        // Switch 1 -> 2 and advance 3 frames so WS 2 has a non-zero vertical slide offset_y.
        let _ = crate::reduce_with_layout(state, Action::SwitchWorkspace(2), Some(&mut engine));
        for _ in 0..3 {
            reconciler.reconcile(state, 1.0 / 60.0);
        }
        reconciler
    }
}

#[test]
fn window_at_z_order_id_tiebreak_rotation_scale_slide_and_filters() {
    let mut state = CompositorState::new(Size::new(1000, 600));
    let windows = HitWindows::allocate(&mut state);
    let reconciler = windows.start_slide(&mut state);
    assert!(reconciler.is_workspace_sliding());
    let slide_offset_y = reconciler.active_workspace_offset_y();
    assert!(
        slide_offset_y > 10.0,
        "expected positive active slide offset, got {slide_offset_y}"
    );

    // 1. Inside w_high_z_low_id (overlaps both tie windows, hidden, faded, outgoing):
    //    w_high_z_low_id (z=20) wins despite having a lower WindowId than w_tie_high_id.
    let hit_high = reconciler
        .window_at(160.0, 140.0 + slide_offset_y)
        .expect("should hit w_high_z_low_id");
    assert_local_hit(hit_high, windows.high, (60.0, 40.0));

    // 2. Overlap of w_tie_low_id and w_tie_high_id (both z=5), outside w_high_z_low_id:
    //    higher WindowId (w_tie_high_id) wins!
    let hit_tie_high = reconciler
        .window_at(250.0, 150.0 + slide_offset_y)
        .expect("should hit w_tie_high_id");
    assert_local_hit(hit_tie_high, windows.tie_high, (100.0, 100.0));

    // 3. Region covered ONLY by w_tie_low_id: falls through to w_tie_low_id.
    let hit_tie_low = reconciler
        .window_at(75.0, 150.0 + slide_offset_y)
        .expect("should hit w_tie_low_id");
    assert_local_hit(hit_tie_low, windows.tie_low, (25.0, 100.0));

    // 4. Region covered by outgoing w_out (near top of screen, above slid WS 2): must miss!
    assert_eq!(reconciler.window_at(20.0, 20.0), None);

    check_transformed_hits(&reconciler, windows.transformed, slide_offset_y);
}

fn assert_local_hit(hit: (WindowId, f32, f32), id: WindowId, (x, y): (f32, f32)) {
    assert_eq!(hit.0, id);
    assert!((hit.1 - x).abs() < 1e-3);
    assert!((hit.2 - y).abs() < 1e-3);
}

fn check_transformed_hits(
    reconciler: &SpringReconciler,
    w_transformed: WindowId,
    slide_offset_y: f32,
) {
    // 5. Rotated + scaled + anchored window under active workspace slide offset_y:
    //    must match shifted `visual_pose(w_transformed).hit_test_local(px, py)` exactly!
    let shifted_pose = reconciler
        .visual_pose(w_transformed)
        .expect("transformed pose");
    for &(px, py) in &[
        (640.0, 200.0 + slide_offset_y),
        (600.0, 230.0 + slide_offset_y),
        (740.0, 160.0 + slide_offset_y),
        (565.0, 125.0 + slide_offset_y),
        (850.0, 125.0 + slide_offset_y),
    ] {
        let expected = shifted_pose
            .hit_test_local(px, py)
            .map(|(lx, ly)| (w_transformed, lx, ly));
        let actual = reconciler.window_at(px, py);
        match (actual, expected) {
            (Some((aid, alx, aly)), Some((eid, elx, ely))) => {
                assert_eq!(aid, eid);
                assert!(
                    (alx - elx).abs() < 1e-4 && (aly - ely).abs() < 1e-4,
                    "mismatch at ({px}, {py}): actual=({alx}, {aly}), expected=({elx}, {ely})"
                );
            }
            (None, None) => {}
            (a, e) => panic!("hit mismatch at ({px}, {py}): actual={a:?}, expected={e:?}"),
        }
    }
}

#[test]
fn spring_reconciler_smoothly_interpolates_non_uniform_scale_and_3d_pose() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let w1 = state.allocate_window_id();
    let mut poses = BTreeMap::new();
    poses.insert(
        w1,
        WindowPose {
            rect: Rect::new(200.0, 120.0, 400.0, 300.0),
            ..WindowPose::default()
        },
    );
    let mut engine = CustomPoseLayout { poses };
    let _ = crate::reduce_with_layout(
        &mut state,
        Action::WindowAdded { id: w1 },
        Some(&mut engine),
    );
    let mut reconciler = SpringReconciler::new(SpringConfig::default());
    settle_with_limit(&mut reconciler, &state, 180);

    let target = WindowPose {
        rect: Rect::new(200.0, 120.0, 400.0, 300.0),
        scale_x: 1.3,
        scale_y: 0.7,
        rotate_x: 0.25,
        rotate_y: -0.45,
        perspective: 800.0,
        ..WindowPose::default()
    };
    engine.poses.insert(w1, target.clone());
    let _ = crate::reduce_with_layout(&mut state, Action::Relayout, Some(&mut engine));

    reconciler.reconcile(&state, 1.0 / 60.0);
    let mid = reconciler.visual_pose(w1).expect("mid pose");
    assert!(mid.scale_x > 1.0 && mid.scale_x < target.scale_x);
    assert!(mid.scale_y < 1.0 && mid.scale_y > target.scale_y);
    assert!(mid.rotate_x > 0.0 && mid.rotate_x < target.rotate_x);
    assert!(mid.rotate_y < 0.0 && mid.rotate_y > target.rotate_y);
    assert!(
        mid.perspective > target.perspective,
        "interpolating inv_perspective must start farther than target (never crossing near plane): {}",
        mid.perspective
    );
    assert!(mid.projected_aabb().is_some());

    settle_with_limit(&mut reconciler, &state, 240);
    let settled = reconciler.visual_pose(w1).expect("settled pose");
    assert_eq!(settled.scale_x, target.scale_x);
    assert_eq!(settled.scale_y, target.scale_y);
    assert_eq!(settled.rotate_x, target.rotate_x);
    assert_eq!(settled.rotate_y, target.rotate_y);
    assert_eq!(settled.perspective, target.perspective);
}
