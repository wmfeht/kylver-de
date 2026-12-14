use super::*;

#[test]
fn focus_next_cycles_through_windows() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();

    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
    assert_eq!(state.focused_window(), Some(w2));

    let effects = reduce(&mut state, Action::FocusNext);
    assert_eq!(state.focused_window(), Some(w1));
    assert!(effects.contains(&Effect::SetKeyboardFocus { id: Some(w1) }));
}

#[test]
fn switch_workspace_does_not_cycle_layout_and_cycle_action_is_per_workspace() {
    let mut state = CompositorState::new(Size::new(1000, 600));
    let _ = reduce(
        &mut state,
        Action::SetAvailableLayouts {
            layouts: vec![
                "kylver.master".to_owned(),
                "kylver.dwindle".to_owned(),
                "kylver.scroll".to_owned(),
            ],
            default_layout: "kylver.master".to_owned(),
        },
    );
    assert_eq!(state.active_workspace(), 1);
    assert_eq!(state.active_layout_id(), "kylver.master");

    // Repeated Mod+1 (`SwitchWorkspace(1)`) must NOT cycle workspace 1's layout.
    let _ = reduce(&mut state, Action::SwitchWorkspace(1));
    assert_eq!(state.active_layout_id(), "kylver.master");

    // Explicit `CycleWorkspaceLayout` (bar icon click) cycles workspace 1 independently.
    let _ = reduce(&mut state, Action::CycleWorkspaceLayout);
    assert_eq!(state.active_layout_id(), "kylver.dwindle");

    // Switching to workspace 2 starts on default master without altering workspace 1.
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    assert_eq!(state.active_workspace(), 2);
    assert_eq!(state.active_layout_id(), "kylver.master");
    assert_eq!(state.workspace_layout_id(1), "kylver.dwindle");

    // Returning to workspace 1 restores dwindle; repeating SwitchWorkspace(1) leaves it unchanged.
    let _ = reduce(&mut state, Action::SwitchWorkspace(1));
    assert_eq!(state.active_layout_id(), "kylver.dwindle");
    let _ = reduce(&mut state, Action::SwitchWorkspace(1));
    assert_eq!(state.active_layout_id(), "kylver.dwindle");

    // Explicit `CycleWorkspaceLayout` advances dwindle -> scroll -> master.
    let _ = reduce(&mut state, Action::CycleWorkspaceLayout);
    assert_eq!(state.active_layout_id(), "kylver.scroll");
    let _ = reduce(&mut state, Action::CycleWorkspaceLayout);
    assert_eq!(state.active_layout_id(), "kylver.master");

    // `SetWorkspaceLayouts` restores persisted assignments and ignores unknown/ws-0 entries.
    let mut restored = BTreeMap::new();
    restored.insert(0, "kylver.scroll".to_owned());
    restored.insert(1, "kylver.scroll".to_owned());
    restored.insert(3, "kylver.dwindle".to_owned());
    restored.insert(4, "kylver.unknown".to_owned());
    let _ = reduce(&mut state, Action::SetWorkspaceLayouts(restored));
    assert_eq!(state.workspace_layout_id(1), "kylver.scroll");
    assert_eq!(state.workspace_layout_id(2), "kylver.master");
    assert_eq!(state.workspace_layout_id(3), "kylver.dwindle");
    assert_eq!(state.workspace_layout_id(4), "kylver.master");
    assert!(!state.workspace_layouts().contains_key(&0));
    assert!(!state.workspace_layouts().contains_key(&4));
}

#[test]
fn moving_floating_window_to_workspace_dispatches_layout_events_for_stateful_z_order() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let mut engine = MockStatefulLayout::default();
    let w1 = state.allocate_window_id();
    let _ = reduce_with_layout(
        &mut state,
        Action::WindowAdded { id: w1 },
        Some(&mut engine),
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::ToggleFloating { id: w1 },
        Some(&mut engine),
    );

    engine.events.clear();
    let _ = reduce_with_layout(
        &mut state,
        Action::MoveWindowsToWorkspace {
            windows: vec![w1],
            workspace: 2,
        },
        Some(&mut engine),
    );

    assert_eq!(state.window(w1).expect("w1").workspace, 2);
    assert!(
        engine
            .events
            .contains(&(1, LayoutEvent::WindowRemoved { id: w1 })),
        "moving floating window must emit WindowRemoved to source workspace layout: {:?}",
        engine.events
    );
    assert!(
        engine.events.contains(&(
            2,
            LayoutEvent::WindowAdded {
                id: w1,
                app_id: String::new(),
                title: String::new(),
            }
        )),
        "moving floating window must emit WindowAdded to destination workspace layout: {:?}",
        engine.events
    );
}

