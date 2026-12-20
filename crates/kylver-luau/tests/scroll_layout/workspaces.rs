// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn move_column_to_workspace_and_close_neighbor_focus() {
    let mut layout = Layout::scroll();
    layout.add_windows([1, 2, 3, 4]);

    // Stack 2 into column 1 -> columns: [[1, 2], [3], [4]].
    layout.focus(2);
    layout.command("consume_or_expel_left");
    layout.command("toggle_column_tabbed_display");

    // Move column 1 (both windows 1 & 2!) to workspace 2.
    layout.move_column(LayoutValue::Int(2));

    layout.assert_workspace(&[1, 2], 2);
    layout.assert_workspace(&[3, 4], 1);

    // Closing column 3 focuses right neighbor (4); focus_column_first / move_column_to_first work.
    layout.focus(3);
    layout.apply(Action::WindowRemoved { id: WindowId(3) });
    assert_eq!(layout.state.focused_window(), Some(WindowId(4)));
}

#[test]
fn scroll_stash_unstash_and_overview_confirm_vs_pull_column_placement() {
    let mut layout = Layout::scroll();
    // Workspace 1: 3 columns [1, 2, 3] (50% each, so 1 & 2 fill viewport, 3 overflows right).
    layout.add_windows([1, 2, 3]);
    assert_eq!(layout.order(1), [1, 2, 3].map(WindowId));

    // Focus column 1 (so column 3 is scrolled off-screen to the right).
    layout.focus(1);
    assert!(
        layout.rect(3).x >= 1900.0,
        "column 3 should be scrolled off-screen right when column 1 is focused, got x={}",
        layout.rect(3).x
    );

    // 1. Same-workspace Overview Confirm on column 3: scrolls viewport to reveal column 3 without
    // reordering columns.
    confirm_overview(&mut layout, 3);

    assert_eq!(layout.state.focused_window(), Some(WindowId(3)));
    assert_eq!(layout.order(1), [1, 2, 3].map(WindowId));
    assert!(
        layout.rect(3).x >= 0.0 && layout.rect(3).x + layout.rect(3).width <= 1920.0,
        "Confirm on scroll column 3 must scroll viewport to reveal it: {:?}",
        layout.rect(3)
    );

    // 2. Stash column 2: scroll layout receives WindowRemoved and drops column 2 cleanly.
    layout.focus(2);
    layout.apply(Action::StashFocused);
    assert!(layout.state.is_window_stashed(WindowId(2)));
    assert_eq!(
        layout.order(1),
        [1, 3].map(WindowId),
        "scroll must drop stashed window 2 from columns immediately"
    );

    // 3. Focus column 1, then Confirm stashed window 2 in Overview -> unstashes and inserts as a
    // new column immediately adjacent to column 1 (`[1, 2, 3]`) and reveals it in viewport!
    layout.focus(1);
    confirm_overview(&mut layout, 2);

    assert!(!layout.state.is_window_stashed(WindowId(2)));
    assert_eq!(layout.state.focused_window(), Some(WindowId(2)));
    assert_eq!(
        layout.order(1),
        [1, 2, 3].map(WindowId),
        "unstashing into scroll must insert immediately right of the focused column (1)"
    );
    let restored = layout.rect(2);
    assert!(
        restored.x >= 0.0 && restored.x + restored.width <= 1920.0,
        "unstashed scroll column 2 must be scrolled into view: {:?}",
        restored
    );

    pull_from_next_workspace(&mut layout);
}

