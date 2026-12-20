// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn three_finger_swipe_inertia_and_mod_scroll_axis() {
    let mut layout = Layout::scroll();
    layout.add_windows([1, 2, 3]);

    // Focus column 1 (camera_x = 0).
    layout.focus(1);
    let x1_before = layout.rect(1).x;

    // 3-finger horizontal swipe begin -> update (snaps springs 1:1) -> end (inertial projection focuses col 3!).
    layout.swipe(GesturePhase::Begin, 0.0, 0.0);
    layout.swipe(GesturePhase::Update, 400.0, 0.0);
    assert!(
        layout.state.snap_tiled_springs(),
        "live swipe update must snap springs 1:1"
    );
    assert_eq!(
        layout.rect(1).x,
        x1_before - 400.0,
        "strip must track 3-finger swipe offset 1:1"
    );

    // High positive horizontal velocity projects camera well onto column 3.
    layout.swipe(GesturePhase::End, 0.0, 8000.0);
    assert!(
        !layout.state.snap_tiled_springs(),
        "swipe end must re-enable spring smoothing"
    );
    assert_eq!(
        layout.state.focused_window(),
        Some(WindowId(3)),
        "inertial projection must land focus on column 3"
    );

    // Mod+Scroll left steps focus back to column 2.
    layout.apply(Action::LayoutScrollAxis {
        dx: 0.0,
        dy: -1.0,
        modifiers: KeyModifiers {
            mod_key: true,
            shift: false,
            ctrl: false,
        },
    });
    assert_eq!(layout.state.focused_window(), Some(WindowId(2)));
}

#[test]
fn interactive_drag_move_stack_and_resize_single_column() {
    let mut layout = Layout::scroll();
    layout.add_windows([1, 2]);

    resize_first_column(&mut layout);

    // Interactive move drag of window 2 onto top 25% of column 1 shifts window 1 into the lower
    // stack slot live without emitting a translucent drop_preview rect or mid-drag ConfigureWindow.
    let col1_before = layout.rect(1);
    let col1_center_x = col1_before.x + col1_before.width * 0.5;
    let w2_start_x = layout.rect(2).x + 100.0;
    let begin_fx = layout.apply(Action::BeginMove {
        window: WindowId(2),
        pointer: (w2_start_x, 500.0),
    });
    assert!(
        !begin_fx
            .iter()
            .any(|e| matches!(e, kylver_core::Effect::ConfigureWindow { .. })),
        "BeginMove in scroll must emit zero ConfigureWindow effects"
    );
    let update_fx = layout.apply(Action::UpdateGrab {
        pointer: (col1_center_x, 80.0),
    });
    assert!(
        !update_fx
            .iter()
            .any(|e| matches!(e, kylver_core::Effect::ConfigureWindow { .. })),
        "UpdateGrab during move in scroll must emit zero ConfigureWindow effects"
    );
    assert_eq!(
        layout.state.drop_preview(),
        None,
        "live layout-shift preview in scroll must suppress translucent drop_preview overlay"
    );
    assert!(
        layout.rect(1).y > col1_before.y && layout.rect(1).height < col1_before.height,
        "window 1 must preview its shifted lower stack slot mid-drag (before: {col1_before:?}, preview: {:?})",
        layout.rect(1)
    );
    let end_fx = layout.apply(Action::EndGrab);
    assert!(
        end_fx
            .iter()
            .any(|e| matches!(e, kylver_core::Effect::ConfigureWindow { .. })),
        "EndGrab in scroll must emit ConfigureWindow once on drop"
    );
    assert_eq!(layout.rect(2).x, layout.rect(1).x);
    assert!(
        layout.rect(2).y < layout.rect(1).y,
        "dropping on top 25% must stack window 2 above window 1"
    );
}

