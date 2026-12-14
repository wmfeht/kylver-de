use super::*;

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

    // Open overview and begin a grab before locking; LockSession must tear down both.
    let _ = reduce(&mut state, Action::OpenOverview);
    assert!(state.overview().active);

    let lock_fx = reduce(&mut state, Action::LockSession);
    assert!(state.is_locked());
    assert_eq!(state.session_lock_phase(), SessionLockPhase::Locking);
    assert!(!state.overview().active);
    assert!(state.active_grab().is_none());
    assert_eq!(state.focused_window(), None);
    assert!(lock_fx.contains(&Effect::LockSession));
    assert!(lock_fx.contains(&Effect::SetKeyboardFocus { id: None }));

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
    assert!(!state.is_locked());
    assert_eq!(state.session_lock_phase(), SessionLockPhase::Unlocked);
    assert_eq!(state.focused_window(), Some(w2));
    assert!(unlock_fx.contains(&Effect::SetKeyboardFocus { id: Some(w2) }));

    // Also verify LockSession clears active pointer grabs and emits SetKeyboardFocus(None)
    // even when no window is focused.
    let _ = reduce(
        &mut state,
        Action::BeginMove {
            window: w1,
            pointer: (100.0, 100.0),
        },
    );
    assert!(state.active_grab().is_some());
    let lock_from_grab = reduce(&mut state, Action::LockSession);
    assert!(state.active_grab().is_none());
    assert_eq!(state.session_lock_phase(), SessionLockPhase::Locking);
    assert!(lock_from_grab.contains(&Effect::LockSession));
    assert!(lock_from_grab.contains(&Effect::SetKeyboardFocus { id: None }));
}

#[test]
fn overview_workspace_switch_emits_zero_configure_windows_until_confirmed() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
    let _ = reduce(&mut state, Action::SwitchWorkspace(1));
    let w1_size = state.window(w1).expect("w1").configured_size;
    let w2_size = state.window(w2).expect("w2").configured_size;
    assert!(state.window(w1).expect("w1").activated);
    assert!(!state.window(w2).expect("w2").activated);

    // Open overview and switch to ws 2: zero ConfigureWindow events emitted.
    let open_fx = reduce(&mut state, Action::OpenOverview);
    assert!(
        !open_fx
            .iter()
            .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
    );
    let ws_fx = reduce(&mut state, Action::OverviewSwitchWorkspaceDelta(1));
    assert!(
        !ws_fx
            .iter()
            .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
    );
    assert!(state.window(w1).expect("w1").activated);

    // Cancel overview -> restores ws 1 with zero ConfigureWindow events.
    let cancel_fx = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Cancel,
        },
    );
    assert!(
        !cancel_fx
            .iter()
            .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
    );
    assert!(state.window(w1).expect("w1").activated);
    assert!(!state.window(w2).expect("w2").activated);

    // Re-open overview, switch to ws 2, and confirm -> deactivates w1 and activates w2.
    let _ = reduce(&mut state, Action::OpenOverview);
    let ws_fx2 = reduce(&mut state, Action::OverviewSwitchWorkspaceDelta(1));
    assert!(
        !ws_fx2
            .iter()
            .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
    );
    let confirm_fx = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        },
    );
    assert_eq!(state.active_workspace(), 2);
    assert_eq!(state.focused_window(), Some(w2));
    assert!(!state.window(w1).expect("w1").activated);
    assert!(state.window(w2).expect("w2").activated);
    assert!(confirm_fx.contains(&Effect::ConfigureWindow {
        id: w1,
        size: w1_size,
        activated: false,
        tiled: true,
        fullscreen: false,
        maximized: false,
        suspended: false,
    }));
    assert!(confirm_fx.contains(&Effect::ConfigureWindow {
        id: w2,
        size: w2_size,
        activated: true,
        tiled: true,
        fullscreen: false,
        maximized: false,
        suspended: false,
    }));
}

