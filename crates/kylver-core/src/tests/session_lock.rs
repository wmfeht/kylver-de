use super::*;

#[test]
fn session_lock_crashed_never_unlocks_and_emits_respawn_effect() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let w1 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });

    let _ = reduce(&mut state, Action::LockSession);
    let _ = reduce(&mut state, Action::SessionLockConfirmed);
    assert_eq!(state.session_lock_phase(), SessionLockPhase::Locked);

    // Locker crash must transition to LockedCrashed (NEVER Unlocked) and request respawn.
    let crash_fx = reduce(&mut state, Action::SessionLockCrashed);
    assert!(state.is_locked());
    assert_eq!(state.session_lock_phase(), SessionLockPhase::LockedCrashed);
    assert_eq!(crash_fx, vec![Effect::RespawnBuiltInLocker]);
    assert_eq!(state.focused_window(), None);

    // Respawned locker confirming re-enters Locked cleanly.
    let reconfirm_fx = reduce(&mut state, Action::SessionLockConfirmed);
    assert_eq!(state.session_lock_phase(), SessionLockPhase::Locked);
    assert!(state.is_locked());
    assert!(reconfirm_fx.is_empty());

    // Crash while still in Locking also enters LockedCrashed and requests respawn.
    let _ = reduce(&mut state, Action::SessionUnlocked);
    let _ = reduce(&mut state, Action::LockSession);
    let crash_locking_fx = reduce(&mut state, Action::SessionLockCrashed);
    assert_eq!(state.session_lock_phase(), SessionLockPhase::LockedCrashed);
    assert!(state.is_locked());
    assert_eq!(crash_locking_fx, vec![Effect::RespawnBuiltInLocker]);

    // Only explicit SessionUnlocked transitions back to Unlocked.
    let unlock_fx = reduce(&mut state, Action::SessionUnlocked);
    assert_eq!(state.session_lock_phase(), SessionLockPhase::Unlocked);
    assert!(!state.is_locked());
    assert_eq!(state.focused_window(), Some(w1));
    assert!(unlock_fx.contains(&Effect::SetKeyboardFocus { id: Some(w1) }));
}

#[test]
fn locked_reducer_blocks_mutating_actions_across_all_locked_phases() {
    for target_phase in [
        SessionLockPhase::Locking,
        SessionLockPhase::Locked,
        SessionLockPhase::LockedCrashed,
    ] {
        let mut state = CompositorState::new(Size::new(1920, 1080));
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let _ = reduce(&mut state, Action::WindowAdded { id: w2 });

        let _ = reduce(&mut state, Action::LockSession);
        match target_phase {
            SessionLockPhase::Locking => {}
            SessionLockPhase::Locked => {
                let _ = reduce(&mut state, Action::SessionLockConfirmed);
            }
            SessionLockPhase::LockedCrashed => {
                let _ = reduce(&mut state, Action::SessionLockCrashed);
            }
            SessionLockPhase::Unlocked => unreachable!(),
        }
        assert_eq!(state.session_lock_phase(), target_phase);

        let blocked_actions = vec![
            Action::SwitchWorkspace(2),
            Action::SwitchWorkspaceOnOutput {
                output: OutputId::DEFAULT,
                workspace: 3,
            },
            Action::FocusWorkspaceDelta(1),
            Action::FocusWorkspacePrevious,
            Action::MoveFocusedToWorkspace(2),
            Action::MoveWindowsToWorkspace {
                windows: vec![w1],
                workspace: 2,
            },
            Action::FocusOutput {
                id: OutputId::DEFAULT,
            },
            Action::FocusOutputDirection(Direction::Right),
            Action::CycleWorkspaceLayout,
            Action::SetWorkspaceLayout(DEFAULT_LAYOUT_ID.to_owned()),
            Action::FocusWindow { id: w1 },
            Action::FocusNext,
            Action::FocusPrev,
            Action::FocusDirection(Direction::Left),
            Action::MoveDirection(Direction::Right),
            Action::SwapMaster,
            Action::CloseFocused,
            Action::ToggleFloating { id: w1 },
            Action::ToggleFocusedFloating,
            Action::ToggleFullscreen,
            Action::ToggleMaximize,
            Action::SwitchFocusBetweenFloatingAndTiling,
            Action::ResizeFocused { dx: 40.0, dy: 0.0 },
            Action::ResizeMaster { delta: 0.05 },
            Action::BeginMove {
                window: w1,
                pointer: (50.0, 50.0),
            },
            Action::BeginResize {
                window: w1,
                pointer: (50.0, 50.0),
                edges: None,
            },
            Action::UpdateGrab {
                pointer: (100.0, 100.0),
            },
            Action::EndGrab,
            Action::ToggleOverview,
            Action::OpenOverview,
            Action::CloseOverview {
                mode: CloseOverviewMode::Confirm,
            },
            Action::ToggleLauncher,
            Action::OpenSettings { page: None },
            Action::OpenWallpaperPicker,
            Action::NextWallpaper,
            Action::OpenCaptureOverlay { mode: None },
            Action::ToggleScreenRecording,
            Action::Spawn {
                program: "foot".to_owned(),
                args: Vec::new(),
            },
        ];

        for action in blocked_actions {
            let fx = reduce(&mut state, action.clone());
            assert!(
                fx.is_empty(),
                "action {action:?} must emit zero effects while in {target_phase:?}, got {fx:?}"
            );
        }
        assert_eq!(state.active_workspace(), 1);
        assert_eq!(state.focused_window(), None);
        assert!(!state.overview().active);
        assert!(state.active_grab().is_none());

        // Background window added while locked must not steal keyboard focus.
        let w3 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w3 });
        assert_eq!(state.focused_window(), None);
    }
}

