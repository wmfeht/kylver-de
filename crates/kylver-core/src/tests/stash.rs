// SPDX-License-Identifier: MIT

use super::*;

fn stash_fullscreen() -> (CompositorState, [WindowId; 3], Vec<Effect>) {
    let (mut state, ids @ [_, _, w3]) = desktop(Size::new(1280, 720));
    let _ = reduce(&mut state, Action::ToggleFullscreen);
    assert!(state.window(w3).expect("w3").fullscreen);
    assert!(state.has_active_fullscreen());
    assert_eq!(state.focused_window(), Some(w3));
    let stash_fx = reduce(&mut state, Action::StashFocused);
    (state, ids, stash_fx)
}

#[test]
fn stashing_fullscreen_transfers_focus_and_excludes_window_from_queries() {
    let (state, [w1, w2, w3], stash_fx) = stash_fullscreen();
    let w3_state = state.window(w3).expect("w3");
    assert!(w3_state.stashed);
    assert!(!w3_state.fullscreen);
    assert!(!w3_state.activated);
    assert_eq!(w3_state.stash_origin_workspace, Some(1));
    assert_eq!(state.stashed_window_order(), vec![w3]);
    assert!(state.is_window_stashed(w3));
    assert_eq!(state.stash_len(), 1);
    assert!(stash_fx.contains(&Effect::EvaluateWindowStashSuspend { id: w3 }));
    assert!(!state.has_active_fullscreen());
    assert!(!state.has_fullscreen_on_output(OutputId::DEFAULT));
    assert_eq!(state.focused_window(), Some(w2));
    assert_eq!(state.workspace_window_order(1), vec![w1, w2]);
    assert_eq!(state.active_workspace_window_order(), vec![w1, w2]);
    assert!(!state.windows_back_to_front().iter().any(|w| w.id == w3));
    assert!(
        !state
            .windows_back_to_front_on_output(OutputId::DEFAULT)
            .iter()
            .any(|w| w.id == w3)
    );
    let summaries = state.workspace_summaries(3);
    assert_eq!(summaries[0].window_count, 2);
}

#[test]
fn focus_navigation_and_direct_actions_ignore_stashed_windows() {
    let (mut state, [w1, w2, w3], _) = stash_fullscreen();
    let _ = reduce(&mut state, Action::FocusNext);
    assert_eq!(state.focused_window(), Some(w1));
    let _ = reduce(&mut state, Action::FocusNext);
    assert_eq!(state.focused_window(), Some(w2));
    let _ = reduce(&mut state, Action::FocusPrev);
    assert_eq!(state.focused_window(), Some(w1));
    assert!(reduce(&mut state, Action::FocusWindow { id: w3 }).is_empty());
    assert_eq!(state.focused_window(), Some(w1));
    let _ = reduce(
        &mut state,
        Action::SetFullscreen {
            id: w3,
            fullscreen: true,
        },
    );
    assert!(!state.window(w3).expect("w3").fullscreen);
    let _ = reduce(&mut state, Action::ToggleFloating { id: w3 });
    assert!(!state.window(w3).expect("w3").floating);
}

fn freeze_while_locked(state: &mut CompositorState, w1: WindowId, w3: WindowId) {
    // Host suspend state feedback updates mirror + configured_suspended, even while locked.
    let _ = reduce(
        state,
        Action::WindowSuspendStateChanged {
            id: w3,
            state: StashSuspendState::WaylandSuspended,
        },
    );
    assert_eq!(
        state.window(w3).expect("w3").stash_suspend_state,
        StashSuspendState::WaylandSuspended
    );
    assert!(state.window(w3).expect("w3").configured_suspended);

    // Locked session blocks stash/unstash mutations while allowing suspend state feedback.
    let _ = reduce(state, Action::LockSession);
    assert!(reduce(state, Action::StashFocused).is_empty());
    assert!(reduce(state, Action::StashWindow(w1)).is_empty());
    assert!(
        reduce(
            state,
            Action::UnstashWindow {
                id: w3,
                target_workspace: 1,
            },
        )
        .is_empty()
    );
    let _ = reduce(
        state,
        Action::WindowSuspendStateChanged {
            id: w3,
            state: StashSuspendState::ProcessFrozen,
        },
    );
    assert_eq!(
        state.window(w3).expect("w3").stash_suspend_state,
        StashSuspendState::ProcessFrozen
    );
    let _ = reduce(state, Action::SessionUnlocked);
}

