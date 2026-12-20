// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn window_insertion_right_of_focused_without_shrinking_existing_columns() {
    // Output 1920x1080, outer = 12, inner = 10 => viewport_w = 1896, viewport_h = 1056.
    // Gap-aware 0.5 column width = floor((1896 + 10) * 0.5 - 10 + 1e-6) = 943.
    let mut layout = Layout::scroll();

    layout.add(1);
    assert_eq!(layout.rect(1).width, 943.0);
    assert_eq!(layout.rect(1).height, 1056.0);

    // Add window 2: window 1's size MUST NOT shrink.
    let fx2 = layout.add(2);
    layout.assert_widths(&[1, 2], 943.0);
    assert!(layout.rect(2).x > layout.rect(1).x);
    for fx in &fx2 {
        if let Effect::ConfigureWindow { id, size, .. } = fx
            && *id == WindowId(1)
        {
            assert_eq!(
                *size,
                Size::new(943, 1056),
                "opening window 2 must never shrink window 1"
            );
        }
    }

    // Focus window 1, then open window 3 -> MUST insert immediately to the RIGHT of window 1
    // (between window 1 and window 2), leaving window 2 completely untouched (zero ConfigureWindow).
    layout.focus(1);
    let fx3 = layout.add(3);
    layout.assert_widths(&[1, 3, 2], 943.0);
    assert!(
        layout.rect(1).x < layout.rect(3).x && layout.rect(3).x < layout.rect(2).x,
        "window 3 must be inserted right of focused window 1 (between 1 and 2)"
    );
    assert!(
        !fx3.iter()
            .any(|fx| matches!(fx, Effect::ConfigureWindow { id, .. } if *id == WindowId(2))),
        "unfocused existing column (window 2) must receive zero ConfigureWindow reflows"
    );
}

#[test]
fn centering_modes_and_manual_center_commands() {
    let mut layout = Layout::scroll();
    // viewport_w = 1896, inner = 10, col_w = 943.
    layout.add_windows([1, 2, 3]);

    // Default mode: "never". Focus 1 -> camera_x = 0 (cols 1 & 2 visible).
    layout.focus(1);
    assert_eq!(layout.rect(1).x, 12.0);
    // Focus 2 (already fully visible) -> camera stays put at 0!
    layout.focus(2);
    assert_eq!(layout.rect(1).x, 12.0);
    assert_eq!(layout.rect(2).x, 12.0 + 943.0 + 10.0);

    // Mode "always": focusing column 1 centers column 1 in viewport.
    layout.set_center_mode("always");
    layout.focus(1);
    let vp_center = 12.0 + 1896.0 * 0.5;
    let c1_center = layout.rect(1).x + layout.rect(1).width * 0.5;
    assert!((c1_center - vp_center).abs() <= 1.0);

    // Mode "on-overflow": make col 2 wider (0.66667 = 1261px) so col 1 (943) + gap (10) + col 2 (1261) = 2214 > 1896.
    layout.set_center_mode("on-overflow");
    layout.focus(2);
    layout.set_width("0.66667");
    // Switch 1 -> 2: overflows viewport -> must center col 2!
    layout.focus(1);
    layout.focus(2);
    let c2_center = layout.rect(2).x + layout.rect(2).width * 0.5;
    assert!(
        (c2_center - vp_center).abs() <= 1.0,
        "on-overflow must center column 2 when prev+next exceed viewport"
    );

    // Manual `center_column` and `center_visible_columns` in "never" mode.
    let mut never_args = BTreeMap::new();
    never_args.insert("mode".to_owned(), LayoutValue::String("never".to_owned()));
    layout.command_with("set_center_focused_column", never_args);
    // Shrink col 1 and col 2 to 0.33333 so both fit easily with spare space.
    for id in [1, 2] {
        layout.focus(id);
        layout.set_width("0.33333");
    }
    layout.focus(1);
    layout.command("center_column");
    let c1_after = layout.rect(1).x + layout.rect(1).width * 0.5;
    assert!((c1_after - vp_center).abs() <= 1.0);

    // Bring cols 1 & 2 into view from left, then `center_visible_columns`.
    layout.focus(2);
    layout.focus(1);
    layout.command("center_visible_columns");
    let group_left = layout.rect(1).x;
    let group_right = layout.rect(2).x + layout.rect(2).width;
    let group_center = (group_left + group_right) * 0.5;
    assert!(
        (group_center - vp_center).abs() <= 1.0,
        "center_visible_columns must center visible group: group_center={group_center}, vp_center={vp_center}"
    );
}