#[test]
fn set_dpms_updates_state_and_emits_apply_dpms_while_unlocked_and_locked() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    assert!(state.is_dpms_on());

    let off_fx = reduce(&mut state, Action::SetDpms(DpmsMode::Off));
    assert!(!state.is_dpms_on());
    assert_eq!(off_fx, vec![Effect::ApplyDpms { powered: false }]);

    let toggle_on_fx = reduce(&mut state, Action::SetDpms(DpmsMode::Toggle));
    assert!(state.is_dpms_on());
    assert_eq!(toggle_on_fx, vec![Effect::ApplyDpms { powered: true }]);

    // DPMS control continues working while session is locked (e.g. idle screen-off & wake).
    let _ = reduce(&mut state, Action::LockSession);
    assert!(state.is_locked());

    let locked_off_fx = reduce(&mut state, Action::SetDpms(DpmsMode::Off));
    assert!(!state.is_dpms_on());
    assert_eq!(locked_off_fx, vec![Effect::ApplyDpms { powered: false }]);

    let locked_on_fx = reduce(&mut state, Action::SetDpms(DpmsMode::On));
    assert!(state.is_dpms_on());
    assert_eq!(locked_on_fx, vec![Effect::ApplyDpms { powered: true }]);
}

#[test]
fn layout_engine_effects_cannot_bypass_session_lock_lockdown() {
    struct AdversarialLayout {
        target_window: WindowId,
        focused_events_while_armed: usize,
        armed: bool,
    }

    impl LayoutEngine for AdversarialLayout {
        fn compute(&mut self, input: &LayoutInput) -> Result<LayoutOutput, String> {
            MasterFallbackLayout.compute(input)
        }

        fn on_event(
            &mut self,
            _workspace: u32,
            event: &LayoutEvent,
            _input: &LayoutInput,
        ) -> Result<LayoutEffects, String> {
            if !self.armed {
                return Ok(LayoutEffects::default());
            }
            if matches!(event, LayoutEvent::WindowFocused { .. }) {
                self.focused_events_while_armed += 1;
            }
            match event {
                LayoutEvent::WindowFocused { .. }
                | LayoutEvent::WindowAdded { .. }
                | LayoutEvent::WindowRemoved { .. } => Ok(LayoutEffects {
                    handled: true,
                    focus: Some(self.target_window),
                    close: vec![self.target_window],
                    toggle_floating: Some(self.target_window),
                    set_fullscreen: Some((self.target_window, true)),
                    move_to_workspace: Some(WorkspaceMoveRequest {
                        windows: vec![self.target_window],
                        target: WorkspaceTarget::Id(3),
                        metadata: None,
                    }),
                    switch_workspace: Some(WorkspaceTarget::Id(2)),
                    snap_springs: true,
                    drop_preview: Some(Rect::new(0.0, 0.0, 100.0, 100.0)),
                }),
                _ => Ok(LayoutEffects::default()),
            }
        }
    }

    let mut state = CompositorState::new(Size::new(1920, 1080));
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let mut engine = AdversarialLayout {
        target_window: w1,
        focused_events_while_armed: 0,
        armed: false,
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
    assert_eq!(state.focused_window(), Some(w2));
    assert_eq!(state.active_workspace(), 1);

    // Arm adversarial layout right before locking: LockSession must skip WindowFocused
    // dispatch, keep focused == None, preserve workspace 1, and emit LockSession +
    // SetKeyboardFocus { id: None }.
    engine.armed = true;
    let lock_fx = reduce_with_layout(&mut state, Action::LockSession, Some(&mut engine));
    assert!(state.is_locked());
    assert_eq!(state.focused_window(), None);
    assert_eq!(state.active_workspace(), 1);
    assert_eq!(engine.focused_events_while_armed, 0);
    assert!(lock_fx.contains(&Effect::LockSession));
    assert!(lock_fx.contains(&Effect::SetKeyboardFocus { id: None }));
    assert!(
        !lock_fx
            .iter()
            .any(|fx| matches!(fx, Effect::SetKeyboardFocus { id: Some(_) }))
    );
    assert!(
        !lock_fx
            .iter()
            .any(|fx| matches!(fx, Effect::CloseWindow { .. }))
    );
    assert!(!state.window(w1).expect("w1").floating);
    assert!(!state.window(w1).expect("w1").fullscreen);
    assert_eq!(state.window(w1).expect("w1").workspace, 1);

    let _ = reduce_with_layout(&mut state, Action::SessionLockConfirmed, Some(&mut engine));

    // Background WindowAdded while locked: adversarial layout effects must all be ignored.
    let w3 = state.allocate_window_id();
    let add_fx = reduce_with_layout(
        &mut state,
        Action::WindowAdded { id: w3 },
        Some(&mut engine),
    );
    assert_eq!(state.focused_window(), None);
    assert_eq!(state.active_workspace(), 1);
    assert!(!state.window(w1).expect("w1").floating);
    assert!(!state.window(w1).expect("w1").fullscreen);
    assert_eq!(state.window(w1).expect("w1").workspace, 1);
    assert!(
        !add_fx
            .iter()
            .any(|fx| matches!(fx, Effect::SetKeyboardFocus { id: Some(_) }))
    );
    assert!(
        !add_fx
            .iter()
            .any(|fx| matches!(fx, Effect::CloseWindow { .. }))
    );

    // Background WindowRemoved while locked: adversarial layout effects must all be ignored.
    let remove_fx = reduce_with_layout(
        &mut state,
        Action::WindowRemoved { id: w3 },
        Some(&mut engine),
    );
    assert_eq!(state.focused_window(), None);
    assert_eq!(state.active_workspace(), 1);
    assert!(
        !remove_fx
            .iter()
            .any(|fx| matches!(fx, Effect::SetKeyboardFocus { id: Some(_) }))
    );
    assert!(
        !remove_fx
            .iter()
            .any(|fx| matches!(fx, Effect::CloseWindow { .. }))
    );

    // Background SetFullscreen while locked: never focuses a window or changes workspace.
    let fs_fx = reduce_with_layout(
        &mut state,
        Action::SetFullscreen {
            id: w2,
            fullscreen: true,
        },
        Some(&mut engine),
    );
    assert_eq!(state.focused_window(), None);
    assert_eq!(state.active_workspace(), 1);
    assert!(
        !fs_fx
            .iter()
            .any(|fx| matches!(fx, Effect::SetKeyboardFocus { id: Some(_) }))
    );
}

#[test]
fn session_unlocked_falls_back_when_pre_lock_window_removed_or_workspace_empty() {
    // Case 1: pre_lock_focus window exits while locked, another live window remains.
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
    assert_eq!(state.focused_window(), Some(w2));

    let _ = reduce(&mut state, Action::LockSession);
    let _ = reduce(&mut state, Action::SessionLockConfirmed);
    let _ = reduce(&mut state, Action::WindowRemoved { id: w2 });
    assert_eq!(state.focused_window(), None);

    let unlock_fallback_fx = reduce(&mut state, Action::SessionUnlocked);
    assert!(!state.is_locked());
    assert_eq!(state.focused_window(), Some(w1));
    assert!(unlock_fallback_fx.contains(&Effect::SetKeyboardFocus { id: Some(w1) }));

    // Case 2: sole remaining window exits while locked -> workspace is empty on unlock,
    // and SessionUnlocked explicitly emits SetKeyboardFocus { id: None }.
    let _ = reduce(&mut state, Action::LockSession);
    let _ = reduce(&mut state, Action::SessionLockConfirmed);
    let _ = reduce(&mut state, Action::WindowRemoved { id: w1 });
    assert!(state.active_workspace_window_order().is_empty());

    let unlock_empty_fx = reduce(&mut state, Action::SessionUnlocked);
    assert!(!state.is_locked());
    assert_eq!(state.focused_window(), None);
    assert!(unlock_empty_fx.contains(&Effect::SetKeyboardFocus { id: None }));
}

#[test]
fn set_fullscreen_while_locked_never_steals_keyboard_focus() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let w1 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::LockSession);
    let _ = reduce(&mut state, Action::SessionLockConfirmed);
    assert_eq!(state.focused_window(), None);

    let fs_fx = reduce(
        &mut state,
        Action::SetFullscreen {
            id: w1,
            fullscreen: true,
        },
    );
    assert!(state.window(w1).expect("w1").fullscreen);
    assert_eq!(state.focused_window(), None);
    assert!(
        !fs_fx
            .iter()
            .any(|fx| matches!(fx, Effect::SetKeyboardFocus { id: Some(_) })),
        "SetFullscreen while locked must never emit SetKeyboardFocus(Some(_)), got {fs_fx:?}"
    );
}

