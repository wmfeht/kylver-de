use super::*;

#[test]
fn fullscreen_exits_when_focus_cycles_or_moves_to_hidden_window_and_on_window_added() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let w3 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w3 });

    // Issue #79 repro: w3 fullscreen, then FocusNext twice -> w3 must exit fullscreen so w1
    // and w2 are never focused behind a z=500 fullscreen window.
    let _ = reduce(
        &mut state,
        Action::SetFullscreen {
            id: w3,
            fullscreen: true,
        },
    );
    assert!(state.window(w3).expect("w3").fullscreen);
    assert_eq!(state.focused_window(), Some(w3));

    let next1_fx = reduce(&mut state, Action::FocusNext);
    assert_eq!(state.focused_window(), Some(w1));
    assert!(
        !state.window(w3).expect("w3").fullscreen,
        "FocusNext must exit fullscreen on w3 so w1 is visible"
    );
    assert!(next1_fx.iter().any(|e| matches!(
        e,
        Effect::ConfigureWindow {
            id,
            fullscreen: false,
            ..
        } if *id == w3
    )));
    assert!(
        state.window(w1).expect("w1").desired_pose.z_index < FULLSCREEN_Z
            && state.window(w3).expect("w3").desired_pose.z_index < FULLSCREEN_Z
    );

    let _ = reduce(&mut state, Action::FocusNext);
    assert_eq!(state.focused_window(), Some(w2));
    assert!(!state.has_active_fullscreen());

    // FocusPrev while w3 is fullscreen also exits fullscreen on w3.
    let _ = reduce(
        &mut state,
        Action::SetFullscreen {
            id: w3,
            fullscreen: true,
        },
    );
    let _ = reduce(&mut state, Action::FocusPrev);
    assert_eq!(state.focused_window(), Some(w2));
    assert!(!state.window(w3).expect("w3").fullscreen);

    // FocusDirection while w3 is fullscreen moves to a neighbor and exits fullscreen on w3.
    let _ = reduce(
        &mut state,
        Action::SetFullscreen {
            id: w3,
            fullscreen: true,
        },
    );
    let dir_fx = reduce(&mut state, Action::FocusDirection(Direction::Left));
    assert_eq!(state.focused_window(), Some(w1));
    assert!(!state.window(w3).expect("w3").fullscreen);
    assert!(dir_fx.iter().any(|e| matches!(
        e,
        Effect::ConfigureWindow {
            id,
            fullscreen: false,
            ..
        } if *id == w3
    )));

    // FocusWindow to a non-fullscreen window exits fullscreen on w3.
    let _ = reduce(
        &mut state,
        Action::SetFullscreen {
            id: w3,
            fullscreen: true,
        },
    );
    let _ = reduce(&mut state, Action::FocusWindow { id: w2 });
    assert_eq!(state.focused_window(), Some(w2));
    assert!(!state.window(w3).expect("w3").fullscreen);

    // WindowAdded (tiled and then floated) during fullscreen exits fullscreen so the new
    // window is immediately visible and not hidden behind w3.
    let _ = reduce(
        &mut state,
        Action::SetFullscreen {
            id: w3,
            fullscreen: true,
        },
    );
    let w4 = state.allocate_window_id();
    let add_fx = reduce(&mut state, Action::WindowAdded { id: w4 });
    assert_eq!(state.focused_window(), Some(w4));
    assert!(!state.window(w3).expect("w3").fullscreen);
    assert!(add_fx.iter().any(|e| matches!(
        e,
        Effect::ConfigureWindow {
            id,
            fullscreen: false,
            ..
        } if *id == w3
    )));
    let _ = reduce(&mut state, Action::ToggleFloating { id: w4 });
    assert!(state.window(w4).expect("w4").floating);
    assert_eq!(
        state.windows_back_to_front().last().map(|w| w.id),
        Some(w4),
        "floated new window must draw on top once fullscreen exited"
    );

    // MoveDirection while fullscreen and closing a hidden window keep fullscreen and focus.
    let _ = reduce(
        &mut state,
        Action::SetFullscreen {
            id: w3,
            fullscreen: true,
        },
    );
    let _ = reduce(&mut state, Action::MoveDirection(Direction::Left));
    assert_eq!(state.focused_window(), Some(w3));
    assert!(state.window(w3).expect("w3").fullscreen);

    let _ = reduce(&mut state, Action::WindowRemoved { id: w1 });
    assert_eq!(state.focused_window(), Some(w3));
    assert!(state.window(w3).expect("w3").fullscreen);
}

