use super::*;

#[test]
fn tiled_move_drag_swaps_stack_window_into_master_slot() {
    let mut state = CompositorState::new(Size::new(1000, 600));
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });

    // Grab w2 (stack on right) and drag over w1 (master on left).
    let _ = reduce(
        &mut state,
        Action::BeginMove {
            window: w2,
            pointer: (700.0, 300.0),
        },
    );
    let _ = reduce(
        &mut state,
        Action::UpdateGrab {
            pointer: (200.0, 300.0),
        },
    );
    assert_eq!(state.active_drop_target(), Some(w1));
    assert_eq!(
        state.window(w2).expect("w2").desired_pose.z_index,
        DRAG_ACTIVE_Z
    );

    let effects = reduce(&mut state, Action::EndGrab);
    assert_eq!(state.window_order(), &[w2, w1]);
    assert_eq!(state.active_drop_target(), None);
    assert!(effects.contains(&Effect::ConfigureWindow {
        id: w2,
        size: Size::new(531, 576),
        activated: true,
        tiled: true,
        fullscreen: false,
        maximized: false,
        suspended: false,
    }));
}

#[test]
fn tiled_resize_drag_adjusts_master_ratio_one_to_one() {
    let mut state = CompositorState::new(Size::new(1000, 600));
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
    let start_w = state.window(w1).expect("w1").desired_pose.rect.width;

    let _ = reduce(
        &mut state,
        Action::BeginResize {
            window: w1,
            pointer: (400.0, 300.0),
            edges: None,
        },
    );
    let effects = reduce(
        &mut state,
        Action::UpdateGrab {
            pointer: (500.0, 300.0),
        },
    );
    let end_w = state.window(w1).expect("w1").desired_pose.rect.width;
    assert!((end_w - (start_w + 100.0)).abs() <= 1.0);
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::ConfigureWindow { id, .. } if *id == w1))
    );
    let _ = reduce(&mut state, Action::EndGrab);
}

#[test]
fn stack_vertical_resize_tracks_one_to_one_from_both_top_and_bottom_windows() {
    let mut state = CompositorState::new(Size::new(1000, 600));
    let master = state.allocate_window_id();
    let top = state.allocate_window_id();
    let bottom = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: master });
    let _ = reduce(&mut state, Action::WindowAdded { id: top });
    let _ = reduce(&mut state, Action::WindowAdded { id: bottom });

    let top_rect0 = state.window(top).expect("top").desired_pose.rect;
    let top_h0 = top_rect0.height;
    let bot_h0 = state
        .window(bottom)
        .expect("bottom")
        .desired_pose
        .rect
        .height;

    // Dragging top stack window's inner bottom edge DOWN by +80 px grows top by +80 and
    // shrinks bottom by -80.
    let top_grab_x = top_rect0.x + top_rect0.width * 0.5;
    let top_grab_y = top_rect0.y + top_rect0.height - 20.0;
    let _ = reduce(
        &mut state,
        Action::BeginResize {
            window: top,
            pointer: (top_grab_x, top_grab_y),
            edges: None,
        },
    );
    let _ = reduce(
        &mut state,
        Action::UpdateGrab {
            pointer: (top_grab_x, top_grab_y + 80.0),
        },
    );
    let _ = reduce(&mut state, Action::EndGrab);
    let top_h1 = state.window(top).expect("top").desired_pose.rect.height;
    let bot_rect1 = state.window(bottom).expect("bottom").desired_pose.rect;
    let bot_h1 = bot_rect1.height;
    assert!(
        (top_h1 - (top_h0 + 80.0)).abs() <= 1.0,
        "top expected +80, got {}",
        top_h1 - top_h0
    );
    assert!(
        (bot_h1 - (bot_h0 - 80.0)).abs() <= 1.0,
        "bottom expected -80, got {}",
        bot_h1 - bot_h0
    );

    // Dragging bottom stack window's inner top edge UP by -120 px grows bottom by +120 and
    // shrinks top by -120.
    let bot_grab_x = bot_rect1.x + bot_rect1.width * 0.5;
    let bot_grab_y = bot_rect1.y + 20.0;
    let _ = reduce(
        &mut state,
        Action::BeginResize {
            window: bottom,
            pointer: (bot_grab_x, bot_grab_y),
            edges: None,
        },
    );
    let _ = reduce(
        &mut state,
        Action::UpdateGrab {
            pointer: (bot_grab_x, bot_grab_y - 120.0),
        },
    );
    let _ = reduce(&mut state, Action::EndGrab);
    let top_h2 = state.window(top).expect("top").desired_pose.rect.height;
    let bot_h2 = state
        .window(bottom)
        .expect("bottom")
        .desired_pose
        .rect
        .height;
    assert!(
        (top_h2 - (top_h1 - 120.0)).abs() <= 1.0,
        "top expected -120, got {}",
        top_h2 - top_h1
    );
    assert!(
        (bot_h2 - (bot_h1 + 120.0)).abs() <= 1.0,
        "bottom expected +120, got {}",
        bot_h2 - bot_h1
    );
}

