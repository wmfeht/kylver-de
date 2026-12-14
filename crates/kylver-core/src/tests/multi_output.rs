use super::*;

#[test]
fn multi_output_isolates_workspaces_and_translates_poses_globally() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    // Adding a second output requesting workspace 1 must automatically assign distinct ws 2.
    let out2 = make_output(2, "HDMI-A-1", Rect::new(1920.0, 0.0, 1280.0, 720.0), 1);
    let _ = reduce(&mut state, Action::OutputAdded(out2));

    assert_eq!(state.outputs().len(), 2);
    assert_eq!(state.output(OutputId(1)).expect("out1").active_workspace, 1);
    assert_eq!(state.output(OutputId(2)).expect("out2").active_workspace, 2);
    assert_eq!(state.focused_output(), OutputId(1));

    // Add window w1 on output 1 (ws 1), then focus output 2 and add w2 (ws 2).
    let w1 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });

    let focus_fx = reduce(&mut state, Action::FocusOutputDirection(Direction::Right));
    assert!(focus_fx.contains(&Effect::OutputFocusChanged {
        output: OutputId(2)
    }));
    assert_eq!(state.focused_output(), OutputId(2));
    assert_eq!(state.active_workspace(), 2);
    assert_eq!(state.output_size(), Size::new(1280, 720));

    let w2 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });

    // Output 1's window stays in [0..1920], while output 2's window is translated to [1920..3200].
    let r1 = state.window(w1).expect("w1").desired_pose.rect;
    let r2 = state.window(w2).expect("w2").desired_pose.rect;
    assert_eq!(r1.x, 12.0);
    assert_eq!(r1.width, 1896.0);
    assert_eq!(r2.x, 1920.0 + 12.0);
    assert_eq!(r2.width, 1256.0);

    // Global hit-testing resolves both windows independently.
    assert_eq!(state.window_at(500.0, 400.0).map(|(id, _, _)| id), Some(w1));
    assert_eq!(
        state.window_at(2400.0, 400.0).map(|(id, _, _)| id),
        Some(w2)
    );

    // Switching output 2 to workspace 1 (already visible on output 1) focuses output 1
    // rather than duplicating workspace 1 on two outputs.
    let sw_fx = reduce(&mut state, Action::SwitchWorkspace(1));
    assert!(sw_fx.contains(&Effect::OutputFocusChanged {
        output: OutputId(1)
    }));
    assert_eq!(state.focused_output(), OutputId(1));
    assert_eq!(state.output(OutputId(1)).expect("out1").active_workspace, 1);
    assert_eq!(state.output(OutputId(2)).expect("out2").active_workspace, 2);

    // Per-output insets (all 4 edges) shrink usable layout area while translating left inset.
    let _ = reduce(
        &mut state,
        Action::SetOutputInsets {
            output: OutputId(2),
            insets: OutputInsets::new(30, 40, 50, 20),
        },
    );
    let r2_inset = state.window(w2).expect("w2").desired_pose.rect;
    assert_eq!(r2_inset.x, 1920.0 + 50.0 + 12.0);
    assert_eq!(r2_inset.y, 30.0 + 12.0);
    assert_eq!(r2_inset.width, 1280.0 - 50.0 - 20.0 - 24.0);
    assert_eq!(r2_inset.height, 720.0 - 30.0 - 40.0 - 24.0);
}