#[test]
fn two_fullscreen_windows_stacking_order_follows_focus() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });

    // Issue #90 repro: both w1 and w2 fullscreen; w2 is most recently fullscreened and on top.
    let _ = reduce(
        &mut state,
        Action::SetFullscreen {
            id: w1,
            fullscreen: true,
        },
    );
    let _ = reduce(
        &mut state,
        Action::SetFullscreen {
            id: w2,
            fullscreen: true,
        },
    );
    assert!(state.window(w1).expect("w1").fullscreen);
    assert!(state.window(w2).expect("w2").fullscreen);
    assert_eq!(state.focused_window(), Some(w2));
    assert_eq!(
        state.window(w2).expect("w2").desired_pose.z_index,
        FULLSCREEN_Z
    );
    assert!(
        state.window(w2).expect("w2").desired_pose.z_index
            > state.window(w1).expect("w1").desired_pose.z_index
    );
    assert_eq!(state.windows_back_to_front().last().map(|w| w.id), Some(w2));

    // FocusWindow(w1) raises w1 strictly above w2 (even though w1.id < w2.id) while keeping
    // both windows fullscreen.
    let _ = reduce(&mut state, Action::FocusWindow { id: w1 });
    assert_eq!(state.focused_window(), Some(w1));
    assert!(state.window(w1).expect("w1").fullscreen);
    assert!(state.window(w2).expect("w2").fullscreen);
    assert_eq!(
        state.window(w1).expect("w1").desired_pose.z_index,
        FULLSCREEN_Z
    );
    assert!(
        state.window(w1).expect("w1").desired_pose.z_index
            > state.window(w2).expect("w2").desired_pose.z_index
    );
    assert_eq!(state.windows_back_to_front().last().map(|w| w.id), Some(w1));

    // FocusNext cycles to w2 and raises w2 strictly above w1.
    let _ = reduce(&mut state, Action::FocusNext);
    assert_eq!(state.focused_window(), Some(w2));
    assert!(
        state.window(w2).expect("w2").desired_pose.z_index
            > state.window(w1).expect("w1").desired_pose.z_index
    );
    assert_eq!(state.windows_back_to_front().last().map(|w| w.id), Some(w2));

    // FocusDirection(Left) navigates back to w1 (using underlying tiled rects) and raises w1.
    let _ = reduce(&mut state, Action::FocusDirection(Direction::Left));
    assert_eq!(state.focused_window(), Some(w1));
    assert!(
        state.window(w1).expect("w1").desired_pose.z_index
            > state.window(w2).expect("w2").desired_pose.z_index
    );
    assert_eq!(state.windows_back_to_front().last().map(|w| w.id), Some(w1));

    // Switching to ws 2 and back to ws 1 preserves w1 as focused and on top.
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    let _ = reduce(&mut state, Action::SwitchWorkspace(1));
    assert_eq!(state.focused_window(), Some(w1));
    assert_eq!(state.windows_back_to_front().last().map(|w| w.id), Some(w1));

    // ToggleFullscreen on focused w1 must also clear w2's fullscreen so w1 is not hidden.
    let _ = reduce(&mut state, Action::ToggleFullscreen);
    assert_eq!(state.focused_window(), Some(w1));
    assert!(!state.window(w1).expect("w1").fullscreen);
    assert!(
        !state.window(w2).expect("w2").fullscreen,
        "exiting fullscreen on focused w1 must not leave w2 fullscreen hiding w1"
    );
}

#[test]
fn closing_focused_fullscreen_window_prefers_peer_fullscreen_over_non_fullscreen() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let w3 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w3 });

    // Order is [w1(fs), w2, w3(fs)] with w3 focused.
    let _ = reduce(
        &mut state,
        Action::SetFullscreen {
            id: w1,
            fullscreen: true,
        },
    );
    let _ = reduce(
        &mut state,
        Action::SetFullscreen {
            id: w3,
            fullscreen: true,
        },
    );
    assert_eq!(state.focused_window(), Some(w3));
    assert!(state.window(w1).expect("w1").fullscreen);
    assert!(!state.window(w2).expect("w2").fullscreen);
    assert!(state.window(w3).expect("w3").fullscreen);

    // Removing focused fullscreen w3 must focus peer fullscreen w1 (not w2) and keep w1
    // fullscreen at FULLSCREEN_Z.
    let _ = reduce(&mut state, Action::WindowRemoved { id: w3 });
    assert_eq!(state.focused_window(), Some(w1));
    assert!(
        state.window(w1).expect("w1").fullscreen,
        "peer fullscreen w1 must stay fullscreen when focused fullscreen w3 closes"
    );
    assert_eq!(
        state.window(w1).expect("w1").desired_pose.z_index,
        FULLSCREEN_Z
    );
    assert_eq!(state.windows_back_to_front().last().map(|w| w.id), Some(w1));
}

