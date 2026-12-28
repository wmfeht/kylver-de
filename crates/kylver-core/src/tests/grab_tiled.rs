// SPDX-License-Identifier: MIT

use super::*;

fn master_and_stack() -> (CompositorState, [WindowId; 2]) {
    desktop(Size::new(1000, 600))
}

#[test]
fn tiled_move_drag_swaps_stack_window_into_master_slot() {
    let (mut state, [w1, w2]) = master_and_stack();

    // Grab w2 (stack on right) and drag over w1 (master on left).
    let _ = reduce(
        &mut state,
        Action::BeginMove {
            window: w2,
            pointer: (700.0, 300.0),
        },
    );
    assert_eq!(state.move_grabbed_window(), Some(w2));
    let _ = reduce(
        &mut state,
        Action::UpdateGrab {
            pointer: (200.0, 300.0),
        },
    );
    assert_eq!(state.active_drop_target(), Some(w1));
    assert!(state.tiled_move_displaced_windows().contains(&w1));
    assert!(!state.tiled_move_displaced_windows().contains(&w2));
    assert_eq!(
        state.window(w2).expect("w2").desired_pose.z_index,
        DRAG_ACTIVE_Z
    );

    let effects = reduce(&mut state, Action::EndGrab);
    assert_eq!(state.move_grabbed_window(), None);
    assert!(state.tiled_move_displaced_windows().is_empty());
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
    let (mut state, [w1, _]) = master_and_stack();
    let start_w = state.window(w1).expect("w1").desired_pose.rect.width;

    let _ = reduce(
        &mut state,
        Action::BeginResize {
            window: w1,
            pointer: (400.0, 300.0),
            edges: None,
        },
    );
    assert_eq!(state.move_grabbed_window(), None);
    assert!(state.tiled_move_displaced_windows().is_empty());
    let effects = reduce(
        &mut state,
        Action::UpdateGrab {
            pointer: (500.0, 300.0),
        },
    );
    assert_eq!(state.move_grabbed_window(), None);
    assert!(state.tiled_move_displaced_windows().is_empty());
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
    let (mut state, [_, top, bottom]) = desktop(Size::new(1000, 600));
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
    drag_edge(
        &mut state,
        top,
        (top_grab_x, top_grab_y),
        (top_grab_x, top_grab_y + 80.0),
    );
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
    drag_edge(
        &mut state,
        bottom,
        (bot_grab_x, bot_grab_y),
        (bot_grab_x, bot_grab_y - 120.0),
    );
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
fn keyboard_resize_reconfigures_master() {
    let (mut state, [w1, _]) = master_and_stack();
    let start_w1 = state.window(w1).expect("w1").desired_pose.rect.width;

    let resize_effects = reduce(&mut state, Action::ResizeFocused { dx: 64.0, dy: 0.0 });
    let end_w1 = state.window(w1).expect("w1").desired_pose.rect.width;
    assert!((end_w1 - (start_w1 + 64.0)).abs() <= 1.0);
    assert!(
        resize_effects
            .iter()
            .any(|e| matches!(e, Effect::ConfigureWindow { id, .. } if *id == w1))
    );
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

fn redirect_layout() -> (CompositorState, FocusRedirectLayout, [WindowId; 3]) {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let mut engine = FocusRedirectLayout { redirect_to: None };
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let w3 = state.allocate_window_id();

    for id in [w1, w2, w3] {
        let _ = reduce_with_layout(&mut state, Action::WindowAdded { id }, Some(&mut engine));
    }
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
    (state, engine, [w1, w2, w3])
}

#[test]
fn redirecting_focus_to_previous_tile_preserves_layer_history_without_spurious_effects() {
    let (mut state, mut engine, [w1, w2, w3]) = redirect_layout();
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
}

#[test]
fn removing_or_moving_grabbed_tile_clears_plugin_snap_springs() {
    let (mut state, mut engine, [w1, w2, _]) = redirect_layout();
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
    let (mut state, [w1, _, _]) = desktop(Size::new(1920, 1080));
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
    let [w4, _] = add_windows(&mut state);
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
    let (mut state, [w1, _]) = master_and_stack();
    let default_w = state.window(w1).expect("w1").desired_pose.rect.width;

    // Keyboard resize (`ResizeFocused`) on workspace 1.
    let _ = reduce(&mut state, Action::ResizeFocused { dx: 120.0, dy: 0.0 });
    let ws1_after_kb = state.window(w1).expect("w1").desired_pose.rect.width;
    assert!(ws1_after_kb > default_w + 100.0);

    // Workspace 2 must remain at default width.
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    let [w3, _] = add_windows(&mut state);
    assert_eq!(
        state.window(w3).expect("w3").desired_pose.rect.width,
        default_w
    );

    // Drag resize (`BeginResize` + `UpdateGrab` + `EndGrab`) on workspace 2 (shrink by 100 px).
    drag_edge(&mut state, w3, (400.0, 300.0), (300.0, 300.0));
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
    let [w5, _] = add_windows(&mut state);
    assert_eq!(
        state.window(w5).expect("w5").desired_pose.rect.width,
        default_w
    );
}