#[test]
fn tiled_horizontal_resize_respects_grabbed_edge_for_master_and_stack() {
    let drag = |window_idx: usize,
                edges: Option<ResizeEdges>,
                pointer_rel: (f32, f32),
                dx: f32|
     -> (f32, f32, f32, f32) {
        let mut state = CompositorState::new(Size::new(1920, 1080));
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
        let ids = [w1, w2];
        let target = ids[window_idx];
        let r1_0 = state.window(w1).expect("w1").desired_pose.rect;
        let r2_0 = state.window(w2).expect("w2").desired_pose.rect;
        let target_rect = state.window(target).expect("target").desired_pose.rect;
        let px = target_rect.x + target_rect.width * pointer_rel.0;
        let py = target_rect.y + target_rect.height * pointer_rel.1;

        let _ = reduce(
            &mut state,
            Action::BeginResize {
                window: target,
                pointer: (px, py),
                edges,
            },
        );
        let _ = reduce(
            &mut state,
            Action::UpdateGrab {
                pointer: (px + dx, py),
            },
        );
        let _ = reduce(&mut state, Action::EndGrab);

        let r1_1 = state.window(w1).expect("w1").desired_pose.rect;
        let r2_1 = state.window(w2).expect("w2").desired_pose.rect;
        (r1_0.width, r1_1.width, r2_0.width, r2_1.width)
    };

    // Master (left) + right (inner) edge dragged +100 -> master grows +100, stack shrinks -100.
    let (w1_0, w1_1, w2_0, w2_1) = drag(0, Some(ResizeEdges::RIGHT), (0.95, 0.5), 100.0);
    assert_eq!((w1_0, w2_0), (1037.0, 849.0));
    assert!((w1_1 - 1137.0).abs() <= 1.0, "master right +100: {w1_1}");
    assert!(
        (w2_1 - 749.0).abs() <= 1.0,
        "stack after master right +100: {w2_1}"
    );

    // Master (left) + left (outer) edge dragged +100 (inward) -> master SHRINKS -100!
    for edges in [Some(ResizeEdges::LEFT), None] {
        let (_, w1_1, _, w2_1) = drag(0, edges, (0.05, 0.5), 100.0);
        assert!(
            (w1_1 - 937.0).abs() <= 1.0,
            "master left +100 ({edges:?}) must shrink master to 937, got {w1_1}"
        );
        assert!(
            (w2_1 - 949.0).abs() <= 1.0,
            "master left +100 ({edges:?}) must grow stack to 949, got {w2_1}"
        );
    }

    // Master (left) + left (outer) edge dragged -100 (outward) -> master grows +100.
    let (_, w1_1, _, w2_1) = drag(0, Some(ResizeEdges::LEFT), (0.05, 0.5), -100.0);
    assert!((w1_1 - 1137.0).abs() <= 1.0, "master left -100: {w1_1}");
    assert!(
        (w2_1 - 749.0).abs() <= 1.0,
        "stack after master left -100: {w2_1}"
    );

    // Stack (right) + left (inner) edge dragged +100 (inward) -> stack shrinks -100, master grows +100.
    for edges in [Some(ResizeEdges::LEFT), None] {
        let (_, w1_1, _, w2_1) = drag(1, edges, (0.05, 0.5), 100.0);
        assert!(
            (w1_1 - 1137.0).abs() <= 1.0,
            "stack left +100 ({edges:?}) must grow master to 1137, got {w1_1}"
        );
        assert!(
            (w2_1 - 749.0).abs() <= 1.0,
            "stack left +100 ({edges:?}) must shrink stack to 749, got {w2_1}"
        );
    }

    // Stack (right) + right (outer) edge dragged +100 (outward) -> stack GROWS +100!
    for edges in [Some(ResizeEdges::RIGHT), None] {
        let (_, w1_1, _, w2_1) = drag(1, edges, (0.95, 0.5), 100.0);
        assert!(
            (w2_1 - 949.0).abs() <= 1.0,
            "stack right +100 ({edges:?}) must grow stack to 949, got {w2_1}"
        );
        assert!(
            (w1_1 - 937.0).abs() <= 1.0,
            "stack right +100 ({edges:?}) must shrink master to 937, got {w1_1}"
        );
    }

    // Stack (right) + right (outer) edge dragged -100 (inward) -> stack shrinks -100.
    let (_, w1_1, _, w2_1) = drag(1, Some(ResizeEdges::RIGHT), (0.95, 0.5), -100.0);
    assert!((w2_1 - 749.0).abs() <= 1.0, "stack right -100: {w2_1}");
    assert!(
        (w1_1 - 1137.0).abs() <= 1.0,
        "master after stack right -100: {w1_1}"
    );

    // Conflicting horizontal edges (`left && right`) must be a no-op.
    let both_h = ResizeEdges {
        left: true,
        right: true,
        top: false,
        bottom: false,
    };
    let (w1_0, w1_1, w2_0, w2_1) = drag(0, Some(both_h), (0.5, 0.5), 100.0);
    assert_eq!(w1_1, w1_0);
    assert_eq!(w2_1, w2_0);
}