#[test]
fn output_removal_migrates_workspaces_and_floating_windows_to_primary() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let out2 = make_output(2, "DP-2", Rect::new(1920.0, 0.0, 1920.0, 1080.0), 2);
    let _ = reduce(&mut state, Action::OutputAdded(out2));

    let w1 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });

    let _ = reduce(&mut state, Action::FocusOutput { id: OutputId(2) });
    let w2 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
    let _ = reduce(
        &mut state,
        Action::SetFloatingRect {
            id: w2,
            rect: Rect::new(2020.0, 100.0, 600.0, 400.0),
        },
    );
    // Also switch output 2 to workspace 4 so output 2 owns multiple workspaces (2 and 4).
    let _ = reduce(
        &mut state,
        Action::SwitchWorkspaceOnOutput {
            output: OutputId(2),
            workspace: 4,
        },
    );

    let remove_fx = reduce(&mut state, Action::OutputRemoved { id: OutputId(2) });
    assert!(remove_fx.contains(&Effect::WorkspacesMigrated {
        from: OutputId(2),
        to: OutputId(1),
        workspaces: vec![2, 4],
    }));
    assert!(remove_fx.contains(&Effect::OutputFocusChanged {
        output: OutputId(1)
    }));
    assert_eq!(state.focused_output(), OutputId(1));
    assert_eq!(state.focused_window(), Some(w1));
    assert_eq!(state.workspace_output(2), OutputId(1));
    assert_eq!(state.workspace_output(4), OutputId(1));

    // Floating window on migrated workspace 2 was translated from x=2020 back into [0..1920].
    let w2_rect = state
        .window(w2)
        .expect("w2")
        .floating_rect
        .expect("floating rect");
    assert_eq!(w2_rect.x, 100.0);
    assert_eq!(w2_rect.y, 100.0);
}

#[test]
fn cross_output_move_grab_previews_and_transfers_window_on_release() {
    let mut state = CompositorState::new(Size::new(1000, 600));
    let out2 = make_output(2, "DP-2", Rect::new(1000.0, 0.0, 1000.0, 600.0), 2);
    let _ = reduce(&mut state, Action::OutputAdded(out2));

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
    assert_eq!(state.focused_output(), OutputId(2));
    assert_eq!(state.focused_window(), Some(w1));
    assert!(end_fx.contains(&Effect::OutputFocusChanged {
        output: OutputId(2)
    }));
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

#[test]
fn stateful_layout_drag_and_drop_preview_translate_for_non_origin_output() {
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
fn mirror_output_excluded_from_workspaces_hit_test_focus_and_switch() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let mut mirror = make_output(2, "HDMI-A-1", Rect::new(1920.0, 0.0, 1920.0, 1080.0), 2);
    mirror.mirror_of = Some(OutputId(1));
    let _ = reduce(&mut state, Action::OutputAdded(mirror));

    assert_eq!(state.active_workspaces(), vec![1]);
    assert_eq!(state.output_at(2100.0, 400.0), None);

    let fx_focus = reduce(&mut state, Action::FocusOutput { id: OutputId(2) });
    assert_eq!(state.focused_output(), OutputId(1));
    assert!(fx_focus.is_empty());

    // SwitchWorkspaceOnOutput targeting a mirrored output must be ignored (must not steal
    // focus or switch anything).
    let fx_switch = reduce(
        &mut state,
        Action::SwitchWorkspaceOnOutput {
            output: OutputId(2),
            workspace: 1,
        },
    );
    assert_eq!(state.focused_output(), OutputId(1));
    assert!(fx_switch.is_empty());
}

#[test]
fn unmirroring_output_after_primary_disconnect_recovers_focus_and_emits_effect() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let w1 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });

    let mut mirror = make_output(2, "HDMI-A-1", Rect::new(0.0, 0.0, 1920.0, 1080.0), 1);
    mirror.mirror_of = Some(OutputId(1));
    let _ = reduce(&mut state, Action::OutputAdded(mirror.clone()));

    // Disconnect primary output 1 while output 2 is still mirrored (no independent fallback).
    let _ = reduce(&mut state, Action::OutputRemoved { id: OutputId(1) });
    assert_eq!(state.focused_output(), OutputId(1));

    // Now un-mirror output 2 via OutputUpdated -> must adopt focus and emit OutputFocusChanged.
    mirror.mirror_of = None;
    let update_fx = reduce(&mut state, Action::OutputUpdated(mirror));
    assert!(update_fx.contains(&Effect::OutputFocusChanged {
        output: OutputId(2)
    }));
    assert_eq!(state.focused_output(), OutputId(2));
    assert_eq!(state.active_workspace(), 1);
    assert_eq!(state.focused_window(), Some(w1));
}

