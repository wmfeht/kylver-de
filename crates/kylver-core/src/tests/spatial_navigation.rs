// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn focus_direction_fallback_navigates_spatially_within_layer() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let w1 = WindowId(1);
    let w2 = WindowId(2);
    let w3 = WindowId(3);
    let w4 = WindowId(4);
    let w5 = WindowId(5);

    for id in [w1, w2, w3, w4, w5] {
        let _ = reduce(&mut state, Action::WindowAdded { id });
    }

    // w1 and w2 stay tiled. Float w3 (right), w4 (left, created AFTER w3 to verify spatial
    // order beats creation order), and w5 (below w4). Give w3 a taller height than w4 so
    // pressing Down from w4 must NOT jump sideways to w3.
    let _ = reduce(
        &mut state,
        Action::SetFloatingRect {
            id: w3,
            rect: Rect::new(700.0, 100.0, 400.0, 420.0),
        },
    );
    let _ = reduce(
        &mut state,
        Action::SetFloatingRect {
            id: w4,
            rect: Rect::new(100.0, 100.0, 400.0, 300.0),
        },
    );
    let _ = reduce(
        &mut state,
        Action::SetFloatingRect {
            id: w5,
            rect: Rect::new(100.0, 500.0, 400.0, 300.0),
        },
    );
    let _ = reduce(&mut state, Action::FocusWindow { id: w4 });
    assert_eq!(state.focused_window(), Some(w4));

    // Right from w4 (x=100) goes to w3 (x=700), even though w3 has lower WindowId.
    let _ = reduce(&mut state, Action::FocusDirection(Direction::Right));
    assert_eq!(state.focused_window(), Some(w3));

    // Right from rightmost floating window w3 stays on w3 (never jumps to tiled w1/w2).
    let _ = reduce(&mut state, Action::FocusDirection(Direction::Right));
    assert_eq!(state.focused_window(), Some(w3));

    // Left from w3 returns to w4.
    let _ = reduce(&mut state, Action::FocusDirection(Direction::Left));
    assert_eq!(state.focused_window(), Some(w4));

    // Left from leftmost floating window w4 stays on w4 (never jumps to tiled w1/w2).
    let _ = reduce(&mut state, Action::FocusDirection(Direction::Left));
    assert_eq!(state.focused_window(), Some(w4));

    // Down from w4 picks w5 (directly below), not w3 (sideways + taller).
    let _ = reduce(&mut state, Action::FocusDirection(Direction::Down));
    assert_eq!(state.focused_window(), Some(w5));

    // Up from w5 returns to w4.
    let _ = reduce(&mut state, Action::FocusDirection(Direction::Up));
    assert_eq!(state.focused_window(), Some(w4));

    // Removing w5 leaves only w4 (y:100..400) and taller w3 (y:100..520) side by side:
    // Down from w4 must NOT jump sideways to w3.
    let _ = reduce(&mut state, Action::WindowRemoved { id: w5 });
    let _ = reduce(&mut state, Action::FocusWindow { id: w4 });
    let _ = reduce(&mut state, Action::FocusDirection(Direction::Down));
    assert_eq!(state.focused_window(), Some(w4));

    // Tiled focus stays in the tiled layer and never jumps into floating w3/w4.
    let _ = reduce(&mut state, Action::FocusWindow { id: w1 });
    let _ = reduce(&mut state, Action::FocusDirection(Direction::Right));
    assert_eq!(state.focused_window(), Some(w2));
    let _ = reduce(&mut state, Action::FocusDirection(Direction::Right));
    assert_eq!(state.focused_window(), Some(w2));
    let _ = reduce(&mut state, Action::FocusDirection(Direction::Left));
    assert_eq!(state.focused_window(), Some(w1));
}