#[test]
fn overview_confirm_and_auto_exit_restore_off_workspace_floating_decorations() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(
        &mut state,
        Action::SetFloatingRect {
            id: w1,
            rect: Rect::new(120.0, 90.0, 640.0, 420.0),
        },
    );
    let w1_size = state.window(w1).expect("w1").configured_size;
    assert_eq!(
        state.window(w1).expect("w1").desired_pose.decorations,
        DecorationStyle::FloatingTitlebar
    );
    assert!(state.window(w1).expect("w1").activated);
    assert!(!state.window(w1).expect("w1").configured_tiled);

    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
    let _ = reduce(&mut state, Action::SwitchWorkspace(1));
    assert_eq!(
        state.window(w1).expect("w1").desired_pose.decorations,
        DecorationStyle::FloatingTitlebar
    );

    // Open overview on ws 1, switch to ws 2, and confirm: w1 must restore FloatingTitlebar
    // before/with deactivation so compositor SSD insets do not spuriously resize the client.
    let open_fx = reduce(&mut state, Action::OpenOverview);
    assert!(
        !open_fx
            .iter()
            .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
    );
    assert_eq!(
        state.window(w1).expect("w1").desired_pose.decorations,
        DecorationStyle::TilingBorder
    );
    let ws_fx = reduce(&mut state, Action::OverviewSwitchWorkspaceDelta(1));
    assert!(
        !ws_fx
            .iter()
            .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
    );
    let confirm_fx = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        },
    );
    assert!(!state.is_overview_active());
    assert_eq!(state.active_workspace(), 2);
    assert_eq!(
        state.window(w1).expect("w1").desired_pose.decorations,
        DecorationStyle::FloatingTitlebar
    );
    assert!(!state.window(w1).expect("w1").activated);
    assert!(confirm_fx.contains(&Effect::ConfigureWindow {
        id: w1,
        size: w1_size,
        activated: false,
        tiled: false,
        fullscreen: false,
        maximized: false,
        suspended: false,
    }));

    // Return to ws 1, re-open overview, switch to ws 2, remove w2 (overview stays open with
    // w1 still visible from ws 1), then switch to empty ws 3 and confirm -> w1 restores
    // FloatingTitlebar and deactivates.
    let _ = reduce(&mut state, Action::SwitchWorkspace(1));
    assert!(state.window(w1).expect("w1").activated);
    assert_eq!(
        state.window(w1).expect("w1").desired_pose.decorations,
        DecorationStyle::FloatingTitlebar
    );
    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::OverviewSwitchWorkspaceDelta(1));
    let remove_fx = reduce(&mut state, Action::WindowRemoved { id: w2 });
    assert!(state.is_overview_active());
    assert!(
        !remove_fx
            .iter()
            .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
    );
    let _ = reduce(&mut state, Action::SwitchWorkspace(3));
    assert_eq!(state.overview().selected, None);
    let exit_fx = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        },
    );
    assert!(!state.is_overview_active());
    assert_eq!(state.active_workspace(), 3);
    assert_eq!(
        state.window(w1).expect("w1").desired_pose.decorations,
        DecorationStyle::FloatingTitlebar
    );
    assert!(!state.window(w1).expect("w1").activated);
    assert!(exit_fx.contains(&Effect::ConfigureWindow {
        id: w1,
        size: w1_size,
        activated: false,
        tiled: false,
        fullscreen: false,
        maximized: false,
        suspended: false,
    }));
}

#[test]
fn overview_confirm_restores_off_workspace_tab_strip_decorations() {
    struct TabStripLayout;

    impl LayoutEngine for TabStripLayout {
        fn compute(
            &mut self,
            input: &LayoutInput,
        ) -> Result<BTreeMap<WindowId, WindowPose>, String> {
            let mut poses = BTreeMap::new();
            for w in &input.windows {
                poses.insert(
                    w.id,
                    WindowPose {
                        rect: Rect::new(
                            12.0,
                            12.0,
                            (input.output_size.width - 24).max(1) as f32,
                            (input.output_size.height - 24).max(1) as f32,
                        ),
                        decorations: DecorationStyle::TabStrip,
                        ..WindowPose::default()
                    },
                );
            }
            Ok(poses)
        }
    }

    let mut engine = TabStripLayout;
    let mut state = CompositorState::new(Size::new(1280, 720));
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let _ = reduce_with_layout(
        &mut state,
        Action::WindowAdded { id: w1 },
        Some(&mut engine),
    );
    let w1_size = state.window(w1).expect("w1").configured_size;
    assert_eq!(
        state.window(w1).expect("w1").desired_pose.decorations,
        DecorationStyle::TabStrip
    );

    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(2), Some(&mut engine));
    let _ = reduce_with_layout(
        &mut state,
        Action::WindowAdded { id: w2 },
        Some(&mut engine),
    );
    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(1), Some(&mut engine));
    assert_eq!(
        state.window(w1).expect("w1").desired_pose.decorations,
        DecorationStyle::TabStrip
    );

    let _ = reduce_with_layout(&mut state, Action::OpenOverview, Some(&mut engine));
    let _ = reduce_with_layout(
        &mut state,
        Action::OverviewSwitchWorkspaceDelta(1),
        Some(&mut engine),
    );
    let confirm_fx = reduce_with_layout(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        },
        Some(&mut engine),
    );
    assert_eq!(state.active_workspace(), 2);
    assert_eq!(
        state.window(w1).expect("w1").desired_pose.decorations,
        DecorationStyle::TabStrip
    );
    assert!(!state.window(w1).expect("w1").activated);
    assert!(confirm_fx.contains(&Effect::ConfigureWindow {
        id: w1,
        size: w1_size,
        activated: false,
        tiled: true,
        fullscreen: false,
        maximized: false,
        suspended: false,
    }));
}

