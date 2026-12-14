use super::*;

#[test]
fn floating_move_and_resize_update_bounds_one_to_one() {
    let mut state = CompositorState::new(Size::new(1000, 600));
    let w1 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::ToggleFloating { id: w1 });
    let start = state.window(w1).expect("w1").desired_pose.rect;

    let _ = reduce(
        &mut state,
        Action::BeginMove {
            window: w1,
            pointer: (200.0, 200.0),
        },
    );
    let _ = reduce(
        &mut state,
        Action::UpdateGrab {
            pointer: (260.0, 240.0),
        },
    );
    let _ = reduce(&mut state, Action::EndGrab);
    let moved = state.window(w1).expect("w1").desired_pose.rect;
    assert!((moved.x - (start.x + 60.0)).abs() < 0.01);
    assert!((moved.y - (start.y + 40.0)).abs() < 0.01);

    // Grabbing bottom-right corner grows width & height while keeping top-left anchored.
    let br_x = moved.x + moved.width - 20.0;
    let br_y = moved.y + moved.height - 20.0;
    let _ = reduce(
        &mut state,
        Action::BeginResize {
            window: w1,
            pointer: (br_x, br_y),
            edges: None,
        },
    );
    let _ = reduce(
        &mut state,
        Action::UpdateGrab {
            pointer: (br_x + 80.0, br_y + 50.0),
        },
    );
    let _ = reduce(&mut state, Action::EndGrab);
    let resized = state.window(w1).expect("w1").desired_pose.rect;
    assert!((resized.x - moved.x).abs() < 0.01);
    assert!((resized.y - moved.y).abs() < 0.01);
    assert!((resized.width - (moved.width + 80.0)).abs() < 0.01);
    assert!((resized.height - (moved.height + 50.0)).abs() < 0.01);

    // Grabbing top-left corner moves x/y while anchoring bottom-right corner.
    let tl_x = resized.x + 20.0;
    let tl_y = resized.y + 20.0;
    let anchor_r = resized.x + resized.width;
    let anchor_b = resized.y + resized.height;
    let _ = reduce(
        &mut state,
        Action::BeginResize {
            window: w1,
            pointer: (tl_x, tl_y),
            edges: None,
        },
    );
    let _ = reduce(
        &mut state,
        Action::UpdateGrab {
            pointer: (tl_x - 40.0, tl_y - 30.0),
        },
    );
    let _ = reduce(&mut state, Action::EndGrab);
    let after_tl = state.window(w1).expect("w1").desired_pose.rect;
    assert!((after_tl.x - (resized.x - 40.0)).abs() < 0.01);
    assert!((after_tl.y - (resized.y - 30.0)).abs() < 0.01);
    assert!(((after_tl.x + after_tl.width) - anchor_r).abs() < 0.01);
    assert!(((after_tl.y + after_tl.height) - anchor_b).abs() < 0.01);

    // Grabbing top-center edge adjusts ONLY y/height (leaves x/width untouched) and clamps
    // safely at MIN_WINDOW_HEIGHT without sliding the anchored bottom edge.
    let tc_x = after_tl.x + after_tl.width * 0.5;
    let tc_y = after_tl.y + 15.0;
    let _ = reduce(
        &mut state,
        Action::BeginResize {
            window: w1,
            pointer: (tc_x, tc_y),
            edges: None,
        },
    );
    let _ = reduce(
        &mut state,
        Action::UpdateGrab {
            pointer: (tc_x + 90.0, tc_y + 1000.0),
        },
    );
    let _ = reduce(&mut state, Action::EndGrab);
    let after_top = state.window(w1).expect("w1").desired_pose.rect;
    assert!((after_top.x - after_tl.x).abs() < 0.01);
    assert!((after_top.width - after_tl.width).abs() < 0.01);
    assert!((after_top.height - MIN_WINDOW_HEIGHT).abs() < 0.01);
    assert!(((after_top.y + after_top.height) - anchor_b).abs() < 0.01);
}