#[test]
fn switching_workspaces_deactivates_off_workspace_windows() {
    let mut state = CompositorState::new(Size::new(1000, 600));
    let w1 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let w1_size = state.window(w1).expect("w1").configured_size;
    assert!(state.window(w1).expect("w1").activated);
    assert!(state.window(w1).expect("w1").configured_tiled);
    assert!(!state.window(w1).expect("w1").configured_fullscreen);

    // Switching to an empty workspace must deactivate w1 and preserve its size/tiled/fullscreen.
    let fx = reduce(&mut state, Action::SwitchWorkspace(2));
    assert_eq!(state.active_workspace(), 2);
    assert_eq!(state.focused_window(), None);
    assert!(!state.window(w1).expect("w1").activated);
    assert!(fx.contains(&Effect::ConfigureWindow {
        id: w1,
        size: w1_size,
        activated: false,
        tiled: true,
        fullscreen: false,
        maximized: false,
        suspended: false,
    }));

    // Switching to another empty workspace does not re-emit ConfigureWindow for already-inactive w1.
    let fx_ws3 = reduce(&mut state, Action::SwitchWorkspace(3));
    assert!(
        !fx_ws3
            .iter()
            .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
    );

    // Add a fullscreen window on ws 3, then leave via FocusWorkspacePrevious -> deactivates while preserving fullscreen.
    let w2 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
    let _ = reduce(
        &mut state,
        Action::SetFullscreen {
            id: w2,
            fullscreen: true,
        },
    );
    let w2_size = state.window(w2).expect("w2").configured_size;
    assert!(state.window(w2).expect("w2").activated);
    assert!(!state.window(w2).expect("w2").configured_tiled);
    assert!(state.window(w2).expect("w2").configured_fullscreen);

    let fx_prev = reduce(&mut state, Action::FocusWorkspacePrevious);
    assert_eq!(state.active_workspace(), 2);
    assert_eq!(state.focused_window(), None);
    assert!(!state.window(w2).expect("w2").activated);
    assert!(fx_prev.contains(&Effect::ConfigureWindow {
        id: w2,
        size: w2_size,
        activated: false,
        tiled: false,
        fullscreen: true,
        maximized: false,
        suspended: false,
    }));

    // Switching back to ws 1 via FocusWorkspaceDelta reactivates w1.
    let fx_back = reduce(&mut state, Action::FocusWorkspaceDelta(-1));
    assert_eq!(state.active_workspace(), 1);
    assert_eq!(state.focused_window(), Some(w1));
    assert!(state.window(w1).expect("w1").activated);
    assert!(fx_back.contains(&Effect::ConfigureWindow {
        id: w1,
        size: w1_size,
        activated: true,
        tiled: true,
        fullscreen: false,
        maximized: false,
        suspended: false,
    }));

    // Switching directly from ws 1 (w1 active) to ws 3 (w2 present) deactivates w1 and activates w2.
    let fx_direct = reduce(&mut state, Action::SwitchWorkspace(3));
    assert!(!state.window(w1).expect("w1").activated);
    assert!(state.window(w2).expect("w2").activated);
    assert!(fx_direct.contains(&Effect::ConfigureWindow {
        id: w1,
        size: w1_size,
        activated: false,
        tiled: true,
        fullscreen: false,
        maximized: false,
        suspended: false,
    }));
    assert!(fx_direct.contains(&Effect::ConfigureWindow {
        id: w2,
        size: w2_size,
        activated: true,
        tiled: false,
        fullscreen: true,
        maximized: false,
        suspended: false,
    }));
}

#[test]
fn moving_focused_window_off_active_workspace_deactivates_it() {
    let mut state = CompositorState::new(Size::new(1000, 600));
    let w1 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let w1_size = state.window(w1).expect("w1").configured_size;
    assert!(state.window(w1).expect("w1").activated);

    // MoveFocusedToWorkspace leaves ws 1 empty and deactivates w1.
    let fx = reduce(&mut state, Action::MoveFocusedToWorkspace(2));
    assert_eq!(state.active_workspace(), 1);
    assert_eq!(state.focused_window(), None);
    assert_eq!(state.window(w1).expect("w1").workspace, 2);
    assert!(!state.window(w1).expect("w1").activated);
    assert!(fx.contains(&Effect::ConfigureWindow {
        id: w1,
        size: w1_size,
        activated: false,
        tiled: true,
        fullscreen: false,
        maximized: false,
        suspended: false,
    }));

    // MoveWindowsToWorkspace moving focused w3 off ws 1 deactivates w3 and activates remaining w2.
    let w2 = state.allocate_window_id();
    let w3 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w3 });
    let w3_size = state.window(w3).expect("w3").configured_size;
    assert_eq!(state.focused_window(), Some(w3));
    assert!(state.window(w3).expect("w3").activated);
    assert!(!state.window(w2).expect("w2").activated);

    let fx_move = reduce(
        &mut state,
        Action::MoveWindowsToWorkspace {
            windows: vec![w3],
            workspace: 2,
        },
    );
    assert_eq!(state.focused_window(), Some(w2));
    assert_eq!(state.window(w3).expect("w3").workspace, 2);
    assert!(!state.window(w3).expect("w3").activated);
    assert!(state.window(w2).expect("w2").activated);
    assert!(fx_move.contains(&Effect::ConfigureWindow {
        id: w3,
        size: w3_size,
        activated: false,
        tiled: true,
        fullscreen: false,
        maximized: false,
        suspended: false,
    }));
    assert!(fx_move.iter().any(|e| matches!(
        e,
        Effect::ConfigureWindow {
            id,
            activated: true,
            ..
        } if *id == w2
    )));
}