#[test]
fn unstash_after_unlock_resumes_frozen_window_in_primary_slot() {
    let (mut state, [w1, w2, w3], _) = stash_fullscreen();
    let _ = reduce(&mut state, Action::FocusWindow { id: w1 });
    freeze_while_locked(&mut state, w1, w3);
    // Unstash w3 into workspace 1: removes from stash_order, inserts at primary slot 0
    // (shifting w1 from slot 0 -> slot 1, preserving w2 at slot 2), emits ResumeStashedWindow
    // and ConfigureWindow with suspended: false, and focuses w3.
    let unstash_fx = reduce(
        &mut state,
        Action::UnstashWindow {
            id: w3,
            target_workspace: 1,
        },
    );
    assert!(!state.is_window_stashed(w3));
    assert!(state.stashed_window_order().is_empty());
    assert_eq!(state.stash_len(), 0);
    assert_eq!(state.window(w3).expect("w3").stash_origin_workspace, None);
    assert_eq!(
        state.window(w3).expect("w3").stash_suspend_state,
        StashSuspendState::Active
    );
    assert!(!state.window(w3).expect("w3").configured_suspended);
    assert_eq!(state.workspace_window_order(1), vec![w3, w1, w2]);
    assert_eq!(state.focused_window(), Some(w3));
    assert!(unstash_fx.contains(&Effect::ResumeStashedWindow { id: w3 }));
    assert!(unstash_fx.iter().any(|fx| matches!(
        fx,
        Effect::ConfigureWindow {
            id,
            activated: true,
            suspended: false,
            ..
        } if *id == w3
    )));

    // Removing a stashed window cleans up `stash_order` cleanly.
    let _ = reduce(&mut state, Action::StashWindow(w2));
    assert_eq!(state.stashed_window_order(), vec![w2]);
    let _ = reduce(&mut state, Action::WindowRemoved { id: w2 });
    assert!(state.stashed_window_order().is_empty());
    assert!(state.window(w2).is_none());
}

fn stashed_shell() -> (CompositorState, MockStatefulLayout, WindowId) {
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
            id: w2,
            app_id: "foot".to_owned(),
            title: "Shell".to_owned(),
        },
        Some(&mut engine),
    );
    engine.events.clear();

    // Stashing w2 must explicitly deliver LayoutEvent::WindowRemoved { id: w2 } to ws 1.
    let stash_fx = reduce_with_layout(&mut state, Action::StashFocused, Some(&mut engine));
    assert!(stash_fx.contains(&Effect::EvaluateWindowStashSuspend { id: w2 }));
    assert!(
        engine
            .events
            .contains(&(1, LayoutEvent::WindowRemoved { id: w2 })),
        "stashing must deliver WindowRemoved to the origin workspace layout engine: {:?}",
        engine.events
    );

    (state, engine, w2)
}

fn destroy_stashed_peer(state: &mut CompositorState, engine: &mut MockStatefulLayout) -> WindowId {
    let w3 = state.allocate_window_id();
    let _ = reduce_with_layout(state, Action::WindowAdded { id: w3 }, Some(engine));
    let _ = reduce_with_layout(state, Action::StashWindow(w3), Some(engine));
    assert!(state.is_window_stashed(w3));
    engine.events.clear();
    let _ = reduce_with_layout(state, Action::WindowRemoved { id: w3 }, Some(engine));
    assert!(state.window(w3).is_none());
    w3
}

#[test]
fn destroying_another_stashed_window_does_not_duplicate_removal() {
    let (mut state, mut engine, _) = stashed_shell();
    let w3 = destroy_stashed_peer(&mut state, &mut engine);
    assert!(
        !engine
            .events
            .contains(&(1, LayoutEvent::WindowRemoved { id: w3 })),
        "destroying a stashed window must not duplicate WindowRemoved: {:?}",
        engine.events
    );
}