#[test]
fn toggle_floating_clamps_offscreen_window_and_drag_keeps_grabbable_margin() {
    struct OffscreenTileLayout;
    impl LayoutEngine for OffscreenTileLayout {
        fn compute(&mut self, input: &LayoutInput) -> Result<LayoutOutput, String> {
            let mut poses = LayoutOutput::new();
            for win in &input.windows {
                if win.floating {
                    if let Some(r) = win.floating_rect {
                        poses.insert(
                            win.id,
                            WindowPose {
                                rect: r,
                                decorations: DecorationStyle::FloatingTitlebar,
                                ..WindowPose::default()
                            },
                        );
                    }
                } else {
                    poses.insert(
                        win.id,
                        WindowPose {
                            rect: Rect::new(-1894.0, 12.0, 943.0, 1056.0),
                            ..WindowPose::default()
                        },
                    );
                }
            }
            Ok(poses)
        }
    }

    let mut state = CompositorState::new(Size::new(1920, 1080));
    let _ = reduce(&mut state, Action::SetTopInset(36));
    let w1 = state.allocate_window_id();
    let mut engine = OffscreenTileLayout;
    let _ = reduce_with_layout(
        &mut state,
        Action::WindowAdded { id: w1 },
        Some(&mut engine),
    );
    assert!(state.window(w1).expect("w1").desired_pose.rect.x < -1000.0);

    // ToggleFloating on an off-screen tiled window must clamp inside usable [0..1920] x [36..1080].
    let _ = reduce_with_layout(
        &mut state,
        Action::ToggleFloating { id: w1 },
        Some(&mut engine),
    );
    let floated = state.window(w1).expect("w1").desired_pose.rect;
    assert!(floated.x >= 0.0 && floated.x + floated.width <= 1920.0);
    assert!(floated.y >= 36.0 && floated.y + floated.height <= 1080.0);

    // Dragging partially past the right edge keeps exact coordinates (not snapped back fully).
    let _ = reduce_with_layout(
        &mut state,
        Action::SetFloatingRect {
            id: w1,
            rect: Rect::new(1400.0, 200.0, 400.0, 300.0),
        },
        Some(&mut engine),
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::BeginMove {
            window: w1,
            pointer: (1500.0, 220.0),
        },
        Some(&mut engine),
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::UpdateGrab {
            pointer: (1800.0, 220.0),
        },
        Some(&mut engine),
    );
    let _ = reduce_with_layout(&mut state, Action::EndGrab, Some(&mut engine));
    assert_eq!(
        state.window(w1).expect("w1").desired_pose.rect,
        Rect::new(1700.0, 200.0, 400.0, 300.0),
        "partially off-edge drag with >= 48px visible must preserve exact drop position"
    );

    // Dragging completely off-screen must clamp so a grabbable margin stays visible with y >= top_inset.
    let _ = reduce_with_layout(
        &mut state,
        Action::BeginMove {
            window: w1,
            pointer: (1720.0, 220.0),
        },
        Some(&mut engine),
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::UpdateGrab {
            pointer: (9000.0, -500.0),
        },
        Some(&mut engine),
    );
    let _ = reduce_with_layout(&mut state, Action::EndGrab, Some(&mut engine));
    let clamped_drag = state.window(w1).expect("w1").desired_pose.rect;
    assert!(clamped_drag.x <= 1920.0 - MIN_FLOATING_VISIBLE_X);
    assert_eq!(clamped_drag.y, 36.0);

    // Programmatic completely off-screen SetFloatingRect must also stay reachable on-screen.
    let _ = reduce_with_layout(
        &mut state,
        Action::SetFloatingRect {
            id: w1,
            rect: Rect::new(-5000.0, 9000.0, 400.0, 300.0),
        },
        Some(&mut engine),
    );
    let clamped_set = state.window(w1).expect("w1").desired_pose.rect;
    assert!(clamped_set.x + clamped_set.width >= MIN_FLOATING_VISIBLE_X);
    assert!(clamped_set.y >= 36.0 && clamped_set.y <= 1080.0 - MIN_FLOATING_VISIBLE_Y);
}

