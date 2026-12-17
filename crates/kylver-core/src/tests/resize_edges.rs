// SPDX-License-Identifier: MIT

use super::*;

fn drag_pair(
    state: &mut CompositorState,
    target: WindowId,
    edges: Option<ResizeEdges>,
    motion: ((f32, f32), (f32, f32)),
) {
    let (relative, delta) = motion;
    let rect = state.window(target).expect("target").desired_pose.rect;
    let pointer = (
        rect.x + rect.width * relative.0,
        rect.y + rect.height * relative.1,
    );
    let _ = reduce(
        state,
        Action::BeginResize {
            window: target,
            pointer,
            edges,
        },
    );
    let _ = reduce(
        state,
        Action::UpdateGrab {
            pointer: (pointer.0 + delta.0, pointer.1 + delta.1),
        },
    );
    let _ = reduce(state, Action::EndGrab);
}

fn drag_horizontal(
    window_idx: usize,
    edges: Option<ResizeEdges>,
    pointer_rel: (f32, f32),
    dx: f32,
) -> (f32, f32, f32, f32) {
    let (mut state, [w1, w2]) = desktop(Size::new(1920, 1080));
    let ids = [w1, w2];
    let target = ids[window_idx];
    let r1_0 = state.window(w1).expect("w1").desired_pose.rect;
    let r2_0 = state.window(w2).expect("w2").desired_pose.rect;
    drag_pair(&mut state, target, edges, (pointer_rel, (dx, 0.0)));
    let r1_1 = state.window(w1).expect("w1").desired_pose.rect;
    let r2_1 = state.window(w2).expect("w2").desired_pose.rect;
    (r1_0.width, r1_1.width, r2_0.width, r2_1.width)
}

#[test]
fn master_resize_tracks_inner_and_outer_edges() {
    // Master (left) + right (inner) edge dragged +100 -> master grows +100, stack shrinks -100.
    let (w1_0, w1_1, w2_0, w2_1) = drag_horizontal(0, Some(ResizeEdges::RIGHT), (0.95, 0.5), 100.0);
    assert_eq!((w1_0, w2_0), (1037.0, 849.0));
    assert!((w1_1 - 1137.0).abs() <= 1.0, "master right +100: {w1_1}");
    assert!(
        (w2_1 - 749.0).abs() <= 1.0,
        "stack after master right +100: {w2_1}"
    );

    // Master (left) + left (outer) edge dragged +100 (inward) -> master SHRINKS -100!
    for edges in [Some(ResizeEdges::LEFT), None] {
        let (_, w1_1, _, w2_1) = drag_horizontal(0, edges, (0.05, 0.5), 100.0);
        assert!(
            (w1_1 - 937.0).abs() <= 1.0,
            "master left +100 ({edges:?}) must shrink master to 937, got {w1_1}"
        );
        assert!(
            (w2_1 - 949.0).abs() <= 1.0,
            "master left +100 ({edges:?}) must grow stack to 949, got {w2_1}"
        );
    }

    // Master (left) + left (outer) edge dragged -100 (outward) -> master grows +100.
    let (_, w1_1, _, w2_1) = drag_horizontal(0, Some(ResizeEdges::LEFT), (0.05, 0.5), -100.0);
    assert!((w1_1 - 1137.0).abs() <= 1.0, "master left -100: {w1_1}");
    assert!(
        (w2_1 - 749.0).abs() <= 1.0,
        "stack after master left -100: {w2_1}"
    );
}

#[test]
fn stack_resize_tracks_inner_and_outer_edges() {
    // Stack (right) + left (inner) edge dragged +100 (inward) -> stack shrinks -100, master grows +100.
    for edges in [Some(ResizeEdges::LEFT), None] {
        let (_, w1_1, _, w2_1) = drag_horizontal(1, edges, (0.05, 0.5), 100.0);
        assert!(
            (w1_1 - 1137.0).abs() <= 1.0,
            "stack left +100 ({edges:?}) must grow master to 1137, got {w1_1}"
        );
        assert!(
            (w2_1 - 749.0).abs() <= 1.0,
            "stack left +100 ({edges:?}) must shrink stack to 749, got {w2_1}"
        );
    }

    // Stack (right) + right (outer) edge dragged +100 (outward) -> stack GROWS +100!
    for edges in [Some(ResizeEdges::RIGHT), None] {
        let (_, w1_1, _, w2_1) = drag_horizontal(1, edges, (0.95, 0.5), 100.0);
        assert!(
            (w2_1 - 949.0).abs() <= 1.0,
            "stack right +100 ({edges:?}) must grow stack to 949, got {w2_1}"
        );
        assert!(
            (w1_1 - 937.0).abs() <= 1.0,
            "stack right +100 ({edges:?}) must shrink master to 937, got {w1_1}"
        );
    }

    // Stack (right) + right (outer) edge dragged -100 (inward) -> stack shrinks -100.
    let (_, w1_1, _, w2_1) = drag_horizontal(1, Some(ResizeEdges::RIGHT), (0.95, 0.5), -100.0);
    assert!((w2_1 - 749.0).abs() <= 1.0, "stack right -100: {w2_1}");
    assert!(
        (w1_1 - 1137.0).abs() <= 1.0,
        "master after stack right -100: {w1_1}"
    );
}