#[test]
fn begin_resize_focuses_secondary_output_and_workspace_switch_translates_floating_rects() {
    let mut state = CompositorState::new(Size::new(1000, 600));
    let out2 = make_output(2, "DP-2", Rect::new(1000.0, 0.0, 1000.0, 600.0), 2);
    let _ = reduce(&mut state, Action::OutputAdded(out2));

    // Create 3 tiled windows (master + 2 stack) on output 2 (workspace 2).
    let _ = reduce(&mut state, Action::FocusOutput { id: OutputId(2) });
    let master = state.allocate_window_id();
    let top = state.allocate_window_id();
    let bottom = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: master });
    let _ = reduce(&mut state, Action::WindowAdded { id: top });
    let _ = reduce(&mut state, Action::WindowAdded { id: bottom });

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
    assert!(begin_fx.contains(&Effect::OutputFocusChanged {
        output: OutputId(2)
    }));
    assert_eq!(state.focused_output(), OutputId(2));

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
    // Switch output 1 onto workspace 5 -> floating rect must translate from x=1150 to x=150!
    let _ = reduce(
        &mut state,
        Action::SwitchWorkspaceOnOutput {
            output: OutputId(1),
            workspace: 5,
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
fn maximize_uses_owning_output_usable_rect_in_multi_output_setup() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let secondary = OutputCoreState {
        id: OutputId(2),
        name: "DP-2".to_owned(),
        logical_rect: Rect::new(1920.0, 0.0, 2560.0, 1440.0),
        scale_120: 120,
        transform: 0,
        insets: OutputInsets::new(36, 0, 0, 0),
        active_workspace: 2,
        prev_workspace: 2,
        mirror_of: None,
        enabled: true,
    };
    let _ = reduce(&mut state, Action::OutputAdded(secondary));
    let _ = reduce(&mut state, Action::FocusOutput { id: OutputId(2) });

    let w_sec = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w_sec });
    let _ = reduce(
        &mut state,
        Action::SetMaximized {
            id: w_sec,
            maximized: true,
        },
    );
    assert_eq!(
        state.window(w_sec).expect("w_sec").desired_pose.rect,
        Rect::new(1920.0, 36.0, 2560.0, 1404.0)
    );
}

#[test]
fn two_outputs_keep_independent_workspace_master_ratios() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let out2 = make_output(2, "DP-2", Rect::new(1920.0, 0.0, 1920.0, 1080.0), 2);
    let _ = reduce(&mut state, Action::OutputAdded(out2));

    // Populate Output 1 (workspace 1) with 2 windows.
    let _ = reduce(&mut state, Action::FocusOutput { id: OutputId(1) });
    let o1_w1 = state.allocate_window_id();
    let o1_w2 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: o1_w1 });
    let _ = reduce(&mut state, Action::WindowAdded { id: o1_w2 });

    // Populate Output 2 (workspace 2) with 2 windows.
    let _ = reduce(&mut state, Action::FocusOutput { id: OutputId(2) });
    let o2_w1 = state.allocate_window_id();
    let o2_w2 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: o2_w1 });
    let _ = reduce(&mut state, Action::WindowAdded { id: o2_w2 });

    let default_w = state.window(o1_w1).expect("o1_w1").desired_pose.rect.width;
    assert_eq!(
        state.window(o2_w1).expect("o2_w1").desired_pose.rect.width,
        default_w
    );

    // Resize master on Output 1 (ws 1) via ResizeMaster -> Output 2 (ws 2) unchanged.
    let _ = reduce(&mut state, Action::FocusOutput { id: OutputId(1) });
    let _ = reduce(&mut state, Action::ResizeMaster { delta: 0.10 });
    let o1_resized_w = state.window(o1_w1).expect("o1_w1").desired_pose.rect.width;
    assert!(o1_resized_w > default_w + 150.0);
    assert_eq!(
        state.window(o2_w1).expect("o2_w1").desired_pose.rect.width,
        default_w,
        "resizing workspace 1 on output 1 must not change workspace 2 on output 2"
    );

    // Drag-resize on Output 2 (ws 2) directly without explicitly focusing Output 2 first.
    let o2_rect = state.window(o2_w1).expect("o2_w1").desired_pose.rect;
    let _ = reduce(
        &mut state,
        Action::BeginResize {
            window: o2_w1,
            pointer: (o2_rect.x + o2_rect.width - 10.0, o2_rect.y + 100.0),
            edges: None,
        },
    );
    let _ = reduce(
        &mut state,
        Action::UpdateGrab {
            pointer: (o2_rect.x + o2_rect.width - 110.0, o2_rect.y + 100.0),
        },
    );
    let _ = reduce(&mut state, Action::EndGrab);

    let o2_shrunk_w = state.window(o2_w1).expect("o2_w1").desired_pose.rect.width;
    assert!((o2_shrunk_w - (default_w - 100.0)).abs() <= 1.0);
    assert_eq!(
        state.window(o1_w1).expect("o1_w1").desired_pose.rect.width,
        o1_resized_w,
        "drag-resizing workspace 2 on output 2 must not change workspace 1 on output 1"
    );
}

