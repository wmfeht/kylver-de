// SPDX-License-Identifier: MIT

use super::*;
use kylver_core::ResizeEdges;

struct Drag {
    target_idx: usize,
    edges: Option<ResizeEdges>,
    pointer_rel: (f32, f32),
    delta: (f32, f32),
}

fn horizontal(target_idx: usize, edges: Option<ResizeEdges>, x: f32) -> Drag {
    Drag {
        target_idx,
        edges,
        pointer_rel: (x, 0.5),
        delta: (100.0, 0.0),
    }
}

fn vertical(target_idx: usize, edges: Option<ResizeEdges>, y: f32, dy: f32) -> Drag {
    Drag {
        target_idx,
        edges,
        pointer_rel: (0.5, y),
        delta: (0.0, dy),
    }
}

fn run_drag(layouts: &mut Layouts, layout_id: &str, window_count: usize, drag: Drag) -> Vec<Rect> {
    let mut desk = layouts.desktop(layout_id, FULL_HD);
    let Drag {
        target_idx,
        edges,
        pointer_rel,
        delta,
    } = drag;
    let mut ids = Vec::with_capacity(window_count);
    for _ in 0..window_count {
        let id = desk.state.allocate_window_id();
        desk.apply(Action::WindowAdded { id });
        ids.push(id);
    }
    let target = ids[target_idx];
    let rect0 = desk.rect(target);
    let px = rect0.x + rect0.width * pointer_rel.0;
    let py = rect0.y + rect0.height * pointer_rel.1;
    desk.apply(Action::BeginResize {
        window: target,
        pointer: (px, py),
        edges,
    });
    desk.apply(Action::UpdateGrab {
        pointer: (px + delta.0, py + delta.1),
    });
    desk.apply(Action::EndGrab);
    ids.into_iter().map(|id| desk.rect(id)).collect()
}

#[test]
fn bundled_master_and_dwindle_drag_resize_respects_grabbed_edge() {
    let mut layouts = Layouts::discover(None);
    for layout_id in SPLIT {
        assert_two_window_edges(&mut layouts, layout_id);
        assert_three_window_edges(&mut layouts, layout_id);
    }
    for layout_id in SPLIT {
        assert_live_preview(&mut layouts, layout_id);
    }
    assert_vertical_edges(&mut layouts);
}

fn assert_two_window_edges(layouts: &mut Layouts, layout_id: &str) {
    // Window 1 (left) + left (outer) edge dragged +100 -> window 1 shrinks 1037 -> 937.
    for edges in [Some(ResizeEdges::LEFT), None] {
        let rects = run_drag(layouts, layout_id, 2, horizontal(0, edges, 0.05));
        assert!(
            (rects[0].width - 937.0).abs() <= 1.0,
            "{layout_id} 2-win w1 left +100 ({edges:?}) expected 937, got {}",
            rects[0].width
        );
        assert!(
            (rects[1].width - 949.0).abs() <= 1.0,
            "{layout_id} 2-win w2 after w1 left +100 ({edges:?}) expected 949, got {}",
            rects[1].width
        );
    }

    // Dragging either inner edge grows the left window by 100.
    for drag in [
        horizontal(0, Some(ResizeEdges::RIGHT), 0.95),
        horizontal(1, Some(ResizeEdges::LEFT), 0.05),
    ] {
        let rects = run_drag(layouts, layout_id, 2, drag);
        assert!((rects[0].width - 1137.0).abs() <= 1.0);
        assert!((rects[1].width - 749.0).abs() <= 1.0);
    }
    // Window 2 (right) + right (outer) edge dragged +100 -> window 2 grows 849 -> 949.
    for edges in [Some(ResizeEdges::RIGHT), None] {
        let rects = run_drag(layouts, layout_id, 2, horizontal(1, edges, 0.95));
        assert!(
            (rects[1].width - 949.0).abs() <= 1.0,
            "{layout_id} 2-win w2 right +100 ({edges:?}) expected 949, got {}",
            rects[1].width
        );
        assert!(
            (rects[0].width - 937.0).abs() <= 1.0,
            "{layout_id} 2-win w1 after w2 right +100 ({edges:?}) expected 937, got {}",
            rects[0].width
        );
    }
}

fn assert_three_window_edges(layouts: &mut Layouts, layout_id: &str) {
    // 3-window horizontal edge tests (w1 left, w2 top-right, w3 bottom-right).

    for (drag, primary, stack) in [
        (horizontal(0, Some(ResizeEdges::LEFT), 0.05), 937.0, 949.0),
        (horizontal(2, Some(ResizeEdges::LEFT), 0.05), 1137.0, 749.0),
        (horizontal(2, Some(ResizeEdges::RIGHT), 0.95), 937.0, 949.0),
    ] {
        let rects = run_drag(layouts, layout_id, 3, drag);
        assert!((rects[0].width - primary).abs() <= 1.0);
        assert!((rects[1].width - stack).abs() <= 1.0);
        assert!((rects[2].width - stack).abs() <= 1.0);
    }
}

