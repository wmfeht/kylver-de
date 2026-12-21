// SPDX-License-Identifier: MIT

use super::*;

fn paired_outputs() -> CompositorState {
    let mut state = CompositorState::new(Size::new(1000, 600));
    let out2 = make_output(2, "DP-2", Rect::new(1000.0, 0.0, 1000.0, 600.0), 2);
    let _ = reduce(&mut state, Action::OutputAdded(out2));
    state
}

#[test]
fn cross_output_move_grab_previews_and_transfers_window_on_release() {
    let mut state = paired_outputs();
    let w1 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    assert_eq!(state.window(w1).expect("w1").workspace, 1);

    // Begin move grab on output 1 and drag pointer onto output 2.
    let _ = reduce(
        &mut state,
        Action::BeginMove {
            window: w1,
            pointer: (500.0, 300.0),
        },
    );
    let _ = reduce(
        &mut state,
        Action::UpdateGrab {
            pointer: (1400.0, 300.0),
        },
    );
    // Live drop preview covers output 2's usable global rect while crossing.
    let preview = state.drop_preview().expect("cross-output drop preview");
    assert_eq!(preview.x, 1000.0);
    assert_eq!(preview.width, 1000.0);

    // Release transfers window to output 2's active workspace (2) and focuses output 2.
    let end_fx = reduce(&mut state, Action::EndGrab);
    assert_eq!(state.drop_preview(), None);
    assert_eq!(state.window(w1).expect("w1").workspace, 2);
    super::multi_output::assert_output_focus(&state, &end_fx, OutputId(2));
    assert_eq!(state.focused_window(), Some(w1));
    let r1 = state.window(w1).expect("w1").desired_pose.rect;
    assert_eq!(r1.x, 1012.0);
    assert_eq!(r1.width, 976.0);

    // MoveWindowToOutput transfers it cleanly back to output 1 (workspace 1).
    let _ = reduce(
        &mut state,
        Action::MoveWindowToOutput {
            window: w1,
            output: OutputId(1),
        },
    );
    assert_eq!(state.window(w1).expect("w1").workspace, 1);
    assert_eq!(state.window(w1).expect("w1").desired_pose.rect.x, 12.0);
}

struct RecordingDragLayout {
    recorded_pointers: Vec<(f32, f32)>,
}

impl LayoutEngine for RecordingDragLayout {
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
            LayoutEvent::DragBegin { pointer, .. } => {
                self.recorded_pointers.push(*pointer);
                Ok(LayoutEffects {
                    handled: true,
                    drop_preview: Some(Rect::new(20.0, 40.0, 300.0, 200.0)),
                    ..LayoutEffects::default()
                })
            }
            LayoutEvent::DragUpdate { pointer, .. } => {
                self.recorded_pointers.push(*pointer);
                Ok(LayoutEffects {
                    handled: true,
                    drop_preview: Some(Rect::new(100.0, 60.0, 320.0, 240.0)),
                    ..LayoutEffects::default()
                })
            }
            LayoutEvent::DragEnd { pointer, .. } => {
                self.recorded_pointers.push(*pointer);
                Ok(LayoutEffects {
                    handled: true,
                    ..LayoutEffects::default()
                })
            }
            _ => Ok(LayoutEffects::default()),
        }
    }
}

#[test]
fn stateful_layout_drag_and_drop_preview_translate_for_non_origin_output() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let mut out2 = make_output(2, "DP-2", Rect::new(1920.0, 100.0, 1280.0, 720.0), 2);
    out2.insets = OutputInsets::new(0, 0, 40, 0);
    let _ = reduce(&mut state, Action::OutputAdded(out2));
    let _ = reduce(&mut state, Action::FocusOutput { id: OutputId(2) });

    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let mut engine = RecordingDragLayout {
        recorded_pointers: Vec::new(),
    };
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

    // Origin for workspace 2 layout space is (1920 + 40, 100) = (1960, 100).
    assert_eq!(state.output_layout_origin(2), (1960.0, 100.0));

    let _ = reduce_with_layout(
        &mut state,
        Action::BeginMove {
            window: w1,
            pointer: (2060.0, 250.0),
        },
        Some(&mut engine),
    );
    // Drop preview emitted in output-local (20, 40) must be translated to global (1980, 140).
    assert_eq!(
        state.drop_preview(),
        Some(Rect::new(1980.0, 140.0, 300.0, 200.0))
    );

    let _ = reduce_with_layout(
        &mut state,
        Action::UpdateGrab {
            pointer: (2260.0, 310.0),
        },
        Some(&mut engine),
    );
    assert_eq!(
        state.drop_preview(),
        Some(Rect::new(2060.0, 160.0, 320.0, 240.0))
    );

    let _ = reduce_with_layout(&mut state, Action::EndGrab, Some(&mut engine));
    assert_eq!(
        engine.recorded_pointers,
        vec![(100.0, 150.0), (300.0, 210.0), (300.0, 210.0)]
    );
}

