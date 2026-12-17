// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn cancelled_resize_drag_preserves_proportion_width_and_auto_height() {
    let mut layout = Layout::scroll();
    layout.add_windows([1, 2]);
    layout.command("consume_or_expel_left");
    layout.add(3);

    // Column 1 has stacked [1, 2] with default 0.5 proportion width and auto heights.
    layout.focus(1);
    cancel_corner_resize(&mut layout);

    // Resize output from 1920x1080 to 1600x900:
    // If proportion 0.5 and auto height were truly preserved (not converted to fixed px!),
    // col 1 width becomes floor((1576 + 10) * 0.5 - 10 + 1e-6) = 783 and heights split 876 evenly!
    layout.apply(Action::OutputResized(Size::new(1600, 900)));
    assert_eq!(
        layout.rect(1).width,
        783.0,
        "cancelled resize must restore original proportion width, not fixed px"
    );
    assert_eq!(
        layout.rect(1).height,
        layout.rect(2).height,
        "cancelled resize must restore original auto height"
    );
    assert_eq!(layout.rect(1).height + 10.0 + layout.rect(2).height, 876.0);
}

#[test]
fn keyboard_column_resize_clamps_to_viewport_width_without_accumulation() {
    // Output 1920x1080, outer = 12, inner = 10 => viewport_w = 1896.
    // Issue #23 repro: 30 presses of +100px previously left the column at 3943px.
    let mut layout = Layout::scroll();
    layout.add(1);
    assert_eq!(layout.rect(1).width, 943.0);

    for _ in 0..30 {
        layout.resize(100.0, 0.0);
    }
    let at_max = layout.pose(1);
    assert_eq!(
        at_max.rect.width, 1896.0,
        "repeated +100px keyboard resize must clamp at working area width (vp.w)"
    );
    assert_eq!(at_max.rect.x, 12.0);
    assert!(at_max.hover_focusable);

    // One -100px press must shrink immediately from vp.w (no hidden accumulation past vp.w).
    layout.resize(-100.0, 0.0);
    assert_eq!(
        layout.rect(1).width,
        1796.0,
        "single -100px after upper clamp must shrink immediately from vp.w"
    );

    // Repeated -100px presses clamp at MIN_COL_WIDTH_PX (160) with no hidden underflow.
    for _ in 0..30 {
        layout.resize(-100.0, 0.0);
    }
    assert_eq!(layout.rect(1).width, 160.0);
    layout.resize(100.0, 0.0);
    assert_eq!(layout.rect(1).width, 260.0);

    // Multi-column workspace: growing col 1 clamps at vp.w without disturbing col 2.
    layout.add(2);
    assert_eq!(layout.rect(2).width, 943.0);
    layout.focus(1);
    for _ in 0..30 {
        layout.resize(100.0, 0.0);
    }
    assert_eq!(layout.rect(1).width, 1896.0);
    assert_eq!(layout.rect(2).width, 943.0);
    layout.resize(-100.0, 0.0);
    assert_eq!(layout.rect(1).width, 1796.0);

    // Respects configured struts: working area width = 1920 - 40 - 60 - 24 = 1796.
    let plugin = ScrollOverride::new();
    plugin
        .write_defaults(
            r#"default_column_width = "0.5"
strut_left = 40
strut_right = 60"#,
        )
        .expect("write manifest with struts");
    let mut strut = plugin.load();
    strut.add(1);
    for _ in 0..30 {
        strut.resize(100.0, 0.0);
    }
    assert_eq!(strut.rect(1).width, 1796.0);
    strut.resize(-100.0, 0.0);
    assert_eq!(strut.rect(1).width, 1696.0);
}