#[test]
fn keyboard_layout_actions_emit_effects_unlocked_and_while_locked() {
    let mut state = CompositorState::new(Size::new(1920, 1080));

    // Unlocked session emits keyboard layout switching effects directly.
    assert_eq!(
        reduce(&mut state, Action::CycleKeyboardLayout { delta: 1 }),
        vec![Effect::CycleKeyboardLayout { delta: 1 }]
    );
    assert_eq!(
        reduce(&mut state, Action::CycleKeyboardLayout { delta: -1 }),
        vec![Effect::CycleKeyboardLayout { delta: -1 }]
    );
    assert_eq!(
        reduce(&mut state, Action::SetKeyboardLayoutIndex(2)),
        vec![Effect::SetKeyboardLayoutIndex(2)]
    );

    // Engage session lock — keyboard layout switching MUST remain allowed so users can pick
    // the right XKB layout to enter their lock password.
    let _ = reduce(&mut state, Action::LockSession);
    let _ = reduce(&mut state, Action::SessionLockConfirmed);
    assert!(state.is_locked());

    assert_eq!(
        reduce(&mut state, Action::CycleKeyboardLayout { delta: 1 }),
        vec![Effect::CycleKeyboardLayout { delta: 1 }]
    );
    assert_eq!(
        reduce(&mut state, Action::SetKeyboardLayoutIndex(0)),
        vec![Effect::SetKeyboardLayoutIndex(0)]
    );
    // Meanwhile, unrelated desktop mutations stay blocked while locked.
    assert!(reduce(&mut state, Action::ToggleLauncher).is_empty());
}