#[test]
fn move_windows_into_empty_active_workspace_focuses_window_and_emits_keyboard_focus() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    assert_eq!(state.active_workspace(), 2);
    assert_eq!(state.focused_window(), None);

    let effects = reduce(
        &mut state,
        Action::MoveWindowsToWorkspace {
            windows: vec![w1, w2],
            workspace: 2,
        },
    );

    assert_eq!(state.active_workspace_window_order(), vec![w1, w2]);
    assert_eq!(state.focused_window(), Some(w2));
    assert!(
        effects.contains(&Effect::SetKeyboardFocus { id: Some(w2) }),
        "expected SetKeyboardFocus for newly focused window: {effects:?}"
    );
    assert!(state.window(w2).expect("w2").activated);
    assert!(!state.window(w1).expect("w1").activated);

    // Moving a previously inactive window (`w1`) into an empty active workspace also emits
    // `ConfigureWindow` with `activated: true`.
    let _ = reduce(&mut state, Action::SwitchWorkspace(3));
    assert_eq!(state.focused_window(), None);
    let ws3_effects = reduce(
        &mut state,
        Action::MoveWindowsToWorkspace {
            windows: vec![w1],
            workspace: 3,
        },
    );
    assert_eq!(state.focused_window(), Some(w1));
    assert!(ws3_effects.contains(&Effect::SetKeyboardFocus { id: Some(w1) }));
    assert!(
        ws3_effects.iter().any(|e| matches!(
            e,
            Effect::ConfigureWindow {
                id,
                activated: true,
                ..
            } if *id == w1
        )),
        "expected ConfigureWindow with activated=true for w1: {ws3_effects:?}"
    );

    // Switching back to workspace 2 restores `last_tiled_focus` (`w2`).
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    assert_eq!(state.focused_window(), Some(w2));
}

#[test]
fn move_windows_into_non_empty_active_workspace_preserves_existing_valid_focus() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let w3 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    let _ = reduce(&mut state, Action::WindowAdded { id: w3 });
    assert_eq!(state.active_workspace(), 2);
    assert_eq!(state.focused_window(), Some(w3));

    let effects = reduce(
        &mut state,
        Action::MoveWindowsToWorkspace {
            windows: vec![w1, w2],
            workspace: 2,
        },
    );

    assert_eq!(state.active_workspace_window_order(), vec![w1, w2, w3]);
    assert_eq!(state.focused_window(), Some(w3));
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::SetKeyboardFocus { .. })),
        "moving into a non-empty active workspace with valid focus must not emit SetKeyboardFocus: {effects:?}"
    );
}

#[test]
fn move_windows_into_empty_active_workspace_uses_layout_focus_suggestion_and_handles_floating() {
    struct SuggestFirstAddedLayout {
        target_ws: u32,
        suggest: Option<WindowId>,
        focused_events: Vec<(u32, Option<WindowId>, Option<WindowId>)>,
    }

    impl LayoutEngine for SuggestFirstAddedLayout {
        fn compute(&mut self, input: &LayoutInput) -> Result<LayoutOutput, String> {
            MasterFallbackLayout.compute(input)
        }

        fn on_event(
            &mut self,
            workspace: u32,
            event: &LayoutEvent,
            _input: &LayoutInput,
        ) -> Result<LayoutEffects, String> {
            match event {
                LayoutEvent::WindowAdded { id, .. } if workspace == self.target_ws => {
                    if self.suggest == Some(*id) {
                        return Ok(LayoutEffects {
                            focus: Some(*id),
                            ..LayoutEffects::default()
                        });
                    }
                }
                LayoutEvent::WindowFocused { id, prev_id } => {
                    self.focused_events.push((workspace, *id, *prev_id));
                }
                _ => {}
            }
            Ok(LayoutEffects::default())
        }
    }

    let mut state = CompositorState::new(Size::new(1280, 720));
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let w3 = state.allocate_window_id();
    let mut engine = SuggestFirstAddedLayout {
        target_ws: 2,
        suggest: Some(w1),
        focused_events: Vec::new(),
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
    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(2), Some(&mut engine));
    engine.focused_events.clear();

    let effects = reduce_with_layout(
        &mut state,
        Action::MoveWindowsToWorkspace {
            windows: vec![w1, w2],
            workspace: 2,
        },
        Some(&mut engine),
    );

    assert_eq!(state.focused_window(), Some(w1));
    assert!(effects.contains(&Effect::SetKeyboardFocus { id: Some(w1) }));
    assert_eq!(engine.focused_events, vec![(2, Some(w1), None)]);

    // Moving a floating window into an empty active workspace focuses it and records floating focus.
    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(3), Some(&mut engine));
    assert_eq!(state.focused_window(), None);
    let float_effects = reduce_with_layout(
        &mut state,
        Action::MoveWindowsToWorkspace {
            windows: vec![w3],
            workspace: 3,
        },
        Some(&mut engine),
    );
    assert_eq!(state.focused_window(), Some(w3));
    assert!(float_effects.contains(&Effect::SetKeyboardFocus { id: Some(w3) }));
    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(1), Some(&mut engine));
    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(3), Some(&mut engine));
    assert_eq!(state.focused_window(), Some(w3));
}