#[test]
fn move_column_to_workspace_preserves_preset_fixed_and_maximized_widths() {
    // Output 1920x1080, outer = 12, inner = 10 => vp.w = 1896.
    // Presets: 0.33333 => 625, 0.5 => 943, 0.66667 => 1260.
    let mut layout = Layout::scroll();
    layout.add_windows([1, 2]);

    // Issue #12 repro: cycle window 2 to 0.66667 preset (1260px), move to workspace 2 (never
    // previously initialized), then switch to workspace 2.
    layout.command("switch_preset_column_width");
    assert_eq!(layout.rect(2).width, 1260.0);

    layout.move_column(LayoutValue::Int(2));

    layout.assert_workspace(&[2], 2);
    layout.assert_focus_on(1, WindowId(1));

    layout.apply(Action::SwitchWorkspace(2));
    assert_eq!(layout.state.focused_window(), Some(WindowId(2)));
    assert_eq!(
        layout.rect(2).width,
        1260.0,
        "column preset width must survive move_column_to_workspace"
    );

    // Preset index must also survive: next preset cycles from 0.66667 (idx 3) to 0.33333 (idx 1).
    layout.command("switch_preset_column_width");
    assert_eq!(layout.rect(2).width, 625.0);

    // Manual fixed width survives relative `target = "down"` and `target = "up"` moves.
    layout.set_width("777px");
    assert_eq!(layout.rect(2).width, 777.0);

    layout.move_column(LayoutValue::String("down".to_owned()));
    layout.apply(Action::SwitchWorkspace(3));
    assert_eq!(layout.rect(2).width, 777.0);

    layout.move_column(LayoutValue::String("up".to_owned()));
    layout.apply(Action::SwitchWorkspace(2));
    assert_eq!(layout.rect(2).width, 777.0);

    // Maximized column state and saved pre-maximize width survive move_column_to_workspace.
    layout.command("maximize_column");
    assert_eq!(layout.rect(2).width, 1896.0);

    layout.move_column(LayoutValue::Int(4));
    layout.apply(Action::SwitchWorkspace(4));
    assert_eq!(layout.rect(2).width, 1896.0);

    layout.command("maximize_column");
    assert_eq!(
        layout.rect(2).width,
        777.0,
        "unmaximizing on target workspace must restore pre-maximize saved_width"
    );
}

#[test]
fn move_column_to_workspace_preserves_stacked_column_order_and_heights() {
    // Output 1920x1080, outer = 12, inner = 10 => vp.w = 1896, vp.h = 1056.
    let mut layout = Layout::scroll();
    layout.add_windows([1, 2, 3]);

    // Stack window 2 into column 1 -> columns [[1, 2], [3]].
    layout.focus(2);
    layout.command("consume_or_expel_left");

    // Focus top window 1, set column width to 1260px preset and window 1 height to 300px.
    layout.focus(1);
    layout.command("switch_preset_column_width");
    layout.set_height("300px");

    layout.assert_widths(&[1, 2], 1260.0);
    assert_eq!(layout.rect(1).x, layout.rect(2).x);
    assert_stack_heights(&layout);

    // Move the stacked column to workspace 2 while focused on top window 1.
    layout.move_column(LayoutValue::Int(2));

    layout.assert_workspace(&[1, 2], 2);
    layout.assert_workspace(&[3], 1);
    assert_eq!(layout.state.focused_window(), Some(WindowId(3)));

    // Switch to workspace 2: stack must remain ONE column with identical width, order, heights,
    // and focus on window 1.
    layout.apply(Action::SwitchWorkspace(2));
    assert_eq!(layout.state.focused_window(), Some(WindowId(1)));
    assert_eq!(layout.order(2), [1, 2].map(WindowId));
    assert_eq!(
        layout.rect(1).x,
        layout.rect(2).x,
        "stacked windows must arrive in a single column, not split into two columns"
    );
    layout.assert_widths(&[1, 2], 1260.0);
    assert_stack_heights(&layout);
}