#[test]
fn single_tab_hides_indicator_drag_into_tabbed_column_and_swipe_cancel() {
    let mut layout = Layout::scroll();
    layout.add(1);
    layout.command("toggle_column_tabbed_display");
    // With `tab_indicator_hide_when_single = true`, a 1-window tabbed column suppresses `tab_strip`.
    assert!(layout.pose(1).tab_strip.is_none());
    assert_eq!(layout.pose(1).decorations, DecorationStyle::TilingBorder);

    // Add window 2 and drag-drop it onto the center of tabbed column 1 -> joins as tab 2!
    layout.add(2);
    let col1_cx = layout.rect(1).x + layout.rect(1).width * 0.5;
    let col1_cy = layout.rect(1).y + layout.rect(1).height * 0.5;
    let w2_sx = layout.rect(2).x + 100.0;
    layout.apply(Action::BeginMove {
        window: WindowId(2),
        pointer: (w2_sx, col1_cy),
    });
    layout.apply(Action::UpdateGrab {
        pointer: (col1_cx, col1_cy),
    });
    layout.apply(Action::EndGrab);
    layout.assert_visible_tab(2, &[1]);

    assert_eq!(layout.pose(2).decorations, DecorationStyle::TabStrip);
    assert_eq!(
        layout
            .pose(2)
            .tab_strip
            .as_ref()
            .expect("tabbed column with 2 windows must emit tab_strip")
            .tabs
            .len(),
        2
    );

    // 3-finger swipe cancel restores exact camera position.
    let x_before = layout.rect(2).x;
    layout.swipe(GesturePhase::Begin, 0.0, 0.0);
    layout.swipe(GesturePhase::Update, 250.0, 0.0);
    assert_eq!(layout.rect(2).x, x_before - 250.0);
    layout.swipe(GesturePhase::Cancel, 0.0, 0.0);
    assert_eq!(layout.rect(2).x, x_before);
    assert!(!layout.state.snap_tiled_springs());
}

#[test]
fn non_finite_inputs_invalid_specs_and_unknown_commands_are_safely_rejected() {
    let mut layout = Layout::scroll();

    // Unknown command on an EMPTY workspace must return handled = false.
    let empty_input = layout.state.layout_input_for_workspace(1);
    let unknown_fx = layout
        .reg
        .on_command(1, "totally_unknown_cmd", &BTreeMap::new(), &empty_input)
        .expect("unknown command must not error");
    assert!(!unknown_fx.handled);

    layout.add_windows([1, 2]);
    let w2_before = layout.rect(2).width;

    // Invalid relative pixel specs "+64p" and "+64x" must be rejected without mutating width.
    for bad_spec in ["+64p", "+64x", "-10p", "NaN"] {
        let args = text_arg("spec", bad_spec);

        let input = layout.state.layout_input_for_workspace(1);
        let fx = layout
            .reg
            .on_command(1, "set_column_width", &args, &input)
            .expect("bad spec must not error");
        assert!(!fx.handled, "spec `{bad_spec}` must be rejected");
        assert_eq!(layout.rect(2).width, w2_before);
    }

    reject_non_finite_targets(&mut layout);

    // Non-finite event deltas (ResizeFocused, GestureSwipe, ScrollAxis) must never poison poses.
    layout.resize(f32::NAN, f32::INFINITY);
    layout.swipe(GesturePhase::Begin, 0.0, 0.0);
    layout.swipe(GesturePhase::Update, f32::NAN, 0.0);
    layout.swipe(GesturePhase::End, 0.0, f32::INFINITY);
    layout.apply(Action::LayoutScrollAxis {
        dx: f32::NAN,
        dy: f32::NEG_INFINITY,
        modifiers: KeyModifiers {
            mod_key: true,
            shift: false,
            ctrl: false,
        },
    });

    for id in [1, 2] {
        let r = layout.rect(id);
        assert!(
            r.x.is_finite() && r.y.is_finite() && r.width.is_finite() && r.height.is_finite(),
            "pose rect for window {id} must stay finite: {r:?}"
        );
    }
}

#[test]
fn live_move_preview_shifts_columns_stacks_freezes_hit_test_and_reverts_on_cancel_and_cross_output()
{
    let mut layout = Layout::scroll();
    // Add a second independent output on the right for cross-output revert coverage.
    layout.add_right_output(kylver_core::OutputInsets::default());

    // Create two asymmetric columns on workspace 1: col 1 = 70% wide, col 2 = 30% wide.
    layout.add(1);
    layout.set_width("70%");

    layout.add(2);
    layout.set_width("30%");

    let r1_orig = layout.rect(1);
    let r2_orig = layout.rect(2);
    assert!(
        r1_orig.width > r2_orig.width + 400.0,
        "asymmetric columns required to verify frozen hit-test stability"
    );

    // 1. Begin moving narrow column 2 (window 2).
    let start_pt = (r2_orig.x + 80.0, r2_orig.y + 200.0);
    let begin_fx = layout.apply(Action::BeginMove {
        window: WindowId(2),
        pointer: start_pt,
    });
    assert!(
        !begin_fx
            .iter()
            .any(|e| matches!(e, kylver_core::Effect::ConfigureWindow { .. })),
        "BeginMove in scroll must emit zero ConfigureWindow effects"
    );
    assert_eq!(layout.state.drop_preview(), None);

    preview_left_insertion(&mut layout, r1_orig);

    preview_stack_after_crossing_outputs(&mut layout, r1_orig);

    layout.apply(Action::CancelGrab);
    assert!(layout.state.active_grab().is_none());
    assert_eq!(layout.state.drop_preview(), None);
    assert_restored_columns(&mut layout, r1_orig, r2_orig);

    preview_tab_drop(&mut layout);

    float_during_drag(&mut layout);
}