#[test]
fn unstashing_survivor_restores_metadata_and_focus_after_peer_destruction() {
    let (mut state, mut engine, w2) = stashed_shell();
    destroy_stashed_peer(&mut state, &mut engine);
    assert_eq!(state.stashed_window_order(), [w2]);
    assert!(state.is_window_stashed(w2));
    let shell = state.window(w2).expect("surviving shell");
    assert_eq!(
        (shell.app_id.as_str(), shell.title.as_str()),
        ("foot", "Shell")
    );
    // Unstashing w2 into ws 1 must deliver WindowAdded + WindowFocused to ws 1.
    engine.events.clear();
    let unstash_fx = reduce_with_layout(
        &mut state,
        Action::UnstashWindow {
            id: w2,
            target_workspace: 1,
        },
        Some(&mut engine),
    );
    assert!(!state.is_window_stashed(w2));
    assert_eq!(state.focused_window(), Some(w2));
    assert!(unstash_fx.contains(&Effect::ResumeStashedWindow { id: w2 }));
    assert_shell_rejoined_layout(&engine, w2);
}

fn assert_shell_rejoined_layout(engine: &MockStatefulLayout, shell: WindowId) {
    assert!(
        engine.events.contains(&(
            1,
            LayoutEvent::WindowAdded {
                id: shell,
                app_id: "foot".to_owned(),
                title: "Shell".to_owned(),
            }
        )),
        "unstashing must deliver WindowAdded to destination workspace layout engine: {:?}",
        engine.events
    );
    assert!(
        engine.events.iter().any(|(ws, ev)| *ws == 1
            && matches!(ev, LayoutEvent::WindowFocused { id: Some(id), .. } if *id == shell)),
        "unstashing must deliver WindowFocused for the unstashed window: {:?}",
        engine.events
    );
}

fn dwindle_after_pull() -> (CompositorState, [WindowId; 3]) {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let _ = reduce(
        &mut state,
        Action::SetAvailableLayouts {
            layouts: vec![
                DEFAULT_LAYOUT_ID.to_owned(),
                "kylver.dwindle".to_owned(),
                FLOATING_LAYOUT_ID.to_owned(),
                SCROLL_LAYOUT_ID.to_owned(),
            ],
            default_layout: "kylver.dwindle".to_owned(),
        },
    );
    let ids @ [w1, w2, w3] = add_windows(&mut state);
    assert_eq!(state.workspace_window_order(1), vec![w1, w2, w3]);
    let _ = select_in_overview(&mut state, w2, CloseOverviewMode::Confirm);
    assert_eq!(state.focused_window(), Some(w2));
    assert_eq!(
        state.workspace_window_order(1),
        vec![w1, w2, w3],
        "Confirm on normal window must focus in place without promoting to slot 0"
    );

    let _ = select_in_overview(&mut state, w3, CloseOverviewMode::PullToCurrent);
    assert_eq!(state.focused_window(), Some(w3));
    assert_eq!(
        state.workspace_window_order(1),
        vec![w3, w1, w2],
        "PullToCurrent must insert at slot 0 shifting previous primary to slot 1"
    );
    (state, ids)
}

#[test]
fn confirming_stashed_window_promotes_it_ahead_of_pulled_tile() {
    let (mut state, [w1, w2, w3]) = dwindle_after_pull();
    let _ = reduce(&mut state, Action::StashWindow(w2));
    assert_eq!(state.workspace_window_order(1), vec![w3, w1]);
    let stash_confirm_fx = select_in_overview(&mut state, w2, CloseOverviewMode::Confirm);
    assert!(stash_confirm_fx.contains(&Effect::ResumeStashedWindow { id: w2 }));
    assert!(!state.is_window_stashed(w2));
    assert_eq!(state.focused_window(), Some(w2));
    assert_eq!(
        state.workspace_window_order(1),
        vec![w2, w3, w1],
        "Confirm on stashed window must unstash, pull, and promote to slot 0"
    );
}

