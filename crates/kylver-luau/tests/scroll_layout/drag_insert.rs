// SPDX-License-Identifier: MIT

use super::*;

fn stack_column(count: u64) -> Layout {
    let mut layout = Layout::scroll();
    assert!(count >= 1);
    layout.add(1);
    for id in 2..=count {
        layout.add(id);
        layout.command("consume_or_expel_left");
    }
    layout
}

fn boundary_point(upper: Rect, lower: Rect) -> (f32, f32) {
    let x = upper.x + upper.width * 0.5;
    let y = (upper.y + upper.height + lower.y) * 0.5;
    (x, y)
}

fn drag_to(
    layout: &mut Layout,
    window: u64,
    dest: (f32, f32),
) -> (Vec<Effect>, Vec<Effect>, Vec<Effect>) {
    let r = layout.rect(window);
    let begin = layout.apply(Action::BeginMove {
        window: WindowId(window),
        pointer: (r.x + r.width * 0.5, r.y + r.height * 0.5),
    });
    let update = layout.apply(Action::UpdateGrab { pointer: dest });
    let end = layout.apply(Action::EndGrab);
    (begin, update, end)
}

fn hover_at(layout: &mut Layout, window: u64, dest: (f32, f32)) -> (Vec<Effect>, Vec<Effect>) {
    let r = layout.rect(window);
    let begin = layout.apply(Action::BeginMove {
        window: WindowId(window),
        pointer: (r.x + r.width * 0.5, r.y + r.height * 0.5),
    });
    let update = layout.apply(Action::UpdateGrab { pointer: dest });
    (begin, update)
}

fn assert_stacked_order(layout: &Layout, ids: &[u64]) {
    let expected_x = layout.rect(ids[0]).x;
    for pair in ids.windows(2) {
        let upper = layout.rect(pair[0]);
        let lower = layout.rect(pair[1]);
        assert_eq!(
            lower.x, expected_x,
            "window {} must share column x with window {}",
            pair[1], pair[0]
        );
        assert!(
            upper.y + upper.height <= lower.y,
            "window {} ({upper:?}) must sit above window {} ({lower:?})",
            pair[0],
            pair[1]
        );
    }
}

fn has_configure_window(effects: &[Effect]) -> bool {
    effects
        .iter()
        .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
}

fn computed_rect(layout: &mut Layout, window: u64) -> Rect {
    let poses = layout
        .reg
        .compute(&layout.state.layout_input_for_workspace(1))
        .expect("scroll layout compute must succeed");
    poses[&WindowId(window)].rect
}

#[test]
fn drop_between_two_stacked_windows_previews_slot_and_inserts_in_middle() {
    let mut layout = stack_column(2);
    layout.add(3);
    let r1_before = layout.rect(1);
    let r2_before = layout.rect(2);
    let r3_before = layout.rect(3);
    let seam = boundary_point(r1_before, r2_before);
    let start_ptr = (
        r3_before.x + r3_before.width * 0.5,
        r3_before.y + r3_before.height * 0.5,
    );

    let (begin_fx, update_fx) = hover_at(&mut layout, 3, seam);
    assert!(!has_configure_window(&begin_fx));
    assert!(!has_configure_window(&update_fx));
    assert_eq!(
        layout.state.drop_preview(),
        None,
        "scroll live layout-shift preview must keep drop_preview suppressed"
    );

    let r1_preview = layout.rect(1);
    let r2_preview = layout.rect(2);
    let r3_drag_pose = layout.pose(3);
    assert_eq!(r1_preview.x, r1_before.x);
    assert_eq!(r2_preview.x, r2_before.x);
    assert_eq!(
        r3_drag_pose.rect,
        Rect::new(
            r3_before.x + (seam.0 - start_ptr.0),
            r3_before.y + (seam.1 - start_ptr.1),
            r3_before.width,
            r3_before.height,
        ),
        "grabbed window pose must follow the pointer delta during move grab"
    );
    assert!(!r3_drag_pose.hidden && r3_drag_pose.opacity < 1.0);
    let r3_slot = computed_rect(&mut layout, 3);
    assert_eq!(r3_slot.x, r1_preview.x);
    assert_eq!(r3_slot.width, r1_preview.width);
    assert!(
        r1_preview.height < r1_before.height,
        "upper window must shrink for middle slot preview (before={r1_before:?}, preview={r1_preview:?})"
    );
    assert!(
        r2_preview.y > r2_before.y && r2_preview.height < r2_before.height,
        "lower window must shift down for middle slot preview (before={r2_before:?}, preview={r2_preview:?})"
    );
    assert!(
        r1_preview.y + r1_preview.height <= r3_slot.y && r3_slot.y + r3_slot.height <= r2_preview.y,
        "ScrollLayout.compute must place dragged window slot inside the opened gap (r1={r1_preview:?}, slot={r3_slot:?}, r2={r2_preview:?})"
    );
    let gap_between_preview = r2_preview.y - (r1_preview.y + r1_preview.height);
    assert!(
        gap_between_preview > 200.0,
        "live preview must open a visible slot between stacked windows (gap={gap_between_preview})"
    );
    assert_eq!(
        layout.order(1),
        [1, 2, 3].map(WindowId),
        "real column order must stay untouched until EndGrab"
    );

    let end_fx = layout.apply(Action::EndGrab);
    assert!(has_configure_window(&end_fx));
    assert_eq!(layout.order(1), [1, 3, 2].map(WindowId));
    assert_stacked_order(&layout, &[1, 3, 2]);
}

