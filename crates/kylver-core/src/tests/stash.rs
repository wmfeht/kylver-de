use super::*;

#[test]
fn stash_and_unstash_lifecycle_clears_fullscreen_transfers_focus_and_excludes_from_queries() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let w3 = state.allocate_window_id();

    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w3 });
    let _ = reduce(&mut state, Action::ToggleFullscreen);
    assert!(state.window(w3).expect("w3").fullscreen);
    assert!(state.has_active_fullscreen());
    assert_eq!(state.focused_window(), Some(w3));

    // Stashing focused fullscreen w3 clears fullscreen, transfers focus, excludes from queries,
    // and emits EvaluateWindowStashSuspend.
    let stash_fx = reduce(&mut state, Action::StashFocused);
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

    // Normal focus navigation & direct focus/fullscreen/float/grab ignore stashed w3.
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

    // Host suspend state feedback updates mirror + configured_suspended, even while locked.
    let _ = reduce(
        &mut state,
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
    let _ = reduce(&mut state, Action::LockSession);
    assert!(reduce(&mut state, Action::StashFocused).is_empty());
    assert!(reduce(&mut state, Action::StashWindow(w1)).is_empty());
    assert!(
        reduce(
            &mut state,
            Action::UnstashWindow {
                id: w3,
                target_workspace: 1,
            },
        )
        .is_empty()
    );
    let _ = reduce(
        &mut state,
        Action::WindowSuspendStateChanged {
            id: w3,
            state: StashSuspendState::ProcessFrozen,
        },
    );
    assert_eq!(
        state.window(w3).expect("w3").stash_suspend_state,
        StashSuspendState::ProcessFrozen
    );
    let _ = reduce(&mut state, Action::SessionUnlocked);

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

#[test]
fn stash_emits_window_removed_and_unstash_emits_window_added_to_layout_engine() {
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

    // Removing an already-stashed window must NOT re-emit WindowRemoved to the old workspace.
    let w3 = state.allocate_window_id();
    let _ = reduce_with_layout(
        &mut state,
        Action::WindowAdded { id: w3 },
        Some(&mut engine),
    );
    let _ = reduce_with_layout(&mut state, Action::StashWindow(w3), Some(&mut engine));
    engine.events.clear();
    let _ = reduce_with_layout(
        &mut state,
        Action::WindowRemoved { id: w3 },
        Some(&mut engine),
    );
    assert!(
        !engine
            .events
            .contains(&(1, LayoutEvent::WindowRemoved { id: w3 })),
        "destroying a stashed window must not duplicate WindowRemoved: {:?}",
        engine.events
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
    assert!(unstash_fx.contains(&Effect::ResumeStashedWindow { id: w2 }));
    assert!(
        engine.events.contains(&(
            1,
            LayoutEvent::WindowAdded {
                id: w2,
                app_id: "foot".to_owned(),
                title: "Shell".to_owned(),
            }
        )),
        "unstashing must deliver WindowAdded to destination workspace layout engine: {:?}",
        engine.events
    );
    assert!(
        engine.events.iter().any(|(ws, ev)| *ws == 1
            && matches!(ev, LayoutEvent::WindowFocused { id: Some(id), .. } if *id == w2)),
        "unstashing must deliver WindowFocused for the unstashed window: {:?}",
        engine.events
    );
}

#[test]
fn confirm_focuses_normal_window_in_place_while_pull_and_stash_confirm_promote_slot_zero() {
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
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let w3 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w3 });
    assert_eq!(state.workspace_window_order(1), vec![w1, w2, w3]);

    // 1. Enter (Confirm) on normal window w3 focuses w3 IN PLACE without rearranging slot 0!
    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::OverviewSelectWindow(w2));
    let _ = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        },
    );
    assert_eq!(state.focused_window(), Some(w2));
    assert_eq!(
        state.workspace_window_order(1),
        vec![w1, w2, w3],
        "Confirm on normal window must focus in place without promoting to slot 0"
    );

    // 2. Shift+Enter (PullToCurrent) on normal window w3 inserts w3 at slot 0, shifting old
    // slot 0 (w1) to slot 1 and preserving relative order of remaining tiled windows (w2).
    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::OverviewSelectWindow(w3));
    let _ = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::PullToCurrent,
        },
    );
    assert_eq!(state.focused_window(), Some(w3));
    assert_eq!(
        state.workspace_window_order(1),
        vec![w3, w1, w2],
        "PullToCurrent must insert at slot 0 shifting previous primary to slot 1"
    );

    // 3. Stash w2, then Confirm (Enter) on stashed w2 in overview: unstashes, emits
    // ResumeStashedWindow, pulls into origin_workspace, and promotes to slot 0!
    let _ = reduce(&mut state, Action::StashWindow(w2));
    assert_eq!(state.workspace_window_order(1), vec![w3, w1]);
    let _ = reduce(&mut state, Action::OpenOverview);
    assert!(state.overview().items.contains(&w2));
    let _ = reduce(&mut state, Action::OverviewSelectWindow(w2));
    let stash_confirm_fx = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        },
    );
    assert!(stash_confirm_fx.contains(&Effect::ResumeStashedWindow { id: w2 }));
    assert!(!state.is_window_stashed(w2));
    assert_eq!(state.focused_window(), Some(w2));
    assert_eq!(
        state.workspace_window_order(1),
        vec![w2, w3, w1],
        "Confirm on stashed window must unstash, pull, and promote to slot 0"
    );

    // 4. Floating windows remain floating == true and raise to top of floating z-order without
    // disturbing tiled slot ordering on both Confirm and PullToCurrent / Unstash.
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
    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::OverviewSelectWindow(f1));
    let _ = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        },
    );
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
