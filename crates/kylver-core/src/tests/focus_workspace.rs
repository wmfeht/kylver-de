// SPDX-License-Identifier: MIT

use super::*;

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
    assert_eq!(
        [1, 2, 3, 4].map(|ws| state.workspace_layout_id(ws)),
        [
            "kylver.scroll",
            "kylver.master",
            "kylver.dwindle",
            "kylver.master"
        ]
    );
    assert!(!state.workspace_layouts().contains_key(&0));
    assert!(!state.workspace_layouts().contains_key(&4));
}

#[test]
fn disabled_layouts_stay_active_until_switched_and_are_skipped_by_cycle() {
    let mut state = CompositorState::new(Size::new(1000, 600));
    let _ = reduce(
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
    );
    let _ = reduce(
        &mut state,
        Action::SetWorkspaceLayout("kylver.scroll".to_owned()),
    );
    assert_eq!(state.active_layout_id(), "kylver.scroll");

    let mut disabled = std::collections::BTreeSet::new();
    disabled.insert("kylver.scroll".to_owned());
    let _ = reduce(&mut state, Action::SetDisabledLayouts(disabled));
    assert_eq!(state.active_layout_id(), "kylver.scroll");
    assert_eq!(
        state.enabled_layouts(),
        vec!["kylver.master", "kylver.dwindle", "kylver.floating"]
    );

    let _ = reduce(&mut state, Action::CycleWorkspaceLayout);
    assert_eq!(state.active_layout_id(), "kylver.floating");
    let _ = reduce(&mut state, Action::CycleWorkspaceLayout);
    assert_eq!(state.active_layout_id(), "kylver.master");
    let _ = reduce(&mut state, Action::CycleWorkspaceLayout);
    assert_eq!(state.active_layout_id(), "kylver.dwindle");
    let _ = reduce(&mut state, Action::CycleWorkspaceLayout);
    assert_eq!(state.active_layout_id(), "kylver.floating");

    let mut only_floating = std::collections::BTreeSet::new();
    only_floating.insert("kylver.master".to_owned());
    only_floating.insert("kylver.dwindle".to_owned());
    only_floating.insert("kylver.scroll".to_owned());
    let _ = reduce(&mut state, Action::SetDisabledLayouts(only_floating));
    assert_eq!(state.active_layout_id(), "kylver.floating");
    let _ = reduce(&mut state, Action::CycleWorkspaceLayout);
    assert_eq!(state.active_layout_id(), "kylver.floating");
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

struct Activation {
    id: WindowId,
    size: Size,
    fullscreen: bool,
}

impl Activation {
    fn capture(state: &CompositorState, id: WindowId, fullscreen: bool) -> Self {
        let win = state.window(id).expect("active window");
        assert!(win.activated);
        assert_eq!(win.configured_tiled, !fullscreen);
        assert_eq!(win.configured_fullscreen, fullscreen);
        Self {
            id,
            size: win.configured_size,
            fullscreen,
        }
    }

    #[track_caller]
    fn check(&self, state: &CompositorState, fx: &[Effect], activated: bool) {
        assert_eq!(state.window(self.id).expect("window").activated, activated);
        assert!(
            fx.contains(&Effect::ConfigureWindow {
                id: self.id,
                size: self.size,
                activated,
                tiled: !self.fullscreen,
                fullscreen: self.fullscreen,
                maximized: false,
                suspended: false
            }),
            "unexpected activation effects {fx:?}"
        );
    }
}

#[test]
fn switching_workspaces_deactivates_off_workspace_windows() {
    let mut state = CompositorState::new(Size::new(1000, 600));
    let w1 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let tiled = Activation::capture(&state, w1, false);

    // Switching to an empty workspace must deactivate w1 and preserve its size/tiled/fullscreen.
    let fx = reduce(&mut state, Action::SwitchWorkspace(2));
    assert_eq!(state.active_workspace(), 2);
    assert_eq!(state.focused_window(), None);
    tiled.check(&state, &fx, false);
    // Switching to another empty workspace does not re-emit ConfigureWindow for already-inactive w1.
    let fx_ws3 = reduce(&mut state, Action::SwitchWorkspace(3));
    assert_no_configure(&fx_ws3);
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
    let fullscreen = Activation::capture(&state, w2, true);

    let fx_prev = reduce(&mut state, Action::FocusWorkspacePrevious);
    assert_eq!(state.active_workspace(), 2);
    assert_eq!(state.focused_window(), None);
    fullscreen.check(&state, &fx_prev, false);
    // Switching back to ws 1 via FocusWorkspaceDelta reactivates w1.
    let fx_back = reduce(&mut state, Action::FocusWorkspaceDelta(-1));
    assert_eq!(state.active_workspace(), 1);
    assert_eq!(state.focused_window(), Some(w1));
    tiled.check(&state, &fx_back, true);
    // Switching directly from ws 1 (w1 active) to ws 3 (w2 present) deactivates w1 and activates w2.
    let fx_direct = reduce(&mut state, Action::SwitchWorkspace(3));
    tiled.check(&state, &fx_direct, false);
    fullscreen.check(&state, &fx_direct, true);
}

#[test]
fn moving_focused_window_off_active_workspace_deactivates_it() {
    let mut state = CompositorState::new(Size::new(1000, 600));
    let w1 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let single = Activation::capture(&state, w1, false);

    // MoveFocusedToWorkspace leaves ws 1 empty and deactivates w1.
    let fx = reduce(&mut state, Action::MoveFocusedToWorkspace(2));
    assert_eq!(state.active_workspace(), 1);
    assert_eq!(state.focused_window(), None);
    assert_eq!(state.window(w1).expect("w1").workspace, 2);
    single.check(&state, &fx, false);
    // MoveWindowsToWorkspace moving focused w3 off ws 1 deactivates w3 and activates remaining w2.
    let w2 = state.allocate_window_id();
    let w3 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w3 });
    let focused = Activation::capture(&state, w3, false);
    assert_eq!(state.focused_window(), Some(w3));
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
    focused.check(&state, &fx_move, false);
    assert!(state.window(w2).expect("w2").activated);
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
    let (mut state, [w1, w2]) = desktop(Size::new(1280, 720));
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
    assert_keyboard_focus(&state, &effects, w2);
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
    assert_keyboard_focus(&state, &ws3_effects, w1);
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

