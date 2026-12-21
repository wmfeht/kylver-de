// SPDX-License-Identifier: MIT

use kylver_core::WindowSizeHints;

use super::*;

fn stacked_column_of_three() -> Layout {
    let mut layout = Layout::scroll();
    layout.add(1);
    layout.add(2);
    layout.command("consume_or_expel_left");
    layout.add(3);
    layout.command("consume_or_expel_left");
    layout
}

fn drag_resize(
    layout: &mut Layout,
    window: u64,
    edges: Option<ResizeEdges>,
    motion: ((f32, f32), (f32, f32)),
) {
    let (start, delta) = motion;
    layout.apply(Action::BeginResize {
        window: WindowId(window),
        pointer: start,
        edges,
    });
    layout.apply(Action::UpdateGrab {
        pointer: (start.0 + delta.0, start.1 + delta.1),
    });
    layout.apply(Action::EndGrab);
}

fn edge_anchor_point(rect: Rect, edges: ResizeEdges) -> (f32, f32) {
    let x = if edges.left && !edges.right {
        rect.x + 12.0
    } else if edges.right && !edges.left {
        rect.x + rect.width - 12.0
    } else {
        rect.x + rect.width * 0.5
    };
    let y = if edges.top && !edges.bottom {
        rect.y + 12.0
    } else if edges.bottom && !edges.top {
        rect.y + rect.height - 12.0
    } else {
        rect.y + rect.height * 0.5
    };
    (x, y)
}

fn drag_window_edge(layout: &mut Layout, window: u64, edges: ResizeEdges, delta: (f32, f32)) {
    let start = edge_anchor_point(layout.rect(window), edges);
    drag_resize(layout, window, Some(edges), (start, delta));
}

fn drag_move_window(layout: &mut Layout, window: u64, dest: (f32, f32)) {
    let r = layout.rect(window);
    layout.apply(Action::BeginMove {
        window: WindowId(window),
        pointer: (r.x + r.width * 0.5, r.y + r.height * 0.5),
    });
    layout.apply(Action::UpdateGrab { pointer: dest });
    layout.apply(Action::EndGrab);
}

#[test]
fn middle_window_top_and_bottom_edges_move_only_grabbed_boundary() {
    let mut layout = stacked_column_of_three();
    layout.focus(2);
    let (r1, r2, r3) = (layout.rect(1), layout.rect(2), layout.rect(3));

    drag_window_edge(&mut layout, 2, ResizeEdges::TOP, (0.0, -80.0));
    assert_eq!(layout.rect(1).height, r1.height - 80.0);
    assert_eq!(layout.rect(2).height, r2.height + 80.0);
    assert_eq!(layout.rect(2).y, r2.y - 80.0);
    assert_eq!(layout.rect(2).y + layout.rect(2).height, r2.y + r2.height);
    assert_eq!(layout.rect(3), r3);

    drag_window_edge(&mut layout, 2, ResizeEdges::TOP, (0.0, 120.0));
    assert_eq!(layout.rect(1).height, r1.height + 40.0);
    assert_eq!(layout.rect(2).height, r2.height - 40.0);
    assert_eq!(layout.rect(2).y, r2.y + 40.0);
    assert_eq!(layout.rect(3), r3);

    let (r1_b, r2_b, r3_b) = (layout.rect(1), layout.rect(2), layout.rect(3));
    drag_window_edge(&mut layout, 2, ResizeEdges::BOTTOM, (0.0, 60.0));
    assert_eq!(layout.rect(1), r1_b);
    assert_eq!(layout.rect(2).y, r2_b.y);
    assert_eq!(layout.rect(2).height, r2_b.height + 60.0);
    assert_eq!(layout.rect(3).height, r3_b.height - 60.0);

    let r2_now = layout.rect(2);
    let top_probe = edge_anchor_point(r2_now, ResizeEdges::TOP);
    drag_resize(&mut layout, 2, None, (top_probe, (0.0, -50.0)));
    assert_eq!(layout.rect(1).height, r1_b.height - 50.0);
    assert_eq!(layout.rect(2).height, r2_now.height + 50.0);
    assert_eq!(layout.rect(3).height, r3_b.height - 60.0);
}