#[test]
fn tiled_vertical_resize_respects_grabbed_edge_for_top_middle_and_bottom_stack() {
    let drag_3 = |stack_idx: usize,
                  edges: Option<ResizeEdges>,
                  pointer_rel: (f32, f32),
                  dy: f32|
     -> (f32, f32, f32, f32) {
        let mut state = CompositorState::new(Size::new(1920, 1080));
        let master = state.allocate_window_id();
        let top = state.allocate_window_id();
        let bottom = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: master });
        let _ = reduce(&mut state, Action::WindowAdded { id: top });
        let _ = reduce(&mut state, Action::WindowAdded { id: bottom });
        let stack = [top, bottom];
        let target = stack[stack_idx];
        let top_h0 = state.window(top).expect("top").desired_pose.rect.height;
        let bot_h0 = state
            .window(bottom)
            .expect("bottom")
            .desired_pose
            .rect
            .height;
        let target_rect = state.window(target).expect("target").desired_pose.rect;
        let px = target_rect.x + target_rect.width * pointer_rel.0;
        let py = target_rect.y + target_rect.height * pointer_rel.1;

        let _ = reduce(
            &mut state,
            Action::BeginResize {
                window: target,
                pointer: (px, py),
                edges,
            },
        );
        let _ = reduce(
            &mut state,
            Action::UpdateGrab {
                pointer: (px, py + dy),
            },
        );
        let _ = reduce(&mut state, Action::EndGrab);

        let top_h1 = state.window(top).expect("top").desired_pose.rect.height;
        let bot_h1 = state
            .window(bottom)
            .expect("bottom")
            .desired_pose
            .rect
            .height;
        (top_h0, top_h1, bot_h0, bot_h1)
    };

    // Top stack window + bottom (inner) edge dragged +100 -> top grows 523 -> 623.
    let (t0, t1, b0, b1) = drag_3(0, Some(ResizeEdges::BOTTOM), (0.5, 0.95), 100.0);
    assert_eq!((t0, b0), (523.0, 523.0));
    assert!((t1 - 623.0).abs() <= 1.0, "top bottom +100: {t1}");
    assert!(
        (b1 - 423.0).abs() <= 1.0,
        "bottom after top bottom +100: {b1}"
    );

    // Top stack window + top (outer screen) edge dragged +100 (down/inward) -> top SHRINKS 523 -> 423!
    for edges in [Some(ResizeEdges::TOP), None] {
        let (_, t1, _, b1) = drag_3(0, edges, (0.5, 0.05), 100.0);
        assert!(
            (t1 - 423.0).abs() <= 1.0,
            "top outer-top +100 ({edges:?}) must shrink top to 423, got {t1}"
        );
        assert!(
            (b1 - 623.0).abs() <= 1.0,
            "top outer-top +100 ({edges:?}) must grow bottom to 623, got {b1}"
        );
    }

    // Top stack window + top (outer screen) edge dragged -100 (up/outward) -> top grows 523 -> 623.
    let (_, t1, _, b1) = drag_3(0, Some(ResizeEdges::TOP), (0.5, 0.05), -100.0);
    assert!((t1 - 623.0).abs() <= 1.0, "top outer-top -100: {t1}");
    assert!(
        (b1 - 423.0).abs() <= 1.0,
        "bottom after top outer-top -100: {b1}"
    );

    // Bottom stack window + top (inner) edge dragged -100 (up/outward) -> bottom grows 523 -> 623.
    for edges in [Some(ResizeEdges::TOP), None] {
        let (_, t1, _, b1) = drag_3(1, edges, (0.5, 0.05), -100.0);
        assert!(
            (b1 - 623.0).abs() <= 1.0,
            "bottom inner-top -100 ({edges:?}) must grow bottom to 623, got {b1}"
        );
        assert!(
            (t1 - 423.0).abs() <= 1.0,
            "bottom inner-top -100 ({edges:?}) must shrink top to 423, got {t1}"
        );
    }

    // Bottom stack window + bottom (outer screen) edge dragged +100 (down/outward) -> bottom GROWS 523 -> 623!
    for edges in [Some(ResizeEdges::BOTTOM), None] {
        let (_, t1, _, b1) = drag_3(1, edges, (0.5, 0.95), 100.0);
        assert!(
            (b1 - 623.0).abs() <= 1.0,
            "bottom outer-bottom +100 ({edges:?}) must grow bottom to 623, got {b1}"
        );
        assert!(
            (t1 - 423.0).abs() <= 1.0,
            "bottom outer-bottom +100 ({edges:?}) must shrink top to 423, got {t1}"
        );
    }

    // Bottom stack window + bottom (outer screen) edge dragged -100 (up/inward) -> bottom SHRINKS 523 -> 423!
    let (_, t1, _, b1) = drag_3(1, Some(ResizeEdges::BOTTOM), (0.5, 0.95), -100.0);
    assert!((b1 - 423.0).abs() <= 1.0, "bottom outer-bottom -100: {b1}");
    assert!(
        (t1 - 623.0).abs() <= 1.0,
        "top after bottom outer-bottom -100: {t1}"
    );

    // Conflicting vertical edges (`top && bottom`) must be a no-op.
    let both_v = ResizeEdges {
        left: false,
        right: false,
        top: true,
        bottom: true,
    };
    let (t0, t1, b0, b1) = drag_3(0, Some(both_v), (0.5, 0.5), 100.0);
    assert_eq!(t1, t0);
    assert_eq!(b1, b0);

    // 4 windows (3 stack windows: top, mid, bottom) — middle stack window has inner dividers
    // on BOTH top and bottom edges.
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let master = state.allocate_window_id();
    let top = state.allocate_window_id();
    let mid = state.allocate_window_id();
    let bottom = state.allocate_window_id();
    for id in [master, top, mid, bottom] {
        let _ = reduce(&mut state, Action::WindowAdded { id });
    }
    let top_h0 = state.window(top).expect("top").desired_pose.rect.height;
    let mid_rect0 = state.window(mid).expect("mid").desired_pose.rect;
    let bot_h0 = state
        .window(bottom)
        .expect("bottom")
        .desired_pose
        .rect
        .height;

    // Pull middle window's inner top edge UP by -80 -> mid grows +80, top shrinks -80, bottom unchanged.
    let mid_x = mid_rect0.x + mid_rect0.width * 0.5;
    let mid_top_y = mid_rect0.y + 15.0;
    let _ = reduce(
        &mut state,
        Action::BeginResize {
            window: mid,
            pointer: (mid_x, mid_top_y),
            edges: None,
        },
    );
    let _ = reduce(
        &mut state,
        Action::UpdateGrab {
            pointer: (mid_x, mid_top_y - 80.0),
        },
    );
    let _ = reduce(&mut state, Action::EndGrab);
    let top_h1 = state.window(top).expect("top").desired_pose.rect.height;
    let mid_rect1 = state.window(mid).expect("mid").desired_pose.rect;
    let bot_h1 = state
        .window(bottom)
        .expect("bottom")
        .desired_pose
        .rect
        .height;
    assert!((top_h1 - (top_h0 - 80.0)).abs() <= 1.0);
    assert!((mid_rect1.height - (mid_rect0.height + 80.0)).abs() <= 1.0);
    assert!((bot_h1 - bot_h0).abs() <= 1.0);

    // Pull middle window's inner bottom edge DOWN by +60 -> mid grows +60, bottom shrinks -60, top unchanged.
    let mid_bot_y = mid_rect1.y + mid_rect1.height - 15.0;
    let _ = reduce(
        &mut state,
        Action::BeginResize {
            window: mid,
            pointer: (mid_x, mid_bot_y),
            edges: None,
        },
    );
    let _ = reduce(
        &mut state,
        Action::UpdateGrab {
            pointer: (mid_x, mid_bot_y + 60.0),
        },
    );
    let _ = reduce(&mut state, Action::EndGrab);
    let top_h2 = state.window(top).expect("top").desired_pose.rect.height;
    let mid_h2 = state.window(mid).expect("mid").desired_pose.rect.height;
    let bot_h2 = state
        .window(bottom)
        .expect("bottom")
        .desired_pose
        .rect
        .height;
    assert!((top_h2 - top_h1).abs() <= 1.0);
    assert!((mid_h2 - (mid_rect1.height + 60.0)).abs() <= 1.0);
    assert!((bot_h2 - (bot_h1 - 60.0)).abs() <= 1.0);

    // Corner drag (`TOP_LEFT` on top stack window dragged +80 right, +60 down):
    // left (inner) edge pulled inward -> shrinks width by 80;
    // top (outer) edge pulled inward -> shrinks height by 60.
    let mut corner_state = CompositorState::new(Size::new(1920, 1080));
    let cm = corner_state.allocate_window_id();
    let ct = corner_state.allocate_window_id();
    let cb = corner_state.allocate_window_id();
    for id in [cm, ct, cb] {
        let _ = reduce(&mut corner_state, Action::WindowAdded { id });
    }
    let ct0 = corner_state.window(ct).expect("ct").desired_pose.rect;
    let _ = reduce(
        &mut corner_state,
        Action::BeginResize {
            window: ct,
            pointer: (ct0.x + 15.0, ct0.y + 15.0),
            edges: None,
        },
    );
    let _ = reduce(
        &mut corner_state,
        Action::UpdateGrab {
            pointer: (ct0.x + 95.0, ct0.y + 75.0),
        },
    );
    let _ = reduce(&mut corner_state, Action::EndGrab);
    let ct1 = corner_state.window(ct).expect("ct").desired_pose.rect;
    assert!(
        (ct1.width - (ct0.width - 80.0)).abs() <= 1.0,
        "corner TOP_LEFT +80x must shrink width by 80: {} -> {}",
        ct0.width,
        ct1.width
    );
    assert!(
        (ct1.height - (ct0.height - 60.0)).abs() <= 1.0,
        "corner TOP_LEFT +60y must shrink height by 60: {} -> {}",
        ct0.height,
        ct1.height
    );
}

