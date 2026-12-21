// SPDX-License-Identifier: MIT

use super::*;

fn inset_outputs() -> CompositorState {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let _ = reduce(
        &mut state,
        Action::SetOutputInsets {
            output: OutputId(1),
            insets: OutputInsets::new(32, 0, 50, 0),
        },
    );
    let mut out2 = make_output(2, "DP-2", Rect::new(1920.0, 100.0, 1280.0, 720.0), 2);
    out2.insets = OutputInsets::new(30, 0, 40, 0);
    let _ = reduce(&mut state, Action::OutputAdded(out2));
    state
}

#[test]
fn primary_layout_input_subtracts_left_inset_once() {
    let mut state = inset_outputs();
    let w1 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let w1_rect = Rect::new(200.0, 100.0, 400.0, 300.0);
    let _ = reduce(
        &mut state,
        Action::SetFloatingRect {
            id: w1,
            rect: w1_rect,
        },
    );
    let input1 = state.layout_input_for_workspace(1);
    assert_eq!(
        input1.windows[0].floating_rect,
        Some(Rect::new(150.0, 100.0, 400.0, 300.0)),
        "layout_input_for_workspace must subtract output_layout_origin (insets.left) from floating_rect"
    );
    assert_eq!(state.window(w1).expect("w1").desired_pose.rect, w1_rect);
}

#[test]
fn secondary_layout_keeps_global_floating_rects_even_when_unfocused() {
    let mut state = inset_outputs();
    let _ = reduce(&mut state, Action::FocusOutput { id: OutputId(2) });
    let w2 = state.allocate_window_id();
    let w3 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w3 });

    let w2_rect = Rect::new(2100.0, 160.0, 400.0, 300.0);
    let _ = reduce(
        &mut state,
        Action::SetFloatingRect {
            id: w2,
            rect: w2_rect,
        },
    );
    let input2 = state.layout_input_for_workspace(2);
    let lw2 = input2
        .windows
        .iter()
        .find(|w| w.id == w2)
        .expect("w2 in layout input");
    assert_eq!(
        lw2.floating_rect,
        Some(Rect::new(140.0, 60.0, 400.0, 300.0)),
        "layout_input_for_workspace must subtract output_layout_origin (1960, 100)"
    );
    assert_eq!(
        state.window(w2).expect("w2").desired_pose.rect,
        w2_rect,
        "non-origin output floating window must not be double-offset"
    );

    // ToggleFloating on tiled window w3 on output 2 must land inside output 2's usable rect.
    let _ = reduce(&mut state, Action::ToggleFloating { id: w3 });
    let w3_win = state.window(w3).expect("w3");
    let usable2 = state
        .output(OutputId(2))
        .expect("out2")
        .usable_global_rect();
    assert_eq!(Some(w3_win.desired_pose.rect), w3_win.floating_rect);
    let rect = w3_win.desired_pose.rect;
    assert!(rect.x >= usable2.x && rect.x + rect.width <= usable2.x + usable2.width);
    assert!(rect.y >= usable2.y && rect.y + rect.height <= usable2.y + usable2.height);

    // SetFloatingRect on a visible unfocused output must also relayout that output.
    let _ = reduce(&mut state, Action::FocusOutput { id: OutputId(1) });
    let w2_moved = Rect::new(2200.0, 200.0, 420.0, 310.0);
    let _ = reduce(
        &mut state,
        Action::SetFloatingRect {
            id: w2,
            rect: w2_moved,
        },
    );
    assert_eq!(state.window(w2).expect("w2").desired_pose.rect, w2_moved);
}

fn secondary_floats() -> (CompositorState, OutputCoreState, [WindowId; 3]) {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let _ = reduce(
        &mut state,
        Action::SetOutputInsets {
            output: OutputId(1),
            insets: OutputInsets::new(36, 0, 0, 0),
        },
    );
    let out2 = make_output(2, "DP-2", Rect::new(1920.0, 0.0, 1920.0, 1080.0), 2);
    let _ = reduce(&mut state, Action::OutputAdded(out2.clone()));
    let _ = reduce(&mut state, Action::FocusOutput { id: OutputId(2) });

    let windows @ [w_norm, w_big, w_max] = add_windows(&mut state);
    let _ = reduce(
        &mut state,
        Action::SetFloatingRect {
            id: w_norm,
            rect: Rect::new(3300.0, 600.0, 400.0, 300.0),
        },
    );
    let _ = reduce(
        &mut state,
        Action::SetFloatingRect {
            id: w_big,
            rect: Rect::new(2000.0, 50.0, 1200.0, 800.0),
        },
    );
    let _ = reduce(
        &mut state,
        Action::SetFloatingRect {
            id: w_max,
            rect: Rect::new(3300.0, 600.0, 400.0, 300.0),
        },
    );
    let _ = maximize_window(&mut state, w_max);
    (state, out2, windows)
}

fn shrink_secondary(state: &mut CompositorState, out2: &mut OutputCoreState) {
    out2.logical_rect = Rect::new(1920.0, 0.0, 960.0, 540.0);
    out2.scale_120 = 240;
    let _ = reduce(state, Action::OutputUpdated(out2.clone()));
}

