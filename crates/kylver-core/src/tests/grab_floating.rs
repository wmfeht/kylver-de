// SPDX-License-Identifier: MIT

use super::*;

fn drag_resize(
    state: &mut CompositorState,
    window: WindowId,
    pointer: (f32, f32),
    delta: (f32, f32),
) {
    let _ = reduce(
        state,
        Action::BeginResize {
            window,
            pointer,
            edges: None,
        },
    );
    let _ = reduce(
        state,
        Action::UpdateGrab {
            pointer: (pointer.0 + delta.0, pointer.1 + delta.1),
        },
    );
    let _ = reduce(state, Action::EndGrab);
}

#[test]
fn floating_move_and_resize_update_bounds_one_to_one() {
    let (mut state, [w1]) = desktop(Size::new(1000, 600));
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
    drag_resize(&mut state, w1, (br_x, br_y), (80.0, 50.0));
    let resized = state.window(w1).expect("w1").desired_pose.rect;
    assert_point((resized.x, resized.y), (moved.x, moved.y));
    assert_point(
        (resized.width, resized.height),
        (moved.width + 80.0, moved.height + 50.0),
    );

    // Grabbing top-left corner moves x/y while anchoring bottom-right corner.
    let tl_x = resized.x + 20.0;
    let tl_y = resized.y + 20.0;
    let anchor_r = resized.x + resized.width;
    let anchor_b = resized.y + resized.height;
    drag_resize(&mut state, w1, (tl_x, tl_y), (-40.0, -30.0));
    let after_tl = state.window(w1).expect("w1").desired_pose.rect;
    assert_point(
        (after_tl.x, after_tl.y),
        (resized.x - 40.0, resized.y - 30.0),
    );
    assert_point(
        (after_tl.x + after_tl.width, after_tl.y + after_tl.height),
        (anchor_r, anchor_b),
    );

    // Grabbing top-center edge adjusts ONLY y/height (leaves x/width untouched) and clamps
    // safely at MIN_WINDOW_HEIGHT without sliding the anchored bottom edge.
    let tc_x = after_tl.x + after_tl.width * 0.5;
    let tc_y = after_tl.y + 15.0;
    drag_resize(&mut state, w1, (tc_x, tc_y), (90.0, 1000.0));
    let after_top = state.window(w1).expect("w1").desired_pose.rect;
    assert_point((after_top.x, after_top.width), (after_tl.x, after_tl.width));
    assert!((after_top.height - MIN_WINDOW_HEIGHT).abs() < 0.01);
    assert!(((after_top.y + after_top.height) - anchor_b).abs() < 0.01);
}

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
                            chrome: WindowChrome::Titlebar,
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

fn drag_offscreen_tile(
    state: &mut CompositorState,
    window: WindowId,
    from: (f32, f32),
    to: (f32, f32),
) {
    let mut engine = OffscreenTileLayout;
    for action in [
        Action::BeginMove {
            window,
            pointer: from,
        },
        Action::UpdateGrab { pointer: to },
        Action::EndGrab,
    ] {
        let _ = reduce_with_layout(state, action, Some(&mut engine));
    }
}

#[test]
fn toggle_floating_clamps_offscreen_window_and_drag_keeps_grabbable_margin() {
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
    drag_offscreen_tile(&mut state, w1, (1500.0, 220.0), (1800.0, 220.0));
    assert_eq!(
        state.window(w1).expect("w1").desired_pose.rect,
        Rect::new(1700.0, 200.0, 400.0, 300.0),
        "partially off-edge drag with >= 48px visible must preserve exact drop position"
    );

    // Dragging completely off-screen must clamp so a grabbable margin stays visible with y >= top_inset.
    drag_offscreen_tile(&mut state, w1, (1720.0, 220.0), (9000.0, -500.0));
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

fn assert_integral(rect: Rect) {
    for value in [rect.x, rect.y, rect.width, rect.height] {
        assert_eq!(value.fract(), 0.0, "fractional rect: {rect:?}");
    }
}

#[test]
fn floating_move_and_resize_round_fractional_pointer_deltas_to_integer_logical_rects() {
    let (mut state, [w1]) = desktop(Size::new(1920, 1080));
    let _ = reduce(&mut state, Action::ToggleFloating { id: w1 });

    let initial = state
        .window(w1)
        .expect("w1")
        .floating_rect
        .expect("floating");
    assert_integral(initial);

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
    assert_eq!(
        moved,
        Rect::new(
            (initial.x + 33.37).round(),
            (initial.y + 10.61).round(),
            initial.width,
            initial.height
        )
    );

    // Fractional bottom-right resize delta `(19.64, -12.31)` commits integer width/height.
    let br_x = moved.x + moved.width - 10.0;
    let br_y = moved.y + moved.height - 10.0;
    drag_resize(&mut state, w1, (br_x, br_y), (19.64, -12.31));
    let resized_br = state
        .window(w1)
        .expect("w1")
        .floating_rect
        .expect("resized_br");
    assert_eq!(
        resized_br,
        Rect::new(
            moved.x,
            moved.y,
            (moved.width + 19.64).round(),
            (moved.height - 12.31).round()
        )
    );

    // Fractional top-left resize preserves the anchored right/bottom edges as exact integers.
    let anchor_r = resized_br.x + resized_br.width;
    let anchor_b = resized_br.y + resized_br.height;
    let tl_x = resized_br.x + 10.0;
    let tl_y = resized_br.y + 10.0;
    drag_resize(&mut state, w1, (tl_x, tl_y), (-14.72, 7.28));
    let resized_tl = state
        .window(w1)
        .expect("w1")
        .floating_rect
        .expect("resized_tl");
    assert_integral(resized_tl);
    assert_eq!(resized_tl.x + resized_tl.width, anchor_r);
    assert_eq!(resized_tl.y + resized_tl.height, anchor_b);
}

#[test]
fn toggling_floating_mid_drag_clears_active_grab_and_reverts_live_preview() {
    let (mut state, [w1, w2]) = desktop(Size::new(1920, 1080));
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

struct TitlebarLayout;

impl LayoutEngine for TitlebarLayout {
    fn compute(&mut self, input: &LayoutInput) -> Result<LayoutOutput, String> {
        let mut poses = MasterFallbackLayout.compute(input)?;
        for pose in poses.values_mut() {
            pose.chrome = WindowChrome::Titlebar;
        }
        Ok(poses)
    }

    fn on_event(
        &mut self,
        _: u32,
        event: &LayoutEvent,
        _: &LayoutInput,
    ) -> Result<LayoutEffects, String> {
        Ok(LayoutEffects {
            handled: matches!(
                event,
                LayoutEvent::DragBegin { .. } | LayoutEvent::DragUpdate { .. }
            ),
            ..LayoutEffects::default()
        })
    }
}

#[test]
fn plugin_move_keeps_the_requested_titlebar_through_each_drag_frame() {
    let mut state = CompositorState::new(Size::new(1200, 800));
    let window = state.allocate_window_id();
    let mut layout = TitlebarLayout;
    for action in [
        Action::WindowAdded { id: window },
        Action::BeginMove {
            window,
            pointer: (400.0, 30.0),
        },
        Action::UpdateGrab {
            pointer: (500.0, 210.0),
        },
        Action::UpdateGrab {
            pointer: (1.0, 300.0),
        },
        Action::EndGrab,
    ] {
        let _ = reduce_with_layout(&mut state, action, Some(&mut layout));
        let pose = &state.window(window).expect("dragged window").desired_pose;
        assert_eq!(pose.chrome, WindowChrome::Titlebar);
    }
}