fn drag_vertical(
    stack_idx: usize,
    edges: Option<ResizeEdges>,
    pointer_rel: (f32, f32),
    dy: f32,
) -> (f32, f32, f32, f32) {
    let (mut state, [_, top, bottom]) = desktop(Size::new(1920, 1080));
    let stack = [top, bottom];
    let target = stack[stack_idx];
    let top_h0 = state.window(top).expect("top").desired_pose.rect.height;
    let bot_h0 = state
        .window(bottom)
        .expect("bottom")
        .desired_pose
        .rect
        .height;
    drag_pair(&mut state, target, edges, (pointer_rel, (0.0, dy)));
    let top_h1 = state.window(top).expect("top").desired_pose.rect.height;
    let bot_h1 = state
        .window(bottom)
        .expect("bottom")
        .desired_pose
        .rect
        .height;
    (top_h0, top_h1, bot_h0, bot_h1)
}

#[test]
fn top_tile_resize_tracks_inner_and_outer_edges() {
    // Top stack window + bottom (inner) edge dragged +100 -> top grows 523 -> 623.
    let (t0, t1, b0, b1) = drag_vertical(0, Some(ResizeEdges::BOTTOM), (0.5, 0.95), 100.0);
    assert_eq!((t0, b0), (523.0, 523.0));
    assert!((t1 - 623.0).abs() <= 1.0, "top bottom +100: {t1}");
    assert!(
        (b1 - 423.0).abs() <= 1.0,
        "bottom after top bottom +100: {b1}"
    );

    // Top stack window + top (outer screen) edge dragged +100 (down/inward) -> top SHRINKS 523 -> 423!
    for edges in [Some(ResizeEdges::TOP), None] {
        let (_, t1, _, b1) = drag_vertical(0, edges, (0.5, 0.05), 100.0);
        assert!(
            (t1 - 423.0).abs() <= 1.0,
            "top outer-top +100 ({edges:?}) must shrink top to 423, got {t1}"
        );
        assert!(
            (b1 - 623.0).abs() <= 1.0,
            "top outer-top +100 ({edges:?}) must grow bottom to 623, got {b1}"
        );
    }

    // Top stack window + top (outer screen) edge dragged -100 (up/outward) -> top grows 523 -> 623.
    let (_, t1, _, b1) = drag_vertical(0, Some(ResizeEdges::TOP), (0.5, 0.05), -100.0);
    assert!((t1 - 623.0).abs() <= 1.0, "top outer-top -100: {t1}");
    assert!(
        (b1 - 423.0).abs() <= 1.0,
        "bottom after top outer-top -100: {b1}"
    );
}

#[test]
fn bottom_tile_resize_tracks_inner_and_outer_edges() {
    // Bottom stack window + top (inner) edge dragged -100 (up/outward) -> bottom grows 523 -> 623.
    for edges in [Some(ResizeEdges::TOP), None] {
        let (_, t1, _, b1) = drag_vertical(1, edges, (0.5, 0.05), -100.0);
        assert!(
            (b1 - 623.0).abs() <= 1.0,
            "bottom inner-top -100 ({edges:?}) must grow bottom to 623, got {b1}"
        );
        assert!(
            (t1 - 423.0).abs() <= 1.0,
            "bottom inner-top -100 ({edges:?}) must shrink top to 423, got {t1}"
        );
    }

    // Bottom stack window + bottom (outer screen) edge dragged +100 (down/outward) -> bottom GROWS 523 -> 623!
    for edges in [Some(ResizeEdges::BOTTOM), None] {
        let (_, t1, _, b1) = drag_vertical(1, edges, (0.5, 0.95), 100.0);
        assert!(
            (b1 - 623.0).abs() <= 1.0,
            "bottom outer-bottom +100 ({edges:?}) must grow bottom to 623, got {b1}"
        );
        assert!(
            (t1 - 423.0).abs() <= 1.0,
            "bottom outer-bottom +100 ({edges:?}) must shrink top to 423, got {t1}"
        );
    }

    // Bottom stack window + bottom (outer screen) edge dragged -100 (up/inward) -> bottom SHRINKS 523 -> 423!
    let (_, t1, _, b1) = drag_vertical(1, Some(ResizeEdges::BOTTOM), (0.5, 0.95), -100.0);
    assert!((b1 - 423.0).abs() <= 1.0, "bottom outer-bottom -100: {b1}");
    assert!(
        (t1 - 623.0).abs() <= 1.0,
        "top after bottom outer-bottom -100: {t1}"
    );
}