#[test]
fn keyboard_resize_and_spawn_and_quit_emit_expected_effects() {
    let mut state = CompositorState::new(Size::new(1000, 600));
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
    let start_w1 = state.window(w1).expect("w1").desired_pose.rect.width;

    let resize_effects = reduce(&mut state, Action::ResizeFocused { dx: 64.0, dy: 0.0 });
    let end_w1 = state.window(w1).expect("w1").desired_pose.rect.width;
    assert!((end_w1 - (start_w1 + 64.0)).abs() <= 1.0);
    assert!(
        resize_effects
            .iter()
            .any(|e| matches!(e, Effect::ConfigureWindow { id, .. } if *id == w1))
    );

    let spawn_effects = reduce(
        &mut state,
        Action::Spawn {
            program: "foot".to_owned(),
            args: Vec::new(),
        },
    );
    assert_eq!(
        spawn_effects,
        vec![Effect::SpawnProcess {
            program: "foot".to_owned(),
            args: Vec::new(),
        }]
    );

    let quit_effects = reduce(&mut state, Action::Quit);
    assert_eq!(quit_effects, vec![Effect::QuitCompositor]);
}

#[test]
fn plugin_resize_drag_end_passes_final_pointer_coordinates() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let mut engine = MockStatefulLayout::default();
    let w1 = state.allocate_window_id();
    let _ = reduce_with_layout(
        &mut state,
        Action::WindowAdded { id: w1 },
        Some(&mut engine),
    );

    engine.next_effects = Some(LayoutEffects {
        handled: true,
        snap_springs: true,
        ..LayoutEffects::default()
    });
    let _ = reduce_with_layout(
        &mut state,
        Action::BeginResize {
            window: w1,
            pointer: (400.0, 300.0),
            edges: Some(ResizeEdges::RIGHT),
        },
        Some(&mut engine),
    );
    engine.next_effects = Some(LayoutEffects {
        handled: true,
        snap_springs: true,
        ..LayoutEffects::default()
    });
    let _ = reduce_with_layout(
        &mut state,
        Action::UpdateGrab {
            pointer: (640.0, 320.0),
        },
        Some(&mut engine),
    );
    engine.events.clear();
    let _ = reduce_with_layout(&mut state, Action::EndGrab, Some(&mut engine));

    assert!(engine.events.iter().any(|(_, ev)| matches!(
        ev,
        LayoutEvent::DragEnd {
            kind: DragKind::Resize,
            window,
            pointer,
            cancelled: false,
        } if *window == w1 && *pointer == (640.0, 320.0)
    )));
}