#[test]
fn set_column_width_interactive_resize_and_fixed_widths_clamp_to_viewport() {
    let mut layout = Layout::scroll();
    // viewport_w = 1896.
    layout.add(1);

    // 1. Relative pixel `set_column_width` (+100px / -100px and bare +100 / -100).
    for _ in 0..30 {
        layout.set_width("+100px");
    }
    assert_eq!(layout.rect(1).width, 1896.0);
    layout.set_width("-100px");
    assert_eq!(layout.rect(1).width, 1796.0);

    for _ in 0..10 {
        layout.set_width("+100");
    }
    assert_eq!(layout.rect(1).width, 1896.0);

    // 2. Relative percentage `set_column_width` (+10% / -10%).
    for _ in 0..20 {
        layout.set_width("+10%");
    }
    assert_eq!(layout.rect(1).width, 1896.0);
    layout.set_width("-10%");
    assert!(layout.rect(1).width < 1896.0);

    // 3. Oversized absolute pixel `set_column_width` clamps stored fixed px to vp.w.
    layout.set_width("5000px");
    assert_eq!(layout.rect(1).width, 1896.0);
    // Growing the output afterwards must stay at 1896 (not jump to 2536 from an unclamped 5000px).
    layout.apply(Action::OutputResized(Size::new(2560, 1080)));
    assert_eq!(layout.rect(1).width, 1896.0);
    layout.apply(Action::OutputResized(Size::new(1920, 1080)));
    layout.resize(-100.0, 0.0);
    assert_eq!(layout.rect(1).width, 1796.0);

    // 4. Interactive resize drag far past right edge clamps at vp.w with no accumulation.
    let start_w = layout.rect(1).width;
    layout.apply(Action::BeginResize {
        window: WindowId(1),
        pointer: (start_w, 500.0),
        edges: Some(ResizeEdges::RIGHT),
    });
    layout.apply(Action::UpdateGrab {
        pointer: (start_w + 3000.0, 500.0),
    });
    assert_eq!(layout.rect(1).width, 1896.0);
    layout.apply(Action::EndGrab);
    assert_eq!(layout.rect(1).width, 1896.0);
    layout.resize(-100.0, 0.0);
    assert_eq!(layout.rect(1).width, 1796.0);

    // 5. Existing fixed width clamps dynamically when output shrinks, restores on re-expand,
    //    and shrinks immediately from the clamped width if resized while small.
    layout.set_width("1400px");
    assert_eq!(layout.rect(1).width, 1400.0);

    layout.apply(Action::OutputResized(Size::new(1200, 800)));
    // vp.w = 1200 - 24 = 1176.
    assert_eq!(layout.rect(1).width, 1176.0);

    // Restoring the output restores the saved 1400px fixed width.
    layout.apply(Action::OutputResized(Size::new(1920, 1080)));
    assert_eq!(layout.rect(1).width, 1400.0);

    // Shrinking while output is 1200x800 starts from the visible 1176px (zero dead zone).
    layout.apply(Action::OutputResized(Size::new(1200, 800)));
    layout.resize(-100.0, 0.0);
    assert_eq!(layout.rect(1).width, 1076.0);

    // 6. Very narrow output (vp.w < MIN_COL_WIDTH_PX) must clamp cleanly without inverting bounds.
    layout.apply(Action::OutputResized(Size::new(120, 800)));
    // vp.w = 120 - 24 = 96.
    assert_eq!(layout.rect(1).width, 96.0);
    layout.resize(100.0, 0.0);
    assert_eq!(layout.rect(1).width, 96.0);
    layout.resize(-100.0, 0.0);
    assert_eq!(layout.rect(1).width, 96.0);
}

#[test]
fn stacked_window_height_resize_clamps_without_accumulation() {
    // Output 1920x1080, outer = 12, inner = 10 => vp.h = 1056.
    // With 2 stacked windows: avail_h = 1046, min_h = 100, max_h = 946.
    let mut layout = Layout::scroll();
    layout.add_windows([1, 2]);
    layout.command("consume_or_expel_left");

    // Focus top window 1 and grow height repeatedly via keyboard.
    layout.focus(1);
    for _ in 0..20 {
        layout.resize(0.0, 100.0);
    }
    assert_eq!(layout.rect(1).height, 946.0);
    assert_eq!(layout.rect(2).height, 100.0);

    // One -100px step shrinks immediately from 946 to 846.
    layout.resize(0.0, -100.0);
    assert_eq!(layout.rect(1).height, 846.0);
    assert_eq!(layout.rect(2).height, 200.0);

    // `set_window_height` oversized pixel spec clamps to max_h (946) with immediate -100px shrink.
    layout.set_height("5000px");
    assert_eq!(layout.rect(1).height, 946.0);
    assert_eq!(layout.rect(2).height, 100.0);

    layout.set_height("-100px");
    assert_eq!(layout.rect(1).height, 846.0);
    assert_eq!(layout.rect(2).height, 200.0);

    // Interactive vertical resize drag also clamps cleanly at max_h without accumulation.
    let start_h = layout.rect(1).height;
    layout.apply(Action::BeginResize {
        window: WindowId(1),
        pointer: (500.0, start_h),
        edges: Some(ResizeEdges::BOTTOM),
    });
    layout.apply(Action::UpdateGrab {
        pointer: (500.0, start_h + 2000.0),
    });
    assert_eq!(layout.rect(1).height, 946.0);
    assert_eq!(layout.rect(2).height, 100.0);
    layout.apply(Action::EndGrab);
    layout.resize(0.0, -100.0);
    assert_eq!(layout.rect(1).height, 846.0);
}