fn reject_non_finite_targets(layout: &mut Layout) {
    // Non-finite Float args (NaN / +Inf / -Inf) in index/workspace commands must be rejected safely.
    for bad_num in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let input = layout.state.layout_input_for_workspace(1);
        let mut idx_args = BTreeMap::new();
        idx_args.insert("index".to_owned(), LayoutValue::Float(bad_num));
        assert!(
            !layout
                .reg
                .on_command(1, "focus_column_index", &idx_args, &input)
                .expect("focus_column_index NaN/Inf")
                .handled
        );
        assert!(
            !layout
                .reg
                .on_command(1, "move_column_to_index", &idx_args, &input)
                .expect("move_column_to_index NaN/Inf")
                .handled
        );
        let mut ws_args = BTreeMap::new();
        ws_args.insert("target".to_owned(), LayoutValue::Float(bad_num));
        assert!(
            !layout
                .reg
                .on_command(1, "move_column_to_workspace", &ws_args, &input)
                .expect("move_column_to_workspace NaN/Inf")
                .handled
        );
    }
}

fn resize_first_column(layout: &mut Layout) {
    // Interactive resize on window 1 only resizes column 1 (leaving column 2 untouched!).
    let w1_before = layout.rect(1).width;
    let w2_before = layout.rect(2).width;
    layout.apply(Action::BeginResize {
        window: WindowId(1),
        pointer: (w1_before, 500.0),
        edges: Some(ResizeEdges::RIGHT),
    });
    layout.apply(Action::UpdateGrab {
        pointer: (w1_before + 100.0, 500.0),
    });
    assert!(layout.state.snap_tiled_springs());
    assert_eq!(layout.rect(1).width, w1_before + 100.0);
    assert_eq!(layout.rect(2).width, w2_before);
    layout.apply(Action::EndGrab);
    assert!(!layout.state.snap_tiled_springs());
    assert_eq!(layout.rect(1).width, w1_before + 100.0);
}

fn preview_left_insertion(layout: &mut Layout, r1_orig: Rect) {
    // 2. Drag w2 to x = r1_orig.x + r1_orig.width * 0.45 (left half of pre-drag col 1 -> new_col 1).
    //    In the preview layout `[w2 (30%), w1 (70%)]`, w1 shifts rightward to `r2_orig.width + gap`
    //    so this x now lies INSIDE previewed w1's left half! Because hit-testing uses frozen
    //    pre-drag column spans, nudging here must NOT oscillate!
    let preview_left_pt = (r1_orig.x + r1_orig.width * 0.45, 500.0);
    let u1_fx = layout.apply(Action::UpdateGrab {
        pointer: preview_left_pt,
    });
    assert!(
        !u1_fx
            .iter()
            .any(|e| matches!(e, kylver_core::Effect::ConfigureWindow { .. })),
        "UpdateGrab during move in scroll must emit zero ConfigureWindow effects"
    );
    assert_eq!(layout.state.drop_preview(), None);
    let r1_shifted = layout.rect(1);
    assert!(
        r1_shifted.x > r1_orig.x + 200.0,
        "w1 must shift right to make room for w2 in col 1 during live preview (orig={r1_orig:?}, shifted={r1_shifted:?})"
    );
    // Real state.columns order must remain `[1, 2]` mid-drag.
    let mid_order = layout
        .reg
        .overview_order(1, &layout.state.layout_input_for_workspace(1))
        .expect("overview order mid-drag");
    assert_eq!(
        mid_order,
        [1, 2].map(WindowId),
        "real scroll column order must remain untouched until EndGrab"
    );
    // Nudge 1px inside the overlap region: preview must remain rock-steady with zero oscillation!
    layout.apply(Action::UpdateGrab {
        pointer: (preview_left_pt.0 + 1.0, preview_left_pt.1),
    });
    assert_eq!(
        layout.rect(1),
        r1_shifted,
        "frozen pre-drag spans must prevent oscillation when previewed column shifts under pointer"
    );
}