#[test]
fn reordered_stack_resizes_visual_neighbor_regardless_of_insertion_order() {
    let mut layout = Layout::scroll();
    layout.add_windows([1, 2, 3]);
    layout.focus(2);
    layout.command("consume_or_expel_left");

    layout.focus(1);
    layout.set_height("400px");

    let col_x = layout.rect(1).x + layout.rect(1).width * 0.5;
    drag_move_window(&mut layout, 3, (col_x, 40.0));
    assert!(layout.rect(3).y < layout.rect(1).y);
    assert!(layout.rect(1).y < layout.rect(2).y);

    layout.focus(3);
    layout.set_height("300px");

    layout.focus(1);
    let (top0, mid0, bot0) = (layout.rect(3), layout.rect(1), layout.rect(2));

    drag_window_edge(&mut layout, 1, ResizeEdges::TOP, (0.0, -70.0));
    assert_eq!(layout.rect(3).height, top0.height - 70.0);
    assert_eq!(layout.rect(1).height, mid0.height + 70.0);
    assert_eq!(layout.rect(2), bot0);

    drag_window_edge(&mut layout, 1, ResizeEdges::TOP, (0.0, 50.0));
    assert_eq!(layout.rect(3).height, top0.height - 20.0);
    assert_eq!(layout.rect(1).height, mid0.height + 20.0);
    assert_eq!(layout.rect(2), bot0);

    let (top1, mid1, bot1) = (layout.rect(3), layout.rect(1), layout.rect(2));
    drag_window_edge(&mut layout, 1, ResizeEdges::BOTTOM, (0.0, 60.0));
    assert_eq!(layout.rect(3), top1);
    assert_eq!(layout.rect(1).height, mid1.height + 60.0);
    assert_eq!(layout.rect(2).height, bot1.height - 60.0);
}

#[test]
fn outer_stack_edges_and_degenerate_vertical_drags() {
    let mut layout = stacked_column_of_three();
    let (r1, r2, r3) = (layout.rect(1), layout.rect(2), layout.rect(3));

    drag_window_edge(&mut layout, 1, ResizeEdges::TOP, (0.0, 60.0));
    assert_eq!(layout.rect(1).height, r1.height - 60.0);
    assert_eq!(layout.rect(2).height, r2.height + 60.0);
    assert_eq!(layout.rect(3), r3);

    let (r1b, r2b, r3b) = (layout.rect(1), layout.rect(2), layout.rect(3));
    drag_window_edge(&mut layout, 3, ResizeEdges::BOTTOM, (0.0, -60.0));
    assert_eq!(layout.rect(1), r1b);
    assert_eq!(layout.rect(2).height, r2b.height + 60.0);
    assert_eq!(layout.rect(3).height, r3b.height - 60.0);

    let (r1c, r2c, r3c) = (layout.rect(1), layout.rect(2), layout.rect(3));
    drag_window_edge(&mut layout, 2, ResizeEdges::TOP, (0.0, 0.0));
    assert_eq!(
        (layout.rect(1), layout.rect(2), layout.rect(3)),
        (r1c, r2c, r3c)
    );

    let both_v = ResizeEdges {
        left: false,
        right: false,
        top: true,
        bottom: true,
    };
    drag_window_edge(&mut layout, 2, both_v, (0.0, -100.0));
    assert_eq!(
        (layout.rect(1), layout.rect(2), layout.rect(3)),
        (r1c, r2c, r3c)
    );
}

#[test]
fn vertical_stack_drag_clamps_to_min_and_max_hints() {
    let mut layout = stacked_column_of_three();
    let (r1, r2, r3) = (layout.rect(1), layout.rect(2), layout.rect(3));

    drag_window_edge(&mut layout, 2, ResizeEdges::TOP, (0.0, -2000.0));
    assert_eq!(layout.rect(1).height, 100.0);
    assert_eq!(layout.rect(2).height, r1.height + r2.height - 100.0);
    assert_eq!(layout.rect(3), r3);

    layout.apply(Action::SetWindowSizeHints {
        id: WindowId(2),
        hints: WindowSizeHints {
            min_width: 0,
            min_height: 0,
            max_width: 0,
            max_height: 450,
        },
    });
    drag_window_edge(&mut layout, 2, ResizeEdges::TOP, (0.0, 300.0));
    assert!(layout.rect(2).height < 450.0);
    drag_window_edge(&mut layout, 2, ResizeEdges::TOP, (0.0, -600.0));
    assert_eq!(layout.rect(2).height, 450.0);
    assert_eq!(layout.rect(3), r3);

    let mut upper_capped = stacked_column_of_three();
    let (u1, u2, u3) = (
        upper_capped.rect(1),
        upper_capped.rect(2),
        upper_capped.rect(3),
    );
    upper_capped.apply(Action::SetWindowSizeHints {
        id: WindowId(1),
        hints: WindowSizeHints {
            min_width: 0,
            min_height: 0,
            max_width: 0,
            max_height: 450,
        },
    });
    drag_window_edge(&mut upper_capped, 2, ResizeEdges::TOP, (0.0, 300.0));
    assert_eq!(upper_capped.rect(1).height, 450.0);
    assert_eq!(upper_capped.rect(2).height, u1.height + u2.height - 450.0);
    assert_eq!(upper_capped.rect(3), u3);
}

