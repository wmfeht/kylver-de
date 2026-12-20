// SPDX-License-Identifier: MIT

use super::*;

use crate::{LayoutEngine, LayoutInput, LayoutOutput, TabEntrySpec, TabPosition, TabStripSpec};

#[test]
fn geometry_revision_tracks_all_changes_and_stays_constant_when_idle() {
    let mut state = CompositorState::new(Size::new(1200, 700));
    let mut reconciler = SpringReconciler::new(SpringConfig::default());
    assert_eq!(reconciler.geometry_revision(), 0);

    assert!(!reconciler.reconcile(&state, 1.0 / 60.0));
    assert_idle_revision(&mut reconciler, &state, 0);

    // 1. Spawn bumps on frame 1, every animation step, AND the final settling frame.
    let (w1, w2) = add_pair(&mut state);

    check_animation_revisions(&mut reconciler, &state, "spawn");
    // Repeated idle calls MUST keep geometry_revision strictly constant.
    let idle_rev = reconciler.geometry_revision();
    for _ in 0..10 {
        assert_idle_revision(&mut reconciler, &state, idle_rev);
    }
    assert!(!reconciler.reconcile(&state, 0.0));
    assert_eq!(reconciler.geometry_revision(), idle_rev);
    assert_reduced_revision(&mut reconciler, &state, idle_rev);

    // 2. Resize bumps during motion and on final settling step, then stops while idle.
    let _ = reduce(&mut state, Action::ResizeFocused { dx: 90.0, dy: 0.0 });
    check_animation_revisions(&mut reconciler, &state, "resize");
    let after_resize_rev = reconciler.geometry_revision();
    assert_idle_revision(&mut reconciler, &state, after_resize_rev);

    check_overview_revisions(&mut reconciler, &mut state, after_resize_rev);
    // 4. Window close bumps geometry_revision and settles to constant idle.
    let _ = reduce(&mut state, Action::WindowRemoved { id: w2 });
    let rev_before_close = reconciler.geometry_revision();
    reconciler.reconcile(&state, 1.0 / 60.0);
    assert!(reconciler.geometry_revision() > rev_before_close);
    settle(&mut reconciler, &state);
    let after_close_rev = reconciler.geometry_revision();
    assert_idle_revision(&mut reconciler, &state, after_close_rev);

    // 5. Workspace slide start, every slide step, AND slide settling frame (Some -> None)
    //    must bump geometry_revision, followed by strictly constant idle.
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    let w3 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w3 });

    check_slide_revisions(&mut reconciler, &state);
    let after_slide_rev = reconciler.geometry_revision();
    for _ in 0..5 {
        assert_idle_revision(&mut reconciler, &state, after_slide_rev);
    }

    // 6. Reduced-motion snap (`animations_enabled = false`) bumps on change and stays constant when idle.
    let _ = reduce(&mut state, Action::SwitchWorkspace(1));
    assert!(!reconciler.reconcile_with_animations(&state, 1.0 / 60.0, false));
    let after_rm_switch = reconciler.geometry_revision();
    assert!(after_rm_switch > after_slide_rev);
    assert_reduced_revision(&mut reconciler, &state, after_rm_switch);

    // 7. Empty-desktop overview toggle still bumps geometry_revision once without animating.
    let _ = reduce(&mut state, Action::WindowRemoved { id: w1 });
    let _ = reduce(&mut state, Action::WindowRemoved { id: w3 });
    let _ = reduce(&mut state, Action::SwitchWorkspace(3));
    settle(&mut reconciler, &state);
    let empty_ws_rev = reconciler.geometry_revision();
    let _ = reduce(&mut state, Action::OpenOverview);
    assert_idle_revision(&mut reconciler, &state, empty_ws_rev + 1);
    assert_idle_revision(&mut reconciler, &state, empty_ws_rev + 1);
}

fn assert_idle_revision(reconciler: &mut SpringReconciler, state: &CompositorState, expected: u64) {
    assert!(!reconciler.reconcile(state, 1.0 / 60.0));
    assert_eq!(reconciler.geometry_revision(), expected);
}

fn assert_reduced_revision(
    reconciler: &mut SpringReconciler,
    state: &CompositorState,
    expected: u64,
) {
    assert!(!reconciler.reconcile_with_animations(state, 1.0 / 60.0, false));
    assert_eq!(reconciler.geometry_revision(), expected);
}

fn check_animation_revisions(
    reconciler: &mut SpringReconciler,
    state: &CompositorState,
    phase: &str,
) {
    let mut saw_settle = false;
    let mut prev_rev = reconciler.geometry_revision();
    for _ in 0..200 {
        let was_anim = reconciler.is_animating();
        let active = reconciler.reconcile(state, 1.0 / 60.0);
        let rev = reconciler.geometry_revision();
        assert!(
            rev > prev_rev,
            "{phase}: geometry_revision must bump on every active/settling frame (was_anim={was_anim}, active={active})"
        );
        prev_rev = rev;
        if was_anim && !active {
            saw_settle = true;
            break;
        }
    }
    assert!(saw_settle);
}