#[test]
fn focus_direction_fallback_navigates_spatially_within_layer() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let w1 = WindowId(1);
    let w2 = WindowId(2);
    let w3 = WindowId(3);
    let w4 = WindowId(4);
    let w5 = WindowId(5);

    for id in [w1, w2, w3, w4, w5] {
        let _ = reduce(&mut state, Action::WindowAdded { id });
    }

    // w1 and w2 stay tiled. Float w3 (right), w4 (left, created AFTER w3 to verify spatial
    // order beats creation order), and w5 (below w4). Give w3 a taller height than w4 so
    // pressing Down from w4 must NOT jump sideways to w3.
    let _ = reduce(
        &mut state,
        Action::SetFloatingRect {
            id: w3,
            rect: Rect::new(700.0, 100.0, 400.0, 420.0),
        },
    );
    let _ = reduce(
        &mut state,
        Action::SetFloatingRect {
            id: w4,
            rect: Rect::new(100.0, 100.0, 400.0, 300.0),
        },
    );
    let _ = reduce(
        &mut state,
        Action::SetFloatingRect {
            id: w5,
            rect: Rect::new(100.0, 500.0, 400.0, 300.0),
        },
    );
    let _ = reduce(&mut state, Action::FocusWindow { id: w4 });
    assert_eq!(state.focused_window(), Some(w4));

    // Right from w4 (x=100) goes to w3 (x=700), even though w3 has lower WindowId.
    let _ = reduce(&mut state, Action::FocusDirection(Direction::Right));
    assert_eq!(state.focused_window(), Some(w3));

    // Right from rightmost floating window w3 stays on w3 (never jumps to tiled w1/w2).
    let _ = reduce(&mut state, Action::FocusDirection(Direction::Right));
    assert_eq!(state.focused_window(), Some(w3));

    // Left from w3 returns to w4.
    let _ = reduce(&mut state, Action::FocusDirection(Direction::Left));
    assert_eq!(state.focused_window(), Some(w4));

    // Left from leftmost floating window w4 stays on w4 (never jumps to tiled w1/w2).
    let _ = reduce(&mut state, Action::FocusDirection(Direction::Left));
    assert_eq!(state.focused_window(), Some(w4));

    // Down from w4 picks w5 (directly below), not w3 (sideways + taller).
    let _ = reduce(&mut state, Action::FocusDirection(Direction::Down));
    assert_eq!(state.focused_window(), Some(w5));

    // Up from w5 returns to w4.
    let _ = reduce(&mut state, Action::FocusDirection(Direction::Up));
    assert_eq!(state.focused_window(), Some(w4));

    // Removing w5 leaves only w4 (y:100..400) and taller w3 (y:100..520) side by side:
    // Down from w4 must NOT jump sideways to w3.
    let _ = reduce(&mut state, Action::WindowRemoved { id: w5 });
    let _ = reduce(&mut state, Action::FocusWindow { id: w4 });
    let _ = reduce(&mut state, Action::FocusDirection(Direction::Down));
    assert_eq!(state.focused_window(), Some(w4));

    // Tiled focus stays in the tiled layer and never jumps into floating w3/w4.
    let _ = reduce(&mut state, Action::FocusWindow { id: w1 });
    let _ = reduce(&mut state, Action::FocusDirection(Direction::Right));
    assert_eq!(state.focused_window(), Some(w2));
    let _ = reduce(&mut state, Action::FocusDirection(Direction::Right));
    assert_eq!(state.focused_window(), Some(w2));
    let _ = reduce(&mut state, Action::FocusDirection(Direction::Left));
    assert_eq!(state.focused_window(), Some(w1));
}

