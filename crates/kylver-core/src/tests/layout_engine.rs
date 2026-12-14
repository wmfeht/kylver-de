use super::*;

#[test]
fn stateful_layout_receives_events_commands_and_applies_layout_effects() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let mut engine = MockStatefulLayout::default();
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();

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
        Action::WindowMetadataChanged {
            id: w1,
            app_id: "foot".to_owned(),
            title: "zsh".to_owned(),
        },
        Some(&mut engine),
    );
    assert_eq!(state.layout_input().windows[0].app_id, "foot");
    assert_eq!(state.layout_input().windows[0].title, "zsh");

    // LayoutCommand returns effects: focus w1, snap_springs, drop_preview, close w2.
    engine.next_effects = Some(LayoutEffects {
        handled: true,
        focus: Some(w1),
        close: vec![w2],
        snap_springs: true,
        drop_preview: Some(Rect::new(10.0, 20.0, 300.0, 400.0)),
        ..LayoutEffects::default()
    });
    let mut args = BTreeMap::new();
    args.insert("spec".to_owned(), LayoutValue::String("+10%".to_owned()));
    let fx = reduce_with_layout(
        &mut state,
        Action::LayoutCommand {
            command: "set_column_width".to_owned(),
            args: args.clone(),
        },
        Some(&mut engine),
    );
    assert_eq!(engine.commands.len(), 1);
    assert_eq!(engine.commands[0].1, "set_column_width");
    assert_eq!(engine.commands[0].2, args);
    assert_eq!(state.focused_window(), Some(w1));
    assert!(state.snap_tiled_springs());
    assert_eq!(
        state.drop_preview(),
        Some(Rect::new(10.0, 20.0, 300.0, 400.0))
    );
    assert!(fx.contains(&Effect::CloseWindow { id: w2 }));

    // Custom overview_order is honored and confirming overview fires WindowFocused.
    engine.custom_overview_order = Some(vec![w2, w1]);
    let _ = reduce_with_layout(&mut state, Action::OpenOverview, Some(&mut engine));
    assert_eq!(state.overview().items, vec![w2, w1]);
    engine.events.clear();
    let _ = reduce_with_layout(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        },
        Some(&mut engine),
    );
    assert!(engine.events.iter().any(|(_, ev)| matches!(
        ev,
        LayoutEvent::WindowFocused { id: Some(id), .. } if *id == w1
    )));

    // Workspace switch via LayoutEffects + FocusWorkspacePrevious.
    engine.next_effects = Some(LayoutEffects {
        handled: true,
        switch_workspace: Some(WorkspaceTarget::Down),
        ..LayoutEffects::default()
    });
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusDirection(Direction::Down),
        Some(&mut engine),
    );
    assert_eq!(state.active_workspace(), 2);
    assert_eq!(state.prev_workspace(), 1);

    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWorkspacePrevious,
        Some(&mut engine),
    );
    assert_eq!(state.active_workspace(), 1);

    // Toggle floating/tiling focus switch.
    let _ = reduce_with_layout(
        &mut state,
        Action::ToggleFloating { id: w2 },
        Some(&mut engine),
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: w1 },
        Some(&mut engine),
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::SwitchFocusBetweenFloatingAndTiling,
        Some(&mut engine),
    );
    assert_eq!(state.focused_window(), Some(w2));
    let _ = reduce_with_layout(
        &mut state,
        Action::SwitchFocusBetweenFloatingAndTiling,
        Some(&mut engine),
    );
    assert_eq!(state.focused_window(), Some(w1));
}