#[test]
fn zero_delta_and_single_axis_corner_drags_preserve_auto_heights() {
    let mut layout = stacked_column_of_three();
    drag_window_edge(&mut layout, 2, ResizeEdges::TOP, (0.0, 0.0));
    layout.apply(Action::OutputResized(Size::new(1600, 900)));
    let (a1, a2, a3) = (
        layout.rect(1).height,
        layout.rect(2).height,
        layout.rect(3).height,
    );
    assert!((a1 - a2).abs() <= 1.0 && (a2 - a3).abs() <= 1.0);

    let before_corner = layout.rect(2);
    drag_window_edge(&mut layout, 2, ResizeEdges::TOP_LEFT, (-70.0, 0.0));
    assert_eq!(layout.rect(2).width, before_corner.width + 70.0);
    layout.apply(Action::OutputResized(Size::new(1920, 1080)));
    let (b1, b2, b3) = (
        layout.rect(1).height,
        layout.rect(2).height,
        layout.rect(3).height,
    );
    assert!((b1 - b2).abs() <= 1.0 && (b2 - b3).abs() <= 1.0);

    let (r1, r2, r3) = (layout.rect(1), layout.rect(2), layout.rect(3));
    let start = edge_anchor_point(r2, ResizeEdges::TOP);
    layout.apply(Action::BeginResize {
        window: WindowId(2),
        pointer: start,
        edges: Some(ResizeEdges::TOP),
    });
    layout.apply(Action::UpdateGrab {
        pointer: (start.0, start.1 - 60.0),
    });
    assert_eq!(layout.rect(2).height, r2.height + 60.0);
    layout.apply(Action::UpdateGrab { pointer: start });
    layout.apply(Action::EndGrab);
    assert_eq!(layout.rect(1).height, r1.height);
    assert_eq!(layout.rect(2).height, r2.height);
    assert_eq!(layout.rect(3).height, r3.height);
}

#[test]
fn rebalancing_proportion_siblings_preserves_ratios_across_output_resize() {
    let mut layout = stacked_column_of_three();
    for id in [1, 2, 3] {
        layout.focus(id);
        layout.command("switch_preset_window_height");
    }

    let h2_px = format!("{}px", layout.rect(2).height.round() as i32);
    layout.focus(2);
    layout.set_height(&h2_px);

    // Untouched sibling 1 keeps preset_height_idx = 1, so cycling advances to preset 2 (0.5).
    layout.focus(1);
    layout.command("switch_preset_window_height");
    let avail_1080 = 1080.0 - 24.0 - 20.0;
    assert!(((layout.rect(1).height / avail_1080) - 0.5).abs() <= 0.02);

    let mut prop_layout = stacked_column_of_three();
    for id in [1, 2, 3] {
        prop_layout.focus(id);
        prop_layout.command("switch_preset_window_height");
    }
    prop_layout.focus(1);
    prop_layout.command("switch_preset_window_height");
    let ratio1_1080 = prop_layout.rect(1).height / avail_1080;
    let ratio2_1080 = prop_layout.rect(2).height / avail_1080;
    let ratio3_1080 = prop_layout.rect(3).height / avail_1080;
    assert!((ratio1_1080 - 0.5).abs() <= 0.02);
    assert!(ratio1_1080 > ratio3_1080);

    prop_layout.apply(Action::OutputResized(Size::new(2560, 1440)));
    let avail_1440 = 1440.0 - 24.0 - 20.0;
    assert!(((prop_layout.rect(1).height / avail_1440) - ratio1_1080).abs() <= 0.01);
    assert!(((prop_layout.rect(2).height / avail_1440) - ratio2_1080).abs() <= 0.01);
    assert!(((prop_layout.rect(3).height / avail_1440) - ratio3_1080).abs() <= 0.01);

    prop_layout.focus(2);
    prop_layout.set_height("25%");
    let r1_before = prop_layout.rect(1).height / avail_1440;
    let r2_before = prop_layout.rect(2).height / avail_1440;
    let r3_before = prop_layout.rect(3).height / avail_1440;
    assert!((r2_before - 0.25).abs() <= 0.02);

    prop_layout.apply(Action::OutputResized(Size::new(1600, 900)));
    let avail_900 = 900.0 - 24.0 - 20.0;
    assert!(((prop_layout.rect(1).height / avail_900) - r1_before).abs() <= 0.01);
    assert!(((prop_layout.rect(2).height / avail_900) - r2_before).abs() <= 0.01);
    assert!(((prop_layout.rect(3).height / avail_900) - r3_before).abs() <= 0.01);
}