#[test]
fn opposing_edges_cancel_resize_on_either_axis() {
    let both_h = ResizeEdges {
        left: true,
        right: true,
        top: false,
        bottom: false,
    };
    let (w1_0, w1_1, w2_0, w2_1) = drag_horizontal(0, Some(both_h), (0.5, 0.5), 100.0);
    assert_eq!(w1_1, w1_0);
    assert_eq!(w2_1, w2_0);
    let both_v = ResizeEdges {
        left: false,
        right: false,
        top: true,
        bottom: true,
    };
    let (t0, t1, b0, b1) = drag_vertical(0, Some(both_v), (0.5, 0.5), 100.0);
    assert_eq!(t1, t0);
    assert_eq!(b1, b0);
}

#[test]
fn middle_tile_resize_only_moves_the_grabbed_boundary() {
    let (mut state, [_, top, mid, bottom]) = desktop(Size::new(1920, 1080));
    let top_h0 = state.window(top).expect("top").desired_pose.rect.height;
    let mid_rect0 = state.window(mid).expect("mid").desired_pose.rect;
    let bot_h0 = state
        .window(bottom)
        .expect("bottom")
        .desired_pose
        .rect
        .height;

    // Pull middle window's inner top edge UP by -80 -> mid grows +80, top shrinks -80, bottom unchanged.
    let mid_x = mid_rect0.x + mid_rect0.width * 0.5;
    let mid_top_y = mid_rect0.y + 15.0;
    drag_edge(
        &mut state,
        mid,
        (mid_x, mid_top_y),
        (mid_x, mid_top_y - 80.0),
    );
    let top_h1 = state.window(top).expect("top").desired_pose.rect.height;
    let mid_rect1 = state.window(mid).expect("mid").desired_pose.rect;
    let bot_h1 = state
        .window(bottom)
        .expect("bottom")
        .desired_pose
        .rect
        .height;
    assert!((top_h1 - (top_h0 - 80.0)).abs() <= 1.0);
    assert!((mid_rect1.height - (mid_rect0.height + 80.0)).abs() <= 1.0);
    assert!((bot_h1 - bot_h0).abs() <= 1.0);

    // Pull middle window's inner bottom edge DOWN by +60 -> mid grows +60, bottom shrinks -60, top unchanged.
    let mid_bot_y = mid_rect1.y + mid_rect1.height - 15.0;
    drag_edge(
        &mut state,
        mid,
        (mid_x, mid_bot_y),
        (mid_x, mid_bot_y + 60.0),
    );
    let top_h2 = state.window(top).expect("top").desired_pose.rect.height;
    let mid_h2 = state.window(mid).expect("mid").desired_pose.rect.height;
    let bot_h2 = state
        .window(bottom)
        .expect("bottom")
        .desired_pose
        .rect
        .height;
    assert!((top_h2 - top_h1).abs() <= 1.0);
    assert!((mid_h2 - (mid_rect1.height + 60.0)).abs() <= 1.0);
    assert!((bot_h2 - (bot_h1 - 60.0)).abs() <= 1.0);
}

#[test]
fn inferred_top_left_corner_shrinks_both_dimensions() {
    let (mut corner_state, [_, ct, _]) = desktop(Size::new(1920, 1080));
    let ct0 = corner_state.window(ct).expect("ct").desired_pose.rect;
    drag_edge(
        &mut corner_state,
        ct,
        (ct0.x + 15.0, ct0.y + 15.0),
        (ct0.x + 95.0, ct0.y + 75.0),
    );
    let ct1 = corner_state.window(ct).expect("ct").desired_pose.rect;
    assert!(
        (ct1.width - (ct0.width - 80.0)).abs() <= 1.0,
        "corner TOP_LEFT +80x must shrink width by 80: {} -> {}",
        ct0.width,
        ct1.width
    );
    assert!(
        (ct1.height - (ct0.height - 60.0)).abs() <= 1.0,
        "corner TOP_LEFT +60y must shrink height by 60: {} -> {}",
        ct0.height,
        ct1.height
    );
}
