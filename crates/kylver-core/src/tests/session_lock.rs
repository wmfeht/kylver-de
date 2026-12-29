// SPDX-License-Identifier: MIT

use super::*;

fn assert_locked(state: &CompositorState, phase: SessionLockPhase) {
    assert!(state.is_locked());
    assert_eq!(state.session_lock_phase(), phase);
    assert_eq!(state.focused_window(), None);
}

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
    assert_locked(&state, SessionLockPhase::LockedCrashed);
    assert_eq!(crash_fx, vec![Effect::RespawnBuiltInLocker]);

    // Respawned locker confirming re-enters Locked cleanly.
    let reconfirm_fx = reduce(&mut state, Action::SessionLockConfirmed);
    assert_locked(&state, SessionLockPhase::Locked);
    assert!(reconfirm_fx.is_empty());

    // Crash while still in Locking also enters LockedCrashed and requests respawn.
    let _ = reduce(&mut state, Action::SessionUnlocked);
    let _ = reduce(&mut state, Action::LockSession);
    let crash_locking_fx = reduce(&mut state, Action::SessionLockCrashed);
    assert_locked(&state, SessionLockPhase::LockedCrashed);
    assert_eq!(crash_locking_fx, vec![Effect::RespawnBuiltInLocker]);

    // Only explicit SessionUnlocked transitions back to Unlocked.
    let unlock_fx = reduce(&mut state, Action::SessionUnlocked);
    assert_eq!(
        (state.session_lock_phase(), state.is_locked()),
        (SessionLockPhase::Unlocked, false)
    );
    assert_eq!(state.focused_window(), Some(w1));
    assert!(unlock_fx.contains(&Effect::SetKeyboardFocus { id: Some(w1) }));
}

fn blocked_actions(w1: WindowId) -> Vec<Action> {
    vec![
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
    ]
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
        for action in blocked_actions(w1) {
            let fx = reduce(&mut state, action.clone());
            assert!(
                fx.is_empty(),
                "action {action:?} must emit zero effects while in {target_phase:?}, got {fx:?}"
            );
        }
        assert_eq!(state.active_workspace(), 1);
        assert_locked(&state, target_phase);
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
    assert_eq!(
        off_fx,
        vec![Effect::ApplyDpms {
            powered: false,
            target: None,
        }]
    );

    let toggle_on_fx = reduce(&mut state, Action::SetDpms(DpmsMode::Toggle));
    assert!(state.is_dpms_on());
    assert_eq!(
        toggle_on_fx,
        vec![Effect::ApplyDpms {
            powered: true,
            target: None,
        }]
    );

    // DPMS control continues working while session is locked (e.g. idle screen-off & wake).
    let _ = reduce(&mut state, Action::LockSession);
    assert!(state.is_locked());

    let locked_off_fx = reduce(&mut state, Action::SetDpms(DpmsMode::Off));
    assert!(!state.is_dpms_on());
    assert_eq!(
        locked_off_fx,
        vec![Effect::ApplyDpms {
            powered: false,
            target: None,
        }]
    );

    let locked_on_fx = reduce(&mut state, Action::SetDpms(DpmsMode::On));
    assert!(state.is_dpms_on());
    assert_eq!(
        locked_on_fx,
        vec![Effect::ApplyDpms {
            powered: true,
            target: None,
        }]
    );
}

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

fn assert_layout_isolated(state: &CompositorState, w1: WindowId, effects: &[Effect]) {
    assert_eq!(state.focused_window(), None);
    assert_eq!(state.active_workspace(), 1);
    let target = state.window(w1).expect("target");
    assert!(!target.floating && !target.fullscreen);
    assert_eq!(target.workspace, 1);
    assert!(
        !effects.iter().any(|fx| matches!(
            fx,
            Effect::SetKeyboardFocus { id: Some(_) } | Effect::CloseWindow { .. }
        )),
        "{effects:?}"
    );
}

#[test]
fn layout_engine_effects_cannot_bypass_session_lock_lockdown() {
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
    assert_layout_isolated(&state, w1, &lock_fx);
    assert_eq!(engine.focused_events_while_armed, 0);
    assert!(lock_fx.contains(&Effect::LockSession));
    assert!(lock_fx.contains(&Effect::SetKeyboardFocus { id: None }));

    let _ = reduce_with_layout(&mut state, Action::SessionLockConfirmed, Some(&mut engine));

    // Background WindowAdded while locked: adversarial layout effects must all be ignored.
    let w3 = state.allocate_window_id();
    for action in [
        Action::WindowAdded { id: w3 },
        Action::WindowRemoved { id: w3 },
        Action::SetFullscreen {
            id: w2,
            fullscreen: true,
        },
    ] {
        let effects = reduce_with_layout(&mut state, action, Some(&mut engine));
        assert_layout_isolated(&state, w1, &effects);
    }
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

fn assert_keyboard_layout_change(state: &mut CompositorState, index: u32) {
    assert_eq!(
        reduce(state, Action::CycleKeyboardLayout { delta: 1 }),
        vec![Effect::CycleKeyboardLayout { delta: 1 }]
    );
    assert_eq!(
        reduce(state, Action::SetKeyboardLayoutIndex(index)),
        vec![Effect::SetKeyboardLayoutIndex(index)]
    );
}

#[test]
fn keyboard_layout_actions_emit_effects_unlocked_and_while_locked() {
    let mut state = CompositorState::new(Size::new(1920, 1080));

    // Unlocked session emits keyboard layout switching effects directly.
    assert_keyboard_layout_change(&mut state, 2);
    assert_eq!(
        reduce(&mut state, Action::CycleKeyboardLayout { delta: -1 }),
        vec![Effect::CycleKeyboardLayout { delta: -1 }]
    );

    // Engage session lock — keyboard layout switching MUST remain allowed so users can pick
    // the right XKB layout to enter their lock password.
    let _ = reduce(&mut state, Action::LockSession);
    let _ = reduce(&mut state, Action::SessionLockConfirmed);
    assert!(state.is_locked());

    assert_keyboard_layout_change(&mut state, 0);
    // Meanwhile, unrelated desktop mutations stay blocked while locked.
    assert!(reduce(&mut state, Action::ToggleLauncher).is_empty());
}

#[test]
fn set_output_workspace_layouts_is_allowed_while_locked() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let out2 = OutputId(2);
    let _ = reduce(
        &mut state,
        Action::OutputAdded(make_output(
            2,
            "DP-2",
            Rect::new(1920.0, 0.0, 1920.0, 1080.0),
            1,
        )),
    );
    let _ = reduce(
        &mut state,
        Action::SetAvailableLayouts {
            layouts: vec!["kylver.master".to_owned(), "kylver.scroll".to_owned()],
            default_layout: "kylver.master".to_owned(),
        },
    );
    let _ = reduce(&mut state, Action::LockSession);
    let _ = reduce(&mut state, Action::SessionLockConfirmed);
    assert!(state.is_locked());

    let mut layouts = std::collections::BTreeMap::new();
    layouts.insert(1, "kylver.scroll".to_owned());
    let _ = reduce(
        &mut state,
        Action::SetOutputWorkspaceLayouts {
            output: out2,
            layouts,
        },
    );
    assert_eq!(state.workspace_layout_id_on(out2, 1), "kylver.scroll");
    assert_eq!(
        state.workspace_layout_id_on(OutputId::DEFAULT, 1),
        "kylver.master"
    );
}