#[test]
fn focus_direction_fallback_handles_floating_layout_and_skips_hidden() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let _ = reduce(
        &mut state,
        Action::SetAvailableLayouts {
            layouts: vec!["kylver.floating".to_owned()],
            default_layout: "kylver.floating".to_owned(),
        },
    );
    let w1 = WindowId(1);
    let w2 = WindowId(2);
    let w3 = WindowId(3);
    for id in [w1, w2, w3] {
        let _ = reduce(&mut state, Action::WindowAdded { id });
    }
    // Cascaded overlapping windows on a floating-layout workspace (only w2 has pinned
    // `floating = true`, while w1/w3 are unpinned floating-layout windows).
    state.windows.get_mut(&w1).expect("w1").desired_pose.rect =
        Rect::new(100.0, 100.0, 600.0, 400.0);
    state.windows.get_mut(&w2).expect("w2").floating = true;
    state.windows.get_mut(&w2).expect("w2").desired_pose.rect =
        Rect::new(140.0, 140.0, 600.0, 400.0);
    state.windows.get_mut(&w3).expect("w3").desired_pose.rect =
        Rect::new(180.0, 180.0, 600.0, 400.0);
    state.windows.get_mut(&w2).expect("w2").desired_pose.hidden = true;
    state.focused = Some(w1);

    // Hidden w2 is skipped; Right from w1 focuses w3.
    let _ = reduce(&mut state, Action::FocusDirection(Direction::Right));
    assert_eq!(state.focused_window(), Some(w3));

    // Left from w3 returns to w1.
    let _ = reduce(&mut state, Action::FocusDirection(Direction::Left));
    assert_eq!(state.focused_window(), Some(w1));
}

#[test]
fn move_direction_fallback_swaps_spatial_tiled_neighbor_and_respects_boundaries() {
    // Issue #126: 1920x1080 default master layout produces:
    // w1: (12, 12, 1037, 1056) left
    // w2: (1059, 12, 849, 523) top-right
    // w3: (1059, 545, 849, 523) bottom-right
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let w3 = state.allocate_window_id();
    for id in [w1, w2, w3] {
        let _ = reduce(&mut state, Action::WindowAdded { id });
    }
    let left_rect = Rect::new(12.0, 12.0, 1037.0, 1056.0);
    let top_right_rect = Rect::new(1059.0, 12.0, 849.0, 523.0);
    let bottom_right_rect = Rect::new(1059.0, 545.0, 849.0, 523.0);
    assert_eq!(state.window(w1).expect("w1").desired_pose.rect, left_rect);
    assert_eq!(
        state.window(w2).expect("w2").desired_pose.rect,
        top_right_rect
    );
    assert_eq!(
        state.window(w3).expect("w3").desired_pose.rect,
        bottom_right_rect
    );

    // MoveDirection(Left) from bottom-right w3 swaps with left w1 (NOT top-right w2).
    assert_eq!(state.focused_window(), Some(w3));
    let _ = reduce(&mut state, Action::MoveDirection(Direction::Left));
    assert_eq!(state.focused_window(), Some(w3));
    assert_eq!(state.active_workspace_window_order(), vec![w3, w2, w1]);
    assert_eq!(state.window(w3).expect("w3").desired_pose.rect, left_rect);
    assert_eq!(
        state.window(w2).expect("w2").desired_pose.rect,
        top_right_rect
    );
    assert_eq!(
        state.window(w1).expect("w1").desired_pose.rect,
        bottom_right_rect
    );

    // Nothing exists below, above, or left of master slot w3 -> no-ops.
    for dir in [Direction::Down, Direction::Up, Direction::Left] {
        let _ = reduce(&mut state, Action::MoveDirection(dir));
        assert_eq!(
            state.active_workspace_window_order(),
            vec![w3, w2, w1],
            "MoveDirection({dir:?}) from master slot must be a no-op"
        );
    }

    // MoveDirection(Up) from bottom-right w1 swaps with top-right w2; repeating Up or Right
    // from top-right is a no-op.
    let _ = reduce(&mut state, Action::FocusWindow { id: w1 });
    let _ = reduce(&mut state, Action::MoveDirection(Direction::Up));
    assert_eq!(state.active_workspace_window_order(), vec![w3, w1, w2]);
    assert_eq!(
        state.window(w1).expect("w1").desired_pose.rect,
        top_right_rect
    );
    assert_eq!(
        state.window(w2).expect("w2").desired_pose.rect,
        bottom_right_rect
    );
    for dir in [Direction::Up, Direction::Right] {
        let _ = reduce(&mut state, Action::MoveDirection(dir));
        assert_eq!(
            state.active_workspace_window_order(),
            vec![w3, w1, w2],
            "MoveDirection({dir:?}) from top-right slot must be a no-op"
        );
    }

    // Hidden tiled neighbor is skipped by MoveDirection.
    state.windows.get_mut(&w3).expect("w3").desired_pose.hidden = true;
    let _ = reduce(&mut state, Action::MoveDirection(Direction::Left));
    assert_eq!(state.active_workspace_window_order(), vec![w3, w1, w2]);
    state.windows.get_mut(&w3).expect("w3").desired_pose.hidden = false;

    // Floating window MoveDirection is a no-op and never mutates tiled order.
    let f1 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: f1 });
    let _ = reduce(
        &mut state,
        Action::SetFloatingRect {
            id: f1,
            rect: Rect::new(400.0, 200.0, 500.0, 400.0),
        },
    );
    let order_before_float_move = state.active_workspace_window_order();
    for dir in [
        Direction::Left,
        Direction::Right,
        Direction::Up,
        Direction::Down,
    ] {
        let _ = reduce(&mut state, Action::MoveDirection(dir));
        assert_eq!(
            state.active_workspace_window_order(),
            order_before_float_move
        );
        assert_eq!(
            state.window(f1).expect("f1").desired_pose.rect,
            Rect::new(400.0, 200.0, 500.0, 400.0)
        );
    }

    // Floating layout workspace treats MoveDirection as a no-op even for unpinned windows.
    let mut float_state = CompositorState::new(Size::new(1920, 1080));
    let _ = reduce(
        &mut float_state,
        Action::SetAvailableLayouts {
            layouts: vec!["kylver.floating".to_owned()],
            default_layout: "kylver.floating".to_owned(),
        },
    );
    let fw1 = float_state.allocate_window_id();
    let fw2 = float_state.allocate_window_id();
    let _ = reduce(&mut float_state, Action::WindowAdded { id: fw1 });
    let _ = reduce(&mut float_state, Action::WindowAdded { id: fw2 });
    float_state
        .windows
        .get_mut(&fw1)
        .expect("fw1")
        .desired_pose
        .rect = Rect::new(100.0, 100.0, 400.0, 300.0);
    float_state
        .windows
        .get_mut(&fw2)
        .expect("fw2")
        .desired_pose
        .rect = Rect::new(700.0, 100.0, 400.0, 300.0);
    let _ = reduce(&mut float_state, Action::FocusWindow { id: fw2 });
    let _ = reduce(&mut float_state, Action::MoveDirection(Direction::Left));
    assert_eq!(float_state.active_workspace_window_order(), vec![fw1, fw2]);
}

