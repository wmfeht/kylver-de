// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn focus_cycle_follows_reordered_column_order_and_ignores_swap_master() {
    let mut layout = Layout::scroll();
    layout.add_windows(1..=4);
    assert_eq!(layout.order(1), [1, 2, 3, 4].map(WindowId));

    // Initial order: FocusNext from w4 cycles 1 -> 2 -> 3 -> 4.
    let seq = focus_cycle(&mut layout, Action::FocusNext, 4);

    assert_eq!(seq, [1, 2, 3, 4].map(WindowId));

    // Focus w1 and move it right twice: columns become [w2, w3, w1, w4].
    layout.focus(1);
    layout.apply(Action::MoveDirection(Direction::Right));
    layout.apply(Action::MoveDirection(Direction::Right));
    assert_eq!(layout.order(1), [2, 3, 1, 4].map(WindowId));
    assert_eq!(layout.state.focused_window(), Some(WindowId(1)));

    // FocusNext from w1 must follow column order: w4 -> w2 -> w3 -> w1.
    let next_seq = focus_cycle(&mut layout, Action::FocusNext, 4);

    assert_eq!(
        next_seq,
        [4, 2, 3, 1].map(WindowId),
        "FocusNext must follow on-screen column order after MoveDirection reordering"
    );

    // FocusPrev from w1 must mirror column order: w3 -> w2 -> w4 -> w1.
    let prev_seq = focus_cycle(&mut layout, Action::FocusPrev, 4);

    assert_eq!(
        prev_seq,
        [3, 2, 4, 1].map(WindowId),
        "FocusPrev must mirror on-screen column order after MoveDirection reordering"
    );

    // SwapMaster in scroll moves no columns and must not desync FocusNext/FocusPrev or state.order.
    layout.focus(3);
    let order_before_swap = layout.state.active_workspace_window_order();
    layout.apply(Action::SwapMaster);
    assert_eq!(
        layout.state.active_workspace_window_order(),
        order_before_swap,
        "SwapMaster must be a no-op on scroll layout"
    );
    assert_eq!(layout.order(1), [2, 3, 1, 4].map(WindowId));

    let after_swap_next = focus_cycle(&mut layout, Action::FocusNext, 4);

    assert_eq!(
        after_swap_next,
        [1, 4, 2, 3].map(WindowId),
        "SwapMaster in scroll must not alter FocusNext cycle"
    );

    check_insertion_in_cycle(&mut layout);
}

#[test]
fn focus_cycle_walks_stacked_and_tabbed_columns_top_to_bottom() {
    let mut layout = Layout::scroll();
    layout.add_windows(1..=4);

    // Focus w2, consume w3 into w2's column -> [[w1], [w2, w3], [w4]].
    layout.focus(2);
    layout.command("consume_window_into_column");
    assert_eq!(layout.order(1), [1, 2, 3, 4].map(WindowId));

    // Move stacked column right -> [[w1], [w4], [w2, w3]].
    layout.apply(Action::MoveDirection(Direction::Right));
    // Focus w3 and move it up within the stack -> [[w1], [w4], [w3, w2]].
    layout.focus(3);
    layout.apply(Action::MoveDirection(Direction::Up));
    assert_eq!(layout.order(1), [1, 4, 3, 2].map(WindowId));

    // Stacked column: FocusNext from w1 walks columns left-to-right, top-to-bottom within column.
    layout.focus(1);
    let stacked_next = focus_cycle(&mut layout, Action::FocusNext, 4);

    assert_eq!(
        stacked_next,
        [4, 3, 2, 1].map(WindowId),
        "FocusNext must walk columns left-to-right and stacked windows top-to-bottom"
    );

    let stacked_prev = focus_cycle(&mut layout, Action::FocusPrev, 4);

    assert_eq!(
        stacked_prev,
        [2, 3, 4, 1].map(WindowId),
        "FocusPrev must reverse column and stack order"
    );

    // Convert column 3 ([w3, w2]) to tabbed display with w3 active and w2 hidden.
    layout.focus(3);
    layout.command("toggle_column_tabbed_display");
    layout.assert_visible_tab(3, &[2]);

    cycle_through_tabs(&mut layout);
}

