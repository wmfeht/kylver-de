// SPDX-License-Identifier: MIT

use super::*;
use kylver_core::Direction;

#[test]
fn keyboard_height_resize_moves_the_horizontal_divider_on_both_split_layouts() {
    let mut layouts = Layouts::discover(None);
    for layout in SPLIT {
        let mut desk = layouts.fresh_workspace(layout, FULL_HD);
        let [left, top, bottom] = desk.add_windows();
        desk.apply(Action::FocusWindow { id: top });
        desk.apply(Action::ResizeFocused { dx: 0.0, dy: 64.0 });
        assert_eq!(desk.rect(left), LEFT, "{layout}");
        assert!(
            (desk.rect(top).height - TOP_RIGHT.height - 64.0).abs() <= 1.0,
            "{layout}"
        );
        assert!(
            (desk.rect(bottom).height - BOTTOM_RIGHT.height + 64.0).abs() <= 1.0,
            "{layout}"
        );
        desk.apply(Action::ResizeFocused { dx: 0.0, dy: -64.0 });
        assert_tiled_slots(&desk, [left, top, bottom], layout);
    }
}

#[test]
fn dwindle_height_step_counts_the_lower_subtree_as_one_region() {
    let mut layouts = Layouts::discover(None);
    let mut desk = layouts.fresh_workspace(DEFAULT_DWINDLE_LAYOUT_ID, FULL_HD);
    let [left, top, lower_left, lower_right] = desk.add_windows();
    let original = [left, top, lower_left, lower_right].map(|id| (id, desk.rect(id)));
    desk.apply(Action::FocusWindow { id: top });
    desk.apply(Action::ResizeFocused { dx: 0.0, dy: 64.0 });
    assert_eq!(desk.rect(left), LEFT);
    assert!((desk.rect(top).height - TOP_RIGHT.height - 64.0).abs() <= 1.0);
    for id in [lower_left, lower_right] {
        assert!((desk.rect(id).height - BOTTOM_RIGHT.height + 64.0).abs() <= 1.0);
    }
    desk.apply(Action::FocusWindow { id: lower_right });
    desk.apply(Action::ResizeFocused { dx: 0.0, dy: -64.0 });
    desk.assert_rects(original, DEFAULT_DWINDLE_LAYOUT_ID);
}

#[test]
fn bundled_layouts_focus_and_move_direction_are_spatial() {
    let mut layouts = Layouts::discover(None);
    for layout_id in SPLIT {
        let mut desk = layouts.fresh_workspace(layout_id, FULL_HD);
        let ids = desk.add_windows();
        assert_tiled_slots(&desk, ids, layout_id);
        assert_tiled_focus(&mut desk, ids, layout_id);
        assert_tiled_moves(&mut desk, ids, layout_id);
    }
    assert_dwindle_swap(&mut layouts);
    for layout_id in [
        DEFAULT_MASTER_LAYOUT_ID,
        DEFAULT_DWINDLE_LAYOUT_ID,
        DEFAULT_FLOATING_LAYOUT_ID,
    ] {
        let mut desk = layouts.fresh_workspace(layout_id, FULL_HD);
        assert_floating_navigation(&mut desk, layout_id);
    }
}

// Issue #126: one full-height primary and two stacked windows.
const LEFT: Rect = Rect::new(12.0, 12.0, 1037.0, 1056.0);
const TOP_RIGHT: Rect = Rect::new(1059.0, 12.0, 849.0, 523.0);
const BOTTOM_RIGHT: Rect = Rect::new(1059.0, 545.0, 849.0, 523.0);

fn assert_tiled_slots(desk: &Desktop<'_>, [left, top, bottom]: [WindowId; 3], layout_id: &str) {
    desk.assert_rects(
        [(left, LEFT), (top, TOP_RIGHT), (bottom, BOTTOM_RIGHT)],
        layout_id,
    );
}

fn assert_tiled_focus(desk: &mut Desktop<'_>, [w1, w2, w3]: [WindowId; 3], layout_id: &str) {
    // FocusDirection: win3 + Left -> win1 (not win2); win1 + Down/Up/Left -> no-op.
    assert_eq!(desk.state.focused_window(), Some(w3), "{layout_id}");
    desk.apply(Action::FocusDirection(Direction::Left));
    assert_eq!(
        desk.state.focused_window(),
        Some(w1),
        "{layout_id}: FocusDirection(Left) from bottom-right w3 must focus left w1"
    );

    for dir in [Direction::Down, Direction::Up, Direction::Left] {
        desk.apply(Action::FocusDirection(dir));
        assert_eq!(
            desk.state.focused_window(),
            Some(w1),
            "{layout_id}: FocusDirection({dir:?}) from full-height left w1 must be a no-op"
        );
    }

    // FocusDirection: win3 + Up -> win2; win2 + Left -> win1; win2 + Down -> win3;
    // boundary directions on win2/win3 are no-ops.
    desk.apply(Action::FocusWindow { id: w3 });
    desk.apply(Action::FocusDirection(Direction::Up));
    assert_eq!(desk.state.focused_window(), Some(w2), "{layout_id}");
    desk.apply(Action::FocusDirection(Direction::Up));
    assert_eq!(desk.state.focused_window(), Some(w2), "{layout_id}");
    desk.apply(Action::FocusDirection(Direction::Right));
    assert_eq!(desk.state.focused_window(), Some(w2), "{layout_id}");
    desk.apply(Action::FocusDirection(Direction::Left));
    assert_eq!(desk.state.focused_window(), Some(w1), "{layout_id}");
    desk.apply(Action::FocusWindow { id: w2 });
    desk.apply(Action::FocusDirection(Direction::Down));
    assert_eq!(desk.state.focused_window(), Some(w3), "{layout_id}");
    for dir in [Direction::Down, Direction::Right] {
        desk.apply(Action::FocusDirection(dir));
        assert_eq!(desk.state.focused_window(), Some(w3), "{layout_id}");
    }
}

