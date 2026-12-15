use super::*;

#[test]
fn invalid_size_hints_normalize_and_fixed_sizes_override_floating_minimums() {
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
    assert_eq!((inverted.min_width, inverted.max_width), (600, 600));
    assert_eq!((inverted.min_height, inverted.max_height), (400, 400));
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
}

fn floating_layout() -> CompositorState {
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
    state
}

#[test]
fn fixed_size_window_rejects_keyboard_and_pointer_resize() {
    let mut state = floating_layout();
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
            edges: Some(ResizeEdges::BOTTOM_RIGHT),
        },
    );
    assert!(
        state.grabbed_window().is_none(),
        "fixed-size window must not start interactive resize grab"
    );
    assert_no_configure(&begin_fx);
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
}

fn bounded_window() -> (CompositorState, WindowId, Rect) {
    let mut state = floating_layout();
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
    (state, bounded, start_rect)
}

#[test]
fn bottom_right_resize_clamps_both_dimensions_at_size_hints() {
    let (mut state, bounded, _) = bounded_window();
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
}

#[test]
fn top_left_resize_honors_size_hints_without_moving_opposite_corner() {
    let (mut state, bounded, start_rect) = bounded_window();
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
    assert_eq!((tl_min.width, tl_min.height), (504.0, 434.0));
    assert_point(
        (tl_min.x + tl_min.width, tl_min.y + tl_min.height),
        (anchor_right, anchor_bottom),
    );

    // Drag top-left far outward (grow past max): right & bottom edges still stay anchored.
    let _ = reduce(
        &mut state,
        Action::UpdateGrab {
            pointer: (-300.0, -300.0),
        },
    );
    let tl_max = state.window(bounded).expect("bounded").desired_pose.rect;
    assert_eq!((tl_max.width, tl_max.height), (704.0, 584.0));
    assert_point(
        (tl_max.x + tl_max.width, tl_max.y + tl_max.height),
        (anchor_right, anchor_bottom),
    );
    let _ = reduce(&mut state, Action::EndGrab);
}

#[test]
fn keyboard_resize_stops_at_floating_size_hints() {
    let (mut state, bounded, _) = bounded_window();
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

fn set_minimum(state: &mut CompositorState, id: WindowId, min_width: i32, min_height: i32) {
    let hints = WindowSizeHints {
        min_width,
        min_height,
        max_width: 0,
        max_height: 0,
    };
    let _ = reduce(state, Action::SetWindowSizeHints { id, hints });
}

#[test]
fn reversing_keyboard_resize_at_tiled_minimum_has_no_dead_zone() {
    let (mut state, [_, w2]) = desktop(Size::new(1600, 900));
    set_minimum(&mut state, w2, 704, 604);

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
}

#[test]
fn vertical_resize_respects_stack_minima_even_when_width_constraints_conflict() {
    let (mut state, [w1, w2, w3]) = desktop(Size::new(1600, 900));
    set_minimum(&mut state, w2, 704, 200);
    set_minimum(&mut state, w3, 0, 500);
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
    set_minimum(&mut state, w1, 1200, 0);
    set_minimum(&mut state, w2, 1200, 0);
    let _ = reduce(&mut state, Action::ResizeFocused { dx: 64.0, dy: 0.0 });
    let _ = reduce(&mut state, Action::ResizeFocused { dx: -64.0, dy: 0.0 });
    let _ = reduce(&mut state, Action::ResizeMaster { delta: 0.15 });
}
