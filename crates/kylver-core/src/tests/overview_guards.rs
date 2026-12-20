// SPDX-License-Identifier: MIT

use super::*;

fn assert_lock_started(state: &CompositorState, effects: &[Effect]) {
    assert_eq!(
        (state.is_locked(), state.session_lock_phase()),
        (true, SessionLockPhase::Locking)
    );
    assert!(!state.overview().active);
    assert_eq!((state.active_grab(), state.focused_window()), (None, None));
    for effect in [Effect::LockSession, Effect::SetKeyboardFocus { id: None }] {
        assert!(effects.contains(&effect), "{effects:?}");
    }
}

#[test]
fn session_lock_lifecycle_clears_overview_and_grabs_and_restores_focus() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    assert!(!state.is_locked());
    assert_eq!(state.session_lock_phase(), SessionLockPhase::Unlocked);
    assert!(state.is_dpms_on());

    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
    assert_eq!(state.focused_window(), Some(w2));

    // Locking from overview dismisses it and clears keyboard focus.
    let _ = reduce(&mut state, Action::OpenOverview);
    assert!(state.overview().active);

    let lock_fx = reduce(&mut state, Action::LockSession);
    assert_lock_started(&state, &lock_fx);

    // Confirming lock transitions Locking -> Locked cleanly.
    let confirm_fx = reduce(&mut state, Action::SessionLockConfirmed);
    assert_eq!(state.session_lock_phase(), SessionLockPhase::Locked);
    assert!(state.is_locked());
    assert!(confirm_fx.is_empty());

    // Redundant LockSession while already Locked is a no-op.
    let dup_fx = reduce(&mut state, Action::LockSession);
    assert!(dup_fx.is_empty());
    assert_eq!(state.session_lock_phase(), SessionLockPhase::Locked);

    // Unlock restores pre-lock focus (w2) and emits SetKeyboardFocus { id: Some(w2) }.
    let unlock_fx = reduce(&mut state, Action::SessionUnlocked);
    assert_eq!(
        (state.is_locked(), state.session_lock_phase()),
        (false, SessionLockPhase::Unlocked)
    );
    assert_eq!(state.focused_window(), Some(w2));
    assert!(unlock_fx.contains(&Effect::SetKeyboardFocus { id: Some(w2) }));

    // Locking during a move must also clear the pointer grab.
    let _ = reduce(
        &mut state,
        Action::BeginMove {
            window: w1,
            pointer: (100.0, 100.0),
        },
    );
    assert!(state.active_grab().is_some());
    let lock_from_grab = reduce(&mut state, Action::LockSession);
    assert_lock_started(&state, &lock_from_grab);
}

fn windows_on_separate_workspaces() -> (CompositorState, MockStatefulLayout, [WindowId; 2]) {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let mut engine = MockStatefulLayout::default();
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();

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
    assert_eq!(state.active_workspace(), 2);
    assert_eq!(state.focused_window(), Some(w2));
    (state, engine, [w1, w2])
}

fn assert_ignored_grab(
    state: &mut CompositorState,
    engine: &mut MockStatefulLayout,
    action: Action,
) {
    let before = state.focused_window();
    let effects = reduce_with_layout(state, action, Some(engine));
    assert!(effects.is_empty(), "{effects:?}");
    assert!(engine.events.is_empty(), "{:?}", engine.events);
    assert_eq!(
        (state.active_grab(), state.focused_window()),
        (None, before)
    );
}

#[test]
fn inactive_workspace_rejects_move_and_resize() {
    let (mut state, mut engine, [w1, _]) = windows_on_separate_workspaces();
    engine.events.clear();
    let pointer = (200.0, 200.0);
    assert_ignored_grab(
        &mut state,
        &mut engine,
        Action::BeginMove {
            window: w1,
            pointer,
        },
    );
    assert_ignored_grab(
        &mut state,
        &mut engine,
        Action::BeginResize {
            window: w1,
            pointer,
            edges: Some(ResizeEdges::RIGHT),
        },
    );
    assert!(!state.window(w1).expect("w1").floating);
}

