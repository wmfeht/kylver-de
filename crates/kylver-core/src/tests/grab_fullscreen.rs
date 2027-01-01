// SPDX-License-Identifier: MIT

use super::*;

const FULL_RECT: Rect = Rect::new(0.0, 0.0, 1600.0, 900.0);

fn fullscreen_float() -> (CompositorState, WindowId) {
    let mut state = CompositorState::new(Size::new(1600, 900));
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
        FULL_RECT
    );
    (state, w_float)
}

fn assert_fullscreen_pose(state: &CompositorState, id: WindowId) {
    let window = state.window(id).expect("fullscreen window");
    assert!(window.fullscreen);
    assert_eq!(window.desired_pose.rect, FULL_RECT);
    assert!((window.desired_pose.opacity - 1.0).abs() < f32::EPSILON);
}

#[test]
fn fullscreen_floating_window_rejects_move_and_resize() {
    let (mut state, w_float) = fullscreen_float();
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
    assert_fullscreen_pose(&state, w_float);
    let end_fx = reduce(&mut state, Action::EndGrab);
    assert!(end_fx.is_empty());
    assert_fullscreen_pose(&state, w_float);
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
    assert_fullscreen_pose(&state, w_float);
}

fn fullscreen_tile_above_float() -> (CompositorState, WindowId, WindowId) {
    let (mut state, w_float) = fullscreen_float();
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
        FULL_RECT
    );
    (state, w_float, w_tiled)
}

#[test]
fn fullscreen_tiled_window_rejects_move_and_resize() {
    let (mut state, _, w_tiled) = fullscreen_tile_above_float();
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
    assert_fullscreen_pose(&state, w_tiled);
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
}

#[test]
fn entering_fullscreen_mid_move_cancels_grab_and_preview() {
    let (mut state, w_float, _) = fullscreen_tile_above_float();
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
    assert_fullscreen_pose(&state, w_float);
}

#[test]
fn set_fullscreen_on_unfocused_output_preserves_focused_output_invariant() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let out_a = state.focused_output();
    let out2 = make_output(2, "DP-2", Rect::new(1920.0, 0.0, 1280.0, 720.0), 1);
    let out_b = out2.id;
    let _ = reduce(&mut state, Action::OutputAdded(out2));
    let w_a = state.allocate_window_id();
    let w_b = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w_a });
    let _ = reduce(&mut state, Action::WindowAdded { id: w_b });
    let _ = reduce(
        &mut state,
        Action::MoveWindowToOutput {
            window: w_b,
            output: out_b,
        },
    );
    let _ = reduce(&mut state, Action::FocusOutput { id: out_a });
    let _ = reduce(&mut state, Action::FocusWindow { id: w_a });
    assert_eq!(state.focused_output(), out_a);
    assert_eq!(state.focused_window(), Some(w_a));

    let _ = reduce(
        &mut state,
        Action::SetFullscreen {
            id: w_b,
            fullscreen: true,
        },
    );
    assert!(state.window(w_b).expect("w_b").fullscreen);
    assert_eq!(state.focused_output(), out_a);
    assert_eq!(
        state.focused_window(),
        Some(w_a),
        "fullscreening a window on unfocused output B must not split focused_output and focused"
    );
}