#[test]
fn output_shrink_clamps_normal_oversized_and_saved_restore_rects() {
    let (mut state, mut out2, [w_norm, w_big, w_max]) = secondary_floats();
    shrink_secondary(&mut state, &mut out2);
    assert_eq!(
        state.window(w_norm).expect("w_norm").desired_pose.rect,
        Rect::new(2480.0, 240.0, 400.0, 300.0),
        "floating window must clamp inside shrunk output 2 usable area"
    );
    assert_eq!(
        state.window(w_big).expect("w_big").desired_pose.rect,
        Rect::new(1920.0, 0.0, 960.0, 540.0),
        "oversized floating window must shrink to fit shrunk output 2 usable area"
    );
    assert_eq!(
        state
            .window(w_max)
            .expect("w_max")
            .pre_maximize_floating_rect,
        Some(Rect::new(2480.0, 240.0, 400.0, 300.0)),
        "saved pre_maximize_floating_rect must also clamp inside shrunk output 2"
    );
}

fn repositioned_secondary() -> (CompositorState, [WindowId; 3]) {
    let (mut state, mut out2, windows) = secondary_floats();
    shrink_secondary(&mut state, &mut out2);
    // Reposition output 2 to the left of output 1: x=-960, 960x540.
    out2.logical_rect = Rect::new(-960.0, 0.0, 960.0, 540.0);
    let _ = reduce(&mut state, Action::OutputUpdated(out2));
    (state, windows)
}

#[test]
fn reposition_and_workspace_transfer_translate_live_and_saved_coordinates() {
    let (mut state, [w_norm, _, w_max]) = repositioned_secondary();
    let moved_norm = state.window(w_norm).expect("w_norm").desired_pose.rect;
    assert_eq!(
        moved_norm,
        Rect::new(-400.0, 240.0, 400.0, 300.0),
        "floating window must translate with its owning output when repositioned"
    );
    assert_eq!(
        state
            .window(w_max)
            .expect("w_max")
            .pre_maximize_floating_rect,
        Some(Rect::new(-400.0, 240.0, 400.0, 300.0))
    );

    // Moving a floating window to another output translates & clamps its rect into that output.
    let _ = reduce(
        &mut state,
        Action::MoveWindowToOutput {
            window: w_norm,
            output: OutputId(1),
        },
    );
    let on_out1 = state.window(w_norm).expect("w_norm");
    assert_eq!(on_out1.workspace, 1);
    assert_eq!(
        on_out1.floating_rect,
        Some(Rect::new(560.0, 240.0, 400.0, 300.0))
    );
    assert_eq!(
        on_out1.desired_pose.rect,
        Rect::new(560.0, 240.0, 400.0, 300.0)
    );
}

#[test]
fn inset_clamping_survives_output_removal_and_adoption() {
    let (mut state, [w_norm, w_big, _]) = repositioned_secondary();
    let _ = reduce(
        &mut state,
        Action::MoveWindowsToWorkspace {
            windows: vec![w_norm],
            workspace: 1,
        },
    );
    // Raising the top inset pushes this window below the bar.
    let _ = reduce(
        &mut state,
        Action::SetFloatingRect {
            id: w_big,
            rect: Rect::new(-900.0, 10.0, 300.0, 200.0),
        },
    );
    let _ = reduce(
        &mut state,
        Action::SetOutputInsets {
            output: OutputId(2),
            insets: OutputInsets::new(40, 0, 20, 0),
        },
    );
    assert_eq!(
        state.window(w_big).expect("w_big").desired_pose.rect,
        Rect::new(-900.0, 40.0, 300.0, 200.0)
    );

    // OutputRemoved migrates output 2's workspaces to output 1 (with top_inset=36) and clamps.
    let _ = reduce(&mut state, Action::OutputRemoved { id: OutputId(2) });
    let migrated_big = state.window(w_big).expect("w_big");
    assert_eq!(
        migrated_big.floating_rect,
        Some(Rect::new(60.0, 40.0, 300.0, 200.0))
    );

    // Adding a new output 3 with active_workspace 2 does not steal w_big from output 1; moving
    // w_big to output 3 translates its floating rect onto output 3.
    let out3 = make_output(3, "HDMI-A-1", Rect::new(1920.0, 0.0, 1280.0, 720.0), 2);
    let _ = reduce(&mut state, Action::OutputAdded(out3));
    assert_eq!(state.output_for_window(w_big), Some(OutputId(1)));
    let _ = reduce(
        &mut state,
        Action::MoveWindowToOutput {
            window: w_big,
            output: OutputId(3),
        },
    );
    let adopted_big = state.window(w_big).expect("w_big");
    assert_eq!(
        adopted_big.floating_rect,
        Some(Rect::new(1980.0, 40.0, 300.0, 200.0))
    );
    assert_eq!(
        adopted_big.desired_pose.rect,
        Rect::new(1980.0, 40.0, 300.0, 200.0)
    );
}