#[test]
fn move_windows_into_empty_active_workspace_uses_layout_focus_suggestion_and_handles_floating() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let w3 = state.allocate_window_id();
    let mut engine = SuggestFirstAddedLayout {
        target_ws: 2,
        suggest: Some(w1),
        focused_events: Vec::new(),
    };

    for id in [w1, w2, w3] {
        let _ = reduce_with_layout(&mut state, Action::WindowAdded { id }, Some(&mut engine));
    }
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

    assert_keyboard_focus(&state, &effects, w1);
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
    assert_keyboard_focus(&state, &float_effects, w3);
    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(1), Some(&mut engine));
    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(3), Some(&mut engine));
    assert_eq!(state.focused_window(), Some(w3));
}

fn assert_keyboard_focus(state: &CompositorState, effects: &[Effect], id: WindowId) {
    assert_eq!(state.focused_window(), Some(id));
    assert!(
        effects.contains(&Effect::SetKeyboardFocus { id: Some(id) }),
        "{effects:?}"
    );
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
    let inactive = state.window(child).expect("child");
    assert_eq!((inactive.workspace, inactive.activated), (1, false));
    assert_eq!(state.focused_window(), Some(w2));
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::SetKeyboardFocus { .. })),
        "adding to inactive workspace must not change keyboard focus: {effects:?}"
    );
}

#[test]
fn workspace_count_clamps_to_supported_range() {
    assert_eq!(
        [0, 1, 5, 10, 99].map(clamp_workspace_count),
        [1, 1, 5, 10, 10]
    );
}

fn workspace_ids(state: &CompositorState) -> Vec<u32> {
    state
        .configured_workspace_summaries()
        .into_iter()
        .map(|ws| ws.id)
        .collect()
}

#[test]
fn lowering_workspace_count_preserves_occupied_workspaces_until_empty() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    assert_eq!(state.workspace_count(), DEFAULT_WORKSPACE_COUNT);
    assert_eq!(workspace_ids(&state), [1, 2, 3, 4, 5]);
    // Raising workspace_count to 10 expands summaries and allows stepping up to 10.
    let _ = reduce(&mut state, Action::SetWorkspaceCount(99));
    assert_eq!(state.workspace_count(), 10);
    assert_eq!(workspace_ids(&state), (1..=10).collect::<Vec<_>>());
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
    assert_eq!(workspace_ids(&state), [1, 2, 3]);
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
    assert_eq!(workspace_ids(&state), [1]);
}
