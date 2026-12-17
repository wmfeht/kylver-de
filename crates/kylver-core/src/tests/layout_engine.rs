// SPDX-License-Identifier: MIT

use super::*;

fn shell_and_peer() -> (CompositorState, MockStatefulLayout, [WindowId; 2]) {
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
    (state, engine, [w1, w2])
}

#[test]
fn layout_command_forwards_arguments_and_applies_window_effects() {
    let (mut state, mut engine, [w1, w2]) = shell_and_peer();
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
    assert_eq!(engine.commands, [(1, "set_column_width".to_owned(), args)]);
    assert_eq!(state.focused_window(), Some(w1));
    assert!(state.snap_tiled_springs());
    assert_eq!(
        state.drop_preview(),
        Some(Rect::new(10.0, 20.0, 300.0, 400.0))
    );
    assert!(fx.contains(&Effect::CloseWindow { id: w2 }));
}

#[test]
fn confirming_overview_with_custom_order_notifies_layout_of_focus() {
    let (mut state, mut engine, [w1, w2]) = shell_and_peer();
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: w1 },
        Some(&mut engine),
    );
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
}

#[test]
fn layout_workspace_switch_preserves_previous_workspace_and_layer_focus() {
    let (mut state, mut engine, [w1, w2]) = shell_and_peer();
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

struct RecordingLayout {
    computed_layouts: Vec<String>,
}

impl LayoutEngine for RecordingLayout {
    fn compute(&mut self, input: &LayoutInput) -> Result<LayoutOutput, String> {
        self.computed_layouts.push(input.layout_id.clone());
        MasterFallbackLayout.compute(input)
    }
}

fn recording_dwindle_layout() -> (CompositorState, RecordingLayout) {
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
    (state, engine)
}

#[test]
fn set_workspace_layout_switches_directly_without_computing_intermediate_layouts() {
    let (mut state, mut engine) = recording_dwindle_layout();
    // Direct switch dwindle -> master must invoke compute() exactly once for master only.
    engine.computed_layouts.clear();
    let _ = reduce_with_layout(
        &mut state,
        Action::SetWorkspaceLayout("kylver.master".to_owned()),
        Some(&mut engine),
    );
    assert_eq!(state.active_layout_id(), "kylver.master");
    assert_eq!(engine.computed_layouts, vec!["kylver.master".to_owned()]);
}

#[test]
fn redundant_or_invalid_layout_requests_are_noops() {
    let (mut state, mut engine) = recording_dwindle_layout();
    let _ = reduce_with_layout(
        &mut state,
        Action::SetWorkspaceLayout("kylver.master".to_owned()),
        Some(&mut engine),
    );
    for layout in ["kylver.master", "kylver.nonexistent", ""] {
        engine.computed_layouts.clear();
        let effects = reduce_with_layout(
            &mut state,
            Action::SetWorkspaceLayout(layout.to_owned()),
            Some(&mut engine),
        );
        assert!(engine.computed_layouts.is_empty(), "{layout:?}");
        assert!(effects.is_empty(), "{layout:?}");
        assert_eq!(state.active_layout_id(), "kylver.master");
    }
}

#[test]
fn layout_selection_is_local_to_each_workspace() {
    let (mut state, mut engine) = recording_dwindle_layout();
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

fn focus_first_moved(event: &LayoutEvent, _: &LayoutInput) -> LayoutEffects {
    let LayoutEvent::WindowsMovedIn { windows, .. } = event else {
        return LayoutEffects::default();
    };
    LayoutEffects {
        handled: true,
        focus: windows.first().map(|w| w.id),
        ..LayoutEffects::default()
    }
}

impl MockStatefulLayout {
    fn move_group(&mut self, state: &mut CompositorState, windows: [WindowId; 2], workspace: u32) {
        self.next_effects = Some(LayoutEffects {
            handled: true,
            move_to_workspace: Some(WorkspaceMoveRequest {
                windows: windows.to_vec(),
                target: WorkspaceTarget::Id(workspace),
                metadata: Some(LayoutValue::String("col-meta".to_owned())),
            }),
            ..LayoutEffects::default()
        });
        self.events.clear();
        self.commands.clear();
        let _ = reduce_with_layout(
            state,
            Action::LayoutCommand {
                command: "move_group".to_owned(),
                args: BTreeMap::new(),
            },
            Some(self),
        );
        assert_eq!(self.commands.len(), 1);
        assert_eq!(self.commands[0].1, "move_group");
    }

    fn events_on(&self, workspace: u32) -> Vec<&LayoutEvent> {
        self.events
            .iter()
            .filter_map(|(ws, ev)| (*ws == workspace).then_some(ev))
            .collect()
    }
}

fn scroll_group() -> (CompositorState, MockStatefulLayout, [WindowId; 4]) {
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
    let mut engine = MockStatefulLayout {
        event_handler: Some(Box::new(focus_first_moved)),
        ..MockStatefulLayout::default()
    };

    for id in [w1, w2, w3, w4] {
        let _ = reduce_with_layout(&mut state, Action::WindowAdded { id }, Some(&mut engine));
    }
    (state, engine, [w1, w2, w3, w4])
}

#[test]
fn matching_layout_receives_one_group_with_metadata_and_suggests_focus() {
    let (mut state, mut engine, [w1, w2, _, _]) = scroll_group();
    let meta = LayoutValue::String("col-meta".to_owned());
    engine.move_group(&mut state, [w1, w2], 2);
    let ws2_events = engine.events_on(2);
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
}

#[test]
fn unhandled_group_falls_back_to_incremental_window_additions() {
    let (mut state, mut engine, [w1, w2, _, _]) = scroll_group();
    engine.move_group(&mut state, [w1, w2], 2);
    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(2), Some(&mut engine));
    engine.event_handler = Some(Box::new(move |event, input| {
        if let LayoutEvent::WindowAdded { id, .. } = event {
            let ids: Vec<_> = input.windows.iter().map(|w| w.id).collect();
            if *id == w1 {
                assert_eq!(ids, [w1]);
            } else {
                assert_eq!(ids, [w1, w2]);
            }
        }
        LayoutEffects::default()
    }));
    engine.move_group(&mut state, [w1, w2], 4);
    let ws4_events = engine.events_on(4);
    assert_eq!(ws4_events.len(), 3);
    assert!(matches!(ws4_events[0], LayoutEvent::WindowsMovedIn { .. }));
    assert!(matches!(ws4_events[1], LayoutEvent::WindowAdded { id, .. } if *id == w1));
    assert!(matches!(ws4_events[2], LayoutEvent::WindowAdded { id, .. } if *id == w2));
}

#[test]
fn cross_layout_move_drops_group_metadata_and_only_adds_windows() {
    let (mut state, mut engine, [_, _, w3, w4]) = scroll_group();
    engine.move_group(&mut state, [w3, w4], 3);
    let ws3_events = engine.events_on(3);
    assert_eq!(ws3_events.len(), 2);
    assert!(matches!(ws3_events[0], LayoutEvent::WindowAdded { id, .. } if *id == w3));
    assert!(matches!(ws3_events[1], LayoutEvent::WindowAdded { id, .. } if *id == w4));
}