#[test]
fn closing_window_respects_layout_focus_override_and_peer_fullscreen_preference() {
    struct CloseOverrideLayout {
        override_focus: Option<WindowId>,
    }

    impl LayoutEngine for CloseOverrideLayout {
        fn compute(&mut self, input: &LayoutInput) -> Result<LayoutOutput, String> {
            MasterFallbackLayout.compute(input)
        }

        fn on_event(
            &mut self,
            _workspace: u32,
            event: &LayoutEvent,
            _input: &LayoutInput,
        ) -> Result<LayoutEffects, String> {
            if matches!(event, LayoutEvent::WindowRemoved { .. }) {
                return Ok(LayoutEffects {
                    handled: true,
                    focus: self.override_focus,
                    ..LayoutEffects::default()
                });
            }
            Ok(LayoutEffects::default())
        }
    }

    // 1. When no fullscreen window remains, a layout plugin's explicit `fx.focus` still wins
    //    over the MRU focus history fallback.
    let mut state = CompositorState::new(Size::new(1280, 720));
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let w3 = state.allocate_window_id();
    let w4 = state.allocate_window_id();
    let mut engine = CloseOverrideLayout {
        override_focus: Some(w2),
    };
    for id in [w1, w2, w3] {
        let _ = reduce_with_layout(&mut state, Action::WindowAdded { id }, Some(&mut engine));
    }
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: w1 },
        Some(&mut engine),
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::WindowAdded { id: w4 },
        Some(&mut engine),
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::WindowRemoved { id: w4 },
        Some(&mut engine),
    );
    assert_eq!(
        state.focused_window(),
        Some(w2),
        "layout plugin focus override must still win over MRU fallback when no fullscreen remains"
    );

    // 2. When a peer fullscreen window remains and the layout plugin blindly suggests a
    //    non-fullscreen neighbor, the peer fullscreen window stays focused and fullscreen.
    let _ = reduce_with_layout(
        &mut state,
        Action::SetFullscreen {
            id: w1,
            fullscreen: true,
        },
        Some(&mut engine),
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::SetFullscreen {
            id: w3,
            fullscreen: true,
        },
        Some(&mut engine),
    );
    assert_eq!(state.focused_window(), Some(w3));
    engine.override_focus = Some(w2);
    let _ = reduce_with_layout(
        &mut state,
        Action::WindowRemoved { id: w3 },
        Some(&mut engine),
    );
    assert_eq!(state.focused_window(), Some(w1));
    assert!(
        state.window(w1).expect("w1").fullscreen,
        "peer fullscreen window must not be knocked out of fullscreen by a non-fullscreen layout suggestion"
    );

    // 3. With three peer fullscreen windows, closing the focused one prefers the MRU peer
    //    fullscreen window rather than creation order.
    let mut fs_state = CompositorState::new(Size::new(1280, 720));
    let f1 = fs_state.allocate_window_id();
    let f2 = fs_state.allocate_window_id();
    let f3 = fs_state.allocate_window_id();
    for id in [f1, f2, f3] {
        let _ = reduce(&mut fs_state, Action::WindowAdded { id });
    }
    for id in [f1, f2, f3] {
        let _ = reduce(
            &mut fs_state,
            Action::SetFullscreen {
                id,
                fullscreen: true,
            },
        );
    }
    let _ = reduce(&mut fs_state, Action::FocusWindow { id: f1 });
    let _ = reduce(&mut fs_state, Action::FocusWindow { id: f3 });
    let _ = reduce(&mut fs_state, Action::WindowRemoved { id: f3 });
    assert_eq!(fs_state.focused_window(), Some(f1));
    assert!(fs_state.window(f1).expect("f1").fullscreen);
}