#[test]
fn window_focused_override_updates_focus_effects_and_aborted_grab_clears_snap_springs() {
    struct FocusRedirectLayout {
        redirect_to: Option<WindowId>,
    }

    impl LayoutEngine for FocusRedirectLayout {
        fn compute(&mut self, input: &LayoutInput) -> Result<LayoutOutput, String> {
            MasterFallbackLayout.compute(input)
        }

        fn on_event(
            &mut self,
            _workspace: u32,
            event: &LayoutEvent,
            _input: &LayoutInput,
        ) -> Result<LayoutEffects, String> {
            match event {
                LayoutEvent::WindowFocused { .. } => {
                    if let Some(target) = self.redirect_to.take() {
                        return Ok(LayoutEffects {
                            handled: true,
                            focus: Some(target),
                            ..LayoutEffects::default()
                        });
                    }
                }
                LayoutEvent::DragBegin { .. } => {
                    return Ok(LayoutEffects {
                        handled: true,
                        snap_springs: true,
                        ..LayoutEffects::default()
                    });
                }
                _ => {}
            }
            Ok(LayoutEffects::default())
        }
    }

    let mut state = CompositorState::new(Size::new(1280, 720));
    let mut engine = FocusRedirectLayout { redirect_to: None };
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let w3 = state.allocate_window_id();

    let _ = reduce_with_layout(
        &mut state,
        Action::WindowAdded { id: w1 },
        Some(&mut engine),
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::WindowAdded { id: w2 },
        Some(&mut engine),
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::WindowAdded { id: w3 },
        Some(&mut engine),
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::ToggleFloating { id: w3 },
        Some(&mut engine),
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: w1 },
        Some(&mut engine),
    );
    assert_eq!(state.focused_window(), Some(w1));

    // Focusing w2 triggers WindowFocused which redirects back to w1:
    // final focus == prev_focus, so SetKeyboardFocus should NOT be emitted and last_tiled_focus
    // must remain w1.
    engine.redirect_to = Some(w1);
    let fx_same = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: w2 },
        Some(&mut engine),
    );
    assert_eq!(state.focused_window(), Some(w1));
    assert!(
        !fx_same
            .iter()
            .any(|e| matches!(e, Effect::SetKeyboardFocus { .. })),
        "redirecting focus back to prev_focus must not emit spurious SetKeyboardFocus"
    );
    // Switching floating -> tiled must restore w1 (not w2!).
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: w3 },
        Some(&mut engine),
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::SwitchFocusBetweenFloatingAndTiling,
        Some(&mut engine),
    );
    assert_eq!(state.focused_window(), Some(w1));

    // Start a plugin-handled drag that enables snap_tiled_springs, then abort via WindowRemoved:
    // snap_tiled_springs MUST be cleared!
    let _ = reduce_with_layout(
        &mut state,
        Action::BeginMove {
            window: w1,
            pointer: (100.0, 100.0),
        },
        Some(&mut engine),
    );
    assert!(state.snap_tiled_springs());
    let _ = reduce_with_layout(
        &mut state,
        Action::WindowRemoved { id: w1 },
        Some(&mut engine),
    );
    assert!(!state.snap_tiled_springs());

    // Same check when a grabbed window is moved to another workspace!
    let _ = reduce_with_layout(
        &mut state,
        Action::BeginMove {
            window: w2,
            pointer: (100.0, 100.0),
        },
        Some(&mut engine),
    );
    assert!(state.snap_tiled_springs());
    let _ = reduce_with_layout(
        &mut state,
        Action::MoveWindowsToWorkspace {
            windows: vec![w2],
            workspace: 2,
        },
        Some(&mut engine),
    );
    assert!(!state.snap_tiled_springs());
}