#[test]
fn window_size_hints_normalization_and_floating_interactive_resize_clamping() {
    // Normalization edge cases: negative -> 0, min > max -> max raised to min.
    assert_eq!(
        WindowSizeHints {
            min_width: -10,
            min_height: 0,
            max_width: -5,
            max_height: 200,
        }
        .normalized(),
        WindowSizeHints {
            min_width: 0,
            min_height: 0,
            max_width: 0,
            max_height: 200,
        }
    );
    let inverted = WindowSizeHints {
        min_width: 600,
        min_height: 400,
        max_width: 400,
        max_height: 300,
    }
    .normalized();
    assert_eq!(inverted.min_width, 600);
    assert_eq!(inverted.max_width, 600);
    assert_eq!(inverted.min_height, 400);
    assert_eq!(inverted.max_height, 400);
    assert!(inverted.is_fixed_size());

    // Fixed-size smaller than MIN_WINDOW_WIDTH must stay at its fixed size.
    let tiny_fixed = WindowSizeHints {
        min_width: 120,
        min_height: 80,
        max_width: 120,
        max_height: 80,
    };
    assert_eq!(tiny_fixed.clamp_floating_width(50.0), 120.0);
    assert_eq!(tiny_fixed.clamp_floating_height(200.0), 80.0);

    let mut state = CompositorState::new(Size::new(1600, 900));
    let _ = reduce(
        &mut state,
        Action::SetAvailableLayouts {
            layouts: vec![DEFAULT_LAYOUT_ID.to_owned(), FLOATING_LAYOUT_ID.to_owned()],
            default_layout: FLOATING_LAYOUT_ID.to_owned(),
        },
    );
    let _ = reduce(
        &mut state,
        Action::SetWorkspaceLayout(FLOATING_LAYOUT_ID.to_owned()),
    );

    // 1. Fixed-size floating window (254x284 outer): BeginResize must be a no-op.
    let fixed = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: fixed });
    let fixed_rect = Rect::new(300.0, 200.0, 254.0, 284.0);
    let _ = reduce(
        &mut state,
        Action::SetFloatingRect {
            id: fixed,
            rect: fixed_rect,
        },
    );
    let _ = reduce(
        &mut state,
        Action::SetWindowSizeHints {
            id: fixed,
            hints: WindowSizeHints {
                min_width: 254,
                min_height: 284,
                max_width: 254,
                max_height: 284,
            },
        },
    );
    let begin_fx = reduce(
        &mut state,
        Action::BeginResize {
            window: fixed,
            pointer: (554.0, 484.0),
            edges: Some(ResizeEdges {
                left: false,
                right: true,
                top: false,
                bottom: true,
            }),
        },
    );
    assert!(
        state.grabbed_window().is_none(),
        "fixed-size window must not start interactive resize grab"
    );
    assert!(
        !begin_fx
            .iter()
            .any(|e| matches!(e, Effect::ConfigureWindow { .. })),
        "fixed-size BeginResize must emit zero ConfigureWindow"
    );
    let update_fx = reduce(
        &mut state,
        Action::UpdateGrab {
            pointer: (404.0, 364.0),
        },
    );
    assert!(update_fx.is_empty());
    assert_eq!(
        state.window(fixed).expect("fixed").desired_pose.rect,
        fixed_rect
    );
    // Keyboard resize on fixed-size floating window must also be a no-op.
    let kb_fx = reduce(
        &mut state,
        Action::ResizeFocused {
            dx: -64.0,
            dy: -64.0,
        },
    );
    assert!(kb_fx.is_empty());
    assert_eq!(
        state.window(fixed).expect("fixed").desired_pose.rect,
        fixed_rect
    );

    // 2. Bounded floating window: bottom-right and top-left drags clamp to [min, max]
    //    and top-left drag preserves anchored right/bottom edges without drifting.
    let bounded = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: bounded });
    let start_rect = Rect::new(200.0, 150.0, 600.0, 500.0);
    let _ = reduce(
        &mut state,
        Action::SetFloatingRect {
            id: bounded,
            rect: start_rect,
        },
    );
    let _ = reduce(
        &mut state,
        Action::SetWindowSizeHints {
            id: bounded,
            hints: WindowSizeHints {
                min_width: 504,
                min_height: 434,
                max_width: 704,
                max_height: 584,
            },
        },
    );

    // Bottom-right shrink past min.
    let _ = reduce(
        &mut state,
        Action::BeginResize {
            window: bounded,
            pointer: (800.0, 650.0),
            edges: Some(ResizeEdges {
                left: false,
                right: true,
                top: false,
                bottom: true,
            }),
        },
    );
    let _ = reduce(
        &mut state,
        Action::UpdateGrab {
            pointer: (100.0, 100.0),
        },
    );
    let br_min = state.window(bounded).expect("bounded").desired_pose.rect;
    assert_eq!(br_min, Rect::new(200.0, 150.0, 504.0, 434.0));
    // Bottom-right grow past max.
    let _ = reduce(
        &mut state,
        Action::UpdateGrab {
            pointer: (1400.0, 900.0),
        },
    );
    let br_max = state.window(bounded).expect("bounded").desired_pose.rect;
    assert_eq!(br_max, Rect::new(200.0, 150.0, 704.0, 584.0));
    let _ = reduce(&mut state, Action::EndGrab);

    // Reset to start_rect and test top-left anchor preservation on both min and max clamp.
    let _ = reduce(
        &mut state,
        Action::SetFloatingRect {
            id: bounded,
            rect: start_rect,
        },
    );
    let anchor_right = start_rect.x + start_rect.width;
    let anchor_bottom = start_rect.y + start_rect.height;
    let _ = reduce(
        &mut state,
        Action::BeginResize {
            window: bounded,
            pointer: (200.0, 150.0),
            edges: Some(ResizeEdges {
                left: true,
                right: false,
                top: true,
                bottom: false,
            }),
        },
    );
    // Drag top-left far inward (shrink past min): right & bottom edges stay anchored.
    let _ = reduce(
        &mut state,
        Action::UpdateGrab {
            pointer: (700.0, 600.0),
        },
    );
    let tl_min = state.window(bounded).expect("bounded").desired_pose.rect;
    assert_eq!(tl_min.width, 504.0);
    assert_eq!(tl_min.height, 434.0);
    assert!((tl_min.x + tl_min.width - anchor_right).abs() < 0.01);
    assert!((tl_min.y + tl_min.height - anchor_bottom).abs() < 0.01);

    // Drag top-left far outward (grow past max): right & bottom edges still stay anchored.
    let _ = reduce(
        &mut state,
        Action::UpdateGrab {
            pointer: (-300.0, -300.0),
        },
    );
    let tl_max = state.window(bounded).expect("bounded").desired_pose.rect;
    assert_eq!(tl_max.width, 704.0);
    assert_eq!(tl_max.height, 584.0);
    assert!((tl_max.x + tl_max.width - anchor_right).abs() < 0.01);
    assert!((tl_max.y + tl_max.height - anchor_bottom).abs() < 0.01);
    let _ = reduce(&mut state, Action::EndGrab);

    // Floating keyboard resize clamps cleanly against min and max.
    for _ in 0..10 {
        let _ = reduce(
            &mut state,
            Action::ResizeFocused {
                dx: -64.0,
                dy: -64.0,
            },
        );
    }
    let kb_min = state.window(bounded).expect("bounded").desired_pose.rect;
    assert_eq!(kb_min.width, 504.0);
    assert_eq!(kb_min.height, 434.0);
    for _ in 0..10 {
        let _ = reduce(&mut state, Action::ResizeFocused { dx: 64.0, dy: 64.0 });
    }
    let kb_max = state.window(bounded).expect("bounded").desired_pose.rect;
    assert_eq!(kb_max.width, 704.0);
    assert_eq!(kb_max.height, 584.0);
}