#[test]
fn layout_effects_applies_focus_after_workspace_switch_and_guards_active_workspace() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let mut engine = MockStatefulLayout::default();
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let w3 = state.allocate_window_id();

    let _ = reduce_with_layout(
        &mut state,
        Action::WindowAdded { id: w1 },
        Some(&mut engine),
    );
    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(2), Some(&mut engine));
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
    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(1), Some(&mut engine));
    assert_eq!(state.active_workspace(), 1);
    assert_eq!(state.focused_window(), Some(w1));

    // Return both switch_workspace(2) AND focus(w2): switch_workspace runs first (picking w3),
    // then fx.focus selects w2 cleanly without being clobbered.
    engine.next_effects = Some(LayoutEffects {
        handled: true,
        focus: Some(w2),
        switch_workspace: Some(WorkspaceTarget::Id(2)),
        ..LayoutEffects::default()
    });
    let _ = reduce_with_layout(
        &mut state,
        Action::LayoutCommand {
            command: "jump_to_w2".to_owned(),
            args: BTreeMap::new(),
        },
        Some(&mut engine),
    );
    assert_eq!(state.active_workspace(), 2);
    assert_eq!(state.focused_window(), Some(w2));

    // Requesting focus on a window belonging to another workspace (w1 on ws 1) must be ignored.
    engine.next_effects = Some(LayoutEffects {
        handled: true,
        focus: Some(w1),
        ..LayoutEffects::default()
    });
    let _ = reduce_with_layout(
        &mut state,
        Action::LayoutCommand {
            command: "bad_cross_ws_focus".to_owned(),
            args: BTreeMap::new(),
        },
        Some(&mut engine),
    );
    assert_eq!(state.active_workspace(), 2);
    assert_eq!(state.focused_window(), Some(w2));
}

#[test]
fn set_workspace_layout_switches_directly_without_computing_intermediate_layouts() {
    struct RecordingLayout {
        computed_layouts: Vec<String>,
    }

    impl LayoutEngine for RecordingLayout {
        fn compute(&mut self, input: &LayoutInput) -> Result<LayoutOutput, String> {
            self.computed_layouts.push(input.layout_id.clone());
            MasterFallbackLayout.compute(input)
        }
    }

    let mut state = CompositorState::new(Size::new(1280, 720));
    let mut engine = RecordingLayout {
        computed_layouts: Vec::new(),
    };
    let _ = reduce_with_layout(
        &mut state,
        Action::SetAvailableLayouts {
            layouts: vec![
                "kylver.master".to_owned(),
                "kylver.dwindle".to_owned(),
                "kylver.scroll".to_owned(),
                "kylver.floating".to_owned(),
            ],
            default_layout: "kylver.master".to_owned(),
        },
        Some(&mut engine),
    );
    let w1 = state.allocate_window_id();
    let _ = reduce_with_layout(
        &mut state,
        Action::WindowAdded { id: w1 },
        Some(&mut engine),
    );

    // Move to `kylver.dwindle` first so switching back to `kylver.master` would have cycled
    // through `kylver.scroll` and `kylver.floating` under the old CycleWorkspaceLayout loop.
    let _ = reduce_with_layout(
        &mut state,
        Action::SetWorkspaceLayout("kylver.dwindle".to_owned()),
        Some(&mut engine),
    );
    assert_eq!(state.active_layout_id(), "kylver.dwindle");

    // Direct switch dwindle -> master must invoke compute() exactly once for master only.
    engine.computed_layouts.clear();
    let _ = reduce_with_layout(
        &mut state,
        Action::SetWorkspaceLayout("kylver.master".to_owned()),
        Some(&mut engine),
    );
    assert_eq!(state.active_layout_id(), "kylver.master");
    assert_eq!(engine.computed_layouts, vec!["kylver.master".to_owned()]);

    // Setting the already-active layout is a no-op (0 compute() calls, 0 effects).
    engine.computed_layouts.clear();
    let noop_effects = reduce_with_layout(
        &mut state,
        Action::SetWorkspaceLayout("kylver.master".to_owned()),
        Some(&mut engine),
    );
    assert!(engine.computed_layouts.is_empty());
    assert!(noop_effects.is_empty());
    assert_eq!(state.active_layout_id(), "kylver.master");

    // Unknown and empty layout IDs are ignored without changing state or recomputing.
    let unknown_effects = reduce_with_layout(
        &mut state,
        Action::SetWorkspaceLayout("kylver.nonexistent".to_owned()),
        Some(&mut engine),
    );
    let empty_effects = reduce_with_layout(
        &mut state,
        Action::SetWorkspaceLayout(String::new()),
        Some(&mut engine),
    );
    assert!(engine.computed_layouts.is_empty());
    assert!(unknown_effects.is_empty());
    assert!(empty_effects.is_empty());
    assert_eq!(state.active_layout_id(), "kylver.master");

    // Per-workspace isolation: changing workspace 2 does not alter workspace 1.
    let _ = reduce_with_layout(
        &mut state,
        Action::SetWorkspaceLayout("kylver.dwindle".to_owned()),
        Some(&mut engine),
    );
    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(2), Some(&mut engine));
    engine.computed_layouts.clear();
    let _ = reduce_with_layout(
        &mut state,
        Action::SetWorkspaceLayout("kylver.scroll".to_owned()),
        Some(&mut engine),
    );
    assert_eq!(engine.computed_layouts, vec!["kylver.scroll".to_owned()]);
    assert_eq!(state.workspace_layout_id(2), "kylver.scroll");
    assert_eq!(state.workspace_layout_id(1), "kylver.dwindle");

    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(1), Some(&mut engine));
    assert_eq!(state.active_layout_id(), "kylver.dwindle");
}