#[test]
fn overview_rejects_grabs_on_active_and_remote_windows() {
    let (mut state, mut engine, [w1, w2]) = windows_on_separate_workspaces();
    let _ = reduce_with_layout(&mut state, Action::OpenOverview, Some(&mut engine));
    assert_eq!(state.focused_window(), Some(w2));
    assert!(state.is_overview_active());
    engine.events.clear();
    let pointer = (300.0, 300.0);
    assert_ignored_grab(
        &mut state,
        &mut engine,
        Action::BeginMove {
            window: w2,
            pointer,
        },
    );
    assert_ignored_grab(
        &mut state,
        &mut engine,
        Action::BeginResize {
            window: w2,
            pointer,
            edges: None,
        },
    );
    let _ = reduce_with_layout(
        &mut state,
        Action::OverviewSwitchWorkspaceDelta(1),
        Some(&mut engine),
    );
    assert_eq!(state.active_workspace(), 3);
    assert_eq!(state.focused_window(), None);
    engine.events.clear();
    assert_ignored_grab(
        &mut state,
        &mut engine,
        Action::BeginMove {
            window: w1,
            pointer: (100.0, 100.0),
        },
    );
}

#[test]
fn inactive_fullscreen_requests_defer_focus_and_configure_until_switch() {
    let (mut state, mut engine, [w1, w2]) = windows_on_separate_workspaces();
    // Background client w1 on ws 1 requests fullscreen while ws 2 is active:
    // flag updates, but focus stays on w2 and zero effects are emitted.
    let bg_fx = reduce_with_layout(
        &mut state,
        Action::SetFullscreen {
            id: w1,
            fullscreen: true,
        },
        Some(&mut engine),
    );
    assert!(state.window(w1).expect("w1").fullscreen);
    assert_eq!(state.focused_window(), Some(w2));
    assert!(bg_fx.is_empty());

    // LayoutEffects::set_fullscreen targeting off-workspace w1 must also not steal focus.
    let _ = reduce_with_layout(
        &mut state,
        Action::SetFullscreen {
            id: w1,
            fullscreen: false,
        },
        Some(&mut engine),
    );
    assert!(!state.window(w1).expect("w1").fullscreen);
    engine.next_effects = Some(LayoutEffects {
        handled: true,
        set_fullscreen: Some((w1, true)),
        ..LayoutEffects::default()
    });
    let _ = reduce_with_layout(
        &mut state,
        Action::LayoutCommand {
            command: "bg_fullscreen".to_owned(),
            args: BTreeMap::new(),
        },
        Some(&mut engine),
    );
    assert!(state.window(w1).expect("w1").fullscreen);
    assert_eq!(state.focused_window(), Some(w2));

    // Switching back to ws 1 applies fullscreen pose and configures w1 as fullscreen.
    let sw_fx = reduce_with_layout(&mut state, Action::SwitchWorkspace(1), Some(&mut engine));
    assert_eq!(state.focused_window(), Some(w1));
    assert!(sw_fx.contains(&Effect::ConfigureWindow {
        id: w1,
        size: Size::new(1280, 720),
        activated: true,
        tiled: false,
        fullscreen: true,
        maximized: false,
        suspended: false,
    }));
}

fn assert_silent_fullscreen(
    state: &mut CompositorState,
    engine: &mut MockStatefulLayout,
    id: WindowId,
) {
    let focus = state.focused_window();
    let effects = reduce_with_layout(
        state,
        Action::SetFullscreen {
            id,
            fullscreen: true,
        },
        Some(engine),
    );
    assert!(state.window(id).expect("fullscreen target").fullscreen);
    assert_eq!(state.focused_window(), focus);
    assert!(effects.is_empty(), "{effects:?}");
}

#[test]
fn overview_defers_background_and_active_fullscreen_effects_until_confirm() {
    let (mut state, mut engine, [w1, w2]) = windows_on_separate_workspaces();
    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(1), Some(&mut engine));
    let _ = reduce_with_layout(
        &mut state,
        Action::SetFullscreen {
            id: w1,
            fullscreen: true,
        },
        Some(&mut engine),
    );
    // Repro with overview active: OpenOverview -> SwitchWorkspace(3) -> SetFullscreen(w1).
    let _ = reduce_with_layout(
        &mut state,
        Action::SetFullscreen {
            id: w1,
            fullscreen: false,
        },
        Some(&mut engine),
    );
    let _ = reduce_with_layout(&mut state, Action::OpenOverview, Some(&mut engine));
    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(3), Some(&mut engine));
    assert_eq!(state.active_workspace(), 3);
    assert_eq!(state.focused_window(), None);

    assert_silent_fullscreen(&mut state, &mut engine, w1);

    // On-workspace SetFullscreen during overview updates flag without stealing focus or
    // emitting ConfigureWindow, and applies cleanly once overview closes.
    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(2), Some(&mut engine));
    let w3 = state.allocate_window_id();
    let _ = reduce_with_layout(
        &mut state,
        Action::WindowAdded { id: w3 },
        Some(&mut engine),
    );
    assert_eq!(state.focused_window(), Some(w3));

    assert_silent_fullscreen(&mut state, &mut engine, w2);

    let close_fx = reduce_with_layout(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        },
        Some(&mut engine),
    );
    assert!(!state.is_overview_active());
    assert!(close_fx.iter().any(|e| matches!(
        e,
        Effect::ConfigureWindow {
            id,
            size: Size {
                width: 1280,
                height: 720,
            },
            fullscreen: true,
            ..
        } if *id == w2
    )));
}