#[test]
fn tiled_keyboard_and_drag_resize_respect_size_hints_without_dead_zone_or_panic() {
    let mut state = CompositorState::new(Size::new(1600, 900));
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
    let _ = reduce(
        &mut state,
        Action::SetWindowSizeHints {
            id: w2,
            hints: WindowSizeHints {
                min_width: 704,
                min_height: 604,
                max_width: 0,
                max_height: 0,
            },
        },
    );

    // Shrink master 10x, then grow master 10x: w2 must never drop below 704px outer width.
    for _ in 0..10 {
        let _ = reduce(&mut state, Action::ResizeFocused { dx: -64.0, dy: 0.0 });
        assert!(
            state.window(w2).expect("w2").desired_pose.rect.width >= 704.0,
            "w2 shrunk below min_width on -64"
        );
    }
    for _ in 0..10 {
        let _ = reduce(&mut state, Action::ResizeFocused { dx: 64.0, dy: 0.0 });
        assert!(
            state.window(w2).expect("w2").desired_pose.rect.width >= 704.0,
            "w2 shrunk below min_width on +64"
        );
    }
    let at_clamp = state.window(w2).expect("w2").desired_pose.rect.width;
    assert_eq!(at_clamp, 704.0);

    // No dead-zone accumulation: single -64 immediately widens w2 above 704.
    let _ = reduce(&mut state, Action::ResizeFocused { dx: -64.0, dy: 0.0 });
    assert!(
        state.window(w2).expect("w2").desired_pose.rect.width > 704.0,
        "reversing after clamp must move immediately without dead-zone accumulation"
    );

    // ResizeMaster also respects w2.min_width.
    for _ in 0..10 {
        let _ = reduce(&mut state, Action::ResizeMaster { delta: 0.10 });
        assert!(state.window(w2).expect("w2").desired_pose.rect.width >= 704.0);
    }

    // Add w3 so stack has two vertically stacked windows; test feasible vertical stack
    // divider clamping on both w2 (min_height = 200) and w3 (min_height = 500).
    let w3 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w3 });
    let _ = reduce(
        &mut state,
        Action::SetWindowSizeHints {
            id: w2,
            hints: WindowSizeHints {
                min_width: 704,
                min_height: 200,
                max_width: 0,
                max_height: 0,
            },
        },
    );
    let _ = reduce(
        &mut state,
        Action::SetWindowSizeHints {
            id: w3,
            hints: WindowSizeHints {
                min_width: 0,
                min_height: 500,
                max_width: 0,
                max_height: 0,
            },
        },
    );
    let _ = reduce(&mut state, Action::FocusWindow { id: w2 });
    for _ in 0..10 {
        let _ = reduce(&mut state, Action::ResizeFocused { dx: 0.0, dy: 80.0 });
    }
    assert!(
        state.window(w3).expect("w3").desired_pose.rect.height >= 499.0,
        "vertical stack resize must not shrink w3 below min_height (got {})",
        state.window(w3).expect("w3").desired_pose.rect.height
    );
    for _ in 0..10 {
        let _ = reduce(&mut state, Action::ResizeFocused { dx: 0.0, dy: -80.0 });
    }
    assert!(
        state.window(w2).expect("w2").desired_pose.rect.height >= 199.0,
        "vertical stack resize must not shrink w2 below min_height (got {})",
        state.window(w2).expect("w2").desired_pose.rect.height
    );

    // Conflicting impossible hints (sum of min_widths > output width) must not panic.
    let _ = reduce(
        &mut state,
        Action::SetWindowSizeHints {
            id: w1,
            hints: WindowSizeHints {
                min_width: 1200,
                min_height: 0,
                max_width: 0,
                max_height: 0,
            },
        },
    );
    let _ = reduce(
        &mut state,
        Action::SetWindowSizeHints {
            id: w2,
            hints: WindowSizeHints {
                min_width: 1200,
                min_height: 0,
                max_width: 0,
                max_height: 0,
            },
        },
    );
    let _ = reduce(&mut state, Action::ResizeFocused { dx: 64.0, dy: 0.0 });
    let _ = reduce(&mut state, Action::ResizeFocused { dx: -64.0, dy: 0.0 });
    let _ = reduce(&mut state, Action::ResizeMaster { delta: 0.15 });
}