#[test]
fn resize_master_is_isolated_per_workspace() {
    // Exact repro from issue #93: 1920x1080 with default outer=12, inner=10, ratio=0.55.
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let w3 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w3 });

    let default_master_w = state.window(w1).expect("w1").desired_pose.rect.width;
    assert_eq!(default_master_w, 1037.0);

    // Grow master on workspace 1 twice (+0.10 total -> 0.65 -> 1226 px).
    let _ = reduce(&mut state, Action::ResizeMaster { delta: 0.05 });
    let _ = reduce(&mut state, Action::ResizeMaster { delta: 0.05 });
    let resized_master_w = state.window(w1).expect("w1").desired_pose.rect.width;
    assert_eq!(resized_master_w, 1226.0);
    assert!((state.master_ratio() - 0.65).abs() < 1e-5);

    // Switch to workspace 2 and open 2 windows: must use default ratio (1037 px).
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    let w4 = state.allocate_window_id();
    let w5 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w4 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w5 });
    assert!(
        (state.master_ratio() - DEFAULT_MASTER_RATIO).abs() < 1e-5,
        "workspace 2 must start with default master_ratio, got {}",
        state.master_ratio()
    );
    assert_eq!(
        state.window(w4).expect("w4").desired_pose.rect.width,
        default_master_w,
        "workspace 2 master width must not inherit workspace 1's resized ratio"
    );

    // Shrink workspace 2 and verify switching back to workspace 1 restores 1226 px.
    let _ = reduce(&mut state, Action::ResizeMaster { delta: -0.10 });
    let ws2_shrunk_w = state.window(w4).expect("w4").desired_pose.rect.width;
    assert!(ws2_shrunk_w < default_master_w);

    let _ = reduce(&mut state, Action::SwitchWorkspace(1));
    assert!((state.master_ratio() - 0.65).abs() < 1e-5);
    assert_eq!(
        state.window(w1).expect("w1").desired_pose.rect.width,
        resized_master_w
    );
}