#[test]
fn hover_focusable_blocks_peeking_and_offscreen_columns() {
    // viewport_w = 1896, max_scroll = 0.0.
    // Make col 1 = 0.66667 (1261px) and col 2 = 0.5 (943px) -> col 2 peeks onto screen but overflows right edge!
    let mut layout = Layout::scroll();
    layout.add(1);
    layout.set_width("0.66667");
    layout.add_windows([2, 3]);

    // Focus col 1 -> camera_x = 0. Col 1 is fully visible; col 2 peeks; col 3 is completely off-screen.
    layout.focus(1);
    assert!(layout.pose(1).hover_focusable);
    assert!(
        !layout.pose(2).hover_focusable,
        "peeking edge column must not be hover_focusable when max_scroll = 0.0"
    );
    assert!(
        !layout.pose(3).hover_focusable,
        "off-screen column must not be hover_focusable"
    );
}

#[test]
fn column_width_presets_set_maximize_expand_and_edges() {
    let mut layout = Layout::scroll();
    layout.apply(Action::SetTopInset(36));
    // viewport_w = 1896, inner = 10.
    // Presets (floored): 0.33333 -> 625, 0.5 -> 943, 0.66667 -> 1260.
    layout.add(1);
    assert_eq!(layout.rect(1).width, 943.0);

    // Forward preset cycle: 0.5 -> 0.66667 -> 0.33333 -> 0.5.
    layout.command("switch_preset_column_width");
    assert_eq!(layout.rect(1).width, 1260.0);
    layout.command("switch_preset_column_width");
    assert_eq!(layout.rect(1).width, 625.0);

    // Backwards preset cycle: 0.33333 -> 0.66667.
    layout.command_with(
        "switch_preset_column_width",
        Args::from([("backwards".to_owned(), LayoutValue::Bool(true))]),
    );
    assert_eq!(layout.rect(1).width, 1260.0);

    // `set_column_width` absolute px and relative %.
    layout.set_width("800px");
    assert_eq!(layout.rect(1).width, 800.0);

    layout.set_width("+10%");
    assert!(layout.rect(1).width > 980.0);

    // `resize_focused` works even on a lone 1-column workspace!
    let before_resize_w = layout.rect(1).width;
    layout.resize(-40.0, 0.0);
    assert_eq!(layout.rect(1).width, before_resize_w - 40.0);

    // `set_column_width` "auto" uses client committed width.
    layout.apply(Action::WindowCommittedSize {
        id: WindowId(1),
        size: Size::new(720, 600),
    });
    layout.set_width("auto");
    assert_eq!(layout.rect(1).width, 720.0);

    // `maximize_column` toggles full viewport width and restores saved width.
    layout.command("maximize_column");
    assert_eq!(layout.rect(1).width, 1896.0);
    layout.command("maximize_column");
    assert_eq!(layout.rect(1).width, 720.0);

    // `expand_column_to_available_width` with two visible columns (625px + 625px -> expands col 2 to 1261px).
    layout.set_width("0.33333");
    layout.add(2);
    layout.set_width("0.33333");
    layout.command("expand_column_to_available_width");
    assert_eq!(layout.rect(1).width, 625.0);
    assert_eq!(layout.rect(2).width, 1261.0);
    assert_eq!(layout.rect(1).width + 10.0 + layout.rect(2).width, 1896.0);

    // `toggle_maximize_window_to_edges`: fills (0, top_inset, 1920, 1080 - 36) with no decorations.
    layout.command("toggle_maximize_window_to_edges");
    let edge_pose = layout.pose(2);
    assert_eq!(edge_pose.rect, Rect::new(0.0, 36.0, 1920.0, 1044.0));
    assert_eq!(edge_pose.decorations, DecorationStyle::None);
    assert_eq!(edge_pose.z_index, 40);
    layout.command("toggle_maximize_window_to_edges");
    assert_eq!(layout.pose(2).decorations, DecorationStyle::TilingBorder);
}