#[test]
fn drop_between_windows_in_three_window_stack_and_from_left_column() {
    let mut upper_case = stack_column(3);
    upper_case.add(4);
    let seam_1_2 = boundary_point(upper_case.rect(1), upper_case.rect(2));
    drag_to(&mut upper_case, 4, seam_1_2);
    assert_eq!(upper_case.order(1), [1, 4, 2, 3].map(WindowId));
    assert_stacked_order(&upper_case, &[1, 4, 2, 3]);

    let mut lower_case = stack_column(3);
    lower_case.add(4);
    let seam_2_3 = boundary_point(lower_case.rect(2), lower_case.rect(3));
    drag_to(&mut lower_case, 4, seam_2_3);
    assert_eq!(lower_case.order(1), [1, 2, 4, 3].map(WindowId));
    assert_stacked_order(&lower_case, &[1, 2, 4, 3]);

    let mut left_src = Layout::scroll();
    left_src.add(1);
    left_src.add(2);
    left_src.add(3);
    left_src.command("consume_or_expel_left");
    left_src.focus(1);
    let seam_right = boundary_point(left_src.rect(2), left_src.rect(3));
    drag_to(&mut left_src, 1, seam_right);
    assert_eq!(left_src.order(1), [2, 1, 3].map(WindowId));
    assert_stacked_order(&left_src, &[2, 1, 3]);
}

#[test]
fn same_column_reorder_and_own_adjacent_boundaries_are_safe_noops() {
    let mut layout = stack_column(3);
    let seam_2_3 = boundary_point(layout.rect(2), layout.rect(3));

    let (_, _) = hover_at(&mut layout, 1, seam_2_3);
    assert!(
        layout.rect(2).y < layout.rect(3).y,
        "preview must keep 2 above 3"
    );
    assert!(
        layout.rect(3).y - (layout.rect(2).y + layout.rect(2).height) > 200.0,
        "preview must open the middle slot between 2 and 3"
    );
    layout.apply(Action::EndGrab);
    assert_eq!(layout.order(1), [2, 1, 3].map(WindowId));
    assert_stacked_order(&layout, &[2, 1, 3]);

    let seam_2_1 = boundary_point(layout.rect(2), layout.rect(1));
    drag_to(&mut layout, 3, seam_2_1);
    assert_eq!(layout.order(1), [2, 3, 1].map(WindowId));
    assert_stacked_order(&layout, &[2, 3, 1]);

    let before = [layout.rect(2), layout.rect(3), layout.rect(1)];
    let s1 = boundary_point(layout.rect(2), layout.rect(3));
    let s2 = boundary_point(layout.rect(3), layout.rect(1));

    drag_to(&mut layout, 2, s1);
    assert_eq!(layout.order(1), [2, 3, 1].map(WindowId));
    assert_eq!(
        [layout.rect(2), layout.rect(3), layout.rect(1)],
        before,
        "dragging top window onto its own lower boundary must be a no-op"
    );

    drag_to(&mut layout, 1, s2);
    assert_eq!(layout.order(1), [2, 3, 1].map(WindowId));
    assert_eq!(
        [layout.rect(2), layout.rect(3), layout.rect(1)],
        before,
        "dragging bottom window onto its own upper boundary must be a no-op"
    );

    drag_to(&mut layout, 3, s1);
    assert_eq!(layout.order(1), [2, 3, 1].map(WindowId));
    assert_eq!([layout.rect(2), layout.rect(3), layout.rect(1)], before);

    drag_to(&mut layout, 3, s2);
    assert_eq!(layout.order(1), [2, 3, 1].map(WindowId));
    assert_eq!([layout.rect(2), layout.rect(3), layout.rect(1)], before);
}