#[test]
fn focus_cycle_with_mixed_tiled_floating_and_fullscreen_in_scroll() {
    let mut layout = Layout::scroll();
    layout.add_windows(1..=5);

    // Float w4 and w5; reorder tiled columns [w1, w2, w3] -> [w2, w3, w1].
    layout.apply(Action::ToggleFloating { id: WindowId(4) });
    layout.apply(Action::ToggleFloating { id: WindowId(5) });
    layout.focus(1);
    layout.apply(Action::MoveDirection(Direction::Right));
    layout.apply(Action::MoveDirection(Direction::Right));
    assert_eq!(layout.order(1), [2, 3, 1].map(WindowId));

    // Canonical cycle order is tiled columns [w2, w3, w1] followed by floating [w4, w5].
    let next_seq = focus_cycle(&mut layout, Action::FocusNext, 5);

    assert_eq!(
        next_seq,
        [4, 5, 2, 3, 1].map(WindowId),
        "FocusNext must cycle tiled columns in order then floating windows"
    );

    // FocusPrev from w2 wraps to last floating window (w5), then w4, then last column (w1).
    layout.focus(2);
    let prev_seq = focus_cycle(&mut layout, Action::FocusPrev, 5);

    assert_eq!(
        prev_seq,
        [5, 4, 1, 3, 2].map(WindowId),
        "FocusPrev must reverse tiled + floating canonical order"
    );

    // Fullscreen on reordered w1: FocusNext moves to floating w4 (next in order) and exits fullscreen.
    layout.apply(Action::SetFullscreen {
        id: WindowId(1),
        fullscreen: true,
    });
    assert!(layout.window(WindowId(1)).fullscreen);
    let fs_next_fx = layout.apply(Action::FocusNext);
    assert_eq!(layout.state.focused_window(), Some(WindowId(4)));
    assert!(
        !layout.window(WindowId(1)).fullscreen,
        "FocusNext from fullscreen w1 to non-fullscreen w4 must exit fullscreen on w1"
    );
    assert!(
        fs_next_fx.iter().any(|fx| matches!(
            fx,
            Effect::ConfigureWindow {
                id,
                fullscreen: false,
                ..
            } if *id == WindowId(1)
        )),
        "exiting fullscreen on FocusNext must emit ConfigureWindow(fullscreen=false)"
    );

    check_tiled_fullscreen_cycle();

    check_two_fullscreen_windows();
}

fn focus_cycle(layout: &mut Layout, direction: Action, steps: usize) -> Vec<WindowId> {
    (0..steps)
        .map(|_| {
            layout.apply(direction.clone());
            layout.state.focused_window().expect("focused")
        })
        .collect()
}

fn check_insertion_in_cycle(layout: &mut Layout) {
    // Adding w5 while w2 is focused inserts w5 right of w2: [w2, w5, w3, w1, w4].
    layout.focus(2);
    layout.add(5);
    assert_eq!(layout.state.focused_window(), Some(WindowId(5)));
    assert_eq!(layout.order(1), [2, 5, 3, 1, 4].map(WindowId));
    layout.apply(Action::FocusNext);
    assert_eq!(layout.state.focused_window(), Some(WindowId(3)));
    layout.apply(Action::FocusPrev);
    assert_eq!(layout.state.focused_window(), Some(WindowId(5)));
    layout.apply(Action::FocusPrev);
    assert_eq!(layout.state.focused_window(), Some(WindowId(2)));
}