#[test]
fn floating_move_and_resize_round_fractional_pointer_deltas_to_integer_logical_rects() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let w1 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::ToggleFloating { id: w1 });

    let initial = state
        .window(w1)
        .expect("w1")
        .floating_rect
        .expect("floating");
    assert_eq!(initial.x.fract(), 0.0);
    assert_eq!(initial.y.fract(), 0.0);
    assert_eq!(initial.width.fract(), 0.0);
    assert_eq!(initial.height.fract(), 0.0);

    // Fractional move delta `(33.37, 10.61)` must commit rounded integer `(x, y)`.
    let _ = reduce(
        &mut state,
        Action::BeginMove {
            window: w1,
            pointer: (300.0, 300.0),
        },
    );
    let _ = reduce(
        &mut state,
        Action::UpdateGrab {
            pointer: (333.37, 310.61),
        },
    );
    let _ = reduce(&mut state, Action::EndGrab);

    let moved = state.window(w1).expect("w1").floating_rect.expect("moved");
    assert_eq!(moved.x, (initial.x + 33.37).round());
    assert_eq!(moved.y, (initial.y + 10.61).round());
    assert_eq!(moved.width, initial.width);
    assert_eq!(moved.height, initial.height);

    // Fractional bottom-right resize delta `(19.64, -12.31)` commits integer width/height.
    let br_x = moved.x + moved.width - 10.0;
    let br_y = moved.y + moved.height - 10.0;
    let _ = reduce(
        &mut state,
        Action::BeginResize {
            window: w1,
            pointer: (br_x, br_y),
            edges: None,
        },
    );
    let _ = reduce(
        &mut state,
        Action::UpdateGrab {
            pointer: (br_x + 19.64, br_y - 12.31),
        },
    );
    let _ = reduce(&mut state, Action::EndGrab);

    let resized_br = state
        .window(w1)
        .expect("w1")
        .floating_rect
        .expect("resized_br");
    assert_eq!(resized_br.x, moved.x);
    assert_eq!(resized_br.y, moved.y);
    assert_eq!(resized_br.width, (moved.width + 19.64).round());
    assert_eq!(resized_br.height, (moved.height - 12.31).round());

    // Fractional top-left resize preserves the anchored right/bottom edges as exact integers.
    let anchor_r = resized_br.x + resized_br.width;
    let anchor_b = resized_br.y + resized_br.height;
    let tl_x = resized_br.x + 10.0;
    let tl_y = resized_br.y + 10.0;
    let _ = reduce(
        &mut state,
        Action::BeginResize {
            window: w1,
            pointer: (tl_x, tl_y),
            edges: None,
        },
    );
    let _ = reduce(
        &mut state,
        Action::UpdateGrab {
            pointer: (tl_x - 14.72, tl_y + 7.28),
        },
    );
    let _ = reduce(&mut state, Action::EndGrab);

    let resized_tl = state
        .window(w1)
        .expect("w1")
        .floating_rect
        .expect("resized_tl");
    assert_eq!(resized_tl.x.fract(), 0.0);
    assert_eq!(resized_tl.y.fract(), 0.0);
    assert_eq!(resized_tl.width.fract(), 0.0);
    assert_eq!(resized_tl.height.fract(), 0.0);
    assert_eq!(resized_tl.x + resized_tl.width, anchor_r);
    assert_eq!(resized_tl.y + resized_tl.height, anchor_b);
}