#[test]
fn keyboard_and_drag_resize_are_isolated_per_workspace() {
    let mut state = CompositorState::new(Size::new(1000, 600));
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
    let default_w = state.window(w1).expect("w1").desired_pose.rect.width;

    // Keyboard resize (`ResizeFocused`) on workspace 1.
    let _ = reduce(&mut state, Action::ResizeFocused { dx: 120.0, dy: 0.0 });
    let ws1_after_kb = state.window(w1).expect("w1").desired_pose.rect.width;
    assert!(ws1_after_kb > default_w + 100.0);

    // Workspace 2 must remain at default width.
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    let w3 = state.allocate_window_id();
    let w4 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w3 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w4 });
    assert_eq!(
        state.window(w3).expect("w3").desired_pose.rect.width,
        default_w
    );

    // Drag resize (`BeginResize` + `UpdateGrab` + `EndGrab`) on workspace 2 (shrink by 100 px).
    let _ = reduce(
        &mut state,
        Action::BeginResize {
            window: w3,
            pointer: (400.0, 300.0),
            edges: None,
        },
    );
    let _ = reduce(
        &mut state,
        Action::UpdateGrab {
            pointer: (300.0, 300.0),
        },
    );
    let _ = reduce(&mut state, Action::EndGrab);
    let ws2_after_drag = state.window(w3).expect("w3").desired_pose.rect.width;
    assert!((ws2_after_drag - (default_w - 100.0)).abs() <= 1.0);

    // Workspace 1 must retain its keyboard-resized width untouched.
    let _ = reduce(&mut state, Action::SwitchWorkspace(1));
    assert_eq!(
        state.window(w1).expect("w1").desired_pose.rect.width,
        ws1_after_kb
    );

    // Workspace 3 (never resized) still gets the default ratio.
    let _ = reduce(&mut state, Action::SwitchWorkspace(3));
    let w5 = state.allocate_window_id();
    let w6 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w5 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w6 });
    assert_eq!(
        state.window(w5).expect("w5").desired_pose.rect.width,
        default_w
    );
}