#[test]
fn workspace_move_request_forwards_metadata_on_matching_layout_and_falls_back_otherwise() {
    struct MoveMetadataLayout {
        handle_moved_in: bool,
        emit_metadata: Option<LayoutValue>,
        move_windows: Vec<WindowId>,
        move_target: WorkspaceTarget,
        events: Vec<(u32, LayoutEvent, Vec<WindowId>)>,
    }

    impl LayoutEngine for MoveMetadataLayout {
        fn compute(&mut self, input: &LayoutInput) -> Result<LayoutOutput, String> {
            MasterFallbackLayout.compute(input)
        }

        fn on_event(
            &mut self,
            workspace: u32,
            event: &LayoutEvent,
            input: &LayoutInput,
        ) -> Result<LayoutEffects, String> {
            let ids = input.windows.iter().map(|w| w.id).collect();
            self.events.push((workspace, event.clone(), ids));
            if let LayoutEvent::WindowsMovedIn { windows, .. } = event
                && self.handle_moved_in
            {
                return Ok(LayoutEffects {
                    handled: true,
                    focus: windows.first().map(|w| w.id),
                    ..LayoutEffects::default()
                });
            }
            Ok(LayoutEffects::default())
        }

        fn on_command(
            &mut self,
            _workspace: u32,
            command: &str,
            _args: &BTreeMap<String, LayoutValue>,
            _input: &LayoutInput,
        ) -> Result<LayoutEffects, String> {
            if command == "move_group" {
                return Ok(LayoutEffects {
                    handled: true,
                    move_to_workspace: Some(WorkspaceMoveRequest {
                        windows: self.move_windows.clone(),
                        target: self.move_target,
                        metadata: self.emit_metadata.clone(),
                    }),
                    ..LayoutEffects::default()
                });
            }
            Ok(LayoutEffects::default())
        }
    }

    let mut state = CompositorState::new(Size::new(1280, 720));
    let _ = reduce(
        &mut state,
        Action::SetAvailableLayouts {
            layouts: vec!["kylver.scroll".to_owned(), "kylver.master".to_owned()],
            default_layout: "kylver.scroll".to_owned(),
        },
    );
    // Workspace 3 uses a different layout (`kylver.master`).
    let _ = reduce(&mut state, Action::SwitchWorkspace(3));
    let _ = reduce(
        &mut state,
        Action::SetWorkspaceLayout("kylver.master".to_owned()),
    );
    let _ = reduce(&mut state, Action::SwitchWorkspace(1));

    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let w3 = state.allocate_window_id();
    let w4 = state.allocate_window_id();
    let meta = LayoutValue::String("col-meta".to_owned());

    let mut engine = MoveMetadataLayout {
        handle_moved_in: true,
        emit_metadata: Some(meta.clone()),
        move_windows: vec![w1, w2],
        move_target: WorkspaceTarget::Id(2),
        events: Vec::new(),
    };

    for id in [w1, w2, w3, w4] {
        let _ = reduce_with_layout(&mut state, Action::WindowAdded { id }, Some(&mut engine));
    }

    // 1. Matching layout (`kylver.scroll` -> `kylver.scroll`) + handled: receives single
    //    WindowsMovedIn with metadata, no fallback WindowAdded, and updates target workspace focus.
    engine.events.clear();
    let _ = reduce_with_layout(
        &mut state,
        Action::LayoutCommand {
            command: "move_group".to_owned(),
            args: BTreeMap::new(),
        },
        Some(&mut engine),
    );
    let ws2_events: Vec<&LayoutEvent> = engine
        .events
        .iter()
        .filter_map(|(ws, ev, _)| (*ws == 2).then_some(ev))
        .collect();
    assert_eq!(ws2_events.len(), 1);
    assert!(matches!(
        ws2_events[0],
        LayoutEvent::WindowsMovedIn { windows, metadata }
            if windows.iter().map(|w| w.id).collect::<Vec<_>>() == vec![w1, w2]
                && metadata.as_ref() == Some(&meta)
    ));
    // Switching to ws 2 focuses `w1` (suggested by WindowsMovedIn), not `w2` (order.last()).
    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(2), Some(&mut engine));
    assert_eq!(state.focused_window(), Some(w1));

    // 2. Unhandled WindowsMovedIn (`handle_moved_in = false`) falls back to sequential
    //    WindowAdded events where each event sees only previously-added windows.
    engine.handle_moved_in = false;
    engine.move_windows = vec![w1, w2];
    engine.move_target = WorkspaceTarget::Id(4);
    engine.events.clear();
    let _ = reduce_with_layout(
        &mut state,
        Action::LayoutCommand {
            command: "move_group".to_owned(),
            args: BTreeMap::new(),
        },
        Some(&mut engine),
    );
    let ws4_events: Vec<(&LayoutEvent, &Vec<WindowId>)> = engine
        .events
        .iter()
        .filter_map(|(ws, ev, ids)| (*ws == 4).then_some((ev, ids)))
        .collect();
    assert_eq!(ws4_events.len(), 3);
    assert!(matches!(
        ws4_events[0].0,
        LayoutEvent::WindowsMovedIn { .. }
    ));
    assert!(matches!(ws4_events[1].0, LayoutEvent::WindowAdded { id, .. } if *id == w1));
    assert_eq!(ws4_events[1].1, &vec![w1]);
    assert!(matches!(ws4_events[2].0, LayoutEvent::WindowAdded { id, .. } if *id == w2));
    assert_eq!(ws4_events[2].1, &vec![w1, w2]);

    // 3. Cross-layout move (`kylver.scroll` -> `kylver.master` on ws 3): drops metadata and
    //    delivers only standard WindowAdded events.
    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(1), Some(&mut engine));
    engine.handle_moved_in = true;
    engine.move_windows = vec![w3, w4];
    engine.move_target = WorkspaceTarget::Id(3);
    engine.events.clear();
    let _ = reduce_with_layout(
        &mut state,
        Action::LayoutCommand {
            command: "move_group".to_owned(),
            args: BTreeMap::new(),
        },
        Some(&mut engine),
    );
    let ws3_events: Vec<&LayoutEvent> = engine
        .events
        .iter()
        .filter_map(|(ws, ev, _)| (*ws == 3).then_some(ev))
        .collect();
    assert_eq!(ws3_events.len(), 2);
    assert!(matches!(ws3_events[0], LayoutEvent::WindowAdded { id, .. } if *id == w3));
    assert!(matches!(ws3_events[1], LayoutEvent::WindowAdded { id, .. } if *id == w4));
}