#[test]
fn begin_resize_focuses_secondary_output_and_tracks_stack_divider() {
    let mut state = paired_outputs();
    let _ = reduce(&mut state, Action::FocusOutput { id: OutputId(2) });
    let [_, top, _] = add_windows(&mut state);
    let top_h0 = state.window(top).expect("top").desired_pose.rect.height;

    // Focus back to output 1, then begin vertical stack resize directly on `top` (on output 2).
    let _ = reduce(&mut state, Action::FocusOutput { id: OutputId(1) });
    assert_eq!(state.focused_output(), OutputId(1));

    let begin_fx = reduce(
        &mut state,
        Action::BeginResize {
            window: top,
            pointer: (1750.0, 150.0),
            edges: Some(ResizeEdges::BOTTOM),
        },
    );
    super::multi_output::assert_output_focus(&state, &begin_fx, OutputId(2));

    let _ = reduce(
        &mut state,
        Action::UpdateGrab {
            pointer: (1750.0, 230.0),
        },
    );
    let _ = reduce(&mut state, Action::EndGrab);
    let top_h1 = state.window(top).expect("top").desired_pose.rect.height;
    assert!(
        (top_h1 - (top_h0 + 80.0)).abs() <= 2.0,
        "stack divider resize on secondary output should track +80px, got {} -> {}",
        top_h0,
        top_h1
    );
}

#[test]
fn switching_output_ownership_translates_inactive_workspace_floats() {
    let mut state = paired_outputs();
    let _ = reduce(&mut state, Action::FocusOutput { id: OutputId(2) });
    let [_master, _top, _bottom] = add_windows(&mut state);
    // Add a floating window on workspace 5 owned by output 2, then pull workspace 5 onto output 1.
    let _ = reduce(
        &mut state,
        Action::SwitchWorkspaceOnOutput {
            output: OutputId(2),
            workspace: 5,
        },
    );
    let float_w = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: float_w });
    let _ = reduce(
        &mut state,
        Action::SetFloatingRect {
            id: float_w,
            rect: Rect::new(1150.0, 80.0, 400.0, 300.0),
        },
    );
    // Move output 2 back to workspace 2 so workspace 5 is hidden (still owned by output 2).
    let _ = reduce(
        &mut state,
        Action::SwitchWorkspaceOnOutput {
            output: OutputId(2),
            workspace: 2,
        },
    );
    // Switch output 1 onto its own workspace 5 -> output 2's float_w stays isolated at x=1150.
    let _ = reduce(
        &mut state,
        Action::SwitchWorkspaceOnOutput {
            output: OutputId(1),
            workspace: 5,
        },
    );
    assert_eq!(state.output_for_window(float_w), Some(OutputId(2)));
    assert_eq!(
        state
            .window(float_w)
            .expect("float_w")
            .floating_rect
            .expect("floating_rect")
            .x,
        1150.0
    );
    // Moving float_w to output 1 translates its floating rect from x=1150 to x=150!
    let _ = reduce(
        &mut state,
        Action::MoveWindowToOutput {
            window: float_w,
            output: OutputId(1),
        },
    );
    let moved_rect = state
        .window(float_w)
        .expect("float_w")
        .floating_rect
        .expect("floating_rect");
    assert_eq!(moved_rect.x, 150.0);
    assert_eq!(moved_rect.y, 80.0);
}

#[test]
fn cross_output_drag_reverts_origin_live_preview_and_resize_grab_still_configures_live() {
    let mut state = paired_outputs();
    let [w1, w2] = add_windows(&mut state);
    let r1_orig = state.window(w1).expect("w1").desired_pose.rect;
    let r2_orig = state.window(w2).expect("w2").desired_pose.rect;

    // Drag w2 onto w1 (same output) -> live preview swaps w1 into w2's slot, drop_preview = None.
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
    assert_eq!(state.drop_preview(), None);
    assert_eq!(state.window(w1).expect("w1").desired_pose.rect, r2_orig);

    // Drag onto independent output 2 -> origin output live preview reverts w1 back to r1_orig!
    let cross_fx = reduce(
        &mut state,
        Action::UpdateGrab {
            pointer: (1400.0, 300.0),
        },
    );
    assert_no_configure(&cross_fx);
    assert_eq!(
        state.window(w1).expect("w1").desired_pose.rect,
        r1_orig,
        "dragging onto another independent output must cleanly revert origin preview"
    );
    let _ = reduce(&mut state, Action::CancelGrab);
    assert_eq!(state.window(w2).expect("w2").workspace, 1);
    assert_eq!(state.window(w1).expect("w1").desired_pose.rect, r1_orig);
    assert_eq!(state.window(w2).expect("w2").desired_pose.rect, r2_orig);

    // Sanity check: ActiveGrab::Resize MUST still emit ConfigureWindow live during UpdateGrab!
    let _ = reduce(
        &mut state,
        Action::BeginResize {
            window: w1,
            pointer: (r1_orig.x + r1_orig.width - 10.0, r1_orig.y + 100.0),
            edges: Some(ResizeEdges::RIGHT),
        },
    );
    let resize_fx = reduce(
        &mut state,
        Action::UpdateGrab {
            pointer: (r1_orig.x + r1_orig.width + 60.0, r1_orig.y + 100.0),
        },
    );
    assert!(
        resize_fx
            .iter()
            .any(|e| matches!(e, Effect::ConfigureWindow { id, .. } if *id == w1)),
        "ActiveGrab::Resize MUST still emit ConfigureWindow live during UpdateGrab"
    );
    let _ = reduce(&mut state, Action::EndGrab);
}