fn check_tiled_fullscreen_cycle() {
    // Tiled-only reordered columns [w2, w3, w1, w4] with fullscreen: FocusNext/FocusPrev follow
    // column order and exit fullscreen cleanly.
    let mut tiled = Layout::scroll();
    tiled.add_windows(1..=4);
    tiled.focus(1);
    tiled.apply(Action::MoveDirection(Direction::Right));
    tiled.apply(Action::MoveDirection(Direction::Right));
    assert_eq!(tiled.order(1), [2, 3, 1, 4].map(WindowId));

    tiled.apply(Action::SetFullscreen {
        id: WindowId(1),
        fullscreen: true,
    });
    tiled.apply(Action::FocusNext);
    assert_eq!(tiled.state.focused_window(), Some(WindowId(4)));
    assert!(!tiled.window(WindowId(1)).fullscreen);

    tiled.apply(Action::SetFullscreen {
        id: WindowId(1),
        fullscreen: true,
    });
    tiled.apply(Action::FocusPrev);
    assert_eq!(tiled.state.focused_window(), Some(WindowId(3)));
    assert!(!tiled.window(WindowId(1)).fullscreen);
}

fn check_two_fullscreen_windows() {
    // Two fullscreen windows in reordered columns [w2, w1]: cycling keeps both fullscreen and
    // raises the newly focused fullscreen window above the other.
    let mut pair = Layout::scroll();
    pair.add_windows([1, 2]);
    pair.focus(1);
    pair.apply(Action::MoveDirection(Direction::Right));
    assert_eq!(pair.order(1), [2, 1].map(WindowId));
    pair.apply(Action::SetFullscreen {
        id: WindowId(2),
        fullscreen: true,
    });
    pair.apply(Action::SetFullscreen {
        id: WindowId(1),
        fullscreen: true,
    });
    assert_eq!(pair.state.focused_window(), Some(WindowId(1)));
    pair.apply(Action::FocusNext);
    assert_eq!(pair.state.focused_window(), Some(WindowId(2)));
    assert!(pair.window(WindowId(1)).fullscreen && pair.window(WindowId(2)).fullscreen);
    assert!(pair.pose(2).z_index > pair.pose(1).z_index);
    pair.apply(Action::FocusPrev);
    assert_eq!(pair.state.focused_window(), Some(WindowId(1)));
    assert!(pair.window(WindowId(1)).fullscreen && pair.window(WindowId(2)).fullscreen);
    assert!(pair.pose(1).z_index > pair.pose(2).z_index);
}

fn cycle_through_tabs(layout: &mut Layout) {
    // Cycle forward across tabbed column: w4 -> w3 (visible) -> w2 (unhidden!) -> w1.
    layout.focus(4);
    layout.apply(Action::FocusNext);
    assert_eq!(layout.state.focused_window(), Some(WindowId(3)));
    layout.assert_visible_tab(3, &[2]);

    layout.apply(Action::FocusNext);
    assert_eq!(layout.state.focused_window(), Some(WindowId(2)));
    assert!(
        !layout.pose(2).hidden && layout.pose(3).hidden,
        "FocusNext onto a background tab must activate and unhide it"
    );

    layout.apply(Action::FocusNext);
    assert_eq!(layout.state.focused_window(), Some(WindowId(1)));

    // Cycle backward across tabbed column: w1 -> w2 (visible) -> w3 (unhidden!) -> w4.
    layout.apply(Action::FocusPrev);
    assert_eq!(layout.state.focused_window(), Some(WindowId(2)));
    assert!(!layout.pose(2).hidden && layout.pose(3).hidden);

    layout.apply(Action::FocusPrev);
    assert_eq!(layout.state.focused_window(), Some(WindowId(3)));
    assert!(
        !layout.pose(3).hidden && layout.pose(2).hidden,
        "FocusPrev onto an earlier tab must activate and unhide it"
    );

    layout.apply(Action::FocusPrev);
    assert_eq!(layout.state.focused_window(), Some(WindowId(4)));
}