fn check_overview_revisions(
    reconciler: &mut SpringReconciler,
    state: &mut CompositorState,
    after_resize_rev: u64,
) {
    // 3. Overview toggle open & close bumps geometry_revision and returns to constant idle.
    let _ = reduce(state, Action::OpenOverview);
    assert!(reconciler.reconcile(state, 1.0 / 60.0));
    assert!(reconciler.geometry_revision() > after_resize_rev);
    settle(reconciler, state);
    let ov_idle_rev = reconciler.geometry_revision();
    assert!(!reconciler.reconcile(state, 1.0 / 60.0));
    assert_eq!(reconciler.geometry_revision(), ov_idle_rev);

    let _ = reduce(
        state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        },
    );
    assert!(reconciler.reconcile(state, 1.0 / 60.0));
    assert!(reconciler.geometry_revision() > ov_idle_rev);
    settle(reconciler, state);
    let closed_ov_rev = reconciler.geometry_revision();
    assert!(!reconciler.reconcile(state, 1.0 / 60.0));
    assert_eq!(reconciler.geometry_revision(), closed_ov_rev);
}

fn check_slide_revisions(reconciler: &mut SpringReconciler, state: &CompositorState) {
    let mut saw_slide_settle = false;
    let mut prev_rev = reconciler.geometry_revision();
    for _ in 0..240 {
        let was_sliding = reconciler.is_workspace_sliding();
        let active = reconciler.reconcile(state, 1.0 / 60.0);
        let now_sliding = reconciler.is_workspace_sliding();
        let rev = reconciler.geometry_revision();
        assert!(
            rev > prev_rev,
            "workspace slide start/step/settle must bump geometry_revision (was_sliding={was_sliding}, now_sliding={now_sliding})"
        );
        prev_rev = rev;
        if was_sliding && !now_sliding {
            saw_slide_settle = true;
        }
        if !active {
            break;
        }
    }
    assert!(saw_slide_settle);
}

struct TabUpdateLayout {
    active_tab: usize,
    z_index: i32,
}

impl LayoutEngine for TabUpdateLayout {
    fn compute(&mut self, input: &LayoutInput) -> Result<LayoutOutput, String> {
        let mut out = LayoutOutput::new();
        for w in &input.windows {
            out.insert(
                w.id,
                WindowPose {
                    rect: Rect::new(0.0, 0.0, 800.0, 600.0),
                    z_index: self.z_index,
                    tab_strip: Some(TabStripSpec {
                        position: TabPosition::Top,
                        place_within_column: false,
                        tabs: vec![
                            TabEntrySpec {
                                id: w.id,
                                active: self.active_tab == 0,
                                urgent: false,
                            },
                            TabEntrySpec {
                                id: WindowId(99),
                                active: self.active_tab == 1,
                                urgent: false,
                            },
                        ],
                    }),
                    ..WindowPose::default()
                },
            );
        }
        Ok(out)
    }
}

#[test]
fn geometry_revision_bumps_on_non_animated_pose_attribute_changes() {
    let mut state = CompositorState::new(Size::new(800, 600));
    let mut engine = TabUpdateLayout {
        active_tab: 0,
        z_index: 1,
    };
    let w1 = state.allocate_window_id();
    let _ = crate::reduce_with_layout(
        &mut state,
        Action::WindowAdded { id: w1 },
        Some(&mut engine),
    );

    let mut reconciler = SpringReconciler::new(SpringConfig::default());
    settle(&mut reconciler, &state);
    let settled_rev = reconciler.geometry_revision();
    assert_idle_revision(&mut reconciler, &state, settled_rev);

    // Update only `tab_strip` without moving rect: geometry_revision must bump once!
    engine.active_tab = 1;
    let _ = crate::reduce_with_layout(&mut state, Action::Relayout, Some(&mut engine));
    assert_idle_revision(&mut reconciler, &state, settled_rev + 1);
    assert!(
        reconciler
            .visual_pose_ref(w1)
            .expect("w1")
            .0
            .tab_strip
            .as_ref()
            .expect("tab strip")
            .tabs[1]
            .active
    );
    // Subsequent idle call does not bump.
    assert_idle_revision(&mut reconciler, &state, settled_rev + 1);

    // Update only `z_index` without moving rect: geometry_revision must bump once!
    engine.z_index = 10;
    let _ = crate::reduce_with_layout(&mut state, Action::Relayout, Some(&mut engine));
    assert_idle_revision(&mut reconciler, &state, settled_rev + 2);
    assert_idle_revision(&mut reconciler, &state, settled_rev + 2);
}