#[test]
fn floating_rect_on_non_origin_and_left_inset_output_is_output_local_and_never_double_offset() {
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

    // Primary output with left inset=50: SetFloatingRect must not shift right by +50.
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

    // Secondary output at (1920, 100) with left inset=40 -> origin=(1960, 100).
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
    assert!(w3_win.desired_pose.rect.x >= usable2.x);
    assert!(
        w3_win.desired_pose.rect.x + w3_win.desired_pose.rect.width <= usable2.x + usable2.width
    );
    assert!(w3_win.desired_pose.rect.y >= usable2.y);
    assert!(
        w3_win.desired_pose.rect.y + w3_win.desired_pose.rect.height <= usable2.y + usable2.height
    );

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

#[test]
fn floating_windows_translate_and_clamp_on_output_updates_insets_and_cross_output_moves() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let _ = reduce(
        &mut state,
        Action::SetOutputInsets {
            output: OutputId(1),
            insets: OutputInsets::new(36, 0, 0, 0),
        },
    );
    let mut out2 = make_output(2, "DP-2", Rect::new(1920.0, 0.0, 1920.0, 1080.0), 2);
    let _ = reduce(&mut state, Action::OutputAdded(out2.clone()));
    let _ = reduce(&mut state, Action::FocusOutput { id: OutputId(2) });

    let w_norm = state.allocate_window_id();
    let w_big = state.allocate_window_id();
    let w_max = state.allocate_window_id();
    for id in [w_norm, w_big, w_max] {
        let _ = reduce(&mut state, Action::WindowAdded { id });
    }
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
    let _ = reduce(
        &mut state,
        Action::SetMaximized {
            id: w_max,
            maximized: true,
        },
    );

    // Scale 1.0 -> 2.0 on output 2: logical size shrinks 1920x1080 -> 960x540 at x=1920.
    out2.logical_rect = Rect::new(1920.0, 0.0, 960.0, 540.0);
    out2.scale_120 = 240;
    let _ = reduce(&mut state, Action::OutputUpdated(out2.clone()));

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

    // Reposition output 2 to the left of output 1: x=-960, 960x540.
    out2.logical_rect = Rect::new(-960.0, 0.0, 960.0, 540.0);
    let _ = reduce(&mut state, Action::OutputUpdated(out2.clone()));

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

    // Moving a floating window to a workspace owned by a different output translates & clamps it.
    let _ = reduce(
        &mut state,
        Action::MoveWindowsToWorkspace {
            windows: vec![w_norm],
            workspace: 1,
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

    // Adding a top inset on output 2 pushes a window overlapping y=0 down below the bar,
    // without disturbing windows already below the bar.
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

    // Adding a new output 3 adopting existing workspace 2 translates its floating windows onto output 3.
    let out3 = make_output(3, "HDMI-A-1", Rect::new(1920.0, 0.0, 1280.0, 720.0), 2);
    let _ = reduce(&mut state, Action::OutputAdded(out3));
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

#[test]
fn fullscreen_preserved_for_modal_descendant_and_other_output_but_exits_for_unrelated_window() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let out1 = OutputId(1);
    let out2 = OutputId(2);
    let _ = reduce(
        &mut state,
        Action::OutputAdded(make_output(
            2,
            "DP-2",
            Rect::new(1280.0, 0.0, 1280.0, 720.0),
            2,
        )),
    );
    let _ = reduce(&mut state, Action::FocusOutput { id: out1 });
    let parent = state.allocate_window_id();
    let modal = state.allocate_window_id();
    let unrelated = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: parent });
    let _ = reduce(&mut state, Action::WindowAdded { id: modal });
    let _ = reduce(&mut state, Action::ToggleFloating { id: modal });
    let _ = reduce(&mut state, Action::WindowAdded { id: unrelated });
    state.set_modal_parent(modal, Some(parent));

    let _ = reduce(&mut state, Action::FocusOutput { id: out2 });
    let other_out_win = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: other_out_win });

    let _ = reduce(&mut state, Action::FocusOutput { id: out1 });
    let _ = reduce(
        &mut state,
        Action::SetFullscreen {
            id: parent,
            fullscreen: true,
        },
    );
    assert!(state.window(parent).expect("parent").fullscreen);

    // Focusing modal descendant of fullscreen parent must preserve parent's fullscreen state.
    let _ = reduce(&mut state, Action::FocusWindow { id: modal });
    assert_eq!(state.focused_window(), Some(modal));
    assert!(
        state.window(parent).expect("parent").fullscreen,
        "fullscreen parent must stay fullscreen while its modal child is focused"
    );
    assert_eq!(
        state.window(parent).expect("parent").desired_pose.z_index,
        FULLSCREEN_Z
    );

    // Focusing a window on another output must preserve fullscreen on out1.
    let _ = reduce(&mut state, Action::FocusWindow { id: other_out_win });
    assert_eq!(state.focused_window(), Some(other_out_win));
    assert!(
        state.window(parent).expect("parent").fullscreen,
        "fullscreen on out1 must remain active when focusing a window on out2"
    );

    // Focusing an unrelated non-fullscreen window on out1 must exit fullscreen on parent.
    let _ = reduce(&mut state, Action::FocusWindow { id: unrelated });
    assert_eq!(state.focused_window(), Some(unrelated));
    assert!(
        !state.window(parent).expect("parent").fullscreen,
        "focusing an unrelated window on the same workspace must exit fullscreen"
    );
}