#[test]
fn off_workspace_focus_window_is_ignored_and_overview_set_floating_rect_preserves_size() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();

    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
    assert_eq!(state.active_workspace(), 2);
    assert_eq!(state.focused_window(), Some(w2));

    // Direct FocusWindow for w1 (on ws 1) while ws 2 is active must be ignored.
    let focus_fx = reduce(&mut state, Action::FocusWindow { id: w1 });
    assert!(focus_fx.is_empty());
    assert_eq!(state.focused_window(), Some(w2));

    // SetFloatingRect on an off-workspace window updates its floating rect without affecting
    // active workspace focus or emitting active-workspace effects.
    let off_rect = Rect::new(100.0, 120.0, 500.0, 320.0);
    let off_float_fx = reduce(
        &mut state,
        Action::SetFloatingRect {
            id: w1,
            rect: off_rect,
        },
    );
    assert!(off_float_fx.is_empty());
    let background = state.window(w1).expect("background");
    assert!(background.floating);
    assert_eq!(background.floating_rect, Some(off_rect));
    assert_eq!(state.focused_window(), Some(w2));

    // SetFloatingRect during overview must not alter desired_pose.rect or emit ConfigureWindow
    // until overview exits.
    let w2_before = state.window(w2).expect("w2").desired_pose.rect;
    let _ = reduce(&mut state, Action::OpenOverview);
    let target_rect = Rect::new(200.0, 150.0, 480.0, 300.0);
    let ov_float_fx = reduce(
        &mut state,
        Action::SetFloatingRect {
            id: w2,
            rect: target_rect,
        },
    );
    assert!(ov_float_fx.is_empty());
    assert_eq!(
        state.window(w2).expect("w2").desired_pose.rect.width,
        w2_before.width
    );
    assert_eq!(
        state.window(w2).expect("w2").desired_pose.rect.height,
        w2_before.height
    );

    let close_fx = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        },
    );
    assert_eq!(state.window(w2).expect("w2").desired_pose.rect, target_rect);
    assert!(close_fx.iter().any(|e| matches!(
        e,
        Effect::ConfigureWindow {
            id,
            size: Size {
                width: 480,
                height: 300,
            },
            tiled: false,
            ..
        } if *id == w2
    )));
}

#[test]
fn focus_cycle_honors_layout_overview_order_and_appends_unlisted_windows() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let mut engine = MockStatefulLayout::default();

    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let w3 = state.allocate_window_id();
    let ws2_win = state.allocate_window_id();
    for id in [w1, w2, w3] {
        let _ = reduce_with_layout(&mut state, Action::WindowAdded { id }, Some(&mut engine));
    }
    let _ = reduce_with_layout(
        &mut state,
        Action::WindowAddedOnWorkspace {
            id: ws2_win,
            workspace: 2,
        },
        Some(&mut engine),
    );
    // Float w2 so the plugin omits it from tiled overview_order; core appends it in fallback order.
    let _ = reduce_with_layout(
        &mut state,
        Action::ToggleFloating { id: w2 },
        Some(&mut engine),
    );

    // Plugin reports [w3, duplicate w3, unknown WindowId(999), cross-ws ws2_win, w1].
    // Canonical order must sanitize to [w3, w1, w2].
    engine.custom_overview_order = Some(vec![w3, w3, WindowId(999), ws2_win, w1]);
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusWindow { id: w3 },
        Some(&mut engine),
    );

    let mut next_seq = Vec::new();
    for _ in 0..3 {
        let _ = reduce_with_layout(&mut state, Action::FocusNext, Some(&mut engine));
        next_seq.push(state.focused_window().expect("focused"));
    }
    assert_eq!(next_seq, vec![w1, w2, w3]);

    let mut prev_seq = Vec::new();
    for _ in 0..3 {
        let _ = reduce_with_layout(&mut state, Action::FocusPrev, Some(&mut engine));
        prev_seq.push(state.focused_window().expect("focused"));
    }
    assert_eq!(prev_seq, vec![w2, w1, w3]);

    // Unfocused FocusDirection fallback also starts at canonical order's first entry (w3).
    state.focused = None;
    let _ = reduce_with_layout(
        &mut state,
        Action::FocusDirection(Direction::Right),
        Some(&mut engine),
    );
    assert_eq!(state.focused_window(), Some(w3));
}