fn preview_stack_after_crossing_outputs(layout: &mut Layout, r1_orig: Rect) {
    // 3. Drag onto independent output 2 -> origin output 1 live preview reverts cleanly!
    layout.apply(Action::UpdateGrab {
        pointer: (2400.0, 500.0),
    });
    assert_eq!(
        layout.rect(1),
        r1_orig,
        "dragging onto another independent output must revert scroll live preview on origin output"
    );

    // 4. Drag back over col 1 top 25% -> stack preview shifts w1 to bottom half, then CancelGrab
    //    cleanly reverts everything back to pre-drag columns & positions.
    layout.apply(Action::UpdateGrab {
        pointer: (r1_orig.x + r1_orig.width * 0.5, 80.0),
    });
    assert_eq!(layout.state.drop_preview(), None);
    assert!(
        layout.rect(1).y > r1_orig.y && layout.rect(1).height < r1_orig.height,
        "dragging over top 25% of col 1 must preview stacked lower half for w1"
    );
}

fn assert_restored_columns(layout: &mut Layout, r1_orig: Rect, r2_orig: Rect) {
    assert_eq!(layout.rect(1), r1_orig);
    assert_eq!(layout.rect(2), r2_orig);
    let post_cancel_order = layout
        .reg
        .overview_order(1, &layout.state.layout_input_for_workspace(1))
        .expect("overview order after cancel");
    assert_eq!(post_cancel_order, [1, 2].map(WindowId));
}

fn preview_tab_drop(layout: &mut Layout) {
    // 5. Verify tiled_rect is preserved during scroll live preview, hovering over a tabbed column
    //    keeps the dragged window visible with TilingBorder decorations, and toggling floating
    //    mid-drag cleanly clears both core active_grab and scroll active_drag.
    let w1_tiled_before = layout.state.window(WindowId(1)).expect("w1").tiled_rect;
    layout.focus(1);
    layout.command("toggle_column_tabbed_display");
    let col1_rect = layout.rect(1);
    let col2_rect = layout.rect(2);

    layout.apply(Action::BeginMove {
        window: WindowId(2),
        pointer: (col2_rect.x + 80.0, col2_rect.y + 200.0),
    });
    // Hover over the center of tabbed column 1 (resolves to drop_target.kind == "tab").
    layout.apply(Action::UpdateGrab {
        pointer: (
            col1_rect.x + col1_rect.width * 0.5,
            col1_rect.y + col1_rect.height * 0.5,
        ),
    });
    assert_eq!(
        layout.state.window(WindowId(1)).expect("w1").tiled_rect,
        w1_tiled_before,
        "scroll live preview must not overwrite win.tiled_rect with transient preview poses"
    );
    let dragged_pose = layout.pose(2);
    assert!(
        !dragged_pose.hidden,
        "dragged window must stay visible when hovering over a tabbed column"
    );
    assert_eq!(
        dragged_pose.decorations,
        DecorationStyle::TilingBorder,
        "dragged window must retain TilingBorder decorations when hovering over a tabbed column"
    );
    assert!(
        dragged_pose.tab_strip.is_none(),
        "dragged window must not carry a tab_strip while floating under the cursor"
    );
    let col1_preview_pose = layout.pose(1);
    assert!(
        !col1_preview_pose.hidden,
        "hovered tabbed column's existing active tab must remain visible during preview"
    );
    assert_eq!(col1_preview_pose.decorations, DecorationStyle::TabStrip);
    assert_eq!(
        col1_preview_pose
            .tab_strip
            .as_ref()
            .expect("hovered tabbed column must show preview tab_strip")
            .tabs
            .len(),
        2
    );
}

fn float_during_drag(layout: &mut Layout) {
    // Toggle floating on the dragged window mid-drag -> clears grab and scroll active_drag cleanly.
    layout.apply(Action::ToggleFloating { id: WindowId(2) });
    assert!(
        layout.state.active_grab().is_none(),
        "toggling floating mid-drag in scroll must clear core active_grab"
    );
    assert!(layout.state.window(WindowId(2)).expect("w2").floating);
    let w2_float_rect = layout.rect(2);
    // Subsequent UpdateGrab must be ignored and col 1 must no longer show a 2-tab preview!
    layout.apply(Action::UpdateGrab {
        pointer: (100.0, 100.0),
    });
    assert_eq!(layout.rect(2), w2_float_rect);
    assert!(
        layout.pose(1).tab_strip.is_none(),
        "clearing scroll active_drag on mid-drag float toggle must revert tabbed preview"
    );
}