#[test]
fn maximized_preserved_for_floating_windows_other_outputs_and_floating_layout() {
    let mut state = CompositorState::new(Size::new(1600, 900));
    let out1 = state.focused_output();
    let out2 = OutputId(2);
    let _ = reduce(
        &mut state,
        Action::OutputAdded(OutputCoreState {
            id: out2,
            name: "DP-2".to_owned(),
            logical_rect: Rect::new(1600.0, 0.0, 1600.0, 900.0),
            scale_120: 120,
            transform: 0,
            insets: OutputInsets::default(),
            active_workspace: 2,
            prev_workspace: 2,
            mirror_of: None,
            enabled: true,
        }),
    );
    let _ = reduce(&mut state, Action::FocusOutput { id: out1 });

    let parent = state.allocate_window_id();
    let peer_max = state.allocate_window_id();
    let floating_win = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: parent });
    let _ = reduce(&mut state, Action::WindowAdded { id: peer_max });
    let _ = reduce(&mut state, Action::WindowAdded { id: floating_win });
    let _ = reduce(&mut state, Action::ToggleFloating { id: floating_win });
    state.set_modal_parent(floating_win, Some(parent));

    let _ = reduce(&mut state, Action::FocusOutput { id: out2 });
    let other_out_win = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: other_out_win });

    let _ = reduce(&mut state, Action::FocusOutput { id: out1 });
    let _ = reduce(
        &mut state,
        Action::SetMaximized {
            id: peer_max,
            maximized: true,
        },
    );
    let _ = reduce(
        &mut state,
        Action::SetMaximized {
            id: parent,
            maximized: true,
        },
    );
    assert_eq!(state.focused_window(), Some(parent));
    assert_eq!(
        state.window(parent).expect("parent").desired_pose.z_index,
        FLOATING_BASE_Z - 1
    );

    // Focusing floating/modal child preserves parent's maximize AND keeps parent above peer_max.
    let _ = reduce(&mut state, Action::FocusWindow { id: floating_win });
    assert_eq!(state.focused_window(), Some(floating_win));
    assert!(state.window(parent).expect("parent").maximized);
    assert!(
        state
            .window(floating_win)
            .expect("floating")
            .desired_pose
            .z_index
            > state.window(parent).expect("parent").desired_pose.z_index
    );
    assert_eq!(
        state.window(parent).expect("parent").desired_pose.z_index,
        FLOATING_BASE_Z - 1
    );
    assert!(
        state.window(parent).expect("parent").desired_pose.z_index
            > state
                .window(peer_max)
                .expect("peer_max")
                .desired_pose
                .z_index
    );

    // Focusing a window on output 2 preserves maximize and stacking order on output 1.
    let _ = reduce(&mut state, Action::FocusWindow { id: other_out_win });
    assert!(state.window(parent).expect("parent").maximized);
    assert_eq!(
        state.window(parent).expect("parent").desired_pose.z_index,
        FLOATING_BASE_Z - 1
    );

    // In kylver.floating layout, adding/focusing windows preserves maximize, and switching
    // back to a tiling layout unmaximizes any unfocused maximized window so focus is visible.
    let mut float_state = CompositorState::new(Size::new(1600, 900));
    let _ = reduce(
        &mut float_state,
        Action::SetAvailableLayouts {
            layouts: vec![DEFAULT_LAYOUT_ID.to_owned(), FLOATING_LAYOUT_ID.to_owned()],
            default_layout: FLOATING_LAYOUT_ID.to_owned(),
        },
    );
    let fa = float_state.allocate_window_id();
    let fb = float_state.allocate_window_id();
    let _ = reduce(&mut float_state, Action::WindowAdded { id: fa });
    let _ = reduce(
        &mut float_state,
        Action::SetMaximized {
            id: fa,
            maximized: true,
        },
    );
    let _ = reduce(&mut float_state, Action::WindowAdded { id: fb });
    assert_eq!(float_state.focused_window(), Some(fb));
    assert!(
        float_state.window(fa).expect("fa").maximized,
        "floating layout must preserve maximized state when another window opens"
    );

    let _ = reduce(
        &mut float_state,
        Action::SetWorkspaceLayout(DEFAULT_LAYOUT_ID.to_owned()),
    );
    assert_eq!(float_state.focused_window(), Some(fb));
    assert!(
        !float_state.window(fa).expect("fa").maximized,
        "switching from floating to tiling layout must unmaximize unfocused fa covering focused fb"
    );
}

#[test]
fn cross_output_drag_reverts_origin_live_preview_and_resize_grab_still_configures_live() {
    let mut state = CompositorState::new(Size::new(1000, 600));
    let out2 = make_output(2, "DP-2", Rect::new(1000.0, 0.0, 1000.0, 600.0), 2);
    let _ = reduce(&mut state, Action::OutputAdded(out2));

    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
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
    assert!(
        !cross_fx
            .iter()
            .any(|e| matches!(e, Effect::ConfigureWindow { .. })),
        "cross-output UpdateGrab must emit zero ConfigureWindow effects"
    );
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