#[test]
fn off_workspace_and_overview_grabs_are_ignored_without_stealing_focus() {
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

    // BeginMove and BeginResize targeting w1 (on ws 1) while active_workspace == 2 must be
    // ignored completely (no grab, no focus theft, no floating mutation, no DragBegin event).
    engine.events.clear();
    let move_fx = reduce_with_layout(
        &mut state,
        Action::BeginMove {
            window: w1,
            pointer: (200.0, 200.0),
        },
        Some(&mut engine),
    );
    assert!(move_fx.is_empty());
    assert_eq!(state.active_grab(), None);
    assert_eq!(state.focused_window(), Some(w2));
    assert!(engine.events.is_empty());

    let resize_fx = reduce_with_layout(
        &mut state,
        Action::BeginResize {
            window: w1,
            pointer: (200.0, 200.0),
            edges: Some(ResizeEdges::RIGHT),
        },
        Some(&mut engine),
    );
    assert!(resize_fx.is_empty());
    assert_eq!(state.active_grab(), None);
    assert_eq!(state.focused_window(), Some(w2));
    assert!(!state.window(w1).expect("w1").floating);
    assert!(engine.events.is_empty());

    // While overview is active, BeginMove / BeginResize must be ignored even for windows on
    // the active workspace (and after switching workspaces inside overview).
    let _ = reduce_with_layout(&mut state, Action::OpenOverview, Some(&mut engine));
    assert!(state.is_overview_active());
    engine.events.clear();

    let ov_move_fx = reduce_with_layout(
        &mut state,
        Action::BeginMove {
            window: w2,
            pointer: (300.0, 300.0),
        },
        Some(&mut engine),
    );
    let ov_resize_fx = reduce_with_layout(
        &mut state,
        Action::BeginResize {
            window: w2,
            pointer: (300.0, 300.0),
            edges: None,
        },
        Some(&mut engine),
    );
    assert!(ov_move_fx.is_empty());
    assert!(ov_resize_fx.is_empty());
    assert_eq!(state.active_grab(), None);
    assert_eq!(state.focused_window(), Some(w2));
    assert!(engine.events.is_empty());

    // Repro: OpenOverview on ws 1 -> OverviewSwitchWorkspaceDelta(1) to empty ws 3 -> BeginMove(w1).
    let _ = reduce_with_layout(
        &mut state,
        Action::OverviewSwitchWorkspaceDelta(1),
        Some(&mut engine),
    );
    assert_eq!(state.active_workspace(), 3);
    assert_eq!(state.focused_window(), None);
    engine.events.clear();

    let cross_ov_move_fx = reduce_with_layout(
        &mut state,
        Action::BeginMove {
            window: w1,
            pointer: (100.0, 100.0),
        },
        Some(&mut engine),
    );
    assert!(cross_ov_move_fx.is_empty());
    assert_eq!(state.active_grab(), None);
    assert_eq!(state.focused_window(), None);
    assert!(engine.events.is_empty());
}

#[test]
fn off_workspace_and_overview_fullscreen_updates_flag_without_stealing_focus() {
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

    let ov_bg_fx = reduce_with_layout(
        &mut state,
        Action::SetFullscreen {
            id: w1,
            fullscreen: true,
        },
        Some(&mut engine),
    );
    assert!(state.window(w1).expect("w1").fullscreen);
    assert_eq!(state.focused_window(), None);
    assert!(ov_bg_fx.is_empty());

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

    let ov_active_fx = reduce_with_layout(
        &mut state,
        Action::SetFullscreen {
            id: w2,
            fullscreen: true,
        },
        Some(&mut engine),
    );
    assert!(state.window(w2).expect("w2").fullscreen);
    assert_eq!(state.focused_window(), Some(w3));
    assert!(ov_active_fx.is_empty());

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
    assert!(state.window(w1).expect("w1").floating);
    assert_eq!(state.window(w1).expect("w1").floating_rect, Some(off_rect));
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