#[test]
fn unequal_stack_boundary_and_four_window_outer_seams_stay_targetable() {
    let mut unequal = stack_column(2);
    unequal.focus(1);
    unequal.set_height("200px");
    unequal.add(3);
    let seam = boundary_point(unequal.rect(1), unequal.rect(2));
    assert!(
        seam.1 < 270.0,
        "test setup must place seam inside the top 25% band: {seam:?}"
    );
    drag_to(&mut unequal, 3, seam);
    assert_eq!(unequal.order(1), [1, 3, 2].map(WindowId));
    assert_stacked_order(&unequal, &[1, 3, 2]);

    let mut four_top = stack_column(4);
    four_top.add(5);
    let seam_1_2 = boundary_point(four_top.rect(1), four_top.rect(2));
    drag_to(&mut four_top, 5, seam_1_2);
    assert_eq!(four_top.order(1), [1, 5, 2, 3, 4].map(WindowId));
    assert_stacked_order(&four_top, &[1, 5, 2, 3, 4]);

    let mut four_bottom = stack_column(4);
    four_bottom.add(5);
    let seam_3_4 = boundary_point(four_bottom.rect(3), four_bottom.rect(4));
    drag_to(&mut four_bottom, 5, seam_3_4);
    assert_eq!(four_bottom.order(1), [1, 2, 3, 5, 4].map(WindowId));
    assert_stacked_order(&four_bottom, &[1, 2, 3, 5, 4]);
}

#[test]
fn cancel_restores_layout_and_other_drop_targets_remain_intact() {
    let mut layout = stack_column(2);
    layout.add(3);
    let orig_rects = [layout.rect(1), layout.rect(2), layout.rect(3)];
    let seam = boundary_point(orig_rects[0], orig_rects[1]);

    hover_at(&mut layout, 3, seam);
    assert!(layout.rect(1).height < orig_rects[0].height);
    layout.apply(Action::CancelGrab);
    assert_eq!(layout.order(1), [1, 2, 3].map(WindowId));
    assert_eq!([layout.rect(1), layout.rect(2), layout.rect(3)], orig_rects);

    let col_cx = orig_rects[0].x + orig_rects[0].width * 0.5;
    drag_to(&mut layout, 3, (col_cx, 80.0));
    assert_eq!(layout.order(1), [3, 1, 2].map(WindowId));
    assert_stacked_order(&layout, &[3, 1, 2]);

    let mut bottom_case = stack_column(2);
    bottom_case.add(3);
    let b_cx = bottom_case.rect(1).x + bottom_case.rect(1).width * 0.5;
    drag_to(&mut bottom_case, 3, (b_cx, 1000.0));
    assert_eq!(bottom_case.order(1), [1, 2, 3].map(WindowId));
    assert_stacked_order(&bottom_case, &[1, 2, 3]);

    let mut side_case = stack_column(2);
    side_case.add(3);
    let left_edge = (side_case.rect(1).x + 40.0, 540.0);
    drag_to(&mut side_case, 3, left_edge);
    assert_eq!(side_case.order(1), [3, 1, 2].map(WindowId));
    assert!(side_case.rect(3).x + side_case.rect(3).width <= side_case.rect(1).x);
    assert_stacked_order(&side_case, &[1, 2]);
}