#[test]
fn move_column_to_workspace_preserves_tabbed_display_and_active_tab() {
    let mut layout = Layout::scroll();
    layout.add_windows([1, 2, 3]);

    // Build a 3-window tabbed column [1, 2, 3], width 1100px, with middle tab 2 active.
    layout.focus(2);
    layout.command("consume_or_expel_left");
    layout.focus(3);
    layout.command("consume_or_expel_left");

    layout.set_width("1100px");
    layout.command("toggle_column_tabbed_display");
    layout.focus(2);

    layout.move_column(LayoutValue::Int(2));

    layout.apply(Action::SwitchWorkspace(2));
    assert_eq!(layout.state.focused_window(), Some(WindowId(2)));
    assert_eq!(layout.order(2), [1, 2, 3].map(WindowId));
    assert_eq!(layout.rect(2).width, 1100.0);
    layout.assert_visible_tab(2, &[1, 3]);

    assert_eq!(layout.pose(2).decorations, DecorationStyle::TabStrip);
    let strip = layout
        .pose(2)
        .tab_strip
        .as_ref()
        .expect("tabbed column must preserve tab_strip metadata");
    assert_tabs(strip, &[1, 2, 3], WindowId(2));
}

#[test]
fn move_column_to_workspace_inserts_next_to_target_focused_column() {
    let mut layout = Layout::scroll();

    // Seed workspace 2 with columns [[10], [20], [30]] and focus column 1 (`10`).
    layout.apply(Action::SwitchWorkspace(2));
    layout.add_windows([10, 20, 30]);
    layout.focus(10);

    // Build stacked column [1, 2] of width 700px on workspace 1 and move it to workspace 2.
    layout.apply(Action::SwitchWorkspace(1));
    layout.add_windows([1, 2]);
    layout.command("consume_or_expel_left");
    layout.set_width("700px");

    layout.move_column(LayoutValue::Int(2));

    layout.apply(Action::SwitchWorkspace(2));
    assert_eq!(layout.order(2), [10, 1, 2, 20, 30].map(WindowId));
    assert_eq!(layout.rect(1).x, layout.rect(2).x);
    for [left, right] in [[10, 1], [1, 20], [20, 30]] {
        assert!(layout.rect(left).x < layout.rect(right).x);
    }

    layout.assert_widths(&[1, 2], 700.0);
    layout.assert_widths(&[10, 20, 30], 943.0);
}

#[test]
fn move_direction_edge_workspace_crossing_preserves_column_width() {
    let mut layout = Layout::scroll();
    layout.add_windows([1, 2]);

    // Resize single-window column 2 to 1260px preset, then edge-move Down -> ws 2 and Up -> ws 1.
    layout.command("switch_preset_column_width");
    assert_eq!(layout.rect(2).width, 1260.0);

    for (dir, workspace) in [(Direction::Down, 2), (Direction::Up, 1), (Direction::Up, 1)] {
        // The second Up is a same-workspace no-op.
        layout.apply(Action::MoveDirection(dir));
        layout.assert_focus_on(workspace, WindowId(2));
        assert_eq!(layout.rect(2).width, 1260.0);
    }

    // Edge-move Down from bottom of a stacked column [3, 4] of width 800px carries 800px width
    // to workspace 2 with full viewport height while leaving 3 at 800px on workspace 1.
    layout.add_windows([3, 4]);
    layout.command("consume_or_expel_left");
    layout.set_width("800px");
    assert_eq!(layout.state.focused_window(), Some(WindowId(4)));

    layout.apply(Action::MoveDirection(Direction::Down));
    layout.assert_focus_on(2, WindowId(4));

    assert_eq!(layout.rect(4).width, 800.0);
    assert_eq!(layout.rect(4).height, 1056.0);

    layout.apply(Action::SwitchWorkspace(1));
    layout.assert_workspace(&[3], 1);
    assert_eq!(layout.rect(3).width, 800.0);
}