#[test]
fn find_window_in_direction_handles_zero_gap_edges_and_tall_adjacent_windows() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let w3 = state.allocate_window_id();
    for id in [w1, w2, w3] {
        let _ = reduce(&mut state, Action::WindowAdded { id });
    }

    // Zero-gap touching edge: narrow tall w1 (x=0..200, y=0..1080) touching small bottom-right
    // w2 (x=200..400, y=900..1080). Down from w1 must NOT jump sideways across the shared edge.
    state.windows.get_mut(&w1).expect("w1").desired_pose.rect = Rect::new(0.0, 0.0, 200.0, 1080.0);
    state.windows.get_mut(&w2).expect("w2").desired_pose.rect =
        Rect::new(200.0, 900.0, 200.0, 180.0);
    state.windows.get_mut(&w3).expect("w3").desired_pose.hidden = true;
    state.focused = Some(w1);
    assert_eq!(find_window_in_direction(&state, Direction::Down), None);

    // Tall adjacent w2 immediately left of small bottom w3, with same-row w1 behind w2:
    // Left from w3 must select immediately adjacent w2, never skipping over it to w1.
    state.windows.get_mut(&w3).expect("w3").desired_pose.hidden = false;
    state.windows.get_mut(&w1).expect("w1").desired_pose.rect =
        Rect::new(12.0, 900.0, 1032.0, 168.0);
    state.windows.get_mut(&w2).expect("w2").desired_pose.rect =
        Rect::new(1054.0, 12.0, 200.0, 1056.0);
    state.windows.get_mut(&w3).expect("w3").desired_pose.rect =
        Rect::new(1264.0, 900.0, 644.0, 168.0);
    state.focused = Some(w3);
    assert_eq!(find_window_in_direction(&state, Direction::Left), Some(w2));
}