#[test]
fn relocate_window_to_workspace_restores_exact_previous_focus_fullscreen_and_works_when_locked() {
    let mut state = CompositorState::new(Size::new(1600, 900));
    let p = state.allocate_window_id();
    let w2a = state.allocate_window_id();
    let w2b = state.allocate_window_id();
    let child = state.allocate_window_id();

    let _ = reduce(&mut state, Action::WindowAdded { id: p });
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    let _ = reduce(&mut state, Action::WindowAdded { id: w2a });
    let _ = reduce(&mut state, Action::WindowAdded { id: w2b });
    let _ = reduce(&mut state, Action::FocusWindow { id: w2a });
    assert_eq!(state.focused_window(), Some(w2a));

    // Simulate new_toplevel adding child to active ws 2, then relocating to ws 1.
    let _ = reduce(&mut state, Action::WindowAdded { id: child });
    assert_eq!(state.focused_window(), Some(child));

    let effects = reduce(
        &mut state,
        Action::RelocateWindowToWorkspace {
            windows: vec![child],
            workspace: 1,
            restore_focus: Some(w2a),
            restore_fullscreen: Vec::new(),
            restore_last_fullscreen_focus: None,
            restore_maximized: Vec::new(),
            restore_last_maximized_focus: None,
        },
    );
    assert_eq!(state.window(child).expect("child").workspace, 1);
    assert!(!state.window(child).expect("child").activated);
    assert_eq!(
        state.focused_window(),
        Some(w2a),
        "relocating child must restore exact previously focused window w2a, not last window w2b"
    );
    assert!(effects.contains(&Effect::SetKeyboardFocus { id: Some(w2a) }));

    // SetFloatingRect on inactive workspace 1 updates floating state silently without
    // emitting active-workspace effects, then configures cleanly on SwitchWorkspace(1).
    let float_effects = reduce(
        &mut state,
        Action::SetFloatingRect {
            id: child,
            rect: Rect::new(200.0, 150.0, 480.0, 320.0),
        },
    );
    assert!(float_effects.is_empty());
    assert!(state.window(child).expect("child").floating);
    assert_eq!(
        state.window(child).expect("child").floating_rect,
        Some(Rect::new(200.0, 150.0, 480.0, 320.0))
    );
    assert_eq!(state.focused_window(), Some(w2a));

    // If w2a was fullscreen on ws 2 and a transient child temporarily exited its fullscreen,
    // RelocateWindowToWorkspace must restore w2a's fullscreen state and last_fullscreen_focus.
    let _ = reduce(
        &mut state,
        Action::SetFullscreen {
            id: w2a,
            fullscreen: true,
        },
    );
    assert!(state.window(w2a).expect("w2a").fullscreen);
    assert_eq!(state.last_fullscreen_focus(2), Some(w2a));

    let fs_child = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: fs_child });
    assert!(
        !state.window(w2a).expect("w2a").fullscreen,
        "temporary WindowAdded exits obstructing fullscreen"
    );
    let _ = reduce(
        &mut state,
        Action::RelocateWindowToWorkspace {
            windows: vec![fs_child],
            workspace: 1,
            restore_focus: Some(w2a),
            restore_fullscreen: vec![w2a],
            restore_last_fullscreen_focus: Some(w2a),
            restore_maximized: Vec::new(),
            restore_last_maximized_focus: None,
        },
    );
    assert_eq!(state.window(fs_child).expect("fs_child").workspace, 1);
    assert_eq!(state.focused_window(), Some(w2a));
    assert!(
        state.window(w2a).expect("w2a").fullscreen,
        "relocating child must restore w2a fullscreen state"
    );
    assert_eq!(state.last_fullscreen_focus(2), Some(w2a));
    assert_eq!(
        state.window(w2a).expect("w2a").desired_pose.z_index,
        FULLSCREEN_Z
    );

    // Moving a fullscreen window off ws 2 clears stale last_fullscreen_focus[2].
    let _ = reduce(
        &mut state,
        Action::MoveWindowsToWorkspace {
            windows: vec![w2a],
            workspace: 3,
        },
    );
    assert_eq!(state.last_fullscreen_focus(2), None);

    // Relocation also succeeds while session-locked without granting focus.
    let _ = reduce(&mut state, Action::LockSession);
    let locked_child = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: locked_child });
    let _ = reduce(
        &mut state,
        Action::RelocateWindowToWorkspace {
            windows: vec![locked_child],
            workspace: 1,
            restore_focus: Some(w2b),
            restore_fullscreen: Vec::new(),
            restore_last_fullscreen_focus: None,
            restore_maximized: Vec::new(),
            restore_last_maximized_focus: None,
        },
    );
    assert_eq!(
        state.window(locked_child).expect("locked_child").workspace,
        1
    );
    assert_eq!(state.focused_window(), None);
}