#[test]
fn move_column_to_workspace_edge_cases_same_ws_non_scroll_and_partial_close() {
    let mut layout = mixed_layouts();

    // 1. Moving to the same workspace is a complete no-op.
    layout.add_windows([1, 2]);
    layout.command("consume_or_expel_left");
    layout.command("switch_preset_column_width");
    layout.command("toggle_column_tabbed_display");
    let before_1 = layout.pose(1).clone();
    let before_2 = layout.pose(2).clone();

    layout.move_column(LayoutValue::Int(1));
    layout.assert_workspace(&[1, 2], 1);
    assert_eq!(layout.pose(1), &before_1);
    assert_eq!(layout.pose(2), &before_2);

    // 2. Moving a scroll column to `kylver.master` (ws 2) degrades gracefully without errors.
    layout.move_column(LayoutValue::Int(2));
    layout.apply(Action::SwitchWorkspace(2));
    layout.assert_workspace(&[1, 2], 2);
    assert!(!layout.pose(1).hidden);
    assert!(!layout.pose(2).hidden);
    assert!(
        layout.rect(1).x < layout.rect(2).x,
        "master layout must place windows 1 and 2 in master + stack columns"
    );

    // 3. Moving a scroll column to `kylver.dwindle` (ws 3) also degrades gracefully.
    layout.apply(Action::SwitchWorkspace(1));
    layout.add_windows([3, 4]);
    layout.command("consume_or_expel_left");
    layout.move_column(LayoutValue::Int(3));
    layout.apply(Action::SwitchWorkspace(3));
    layout.assert_workspace(&[3, 4], 3);
    assert!(layout.rect(3).width > 0.0 && layout.rect(4).width > 0.0);

    check_partial_arrival(&mut layout);
}

fn confirm_overview(layout: &mut Layout, id: u64) {
    layout.apply(Action::OpenOverview);
    layout.apply(Action::OverviewSelectWindow(WindowId(id)));
    layout.apply(Action::CloseOverview {
        mode: kylver_core::CloseOverviewMode::Confirm,
    });
}

fn pull_from_next_workspace(layout: &mut Layout) {
    // 4. Add window 4 on workspace 2, return to workspace 1 (focus column 1), open Overview,
    // preview ws 2, and PullToCurrent window 4 -> inserts adjacent to column 1 (`[1, 4, 2, 3]`)!
    layout.apply(Action::SwitchWorkspace(2));
    layout.add(4);
    layout.apply(Action::SwitchWorkspace(1));
    layout.focus(1);
    layout.apply(Action::OpenOverview);
    layout.apply(Action::OverviewSwitchWorkspaceDelta(1));
    assert_eq!(layout.state.overview().selected, Some(WindowId(4)));
    layout.apply(Action::CloseOverview {
        mode: kylver_core::CloseOverviewMode::PullToCurrent,
    });
    layout.assert_focus_on(1, WindowId(4));
    assert_eq!(
        layout.order(1),
        [1, 4, 2, 3].map(WindowId),
        "PullToCurrent into scroll must insert as a new column adjacent to focused column 1"
    );
}

fn assert_stack_heights(layout: &Layout) {
    assert_eq!(layout.rect(1).height, 300.0);
    assert_eq!(layout.rect(2).height, 746.0);
    assert!(layout.rect(1).y < layout.rect(2).y);
}

fn mixed_layouts() -> Layout {
    let mut layout = Layout {
        reg: LayoutPluginRegistry::discover(vec![layouts_dir()], Some(DEFAULT_SCROLL_LAYOUT_ID)),
        state: CompositorState::new(Size::new(1920, 1080)),
    };
    layout.apply(Action::SetAvailableLayouts {
        layouts: vec![
            DEFAULT_SCROLL_LAYOUT_ID.to_owned(),
            DEFAULT_MASTER_LAYOUT_ID.to_owned(),
            DEFAULT_DWINDLE_LAYOUT_ID.to_owned(),
        ],
        default_layout: DEFAULT_SCROLL_LAYOUT_ID.to_owned(),
    });

    // Configure ws 2 as `kylver.master` and ws 3 as `kylver.dwindle`.
    layout.apply(Action::SwitchWorkspace(2));
    layout.apply(Action::SetWorkspaceLayout(
        DEFAULT_MASTER_LAYOUT_ID.to_owned(),
    ));
    layout.apply(Action::SwitchWorkspace(3));
    layout.apply(Action::SetWorkspaceLayout(
        DEFAULT_DWINDLE_LAYOUT_ID.to_owned(),
    ));
    layout.apply(Action::SwitchWorkspace(1));
    layout
}