#[test]
fn closing_focused_window_restores_mru_focus_history_cases_a_b_c() {
    // Case A: windows 1, 2, 3 tiled -> FocusWindow(1) -> WindowAdded(4) -> WindowRemoved(4) => 1.
    {
        let mut state = CompositorState::new(Size::new(1280, 720));
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();
        let w3 = state.allocate_window_id();
        let w4 = state.allocate_window_id();
        for id in [w1, w2, w3] {
            let _ = reduce(&mut state, Action::WindowAdded { id });
        }
        let _ = reduce(&mut state, Action::FocusWindow { id: w1 });
        let _ = reduce(&mut state, Action::WindowAdded { id: w4 });
        assert_eq!(state.focused_window(), Some(w4));

        let fx = reduce(&mut state, Action::WindowRemoved { id: w4 });
        assert_eq!(state.focused_window(), Some(w1));
        assert!(fx.contains(&Effect::SetKeyboardFocus { id: Some(w1) }));

        // Continuing to close unwinds the full MRU stack: 1 -> 3 -> 2 -> None.
        let _ = reduce(&mut state, Action::WindowRemoved { id: w1 });
        assert_eq!(state.focused_window(), Some(w3));
        let _ = reduce(&mut state, Action::WindowRemoved { id: w3 });
        assert_eq!(state.focused_window(), Some(w2));
        let _ = reduce(&mut state, Action::WindowRemoved { id: w2 });
        assert_eq!(state.focused_window(), None);
    }

    // Case B: windows 1, 2, 3 tiled -> FocusWindow(2) -> FocusWindow(1) -> WindowRemoved(1) => 2.
    {
        let mut state = CompositorState::new(Size::new(1280, 720));
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();
        let w3 = state.allocate_window_id();
        for id in [w1, w2, w3] {
            let _ = reduce(&mut state, Action::WindowAdded { id });
        }
        let _ = reduce(&mut state, Action::FocusWindow { id: w2 });
        let _ = reduce(&mut state, Action::FocusWindow { id: w1 });

        let _ = reduce(&mut state, Action::WindowRemoved { id: w1 });
        assert_eq!(state.focused_window(), Some(w2));

        let _ = reduce(&mut state, Action::WindowRemoved { id: w2 });
        assert_eq!(state.focused_window(), Some(w3));
    }

    // Case C: transient dialog added tiled then floated -> FocusWindow(1) -> WindowAdded(4) ->
    // ToggleFloating(4) -> WindowRemoved(4) => 1, while preserving SwitchFocusBetweenFloatingAndTiling.
    {
        let mut state = CompositorState::new(Size::new(1280, 720));
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();
        let w3 = state.allocate_window_id();
        let w4 = state.allocate_window_id();
        let w5 = state.allocate_window_id();
        for id in [w1, w2, w3] {
            let _ = reduce(&mut state, Action::WindowAdded { id });
        }
        let _ = reduce(&mut state, Action::FocusWindow { id: w1 });
        let _ = reduce(&mut state, Action::WindowAdded { id: w4 });
        let _ = reduce(&mut state, Action::ToggleFloating { id: w4 });
        assert_eq!(state.focused_window(), Some(w4));

        let _ = reduce(&mut state, Action::WindowRemoved { id: w4 });
        assert_eq!(state.focused_window(), Some(w1));

        // Floating/tiling toggle still uses last_floating_focus / last_tiled_focus.
        let _ = reduce(&mut state, Action::WindowAdded { id: w5 });
        let _ = reduce(&mut state, Action::ToggleFloating { id: w5 });
        let _ = reduce(&mut state, Action::FocusWindow { id: w2 });
        let _ = reduce(&mut state, Action::SwitchFocusBetweenFloatingAndTiling);
        assert_eq!(state.focused_window(), Some(w5));
        let _ = reduce(&mut state, Action::SwitchFocusBetweenFloatingAndTiling);
        assert_eq!(state.focused_window(), Some(w2));
    }
}

#[test]
fn moving_focused_window_workspace_switch_and_unlock_restore_mru_focus_history() {
    // Moving the focused window to another workspace returns source workspace focus to MRU.
    let mut state = CompositorState::new(Size::new(1280, 720));
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let w3 = state.allocate_window_id();
    let w4 = state.allocate_window_id();
    for id in [w1, w2, w3] {
        let _ = reduce(&mut state, Action::WindowAdded { id });
    }
    let _ = reduce(&mut state, Action::FocusWindow { id: w1 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w4 });
    assert_eq!(state.focused_window(), Some(w4));

    let _ = reduce(&mut state, Action::MoveFocusedToWorkspace(2));
    assert_eq!(state.window(w4).expect("w4").workspace, 2);
    assert_eq!(state.focused_window(), Some(w1));

    // Background removal of the previously focused window on an inactive workspace restores
    // the next MRU window when switching back.
    let _ = reduce(&mut state, Action::FocusWindow { id: w2 });
    let _ = reduce(&mut state, Action::FocusWindow { id: w1 });
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    let _ = reduce(&mut state, Action::WindowRemoved { id: w1 });
    let _ = reduce(&mut state, Action::SwitchWorkspace(1));
    assert_eq!(state.focused_window(), Some(w2));

    // Closing the pre-lock focused window while locked restores the MRU window on unlock.
    let w5 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w5 });
    assert_eq!(state.focused_window(), Some(w5));
    let _ = reduce(&mut state, Action::LockSession);
    let _ = reduce(&mut state, Action::WindowRemoved { id: w5 });
    let _ = reduce(&mut state, Action::SessionUnlocked);
    assert_eq!(state.focused_window(), Some(w2));
}