#[test]
fn consume_expel_vertical_stacking_and_window_heights() {
    let mut layout = Layout::scroll();
    // viewport_h = 1056, inner = 10.
    layout.add_windows([1, 2]);
    assert_eq!(layout.rect(1).height, 1056.0);

    // Focus 2 (right column) and `consume_or_expel_left` -> stacks 2 below 1 inside col 1!
    layout.command("consume_or_expel_left");
    assert_eq!(layout.rect(1).x, layout.rect(2).x);
    assert!(layout.rect(2).y > layout.rect(1).y);
    assert_eq!(layout.rect(1).height + 10.0 + layout.rect(2).height, 1056.0);

    // Focus up moves to window 1; focus down returns to window 2.
    layout.apply(Action::FocusDirection(Direction::Up));
    assert_eq!(layout.state.focused_window(), Some(WindowId(1)));
    layout.apply(Action::FocusDirection(Direction::Down));
    assert_eq!(layout.state.focused_window(), Some(WindowId(2)));

    // `set_window_height` and `reset_window_height` on stacked window 2.
    layout.set_height("300px");
    assert_eq!(layout.rect(2).height, 300.0);
    assert_eq!(layout.rect(1).height, 1056.0 - 10.0 - 300.0);

    layout.command("reset_window_height");
    assert!((layout.rect(1).height - layout.rect(2).height).abs() <= 1.0);

    // `consume_or_expel_right` expels window 2 out into a new column to the right!
    layout.command("consume_or_expel_right");
    assert!(layout.rect(2).x > layout.rect(1).x);
    for id in [1, 2] {
        assert_eq!(layout.rect(id).height, 1056.0);
    }

    // `focus_direction("down")` at bottom edge switches workspace down (1 -> 2).
    assert_eq!(layout.state.active_workspace(), 1);
    layout.apply(Action::FocusDirection(Direction::Down));
    assert_eq!(layout.state.active_workspace(), 2);
}

#[test]
fn tabbed_columns_zero_reflow_and_overview_order() {
    let mut layout = Layout::scroll();
    layout.add_windows([1, 2, 3]);

    // Stack window 2 into column 1 -> columns are [[1, 2], [3]].
    layout.focus(2);
    layout.command("consume_or_expel_left");

    // Toggle tabbed display on column 1 (active = window 2).
    layout.command("toggle_column_tabbed_display");
    let tab_rect = assert_tabbed_column(&layout);

    // Focusing inactive tab 1 switches visibility without changing either window's configured size!
    let fx_switch = layout.focus(1);
    layout.assert_visible_tab(1, &[2]);
    assert_eq!(layout.rect(1), tab_rect);
    assert_eq!(layout.rect(2), tab_rect);

    for fx in &fx_switch {
        if let Effect::ConfigureWindow { size, .. } = fx {
            assert_eq!(
                *size,
                Size::new(tab_rect.width as i32, tab_rect.height as i32),
                "switching tabs must never change window size"
            );
        }
    }

    // `overview_order` must walk left-to-right, including hidden background tab 2!
    let order = layout.order(1);

    assert_eq!(order, [1, 2, 3].map(WindowId));
}