#[test]
fn fullscreen_windows_refuse_interactive_move_and_resize_and_cancel_active_grab() {
    let mut state = CompositorState::new(Size::new(1600, 900));
    let full_rect = Rect::new(0.0, 0.0, 1600.0, 900.0);

    // 1. Floating-fullscreen window (exact probe scenario from #173).
    let w_float = WindowId(1);
    let _ = reduce(&mut state, Action::WindowAdded { id: w_float });
    let _ = reduce(
        &mut state,
        Action::SetFloatingRect {
            id: w_float,
            rect: Rect::new(200.0, 100.0, 640.0, 480.0),
        },
    );
    let _ = reduce(&mut state, Action::FocusWindow { id: w_float });
    let _ = reduce(&mut state, Action::ToggleFullscreen);
    assert!(state.window(w_float).expect("w_float").fullscreen);
    assert_eq!(
        state.window(w_float).expect("w_float").desired_pose.rect,
        full_rect
    );

    let begin_fx = reduce(
        &mut state,
        Action::BeginMove {
            window: w_float,
            pointer: (1100.0, 700.0),
        },
    );
    assert!(
        state.active_grab().is_none(),
        "BeginMove on floating-fullscreen window must not start a grab"
    );
    assert!(
        !begin_fx
            .iter()
            .any(|fx| matches!(fx, Effect::ConfigureWindow { .. })),
        "BeginMove on fullscreen window must not emit ConfigureWindow"
    );
    let _ = reduce(
        &mut state,
        Action::UpdateGrab {
            pointer: (1150.0, 650.0),
        },
    );
    let _ = reduce(
        &mut state,
        Action::UpdateGrab {
            pointer: (1250.0, 500.0),
        },
    );
    let win_mid = state.window(w_float).expect("w_float mid");
    assert!(win_mid.fullscreen);
    assert_eq!(win_mid.desired_pose.rect, full_rect);
    assert!((win_mid.desired_pose.opacity - 1.0).abs() < f32::EPSILON);

    let end_fx = reduce(&mut state, Action::EndGrab);
    assert!(end_fx.is_empty());
    let win_after = state.window(w_float).expect("w_float after");
    assert!(win_after.fullscreen);
    assert_eq!(win_after.desired_pose.rect, full_rect);
    assert!((win_after.desired_pose.opacity - 1.0).abs() < f32::EPSILON);

    // BeginResize on floating-fullscreen window must also be refused.
    let resize_fx = reduce(
        &mut state,
        Action::BeginResize {
            window: w_float,
            pointer: (1580.0, 880.0),
            edges: Some(ResizeEdges::BOTTOM_RIGHT),
        },
    );
    assert!(state.active_grab().is_none());
    assert!(
        !resize_fx
            .iter()
            .any(|fx| matches!(fx, Effect::ConfigureWindow { .. }))
    );
    let _ = reduce(
        &mut state,
        Action::UpdateGrab {
            pointer: (1200.0, 600.0),
        },
    );
    let _ = reduce(&mut state, Action::EndGrab);
    assert_eq!(
        state.window(w_float).expect("w_float").desired_pose.rect,
        full_rect
    );

    // 2. Tiled-fullscreen window must also refuse both BeginMove and BeginResize.
    let _ = reduce(&mut state, Action::ToggleFullscreen);
    assert!(!state.window(w_float).expect("w_float").fullscreen);

    let w_tiled = WindowId(2);
    let _ = reduce(&mut state, Action::WindowAdded { id: w_tiled });
    let _ = reduce(&mut state, Action::FocusWindow { id: w_tiled });
    assert!(!state.window(w_tiled).expect("w_tiled").floating);
    let _ = reduce(&mut state, Action::ToggleFullscreen);
    assert!(state.window(w_tiled).expect("w_tiled").fullscreen);
    assert_eq!(
        state.window(w_tiled).expect("w_tiled").desired_pose.rect,
        full_rect
    );

    let _ = reduce(
        &mut state,
        Action::BeginMove {
            window: w_tiled,
            pointer: (800.0, 450.0),
        },
    );
    assert!(
        state.active_grab().is_none(),
        "BeginMove on tiled-fullscreen window must not start a grab"
    );
    let _ = reduce(
        &mut state,
        Action::UpdateGrab {
            pointer: (950.0, 350.0),
        },
    );
    assert_eq!(
        state.window(w_tiled).expect("w_tiled").desired_pose.rect,
        full_rect
    );
    assert!(
        (state.window(w_tiled).expect("w_tiled").desired_pose.opacity - 1.0).abs() < f32::EPSILON
    );

    let _ = reduce(
        &mut state,
        Action::BeginResize {
            window: w_tiled,
            pointer: (1590.0, 890.0),
            edges: Some(ResizeEdges::BOTTOM_RIGHT),
        },
    );
    assert!(
        state.active_grab().is_none(),
        "BeginResize on tiled-fullscreen window must not start a grab"
    );
    let _ = reduce(&mut state, Action::EndGrab);

    // 3. Entering fullscreen mid-drag cancels the active grab so UpdateGrab cannot move it.
    let _ = reduce(&mut state, Action::ToggleFullscreen);
    let _ = reduce(&mut state, Action::FocusWindow { id: w_float });
    let _ = reduce(
        &mut state,
        Action::BeginMove {
            window: w_float,
            pointer: (400.0, 300.0),
        },
    );
    assert!(state.active_grab().is_some());
    let _ = reduce(
        &mut state,
        Action::SetFullscreen {
            id: w_float,
            fullscreen: true,
        },
    );
    assert!(
        state.active_grab().is_none(),
        "entering fullscreen mid-drag must cancel the active grab"
    );
    assert!(
        !state.snap_tiled_springs(),
        "entering fullscreen mid-drag must clear snap_tiled_springs"
    );
    assert!(
        state.drop_preview().is_none(),
        "entering fullscreen mid-drag must clear drop_preview"
    );
    let _ = reduce(
        &mut state,
        Action::UpdateGrab {
            pointer: (700.0, 500.0),
        },
    );
    let win_fs = state.window(w_float).expect("w_float fs");
    assert!(win_fs.fullscreen);
    assert_eq!(win_fs.desired_pose.rect, full_rect);
    assert!((win_fs.desired_pose.opacity - 1.0).abs() < f32::EPSILON);
}