#[test]
fn confirming_floating_window_preserves_unstashed_tile_order() {
    let (mut state, [w1, w2, w3]) = dwindle_after_pull();
    let _ = reduce(&mut state, Action::StashWindow(w2));
    let _ = select_in_overview(&mut state, w2, CloseOverviewMode::Confirm);
    let f1 = state.allocate_window_id();
    let f2 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: f1 });
    let _ = reduce(
        &mut state,
        Action::SetFloatingRect {
            id: f1,
            rect: Rect::new(100.0, 100.0, 400.0, 300.0),
        },
    );
    let _ = reduce(&mut state, Action::WindowAdded { id: f2 });
    let _ = reduce(
        &mut state,
        Action::SetFloatingRect {
            id: f2,
            rect: Rect::new(150.0, 150.0, 400.0, 300.0),
        },
    );
    let _ = select_in_overview(&mut state, f1, CloseOverviewMode::Confirm);
    assert!(state.window(f1).expect("f1").floating);
    assert_eq!(state.focused_window(), Some(f1));
    assert!(
        state.window(f1).expect("f1").desired_pose.z_index
            > state.window(f2).expect("f2").desired_pose.z_index
    );
    let tiled_order: Vec<WindowId> = state
        .workspace_window_order(1)
        .into_iter()
        .filter(|id| !state.window(*id).expect("w").floating)
        .collect();
    assert_eq!(tiled_order, vec![w2, w3, w1]);
}

#[test]
fn overview_window_at_uses_scrolled_coordinates_across_workspaces_and_stash() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let w1 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    let w2 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
    let w_stash = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w_stash });
    let _ = reduce(&mut state, Action::StashWindow(w_stash));

    // Open on WS 2 so `camera_y` is non-zero and WS 1, WS 2, and STASH are all live.
    let _ = reduce(&mut state, Action::OpenOverview);
    let sx = state.overview().camera_x;
    let sy = state.overview().camera_y;
    assert!(sy.abs() > 10.0);

    for target_id in [w1, w2, w_stash] {
        let card = state
            .overview()
            .cards
            .iter()
            .find(|c| c.window_id() == Some(target_id))
            .expect("card present");
        let screen_cx = card.visual_rect.x + card.visual_rect.width * 0.5 - sx;
        let screen_cy = card.visual_rect.y + card.visual_rect.height * 0.5 - sy;
        assert_eq!(
            state.window_at(screen_cx, screen_cy).map(|(id, _, _)| id),
            Some(target_id),
            "CompositorState::window_at must hit {target_id:?} at scrolled screen coords"
        );
    }
}

fn assert_group_stashed(state: &CompositorState, ids: &[WindowId], fx: &[Effect]) {
    for &id in ids {
        assert!(state.is_window_stashed(id));
        assert!(fx.contains(&Effect::EvaluateWindowStashSuspend { id }));
    }
}

fn assert_group_restored(state: &CompositorState, ids: &[WindowId], workspace: u32, fx: &[Effect]) {
    for &id in ids {
        assert!(!state.is_window_stashed(id));
        assert_eq!(state.window(id).expect("window").workspace, workspace);
        assert!(fx.contains(&Effect::ResumeStashedWindow { id }));
    }
}