#[test]
fn left_edge_drag_on_overflowing_strip_keeps_camera_anchored_on_release() {
    let mut layout = Layout::scroll();
    layout.add_windows([1, 2, 3]);
    for id in [1, 2, 3] {
        layout.focus(id);
        layout.set_width("800px");
    }
    layout.focus(3);
    layout.focus(2);

    let (r2_before, r3_before) = (layout.rect(2), layout.rect(3));
    let left_start = edge_anchor_point(r2_before, ResizeEdges::LEFT);
    layout.apply(Action::BeginResize {
        window: WindowId(2),
        pointer: left_start,
        edges: Some(ResizeEdges::LEFT),
    });
    layout.apply(Action::UpdateGrab {
        pointer: (left_start.0 - 100.0, left_start.1),
    });
    let r2_mid = layout.rect(2);
    assert_eq!(r2_mid.width, r2_before.width + 100.0);
    assert_eq!(r2_mid.x, r2_before.x - 100.0);
    assert_eq!(r2_mid.x + r2_mid.width, r2_before.x + r2_before.width);

    layout.apply(Action::EndGrab);
    assert_eq!(layout.rect(2), r2_mid);
    assert_eq!(layout.rect(3), r3_before);
}

#[test]
fn cancelled_middle_vertical_drag_restores_all_auto_heights() {
    let mut layout = stacked_column_of_three();
    let start = edge_anchor_point(layout.rect(2), ResizeEdges::TOP);
    layout.apply(Action::BeginResize {
        window: WindowId(2),
        pointer: start,
        edges: Some(ResizeEdges::TOP),
    });
    layout.apply(Action::UpdateGrab {
        pointer: (start.0, start.1 - 110.0),
    });
    assert!(layout.rect(2).height > layout.rect(1).height);
    layout.apply(Action::CancelGrab);

    layout.apply(Action::OutputResized(Size::new(1600, 900)));
    let h1 = layout.rect(1).height;
    let h2 = layout.rect(2).height;
    let h3 = layout.rect(3).height;
    assert!((h1 - h2).abs() <= 1.0 && (h2 - h3).abs() <= 1.0);
}

#[test]
fn single_window_column_ignores_vertical_edge_drag() {
    let mut layout = Layout::scroll();
    layout.add(1);
    let r0 = layout.rect(1);
    drag_window_edge(&mut layout, 1, ResizeEdges::TOP, (0.0, 120.0));
    assert_eq!(layout.rect(1), r0);
    drag_window_edge(&mut layout, 1, ResizeEdges::BOTTOM, (0.0, -120.0));
    assert_eq!(layout.rect(1), r0);
}