#[test]
fn scroll_resize_respects_window_min_and_max_size_hints() {
    use kylver_core::WindowSizeHints;

    let mut layout = Layout::scroll_at(Size::new(1600, 900));
    layout.add_windows([1, 2]);

    // Give W2 outer min_width = 704 and max_width = 904.
    layout.apply(Action::SetWindowSizeHints {
        id: WindowId(2),
        hints: WindowSizeHints {
            min_width: 704,
            min_height: 604,
            max_width: 904,
            max_height: 0,
        },
    });
    assert_eq!(layout.state.focused_window(), Some(WindowId(2)));

    check_keyboard_width_hints(&mut layout);

    check_drag_width_hints(&mut layout);

    // Stack W2 into W1's column and verify vertical min_height clamping on both windows.
    layout.command("consume_or_expel_left");

    // W2 (stacked lower window) has min_height = 604; shrinking W2 vertically must stop >= 604.
    for _ in 0..8 {
        layout.resize(0.0, -64.0);
        assert!(
            layout.rect(2).height >= 604.0,
            "stacked scroll window must not shrink below min_height 604 (got {})",
            layout.rect(2).height
        );
    }
    // Growing upper window W1 vertically must also not push W2 below min_height = 604.
    layout.focus(1);
    for _ in 0..8 {
        layout.resize(0.0, 64.0);
        assert!(
            layout.rect(2).height >= 604.0,
            "growing sibling must not shrink stacked window below min_height 604 (got {})",
            layout.rect(2).height
        );
    }

    // Min width exceeding viewport width must clamp cleanly to viewport without panicking.
    layout.apply(Action::SetWindowSizeHints {
        id: WindowId(1),
        hints: WindowSizeHints {
            min_width: 3000,
            min_height: 0,
            max_width: 0,
            max_height: 0,
        },
    });
    assert!(layout.rect(1).width <= 1600.0);
}

fn check_keyboard_width_hints(layout: &mut Layout) {
    // Repeated ResizeFocused { dx: -64 } stops cleanly at 704 without accumulation.
    for _ in 0..10 {
        layout.resize(-64.0, 0.0);
        assert!(
            layout.rect(2).width >= 704.0,
            "scroll column must not shrink below min_width 704 (got {})",
            layout.rect(2).width
        );
    }
    assert_eq!(layout.rect(2).width, 704.0);

    // Reversing immediately widens on the first step (no dead-zone accumulation).
    layout.resize(64.0, 0.0);
    assert_eq!(layout.rect(2).width, 768.0);

    // Growing past max_width stops cleanly at 904.
    for _ in 0..10 {
        layout.resize(64.0, 0.0);
        assert!(
            layout.rect(2).width <= 904.0,
            "scroll column must not exceed max_width 904 (got {})",
            layout.rect(2).width
        );
    }
    assert_eq!(layout.rect(2).width, 904.0);
}

fn check_drag_width_hints(layout: &mut Layout) {
    // Interactive drag resize also clamps to [704, 904].
    let r = layout.rect(2);
    layout.apply(Action::BeginResize {
        window: WindowId(2),
        pointer: (r.x + r.width, r.y + r.height * 0.5),
        edges: Some(ResizeEdges::RIGHT),
    });
    layout.apply(Action::UpdateGrab {
        pointer: (r.x + r.width - 500.0, r.y + r.height * 0.5),
    });
    assert_eq!(layout.rect(2).width, 704.0);
    layout.apply(Action::UpdateGrab {
        pointer: (r.x + r.width + 500.0, r.y + r.height * 0.5),
    });
    assert_eq!(layout.rect(2).width, 904.0);
    layout.apply(Action::EndGrab);
}

fn cancel_corner_resize(layout: &mut Layout) {
    let input = layout.state.layout_input_for_workspace(1);
    let start_w = layout.rect(1).width;
    let start_h = layout.rect(1).height;

    let _ = layout
        .reg
        .on_event(
            1,
            &LayoutEvent::DragBegin {
                kind: DragKind::Resize,
                window: WindowId(1),
                pointer: (start_w, start_h),
                edges: Some(ResizeEdges::BOTTOM_RIGHT),
            },
            &input,
        )
        .expect("drag begin");
    let _ = layout
        .reg
        .on_event(
            1,
            &LayoutEvent::DragUpdate {
                kind: DragKind::Resize,
                window: WindowId(1),
                pointer: (start_w + 180.0, start_h + 120.0),
            },
            &input,
        )
        .expect("drag update");
    let _ = layout
        .reg
        .on_event(
            1,
            &LayoutEvent::DragEnd {
                kind: DragKind::Resize,
                window: WindowId(1),
                pointer: (start_w + 180.0, start_h + 120.0),
                cancelled: true,
            },
            &input,
        )
        .expect("drag cancel");
}