#[test]
fn focus_direction_fallback_handles_floating_layout_and_skips_hidden() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let _ = reduce(
        &mut state,
        Action::SetAvailableLayouts {
            layouts: vec!["kylver.floating".to_owned()],
            default_layout: "kylver.floating".to_owned(),
        },
    );
    let w1 = WindowId(1);
    let w2 = WindowId(2);
    let w3 = WindowId(3);
    for id in [w1, w2, w3] {
        let _ = reduce(&mut state, Action::WindowAdded { id });
    }
    // Cascaded overlapping windows on a floating-layout workspace (only w2 has pinned
    // `floating = true`, while w1/w3 are unpinned floating-layout windows).
    state.windows.get_mut(&w1).expect("w1").desired_pose.rect =
        Rect::new(100.0, 100.0, 600.0, 400.0);
    state.windows.get_mut(&w2).expect("w2").floating = true;
    state.windows.get_mut(&w2).expect("w2").desired_pose.rect =
        Rect::new(140.0, 140.0, 600.0, 400.0);
    state.windows.get_mut(&w3).expect("w3").desired_pose.rect =
        Rect::new(180.0, 180.0, 600.0, 400.0);
    state.windows.get_mut(&w2).expect("w2").desired_pose.hidden = true;
    state.focused = Some(w1);

    // Hidden w2 is skipped; Right from w1 focuses w3.
    let _ = reduce(&mut state, Action::FocusDirection(Direction::Right));
    assert_eq!(state.focused_window(), Some(w3));

    // Left from w3 returns to w1.
    let _ = reduce(&mut state, Action::FocusDirection(Direction::Left));
    assert_eq!(state.focused_window(), Some(w1));
}

fn assert_master_and_stack(state: &CompositorState, windows: [WindowId; 3]) {
    let left_rect = Rect::new(12.0, 12.0, 1037.0, 1056.0);
    let top_right_rect = Rect::new(1059.0, 12.0, 849.0, 523.0);
    let bottom_right_rect = Rect::new(1059.0, 545.0, 849.0, 523.0);
    assert_eq!(state.active_workspace_window_order(), windows);
    let slots = windows.map(|id| state.window(id).expect("tile").desired_pose.rect);
    assert_eq!(slots, [left_rect, top_right_rect, bottom_right_rect]);
}

#[test]
fn directional_moves_swap_visible_neighbors_and_stop_at_boundaries() {
    let (mut state, [w1, w2, w3]) = desktop(Size::new(1920, 1080));
    assert_master_and_stack(&state, [w1, w2, w3]);
    assert_eq!(state.focused_window(), Some(w3));
    let _ = reduce(&mut state, Action::MoveDirection(Direction::Left));
    assert_eq!(state.focused_window(), Some(w3));
    assert_master_and_stack(&state, [w3, w2, w1]);

    // Nothing exists below, above, or left of master slot w3 -> no-ops.
    for dir in [Direction::Down, Direction::Up, Direction::Left] {
        let _ = reduce(&mut state, Action::MoveDirection(dir));
        assert_eq!(
            state.active_workspace_window_order(),
            vec![w3, w2, w1],
            "MoveDirection({dir:?}) from master slot must be a no-op"
        );
    }

    // MoveDirection(Up) from bottom-right w1 swaps with top-right w2; repeating Up or Right
    // from top-right is a no-op.
    let _ = reduce(&mut state, Action::FocusWindow { id: w1 });
    let _ = reduce(&mut state, Action::MoveDirection(Direction::Up));
    assert_master_and_stack(&state, [w3, w1, w2]);
    for dir in [Direction::Up, Direction::Right] {
        let _ = reduce(&mut state, Action::MoveDirection(dir));
        assert_eq!(
            state.active_workspace_window_order(),
            vec![w3, w1, w2],
            "MoveDirection({dir:?}) from top-right slot must be a no-op"
        );
    }

    // Hidden tiled neighbor is skipped by MoveDirection.
    state.windows.get_mut(&w3).expect("w3").desired_pose.hidden = true;
    let _ = reduce(&mut state, Action::MoveDirection(Direction::Left));
    assert_eq!(state.active_workspace_window_order(), vec![w3, w1, w2]);
    state.windows.get_mut(&w3).expect("w3").desired_pose.hidden = false;
}