#[test]
fn column_navigation_reordering_floating_and_edge_workspace_move() {
    let mut layout = Layout::scroll();
    layout.add_windows([1, 2, 3]);

    // `focus_column_first`, `focus_column_last`, `focus_column_index` (1-based).
    layout.command("focus_column_first");
    assert_eq!(layout.state.focused_window(), Some(WindowId(1)));
    layout.command("focus_column_last");
    assert_eq!(layout.state.focused_window(), Some(WindowId(3)));
    layout.command_with(
        "focus_column_index",
        Args::from([("index".to_owned(), LayoutValue::Int(2))]),
    );
    assert_eq!(layout.state.focused_window(), Some(WindowId(2)));

    // `move_column_to_first`, `move_column_to_last`, `move_column_to_index`.
    layout.command("move_column_to_first");
    let order1 = layout.order(1);
    assert_eq!(order1, [2, 1, 3].map(WindowId));

    layout.command("move_column_to_last");
    let order2 = layout.order(1);
    assert_eq!(order2, [1, 3, 2].map(WindowId));

    layout.command_with(
        "move_column_to_index",
        Args::from([("index".to_owned(), LayoutValue::Int(2))]),
    );
    let order3 = layout.order(1);
    assert_eq!(order3, [1, 2, 3].map(WindowId));

    // `Mod+Ctrl+Scroll` moves column left/right, and `MoveDirection(Left/Right)` swaps columns.
    layout.apply(Action::LayoutScrollAxis {
        dx: 0.0,
        dy: 1.0,
        modifiers: KeyModifiers {
            mod_key: true,
            shift: false,
            ctrl: true,
        },
    });
    let order4 = layout.order(1);
    assert_eq!(order4, [1, 3, 2].map(WindowId));

    // `consume_window_into_column` pulls right neighbor into focused column; `expel_window_from_column` expels it.
    layout.focus(1);
    layout.command("consume_window_into_column");
    assert_eq!(layout.rect(1).x, layout.rect(3).x);
    assert!(layout.rect(3).y > layout.rect(1).y);

    // `MoveDirection(Down)` inside stacked column swaps 1 below 3, then `switch_preset_window_height` works.
    layout.apply(Action::MoveDirection(Direction::Down));
    assert!(layout.rect(1).y > layout.rect(3).y);
    layout.command("switch_preset_window_height");
    assert!(layout.rect(1).height < layout.rect(3).height);

    // `MoveDirection(Down)` at bottom edge of column moves focused window 1 to workspace 2 and follows it!
    layout.apply(Action::MoveDirection(Direction::Down));
    assert_eq!(layout.state.active_workspace(), 2);
    layout.assert_workspace(&[1], 2);
    assert_eq!(layout.state.focused_window(), Some(WindowId(1)));

    // Floating a window removes it from the tiled strip; unfloating re-inserts it cleanly.
    layout.apply(Action::SwitchWorkspace(1));
    layout.apply(Action::ToggleFloating { id: WindowId(3) });
    assert!(layout.window(WindowId(3)).floating);
    layout.apply(Action::ToggleFloating { id: WindowId(3) });
    assert!(!layout.window(WindowId(3)).floating);
    let order_after_unfloat = layout.order(1);
    assert!(order_after_unfloat.contains(&WindowId(3)));
}

#[test]
fn closing_unfocused_earlier_tab_in_three_tab_column_preserves_active_tab() {
    let mut layout = Layout::scroll();
    layout.add_windows([1, 2]);
    layout.command("consume_or_expel_left");
    layout.add(3);
    layout.command("consume_or_expel_left");

    // Column 1 is [1, 2, 3]; make it tabbed with window 3 active & focused.
    layout.command("toggle_column_tabbed_display");
    assert_eq!(layout.state.focused_window(), Some(WindowId(3)));
    layout.assert_visible_tab(3, &[1, 2]);

    // Close unfocused earlier tab 1 -> active tab MUST stay window 3 (not shift to window 2!).
    layout.apply(Action::WindowRemoved { id: WindowId(1) });
    assert_eq!(layout.state.focused_window(), Some(WindowId(3)));
    assert!(!layout.pose(3).hidden, "active tab 3 must remain visible");
    assert!(layout.pose(2).hidden, "inactive tab 2 must remain hidden");
    let strip = layout
        .pose(3)
        .tab_strip
        .as_ref()
        .expect("2-tab column must keep tab_strip");
    assert_tabs(strip, &[2, 3], WindowId(3));
}