fn assert_live_preview(layouts: &mut Layouts, layout_id: &str) {
    let mut desk = layouts.start(FULL_HD, Action::SetWorkspaceLayout(layout_id.to_owned()));
    let [w1, w2, w3] = desk.add_windows();
    desk.apply(Action::ResizeMaster { delta: 0.10 });

    let r1_orig = desk.rect(w1);
    let r2_orig = desk.rect(w2);
    let r3_orig = desk.rect(w3);

    let begin_fx = desk.apply(Action::BeginMove {
        window: w2,
        pointer: (r2_orig.x + 60.0, r2_orig.y + 60.0),
    });
    assert!(
        !begin_fx
            .iter()
            .any(|e| matches!(e, kylver_core::Effect::ConfigureWindow { .. })),
        "{layout_id}: BeginMove must emit zero ConfigureWindow"
    );

    // Hover near right edge of w1's wide primary slot -> w1 shifts into w2's slot live!
    let target_pt = (r1_orig.x + r1_orig.width - 25.0, r1_orig.y + 120.0);
    let update_fx = desk.apply(Action::UpdateGrab { pointer: target_pt });
    assert!(
        !update_fx
            .iter()
            .any(|e| matches!(e, kylver_core::Effect::ConfigureWindow { .. })),
        "{layout_id}: UpdateGrab must emit zero ConfigureWindow"
    );

    assert_preview_positions(&desk, (w1, r2_orig), (w3, r3_orig), layout_id);
    // 1px nudge inside w1's frozen pre-drag slot must not oscillate.
    desk.apply(Action::UpdateGrab {
        pointer: (target_pt.0 - 1.0, target_pt.1),
    });
    assert_eq!(desk.state.active_drop_target(), Some(w1));
    assert_eq!(desk.rect(w1), r2_orig);

    // CancelGrab restores exact pre-drag rects and order.
    desk.apply(Action::CancelGrab);
    assert_eq!(desk.state.window_order(), &[w1, w2, w3]);

    desk.assert_rects([(w1, r1_orig), (w2, r2_orig), (w3, r3_orig)], layout_id);
}

fn assert_preview_positions(
    desk: &Desktop<'_>,
    (w1, r2_orig): (WindowId, Rect),
    (w3, r3_orig): (WindowId, Rect),
    layout_id: &str,
) {
    assert_eq!(desk.state.drop_preview(), None);
    assert_eq!(desk.state.active_drop_target(), Some(w1));

    let shifted = desk.rect(w1);
    assert_eq!(
        shifted, r2_orig,
        "{layout_id}: w1 must shift into w2's slot during live preview"
    );
    assert_eq!(desk.rect(w3), r3_orig);
}

fn assert_vertical_edges(layouts: &mut Layouts) {
    // 3-window vertical stack edge tests in bundled `kylver.master`:
    // Top stack window's outer top screen edge dragged down (+100) must shrink it (523 -> 423).
    for edges in [Some(ResizeEdges::TOP), None] {
        let rects = run_drag(
            layouts,
            DEFAULT_MASTER_LAYOUT_ID,
            3,
            vertical(1, edges, 0.05, 100.0),
        );
        assert!(
            (rects[1].height - 423.0).abs() <= 1.0,
            "master w2 top outer +100 ({edges:?}) expected 423, got {}",
            rects[1].height
        );
        assert!(
            (rects[2].height - 623.0).abs() <= 1.0,
            "master w3 after w2 top outer +100 ({edges:?}) expected 623, got {}",
            rects[2].height
        );
    }

    // Top stack window's inner bottom edge dragged down (+100) grows it (523 -> 623).

    let rects = run_drag(
        layouts,
        DEFAULT_MASTER_LAYOUT_ID,
        3,
        vertical(1, Some(ResizeEdges::BOTTOM), 0.95, 100.0),
    );
    assert!((rects[1].height - 623.0).abs() <= 1.0);
    assert!((rects[2].height - 423.0).abs() <= 1.0);

    // Bottom stack window's inner top edge dragged up (-100) grows it (523 -> 623).

    let rects = run_drag(
        layouts,
        DEFAULT_MASTER_LAYOUT_ID,
        3,
        vertical(2, Some(ResizeEdges::TOP), 0.05, -100.0),
    );
    assert!((rects[1].height - 423.0).abs() <= 1.0);
    assert!((rects[2].height - 623.0).abs() <= 1.0);

    // Bottom stack window's outer bottom screen edge dragged down (+100) grows it (523 -> 623).
    for edges in [Some(ResizeEdges::BOTTOM), None] {
        let rects = run_drag(
            layouts,
            DEFAULT_MASTER_LAYOUT_ID,
            3,
            vertical(2, edges, 0.95, 100.0),
        );
        assert!(
            (rects[2].height - 623.0).abs() <= 1.0,
            "master w3 bottom outer +100 ({edges:?}) expected 623, got {}",
            rects[2].height
        );
        assert!(
            (rects[1].height - 423.0).abs() <= 1.0,
            "master w2 after w3 bottom outer +100 ({edges:?}) expected 423, got {}",
            rects[1].height
        );
    }
}