#[test]
fn floating_window_ignores_directional_moves_above_tiled_neighbors() {
    let (mut state, [_, _, _]) = desktop(Size::new(1920, 1080));
    let f1 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: f1 });
    let _ = reduce(
        &mut state,
        Action::SetFloatingRect {
            id: f1,
            rect: Rect::new(400.0, 200.0, 500.0, 400.0),
        },
    );
    let order_before_float_move = state.active_workspace_window_order();
    for dir in [
        Direction::Left,
        Direction::Right,
        Direction::Up,
        Direction::Down,
    ] {
        let _ = reduce(&mut state, Action::MoveDirection(dir));
        assert_eq!(
            state.active_workspace_window_order(),
            order_before_float_move
        );
        assert_eq!(
            state.window(f1).expect("f1").desired_pose.rect,
            Rect::new(400.0, 200.0, 500.0, 400.0)
        );
    }
}

#[test]
fn floating_layout_ignores_directional_moves_for_unpinned_windows() {
    let mut float_state = CompositorState::new(Size::new(1920, 1080));
    let _ = reduce(
        &mut float_state,
        Action::SetAvailableLayouts {
            layouts: vec!["kylver.floating".to_owned()],
            default_layout: "kylver.floating".to_owned(),
        },
    );
    let fw1 = float_state.allocate_window_id();
    let fw2 = float_state.allocate_window_id();
    let _ = reduce(&mut float_state, Action::WindowAdded { id: fw1 });
    let _ = reduce(&mut float_state, Action::WindowAdded { id: fw2 });
    float_state
        .windows
        .get_mut(&fw1)
        .expect("fw1")
        .desired_pose
        .rect = Rect::new(100.0, 100.0, 400.0, 300.0);
    float_state
        .windows
        .get_mut(&fw2)
        .expect("fw2")
        .desired_pose
        .rect = Rect::new(700.0, 100.0, 400.0, 300.0);
    let _ = reduce(&mut float_state, Action::FocusWindow { id: fw2 });
    let _ = reduce(&mut float_state, Action::MoveDirection(Direction::Left));
    assert_eq!(float_state.active_workspace_window_order(), vec![fw1, fw2]);
}

#[test]
fn find_window_in_direction_handles_zero_gap_edges_and_tall_adjacent_windows() {
    let (mut state, [w1, w2, w3]) = desktop(Size::new(1920, 1080));

    // Zero-gap touching edge: narrow tall w1 (x=0..200, y=0..1080) touching small bottom-right
    // w2 (x=200..400, y=900..1080). Down from w1 must NOT jump sideways across the shared edge.
    state.windows.get_mut(&w1).expect("w1").desired_pose.rect = Rect::new(0.0, 0.0, 200.0, 1080.0);
    state.windows.get_mut(&w2).expect("w2").desired_pose.rect =
        Rect::new(200.0, 900.0, 200.0, 180.0);
    state.windows.get_mut(&w3).expect("w3").desired_pose.hidden = true;
    state.focused = Some(w1);
    assert_eq!(find_window_in_direction(&state, Direction::Down), None);

    // Tall adjacent w2 immediately left of small bottom w3, with same-row w1 behind w2:
    // Left from w3 must select immediately adjacent w2, never skipping over it to w1.
    state.windows.get_mut(&w3).expect("w3").desired_pose.hidden = false;
    state.windows.get_mut(&w1).expect("w1").desired_pose.rect =
        Rect::new(12.0, 900.0, 1032.0, 168.0);
    state.windows.get_mut(&w2).expect("w2").desired_pose.rect =
        Rect::new(1054.0, 12.0, 200.0, 1056.0);
    state.windows.get_mut(&w3).expect("w3").desired_pose.rect =
        Rect::new(1264.0, 900.0, 644.0, 168.0);
    state.focused = Some(w3);
    assert_eq!(find_window_in_direction(&state, Direction::Left), Some(w2));
}