#[test]
fn window_added_on_inactive_workspace_preserves_active_focus() {
    let mut state = CompositorState::new(Size::new(1600, 900));
    let p = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let child = state.allocate_window_id();

    let _ = reduce(&mut state, Action::WindowAdded { id: p });
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
    assert_eq!(state.focused_window(), Some(w2));

    let effects = reduce(
        &mut state,
        Action::WindowAddedOnWorkspace {
            id: child,
            workspace: 1,
        },
    );
    assert_eq!(state.window(child).expect("child").workspace, 1);
    assert!(!state.window(child).expect("child").activated);
    assert_eq!(state.focused_window(), Some(w2));
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::SetKeyboardFocus { .. })),
        "adding to inactive workspace must not change keyboard focus: {effects:?}"
    );
}

#[test]
fn workspace_count_clamping_summaries_relative_nav_and_non_orphaning() {
    assert_eq!(clamp_workspace_count(0), 1);
    assert_eq!(clamp_workspace_count(1), 1);
    assert_eq!(clamp_workspace_count(5), 5);
    assert_eq!(clamp_workspace_count(10), 10);
    assert_eq!(clamp_workspace_count(99), 10);

    let mut state = CompositorState::new(Size::new(1920, 1080));
    assert_eq!(state.workspace_count(), DEFAULT_WORKSPACE_COUNT);
    let initial_ids: Vec<u32> = state
        .configured_workspace_summaries()
        .into_iter()
        .map(|ws| ws.id)
        .collect();
    assert_eq!(initial_ids, vec![1, 2, 3, 4, 5]);

    // Raising workspace_count to 10 expands summaries and allows stepping up to 10.
    let _ = reduce(&mut state, Action::SetWorkspaceCount(99));
    assert_eq!(state.workspace_count(), 10);
    let ten_ids: Vec<u32> = state
        .configured_workspace_summaries()
        .into_iter()
        .map(|ws| ws.id)
        .collect();
    assert_eq!(ten_ids, (1..=10).collect::<Vec<u32>>());

    // Switching to workspace 10 and moving a window to workspace 10 works directly.
    let w1 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::MoveFocusedToWorkspace(10));
    assert_eq!(state.window(w1).expect("w1").workspace, 10);
    let _ = reduce(&mut state, Action::SwitchWorkspace(10));
    assert_eq!(state.active_workspace(), 10);
    let _ = reduce(&mut state, Action::SwitchWorkspace(1));

    // Lowering workspace_count to 3 must NEVER orphan or hide window on workspace 10.
    let _ = reduce(&mut state, Action::SetWorkspaceCount(3));
    assert_eq!(state.workspace_count(), 3);
    let lowered_summaries = state.configured_workspace_summaries();
    let lowered_ids: Vec<u32> = lowered_summaries.iter().map(|ws| ws.id).collect();
    assert_eq!(lowered_ids, vec![1, 2, 3, 10]);
    assert_eq!(
        lowered_summaries
            .iter()
            .find(|ws| ws.id == 10)
            .expect("ws 10 summary")
            .window_count,
        1
    );
    assert_eq!(state.max_workspace_id(), 10);

    // Once workspace 10 is closed/emptied, summaries collapse back to 1..=3 and
    // FocusWorkspaceDelta clamps cleanly at 3 instead of creating unbounded empty workspaces.
    let _ = reduce(&mut state, Action::WindowRemoved { id: w1 });
    let collapsed_ids: Vec<u32> = state
        .configured_workspace_summaries()
        .into_iter()
        .map(|ws| ws.id)
        .collect();
    assert_eq!(collapsed_ids, vec![1, 2, 3]);
    assert_eq!(state.max_workspace_id(), 3);

    let _ = reduce(&mut state, Action::SwitchWorkspace(3));
    let _ = reduce(&mut state, Action::FocusWorkspaceDelta(1));
    assert_eq!(
        state.active_workspace(),
        3,
        "FocusWorkspaceDelta(1) must clamp to workspace_count when no higher workspace exists"
    );

    // Lower clamp: 0 -> 1.
    let _ = reduce(&mut state, Action::SwitchWorkspace(1));
    let _ = reduce(&mut state, Action::SetWorkspaceCount(0));
    assert_eq!(state.workspace_count(), 1);
    assert_eq!(
        state
            .configured_workspace_summaries()
            .into_iter()
            .map(|ws| ws.id)
            .collect::<Vec<u32>>(),
        vec![1]
    );
}