#[test]
fn toggling_floating_mid_drag_clears_active_grab_and_reverts_live_preview() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
    let r1_orig = state.window(w1).expect("w1").desired_pose.rect;
    let r2_orig = state.window(w2).expect("w2").desired_pose.rect;

    // 1. Toggle floating on the actively grabbed window mid-drag -> clears grab cleanly.
    let _ = reduce(
        &mut state,
        Action::BeginMove {
            window: w2,
            pointer: (r2_orig.x + 50.0, r2_orig.y + 50.0),
        },
    );
    let _ = reduce(
        &mut state,
        Action::UpdateGrab {
            pointer: (r1_orig.x + 100.0, r1_orig.y + 100.0),
        },
    );
    assert_eq!(state.window(w1).expect("w1").desired_pose.rect, r2_orig);

    let _ = reduce(&mut state, Action::ToggleFloating { id: w2 });
    assert!(
        state.active_grab().is_none(),
        "toggling floating on the grabbed window must clear active_grab"
    );
    assert_eq!(state.drop_preview(), None);
    assert!(state.window(w2).expect("w2").floating);
    let float_rect = state.window(w2).expect("w2").desired_pose.rect;
    // Subsequent UpdateGrab must be a no-op (no stale grab movement!).
    let _ = reduce(
        &mut state,
        Action::UpdateGrab {
            pointer: (1600.0, 900.0),
        },
    );
    assert_eq!(state.window(w2).expect("w2").desired_pose.rect, float_rect);

    // 2. Re-tile w2, drag w2 onto w1, then toggle floating on the hovered target w1 ->
    //    clears hovered_target cleanly while keeping state consistent.
    let _ = reduce(&mut state, Action::ToggleFloating { id: w2 });
    let r1_tiled = state.window(w1).expect("w1").desired_pose.rect;
    let r2_tiled = state.window(w2).expect("w2").desired_pose.rect;
    let _ = reduce(
        &mut state,
        Action::BeginMove {
            window: w2,
            pointer: (r2_tiled.x + 50.0, r2_tiled.y + 50.0),
        },
    );
    let _ = reduce(
        &mut state,
        Action::UpdateGrab {
            pointer: (r1_tiled.x + 100.0, r1_tiled.y + 100.0),
        },
    );
    assert_eq!(state.active_drop_target(), Some(w1));
    let _ = reduce(&mut state, Action::ToggleFloating { id: w1 });
    assert_eq!(
        state.active_drop_target(),
        None,
        "toggling floating on hovered_target must clear hovered_target"
    );
    assert!(state.window(w1).expect("w1").floating);
    let _ = reduce(&mut state, Action::CancelGrab);
}