#[test]
fn column_left_and_right_edges_anchor_opposite_side() {
    let mut layout = Layout::scroll();
    layout.add_windows([1, 2, 3]);
    for id in [1, 2, 3] {
        layout.focus(id);
        layout.set_width("600px");
    }
    layout.focus(2);
    let (c1, c2, c3) = (layout.rect(1), layout.rect(2), layout.rect(3));

    let left_start = edge_anchor_point(c2, ResizeEdges::LEFT);
    layout.apply(Action::BeginResize {
        window: WindowId(2),
        pointer: left_start,
        edges: Some(ResizeEdges::LEFT),
    });
    layout.apply(Action::UpdateGrab {
        pointer: (left_start.0 - 100.0, left_start.1),
    });
    let mid_left_grow = layout.rect(2);
    assert_eq!(mid_left_grow.width, c2.width + 100.0);
    assert_eq!(mid_left_grow.x, c2.x - 100.0);
    assert_eq!(mid_left_grow.x + mid_left_grow.width, c2.x + c2.width);
    assert_eq!(layout.rect(1).width, c1.width);
    assert_eq!(layout.rect(3).width, c3.width);

    layout.apply(Action::UpdateGrab {
        pointer: (left_start.0 + 1000.0, left_start.1),
    });
    let mid_clamped = layout.rect(2);
    assert_eq!(mid_clamped.width, 160.0);
    assert_eq!(mid_clamped.x + mid_clamped.width, c2.x + c2.width);

    layout.apply(Action::CancelGrab);
    assert_eq!(layout.rect(2), c2);

    drag_window_edge(&mut layout, 2, ResizeEdges::RIGHT, (80.0, 0.0));
    assert_eq!(layout.rect(2).x, c2.x);
    assert_eq!(layout.rect(2).width, c2.width + 80.0);
    assert_eq!(layout.rect(1).width, c1.width);
    assert_eq!(layout.rect(3).width, c3.width);

    let c2_after_right = layout.rect(2);
    let both_h = ResizeEdges {
        left: true,
        right: true,
        top: false,
        bottom: false,
    };
    drag_window_edge(&mut layout, 2, both_h, (100.0, 0.0));
    assert_eq!(layout.rect(2), c2_after_right);
}

#[test]
fn top_left_corner_drag_resizes_column_and_upper_stack_neighbor_together() {
    let mut layout = Layout::scroll();
    layout.add(1);
    layout.set_width("600px");
    layout.add(2);
    layout.set_width("600px");
    layout.add(3);
    layout.command("consume_or_expel_left");
    layout.add(4);
    layout.command("consume_or_expel_left");

    layout.focus(3);
    let (r2, r3, r4) = (layout.rect(2), layout.rect(3), layout.rect(4));
    let corner = edge_anchor_point(r3, ResizeEdges::TOP_LEFT);
    layout.apply(Action::BeginResize {
        window: WindowId(3),
        pointer: corner,
        edges: Some(ResizeEdges::TOP_LEFT),
    });
    layout.apply(Action::UpdateGrab {
        pointer: (corner.0 - 70.0, corner.1 - 60.0),
    });
    let (r2_mid, r3_mid, r4_mid) = (layout.rect(2), layout.rect(3), layout.rect(4));

    assert_eq!(r3_mid.width, r3.width + 70.0);
    assert_eq!(r3_mid.x + r3_mid.width, r3.x + r3.width);
    assert_eq!(r2_mid.height, r2.height - 60.0);
    assert_eq!(r3_mid.height, r3.height + 60.0);
    assert_eq!(r4_mid.height, r4.height);
    assert_eq!(layout.rect(1).width, 600.0);
    layout.apply(Action::EndGrab);
}

#[test]
fn oversubscribed_fixed_heights_and_post_drag_commands_stay_exact() {
    let mut layout = stacked_column_of_three();
    for id in [1, 2, 3] {
        layout.focus(id);
        layout.set_height("500px");
    }
    let (r1, r2, r3) = (layout.rect(1), layout.rect(2), layout.rect(3));

    layout.focus(2);
    drag_window_edge(&mut layout, 2, ResizeEdges::TOP, (0.0, -60.0));
    assert_eq!(layout.rect(1).height, r1.height - 60.0);
    assert_eq!(layout.rect(2).height, r2.height + 60.0);
    assert_eq!(layout.rect(3), r3);

    let h2_before_kbd = layout.rect(2).height;
    layout.resize(0.0, -40.0);
    assert_eq!(layout.rect(2).height, h2_before_kbd - 40.0);

    layout.set_height("320px");
    assert_eq!(layout.rect(2).height, 320.0);

    layout.command("switch_preset_window_height");
    assert!((layout.rect(2).height - 345.0).abs() <= 2.0);
}