#[test]
fn stashing_and_unstashing_modal_group_keeps_connected_windows_together() {
    let (mut state, [unrelated, parent, modal1]) = desktop(Size::new(1280, 720));
    let modal2 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: modal2 });
    let _ = reduce(&mut state, Action::ToggleFloating { id: modal1 });
    let _ = reduce(&mut state, Action::ToggleFloating { id: modal2 });
    state.set_modal_parent(modal1, Some(parent));
    state.set_modal_parent(modal2, Some(modal1));
    let _ = reduce(&mut state, Action::FocusWindow { id: modal2 });

    let group = [parent, modal1, modal2];
    let stash_fx = reduce(&mut state, Action::StashFocused);
    assert_group_stashed(&state, &group, &stash_fx);
    assert_eq!(state.focused_window(), Some(unrelated));
    assert!(!state.is_window_stashed(unrelated));
    assert_eq!(
        (
            state.modal_parents.get(&modal1).copied(),
            state.modal_parents.get(&modal2).copied(),
        ),
        (Some(parent), Some(modal1))
    );

    let unstash_fx = reduce(
        &mut state,
        Action::UnstashWindow {
            id: parent,
            target_workspace: 2,
        },
    );
    assert_group_restored(&state, &group, 2, &unstash_fx);
    assert_eq!(state.focused_window(), Some(modal2));
    assert!(
        state.window(modal2).expect("m2").desired_pose.z_index
            > state.window(modal1).expect("m1").desired_pose.z_index
    );

    let restash_fx = reduce(&mut state, Action::StashWindow(modal1));
    assert_group_stashed(&state, &group, &restash_fx);
    let restore_fx = reduce(
        &mut state,
        Action::UnstashWindow {
            id: modal2,
            target_workspace: 1,
        },
    );
    assert_group_restored(&state, &group, 1, &restore_fx);
    assert_eq!(state.focused_window(), Some(modal2));
}

#[test]
fn stashing_branching_modal_group_and_non_modal_transient() {
    let (mut state, [parent, modal_a, modal_b]) = desktop(Size::new(1280, 720));
    let non_modal = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: non_modal });
    state.set_modal_parent(modal_a, Some(parent));
    state.set_modal_parent(modal_b, Some(parent));
    state.set_dialog_parent(non_modal, Some(parent));

    let _ = reduce(&mut state, Action::StashWindow(non_modal));
    assert!(state.is_window_stashed(non_modal));
    for id in [parent, modal_a, modal_b] {
        assert!(!state.is_window_stashed(id));
    }

    let _ = reduce(
        &mut state,
        Action::UnstashWindow {
            id: non_modal,
            target_workspace: 1,
        },
    );
    assert!(!state.is_window_stashed(non_modal));

    let _ = reduce(&mut state, Action::StashWindow(modal_a));
    for id in [parent, modal_a, modal_b] {
        assert!(state.is_window_stashed(id));
    }
    assert!(!state.is_window_stashed(non_modal));

    let _ = reduce(
        &mut state,
        Action::UnstashWindow {
            id: parent,
            target_workspace: 1,
        },
    );
    for id in [parent, modal_a, modal_b] {
        assert!(!state.is_window_stashed(id));
    }
    assert!(matches!(
        state.focused_window(),
        Some(id) if id == modal_a || id == modal_b
    ));
}

#[test]
fn stash_modal_group_ignores_other_workspaces_and_survives_cycles() {
    let (mut state, [parent, same_ws_modal, other_ws_modal]) = desktop(Size::new(1280, 720));
    let _ = reduce(
        &mut state,
        Action::MoveWindowsToWorkspace {
            windows: vec![other_ws_modal],
            workspace: 2,
        },
    );
    state.set_modal_parent(same_ws_modal, Some(parent));
    state.set_modal_parent(other_ws_modal, Some(parent));

    let _ = reduce(&mut state, Action::StashWindow(same_ws_modal));
    assert!(state.is_window_stashed(parent));
    assert!(state.is_window_stashed(same_ws_modal));
    assert!(!state.is_window_stashed(other_ws_modal));

    let _ = reduce(
        &mut state,
        Action::UnstashWindow {
            id: parent,
            target_workspace: 1,
        },
    );
    state.set_modal_parent(parent, Some(same_ws_modal));
    let _ = reduce(&mut state, Action::StashWindow(parent));
    assert!(state.is_window_stashed(parent));
    assert!(state.is_window_stashed(same_ws_modal));
    let _ = reduce(
        &mut state,
        Action::UnstashWindow {
            id: same_ws_modal,
            target_workspace: 1,
        },
    );
    assert!(!state.is_window_stashed(parent));
    assert!(!state.is_window_stashed(same_ws_modal));
    assert!(matches!(
        state.focused_window(),
        Some(id) if id == parent || id == same_ws_modal
    ));
}