fn assert_tiled_moves(desk: &mut Desktop<'_>, [w1, w2, w3]: [WindowId; 3], layout_id: &str) {
    // MoveDirection: win3 + Left swaps with left win1 (moving win3 into left slot and
    // leaving win2 untouched at top-right).
    desk.apply(Action::MoveDirection(Direction::Left));
    assert_eq!(desk.state.focused_window(), Some(w3), "{layout_id}");
    assert_eq!(
        desk.state.active_workspace_window_order(),
        vec![w3, w2, w1],
        "{layout_id}: MoveDirection(Left) from w3 must swap with w1, not w2"
    );

    assert_tiled_slots(desk, [w3, w2, w1], layout_id);
    // MoveDirection from left win3 in Down/Up/Left -> no-op.
    for dir in [Direction::Down, Direction::Up, Direction::Left] {
        desk.apply(Action::MoveDirection(dir));
        assert_eq!(
            desk.state.active_workspace_window_order(),
            vec![w3, w2, w1],
            "{layout_id}: MoveDirection({dir:?}) from left slot must be a no-op"
        );
    }

    // MoveDirection(Up) from bottom-right w1 swaps with top-right w2; Up/Right at top
    // edge are no-ops.
    desk.apply(Action::FocusWindow { id: w1 });
    desk.apply(Action::MoveDirection(Direction::Up));
    assert_eq!(
        desk.state.active_workspace_window_order(),
        vec![w3, w1, w2],
        "{layout_id}"
    );
    assert_eq!(desk.rect(w1), TOP_RIGHT, "{layout_id}");
    assert_eq!(desk.rect(w2), BOTTOM_RIGHT, "{layout_id}");
    for dir in [Direction::Up, Direction::Right] {
        desk.apply(Action::MoveDirection(dir));
        assert_eq!(
            desk.state.active_workspace_window_order(),
            vec![w3, w1, w2],
            "{layout_id}"
        );
    }
}

fn assert_dwindle_swap(layouts: &mut Layouts) {
    let mut desk = layouts.fresh_workspace(DEFAULT_DWINDLE_LAYOUT_ID, FULL_HD);
    let [w1, w2, w3, w4] = desk.add_windows();
    let w2_rect_before = desk.rect(w2);
    let w3_rect_before = desk.rect(w3);
    let w4_rect_before = desk.rect(w4);
    assert_eq!(desk.state.focused_window(), Some(w4));

    desk.apply(Action::MoveDirection(Direction::Up));
    assert_eq!(
        desk.state.active_workspace_window_order(),
        vec![w1, w4, w3, w2],
        "dwindle: MoveDirection(Up) from bottom-right w4 must swap with top-right w2"
    );

    desk.assert_rects(
        [
            (w4, w2_rect_before),
            (w3, w3_rect_before),
            (w2, w4_rect_before),
        ],
        DEFAULT_DWINDLE_LAYOUT_ID,
    );
}

fn assert_floating_navigation(desk: &mut Desktop<'_>, layout_id: &str) {
    // Place the three windows right-to-left, against creation order.
    let [w1, w2, w3] = desk.add_windows();
    let r1 = Rect::new(1300.0, 200.0, 400.0, 300.0);
    let r2 = Rect::new(700.0, 200.0, 400.0, 300.0);
    let r3 = Rect::new(100.0, 200.0, 400.0, 300.0);
    for (id, rect) in [(w1, r1), (w2, r2), (w3, r3)] {
        desk.apply(Action::SetFloatingRect { id, rect });
    }

    desk.apply(Action::FocusWindow { id: w2 });
    desk.apply(Action::FocusDirection(Direction::Right));
    assert_eq!(
        desk.state.focused_window(),
        Some(w1),
        "{layout_id}: Right from middle floating w2 (x=700) must focus rightmost w1 (x=1300)"
    );
    desk.apply(Action::FocusDirection(Direction::Right));
    assert_eq!(desk.state.focused_window(), Some(w1), "{layout_id}");

    desk.apply(Action::FocusDirection(Direction::Left));
    assert_eq!(desk.state.focused_window(), Some(w2), "{layout_id}");

    desk.apply(Action::FocusDirection(Direction::Left));
    assert_eq!(
        desk.state.focused_window(),
        Some(w3),
        "{layout_id}: Left from middle floating w2 (x=700) must focus leftmost w3 (x=100)"
    );
    desk.apply(Action::FocusDirection(Direction::Left));
    assert_eq!(desk.state.focused_window(), Some(w3), "{layout_id}");

    // MoveDirection on floating windows does not alter window order or rects.
    let order_before = desk.state.active_workspace_window_order();
    for dir in [
        Direction::Left,
        Direction::Right,
        Direction::Up,
        Direction::Down,
    ] {
        desk.apply(Action::MoveDirection(dir));
        assert_eq!(
            desk.state.active_workspace_window_order(),
            order_before,
            "{layout_id}: MoveDirection({dir:?}) on floating window must be a no-op"
        );

        desk.assert_rects([(w1, r1), (w2, r2), (w3, r3)], layout_id);
    }
}