#[test]
fn tabbed_column_keeps_center_tab_drop_and_two_stack_boundary_bounce_is_stable() {
    let mut tabbed = stack_column(2);
    tabbed.command("toggle_column_tabbed_display");
    tabbed.add(3);
    let col1 = tabbed.rect(1);
    drag_to(
        &mut tabbed,
        3,
        (col1.x + col1.width * 0.5, col1.y + col1.height * 0.5),
    );
    tabbed.assert_visible_tab(3, &[1, 2]);
    assert_eq!(
        tabbed
            .pose(3)
            .tab_strip
            .as_ref()
            .expect("tabbed column with 3 windows must emit tab_strip")
            .tabs
            .len(),
        3
    );

    let mut bounce = stack_column(2);
    let r1 = bounce.rect(1);
    let r2 = bounce.rect(2);
    let seam = boundary_point(r1, r2);
    hover_at(&mut bounce, 1, seam);
    assert_eq!(bounce.rect(2), r2, "own boundary must not shift sibling");
    bounce.apply(Action::UpdateGrab {
        pointer: (seam.0, 1000.0),
    });
    assert!(
        bounce.rect(2).y < r2.y,
        "dragging past own boundary to bottom must preview swap"
    );
    bounce.apply(Action::UpdateGrab { pointer: seam });
    assert_eq!(
        bounce.rect(2),
        r2,
        "returning to own boundary must revert swap preview without oscillation"
    );
    bounce.apply(Action::CancelGrab);
    assert_eq!(bounce.order(1), [1, 2].map(WindowId));
    assert_eq!(bounce.rect(1), r1);
    assert_eq!(bounce.rect(2), r2);
}

#[test]
fn closing_stacked_window_mid_drag_resnapshots_boundaries() {
    let mut layout = stack_column(3);
    layout.add(4);
    let r1_before = layout.rect(1);
    let r3_before = layout.rect(3);
    let old_seam_2_3 = boundary_point(layout.rect(2), r3_before);

    hover_at(&mut layout, 4, old_seam_2_3);
    layout.apply(Action::WindowRemoved { id: WindowId(2) });

    let seam_1_3 = (
        r1_before.x + r1_before.width * 0.5,
        (r1_before.y + r3_before.y + r3_before.height) * 0.5,
    );
    layout.apply(Action::UpdateGrab { pointer: seam_1_3 });
    let r1_preview = layout.rect(1);
    let r4_slot = computed_rect(&mut layout, 4);
    let r3_preview = layout.rect(3);
    assert_eq!(r4_slot.x, r1_preview.x);
    assert!(
        r1_preview.y + r1_preview.height <= r4_slot.y && r4_slot.y + r4_slot.height <= r3_preview.y,
        "preview after mid-drag removal must place 4 between 1 and 3 (r1={r1_preview:?}, slot={r4_slot:?}, r3={r3_preview:?})"
    );
    assert_eq!(layout.order(1), [1, 3, 4].map(WindowId));

    layout.apply(Action::EndGrab);
    assert_eq!(layout.order(1), [1, 4, 3].map(WindowId));
    assert_stacked_order(&layout, &[1, 4, 3]);
}

#[test]
fn drop_between_stacked_windows_with_top_inset_and_scrolled_camera() {
    let mut layout = Layout::scroll();
    layout.apply(Action::SetTopInset(36));
    layout.add_windows([1, 2, 3, 4]);
    layout.command("consume_or_expel_left");
    layout.add(5);

    let r1 = layout.rect(1);
    let r3 = layout.rect(3);
    let r4 = layout.rect(4);
    assert!(
        r1.x < 0.0,
        "strip must be scrolled to a non-zero camera_x before dragging (r1={r1:?})"
    );
    assert!(
        r3.y >= 36.0,
        "stacked column must respect top_inset (r3={r3:?})"
    );

    let seam = boundary_point(r3, r4);
    assert!(
        seam.1 > 540.0,
        "seam must be shifted below the un-inset midpoint by top_inset (seam={seam:?})"
    );
    let (_, _) = hover_at(&mut layout, 5, seam);
    let r3_preview = layout.rect(3);
    let r5_slot = computed_rect(&mut layout, 5);
    let r4_preview = layout.rect(4);
    assert_eq!(r3_preview.y, r3.y);
    assert!(
        r3_preview.y + r3_preview.height <= r5_slot.y && r5_slot.y + r5_slot.height <= r4_preview.y,
        "preview must place 5 inside the inset-shifted seam (r3={r3_preview:?}, slot={r5_slot:?}, r4={r4_preview:?})"
    );

    layout.apply(Action::EndGrab);
    assert_eq!(layout.order(1), [1, 2, 3, 5, 4].map(WindowId));
    assert_stacked_order(&layout, &[3, 5, 4]);
    assert_eq!(layout.rect(3).y, r3.y);
}