#[test]
fn many_columns_keep_unfocused_z_index_strictly_below_focused_and_maximized() {
    let mut layout = Layout::scroll();
    layout.add_windows(1..=15);

    // Focus column 1 and verify all 14 unfocused columns stay strictly below focused (10).
    layout.focus(1);
    assert_eq!(layout.pose(1).z_index, 10);
    for id in 2..=15 {
        assert!(
            layout.pose(id).z_index < 10,
            "unfocused column {id} z_index ({}) must stay strictly below focused (10)",
            layout.pose(id).z_index
        );
    }

    // Toggle maximized-to-edges on column 1 -> z_index = 40 strictly above all tiled windows.
    layout.command("toggle_maximize_window_to_edges");
    assert_eq!(layout.pose(1).z_index, 40);
    for id in 2..=15 {
        assert!(layout.pose(id).z_index < 40);
    }
}

#[test]
fn center_focused_column_override_does_not_bleed_across_workspaces() {
    let mut layout = Layout::scroll();
    // viewport_w = 1896, inner = 10, col_w = 943, base center_focused_column = "never".
    let vp_center = 12.0 + 1896.0 * 0.5;

    // Workspace 1: 3 columns, override center_focused_column to "always".
    layout.add_windows([1, 2, 3]);

    let mut always_args = BTreeMap::new();
    always_args.insert("mode".to_owned(), LayoutValue::String("always".to_owned()));
    layout.command_with("set_center_focused_column", always_args);

    layout.focus(1);
    let ws1_c1_center = layout.rect(1).x + layout.rect(1).width * 0.5;
    assert!(
        (ws1_c1_center - vp_center).abs() <= 1.0,
        "workspace 1 with `always` override must center column 1: c1_center={ws1_c1_center}, vp_center={vp_center}"
    );

    // Workspace 2: NO override -> MUST continue using base `"never"` (cached base untouched!).
    layout.apply(Action::SwitchWorkspace(2));
    layout.add_windows([10, 11, 12]);

    layout.focus(10);
    assert_eq!(
        layout.rect(10).x,
        12.0,
        "workspace 2 must stay flush left under base `never` mode (no bleed from workspace 1)"
    );
    // Focusing column 2 (already visible) keeps camera_x = 0 under `"never"`.
    layout.focus(11);
    assert_eq!(layout.rect(10).x, 12.0);
    assert_eq!(layout.rect(11).x, 12.0 + 943.0 + 10.0);

    // Switch back to workspace 1: its `"always"` override must still be intact.
    layout.apply(Action::SwitchWorkspace(1));
    layout.focus(2);
    let ws1_c2_center = layout.rect(2).x + layout.rect(2).width * 0.5;
    assert!(
        (ws1_c2_center - vp_center).abs() <= 1.0,
        "workspace 1 must retain its `always` override after visiting workspace 2"
    );

    // Switch back to workspace 2 once more to verify base `"never"` still holds.
    layout.apply(Action::SwitchWorkspace(2));
    layout.focus(10);
    assert_eq!(layout.rect(10).x, 12.0);
}

fn assert_tabbed_column(layout: &Layout) -> Rect {
    let p1 = layout.pose(1);
    let p2 = layout.pose(2);

    assert!(!p2.hidden);
    assert_eq!(p2.opacity, 1.0);
    assert_eq!(p2.decorations, DecorationStyle::TabStrip);
    let strip = p2
        .tab_strip
        .as_ref()
        .expect("active tab in multi-tab column must emit tab_strip");
    assert_eq!(strip.position, TabPosition::Left);
    assert!(!strip.place_within_column);
    assert_tabs(strip, &[1, 2], WindowId(2));

    // Inactive tab MUST be hidden with IDENTICAL rect (zero reflow!).
    assert!(p1.hidden);
    assert_eq!(p1.opacity, 0.0);
    assert_eq!(p1.z_index, -100);
    assert_eq!(p1.rect, p2.rect);
    p2.rect
}