fn tabbed_column_metadata() -> LayoutValue {
    let mut meta_wins = Vec::new();
    for wid in [10_i64, 20, 30] {
        let mut w_tbl = BTreeMap::new();
        w_tbl.insert("id".to_owned(), LayoutValue::Int(wid));
        let mut h_tbl = BTreeMap::new();
        h_tbl.insert("kind".to_owned(), LayoutValue::String("auto".to_owned()));
        h_tbl.insert("weight".to_owned(), LayoutValue::Float(1.0));
        w_tbl.insert("height".to_owned(), LayoutValue::Map(h_tbl));
        w_tbl.insert("maximized_to_edges".to_owned(), LayoutValue::Bool(false));
        meta_wins.push(LayoutValue::Map(w_tbl));
    }
    let mut width_tbl = BTreeMap::new();
    width_tbl.insert("kind".to_owned(), LayoutValue::String("fixed".to_owned()));
    width_tbl.insert("px".to_owned(), LayoutValue::Int(1200));
    let mut meta_tbl = BTreeMap::new();
    meta_tbl.insert(
        "kind".to_owned(),
        LayoutValue::String("scroll_column".to_owned()),
    );
    meta_tbl.insert("version".to_owned(), LayoutValue::Int(1));
    meta_tbl.insert("windows".to_owned(), LayoutValue::List(meta_wins));
    meta_tbl.insert("width".to_owned(), LayoutValue::Map(width_tbl));
    meta_tbl.insert("maximized".to_owned(), LayoutValue::Bool(false));
    meta_tbl.insert(
        "display".to_owned(),
        LayoutValue::String("tabbed".to_owned()),
    );
    meta_tbl.insert("active_window_idx".to_owned(), LayoutValue::Int(2));
    LayoutValue::Map(meta_tbl)
}

fn check_partial_arrival(layout: &mut Layout) {
    // 4. Partial close before arrival: metadata references [10, 20, 30] with active_window_idx=2
    //    (window 20), but window 10 closed before arrival so only [20, 30] arrive on ws 5.
    layout.apply(Action::SwitchWorkspace(5));
    let metadata = tabbed_column_metadata();
    // Put windows 20 and 30 on ws 5 without running scroll's WindowAdded, then dispatch WindowsMovedIn.
    let _ = reduce_with_layout(
        &mut layout.state,
        Action::WindowAdded { id: WindowId(20) },
        None,
    );
    let _ = reduce_with_layout(
        &mut layout.state,
        Action::WindowAdded { id: WindowId(30) },
        None,
    );
    let input_ws5 = layout.state.layout_input_for_workspace(5);
    let fx = layout
        .reg
        .on_event(
            5,
            &LayoutEvent::WindowsMovedIn {
                windows: vec![
                    MovedWindow {
                        id: WindowId(20),
                        app_id: String::new(),
                        title: String::new(),
                    },
                    MovedWindow {
                        id: WindowId(30),
                        app_id: String::new(),
                        title: String::new(),
                    },
                ],
                metadata: Some(metadata),
            },
            &input_ws5,
        )
        .expect("WindowsMovedIn must succeed when a window closed before arrival");
    assert!(fx.handled);
    assert_eq!(fx.focus, Some(WindowId(20)));
    layout.focus(20);
    assert_eq!(layout.order(5), [20, 30].map(WindowId));
    assert_eq!(layout.rect(20).width, 1200.0);
    layout.assert_visible_tab(20, &[30]);
    let strip = layout
        .pose(20)
        .tab_strip
        .as_ref()
        .expect("tab_strip must still be preserved for surviving windows");
    assert_tabs(strip, &[20, 30], WindowId(20));
}
