use super::*;

#[test]
fn tiled_maximize_and_toggle_maximize_cover_usable_area_without_disturbing_order() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let _ = reduce(&mut state, Action::SetTopInset(32));
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });

    let w2_tiled_before = state.window(w2).expect("w2").desired_pose.rect;
    assert_eq!(state.window_order(), &[w1, w2]);

    let max_fx = reduce(&mut state, Action::ToggleMaximize);
    let w2_max = state.window(w2).expect("w2");
    assert!(w2_max.maximized);
    assert!(w2_max.configured_maximized);
    assert!(!w2_max.floating);
    assert_eq!(
        w2_max.desired_pose.rect,
        Rect::new(0.0, 32.0, 1920.0, 1048.0)
    );
    assert!(w2_max.desired_pose.z_index >= MAXIMIZED_TILED_Z);
    assert!(w2_max.desired_pose.z_index < FLOATING_BASE_Z);
    assert!(max_fx.contains(&Effect::ConfigureWindow {
        id: w2,
        size: Size::new(1920, 1048),
        activated: true,
        tiled: true,
        fullscreen: false,
        maximized: true,
        suspended: false,
    }));

    // Unmaximizing returns w2 to its exact tiled layout slot and order.
    let unmax_fx = reduce(&mut state, Action::ToggleMaximize);
    let w2_restored = state.window(w2).expect("w2");
    assert!(!w2_restored.maximized);
    assert!(!w2_restored.configured_maximized);
    assert_eq!(w2_restored.desired_pose.rect, w2_tiled_before);
    assert_eq!(state.window_order(), &[w1, w2]);
    assert!(unmax_fx.contains(&Effect::ConfigureWindow {
        id: w2,
        size: Size::new(
            w2_tiled_before.width.round() as i32,
            w2_tiled_before.height.round() as i32,
        ),
        activated: true,
        tiled: true,
        fullscreen: false,
        maximized: false,
        suspended: false,
    }));
}

#[test]
fn floating_maximize_saves_and_restores_pre_maximize_floating_rect() {
    let mut state = CompositorState::new(Size::new(1600, 900));
    let _ = reduce(&mut state, Action::SetTopInset(36));
    let w1 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });

    let original = Rect::new(200.0, 140.0, 720.0, 480.0);
    let _ = reduce(
        &mut state,
        Action::SetFloatingRect {
            id: w1,
            rect: original,
        },
    );
    assert_eq!(state.window(w1).expect("w1").floating_rect, Some(original));

    let max_fx = reduce(
        &mut state,
        Action::SetMaximized {
            id: w1,
            maximized: true,
        },
    );
    let win = state.window(w1).expect("w1");
    assert!(win.floating);
    assert!(win.maximized);
    assert_eq!(win.pre_maximize_floating_rect, Some(original));
    assert_eq!(win.desired_pose.rect, Rect::new(0.0, 36.0, 1600.0, 864.0));
    assert!(win.desired_pose.z_index >= FLOATING_BASE_Z);
    assert!(max_fx.contains(&Effect::ConfigureWindow {
        id: w1,
        size: Size::new(1600, 864),
        activated: true,
        tiled: false,
        fullscreen: false,
        maximized: true,
        suspended: false,
    }));

    // Redundant SetMaximized(true) must not clobber pre_maximize_floating_rect.
    let _ = reduce(
        &mut state,
        Action::SetMaximized {
            id: w1,
            maximized: true,
        },
    );
    assert_eq!(
        state.window(w1).expect("w1").pre_maximize_floating_rect,
        Some(original)
    );

    let unmax_fx = reduce(
        &mut state,
        Action::SetMaximized {
            id: w1,
            maximized: false,
        },
    );
    let restored = state.window(w1).expect("w1");
    assert!(!restored.maximized);
    assert_eq!(restored.pre_maximize_floating_rect, None);
    assert_eq!(restored.floating_rect, Some(original));
    assert_eq!(restored.desired_pose.rect, original);
    assert!(unmax_fx.contains(&Effect::ConfigureWindow {
        id: w1,
        size: Size::new(720, 480),
        activated: true,
        tiled: false,
        fullscreen: false,
        maximized: false,
        suspended: false,
    }));
}

#[test]
fn fullscreen_takes_precedence_over_maximized_and_restores_cleanly() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let _ = reduce(&mut state, Action::SetTopInset(40));
    let w1 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });

    let _ = reduce(
        &mut state,
        Action::SetMaximized {
            id: w1,
            maximized: true,
        },
    );
    assert_eq!(
        state.window(w1).expect("w1").desired_pose.rect,
        Rect::new(0.0, 40.0, 1920.0, 1040.0)
    );

    // Fullscreen covers full output including top inset and takes visual precedence.
    let fs_fx = reduce(
        &mut state,
        Action::SetFullscreen {
            id: w1,
            fullscreen: true,
        },
    );
    let win_fs = state.window(w1).expect("w1");
    assert!(win_fs.fullscreen);
    assert!(win_fs.maximized);
    assert!(!win_fs.configured_maximized);
    assert_eq!(
        win_fs.desired_pose.rect,
        Rect::new(0.0, 0.0, 1920.0, 1080.0)
    );
    assert_eq!(win_fs.desired_pose.z_index, FULLSCREEN_Z);
    assert!(fs_fx.contains(&Effect::ConfigureWindow {
        id: w1,
        size: Size::new(1920, 1080),
        activated: true,
        tiled: false,
        fullscreen: true,
        maximized: false,
        suspended: false,
    }));

    // Leaving fullscreen restores maximized usable area cleanly.
    let unfs_fx = reduce(
        &mut state,
        Action::SetFullscreen {
            id: w1,
            fullscreen: false,
        },
    );
    let win_back = state.window(w1).expect("w1");
    assert!(!win_back.fullscreen);
    assert!(win_back.maximized);
    assert!(win_back.configured_maximized);
    assert_eq!(
        win_back.desired_pose.rect,
        Rect::new(0.0, 40.0, 1920.0, 1040.0)
    );
    assert!(unfs_fx.contains(&Effect::ConfigureWindow {
        id: w1,
        size: Size::new(1920, 1040),
        activated: true,
        tiled: true,
        fullscreen: false,
        maximized: true,
        suspended: false,
    }));

    // Re-enter fullscreen then call SetMaximized(true) -> clears fullscreen!
    let _ = reduce(
        &mut state,
        Action::SetFullscreen {
            id: w1,
            fullscreen: true,
        },
    );
    assert!(state.window(w1).expect("w1").fullscreen);
    let _ = reduce(
        &mut state,
        Action::SetMaximized {
            id: w1,
            maximized: true,
        },
    );
    let cleared = state.window(w1).expect("w1");
    assert!(!cleared.fullscreen);
    assert!(cleared.maximized);
    assert_eq!(
        cleared.desired_pose.rect,
        Rect::new(0.0, 40.0, 1920.0, 1040.0)
    );
}

#[test]
fn urgency_ignores_focused_visible_window_and_clears_automatically_on_focus() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
    assert_eq!(state.focused_window(), Some(w2));

    // Focused visible window ignores SetUrgent(true).
    let _ = reduce(
        &mut state,
        Action::SetUrgent {
            id: w2,
            urgent: true,
        },
    );
    assert!(!state.window(w2).expect("w2").urgent);
    assert!(!state.workspace_has_urgent(1));

    // Unfocused window on same workspace accepts SetUrgent(true).
    let _ = reduce(
        &mut state,
        Action::SetUrgent {
            id: w1,
            urgent: true,
        },
    );
    assert!(state.window(w1).expect("w1").urgent);
    assert!(state.workspace_has_urgent(1));

    // Focusing w1 automatically clears urgency.
    let _ = reduce(&mut state, Action::FocusWindow { id: w1 });
    assert!(!state.window(w1).expect("w1").urgent);
    assert!(!state.workspace_has_urgent(1));

    // Window on hidden workspace 2 accepts SetUrgent(true) and clears when switching to ws 2.
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    let w3 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w3 });
    let _ = reduce(&mut state, Action::SwitchWorkspace(1));
    assert_eq!(state.active_workspace(), 1);

    let _ = reduce(
        &mut state,
        Action::SetUrgent {
            id: w3,
            urgent: true,
        },
    );
    assert!(state.window(w3).expect("w3").urgent);
    assert!(state.workspace_has_urgent(2));
    assert!(!state.workspace_has_urgent(1));

    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    assert_eq!(state.focused_window(), Some(w3));
    assert!(!state.window(w3).expect("w3").urgent);
    assert!(!state.workspace_has_urgent(2));
}

#[test]
fn toggle_maximize_exits_fullscreen_into_maximized_when_maximized_was_preserved() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let _ = reduce(&mut state, Action::SetTopInset(32));
    let w1 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });

    let _ = reduce(
        &mut state,
        Action::SetMaximized {
            id: w1,
            maximized: true,
        },
    );
    let _ = reduce(
        &mut state,
        Action::SetFullscreen {
            id: w1,
            fullscreen: true,
        },
    );
    let win_fs = state.window(w1).expect("w1");
    assert!(win_fs.fullscreen);
    assert!(win_fs.maximized);
    assert!(!win_fs.configured_maximized);

    // ToggleMaximize from fullscreen (even when maximized was preserved) must exit fullscreen
    // into effective maximized state rather than staying fullscreen.
    let fx = reduce(&mut state, Action::ToggleMaximize);
    let win = state.window(w1).expect("w1");
    assert!(!win.fullscreen);
    assert!(win.maximized);
    assert!(win.configured_maximized);
    assert_eq!(win.desired_pose.rect, Rect::new(0.0, 32.0, 1920.0, 1048.0));
    assert!(fx.contains(&Effect::ConfigureWindow {
        id: w1,
        size: Size::new(1920, 1048),
        activated: true,
        tiled: true,
        fullscreen: false,
        maximized: true,
        suspended: false,
    }));
}

#[test]
fn focused_maximized_tiled_window_always_tops_many_unfocused_maximized_tiled_windows() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let mut ids = Vec::new();
    for _ in 0..30 {
        let id = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id });
        ids.push(id);
    }
    for &id in &ids {
        let _ = reduce(
            &mut state,
            Action::SetMaximized {
                id,
                maximized: true,
            },
        );
    }

    let focused_id = ids[0];
    let _ = reduce(&mut state, Action::FocusWindow { id: focused_id });
    let focused_z = state
        .window(focused_id)
        .expect("focused")
        .desired_pose
        .z_index;
    assert_eq!(focused_z, FLOATING_BASE_Z - 1);

    for &other_id in &ids[1..] {
        let z = state.window(other_id).expect("other").desired_pose.z_index;
        assert!(
            z < focused_z,
            "unfocused maximized tiled window z={z} must be strictly below focused z={focused_z}"
        );
        assert!(z <= FLOATING_BASE_Z - 2);
    }
}

#[test]
fn focus_and_map_actions_exit_obstructing_maximized_and_emit_configure() {
    let mut state = CompositorState::new(Size::new(1600, 900));
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let w3 = state.allocate_window_id();
    for id in [w1, w2, w3] {
        let _ = reduce(&mut state, Action::WindowAdded { id });
    }

    // Maximize w3 and move focus via FocusNext -> must unmaximize w3 and emit ConfigureWindow.
    let _ = reduce(
        &mut state,
        Action::SetMaximized {
            id: w3,
            maximized: true,
        },
    );
    assert!(state.window(w3).expect("w3").maximized);
    assert_eq!(state.focused_window(), Some(w3));

    let next_fx = reduce(&mut state, Action::FocusNext);
    assert_eq!(state.focused_window(), Some(w1));
    assert!(!state.window(w3).expect("w3").maximized);
    assert!(next_fx.iter().any(|e| matches!(
        e,
        Effect::ConfigureWindow {
            id,
            maximized: false,
            ..
        } if *id == w3
    )));

    // FocusPrev from maximized w1 exits maximize.
    let _ = reduce(
        &mut state,
        Action::SetMaximized {
            id: w1,
            maximized: true,
        },
    );
    assert!(state.window(w1).expect("w1").maximized);
    let _ = reduce(&mut state, Action::FocusPrev);
    assert_eq!(state.focused_window(), Some(w3));
    assert!(!state.window(w1).expect("w1").maximized);

    // FocusDirection from maximized w1 (master slot on left) to right stack exits maximize.
    let _ = reduce(
        &mut state,
        Action::SetMaximized {
            id: w1,
            maximized: true,
        },
    );
    let _ = reduce(&mut state, Action::FocusDirection(Direction::Right));
    assert_ne!(state.focused_window(), Some(w1));
    assert!(!state.window(w1).expect("w1").maximized);

    // FocusWindow to tiled w2 exits maximize on w1.
    let _ = reduce(
        &mut state,
        Action::SetMaximized {
            id: w1,
            maximized: true,
        },
    );
    let _ = reduce(&mut state, Action::FocusWindow { id: w2 });
    assert_eq!(state.focused_window(), Some(w2));
    assert!(!state.window(w1).expect("w1").maximized);

    // WindowAdded while w2 is maximized exits maximize on w2 so w4 is visible.
    let _ = reduce(
        &mut state,
        Action::SetMaximized {
            id: w2,
            maximized: true,
        },
    );
    let w4 = state.allocate_window_id();
    let add_fx = reduce(&mut state, Action::WindowAdded { id: w4 });
    assert_eq!(state.focused_window(), Some(w4));
    assert!(!state.window(w2).expect("w2").maximized);
    assert!(add_fx.iter().any(|e| matches!(
        e,
        Effect::ConfigureWindow {
            id,
            maximized: false,
            ..
        } if *id == w2
    )));

    // Confirming a tiled window in overview exits maximize on another window.
    let _ = reduce(
        &mut state,
        Action::SetMaximized {
            id: w1,
            maximized: true,
        },
    );
    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::OverviewSelectWindow(w4));
    let _ = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        },
    );
    assert_eq!(state.focused_window(), Some(w4));
    assert!(!state.window(w1).expect("w1").maximized);

    // Unfloating a focused floating window while w1 is maximized exits maximize on w1.
    let _ = reduce(&mut state, Action::ToggleFloating { id: w4 });
    let _ = reduce(
        &mut state,
        Action::SetMaximized {
            id: w1,
            maximized: true,
        },
    );
    let _ = reduce(&mut state, Action::FocusWindow { id: w4 });
    assert!(
        state.window(w1).expect("w1").maximized,
        "floating w4 sits above maximized w1 without unmaximizing w1"
    );
    let _ = reduce(&mut state, Action::ToggleFocusedFloating);
    assert!(!state.window(w4).expect("w4").floating);
    assert!(
        !state.window(w1).expect("w1").maximized,
        "unfloating focused w4 into tiled layer must exit obstructing maximize on w1"
    );

    // Maximized floating window restores its pre_maximize_floating_rect when focus moves to tiled.
    let orig_float = Rect::new(220.0, 140.0, 640.0, 420.0);
    let _ = reduce(
        &mut state,
        Action::SetFloatingRect {
            id: w4,
            rect: orig_float,
        },
    );
    let _ = reduce(
        &mut state,
        Action::SetMaximized {
            id: w4,
            maximized: true,
        },
    );
    assert!(state.window(w4).expect("w4").maximized);
    let _ = reduce(&mut state, Action::FocusWindow { id: w1 });
    let w4_after = state.window(w4).expect("w4");
    assert!(!w4_after.maximized);
    assert_eq!(w4_after.floating_rect, Some(orig_float));
    assert_eq!(w4_after.desired_pose.rect, orig_float);

    // Window that is both fullscreen AND maximized exits both when focus moves to another tiled window.
    let _ = reduce(
        &mut state,
        Action::SetMaximized {
            id: w1,
            maximized: true,
        },
    );
    let _ = reduce(
        &mut state,
        Action::SetFullscreen {
            id: w1,
            fullscreen: true,
        },
    );
    assert!(state.window(w1).expect("w1").fullscreen);
    assert!(state.window(w1).expect("w1").maximized);
    let _ = reduce(&mut state, Action::FocusWindow { id: w2 });
    let w1_after = state.window(w1).expect("w1");
    assert!(!w1_after.fullscreen);
    assert!(
        !w1_after.maximized,
        "exiting fullscreen for tiled focus must also clear preserved maximized state"
    );
}

#[test]
fn two_maximized_windows_stacking_order_follows_focus_and_unmaximize_clears_peer() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });

    let _ = reduce(
        &mut state,
        Action::SetMaximized {
            id: w1,
            maximized: true,
        },
    );
    let _ = reduce(
        &mut state,
        Action::SetMaximized {
            id: w2,
            maximized: true,
        },
    );
    assert!(state.window(w1).expect("w1").maximized);
    assert!(state.window(w2).expect("w2").maximized);
    assert_eq!(state.focused_window(), Some(w2));
    assert_eq!(
        state.window(w2).expect("w2").desired_pose.z_index,
        FLOATING_BASE_Z - 1
    );
    assert!(
        state.window(w2).expect("w2").desired_pose.z_index
            > state.window(w1).expect("w1").desired_pose.z_index
    );
    assert_eq!(state.windows_back_to_front().last().map(|w| w.id), Some(w2));

    // FocusWindow(w1) raises w1 strictly above w2 while keeping both maximized.
    let _ = reduce(&mut state, Action::FocusWindow { id: w1 });
    assert_eq!(state.focused_window(), Some(w1));
    assert!(state.window(w1).expect("w1").maximized);
    assert!(state.window(w2).expect("w2").maximized);
    assert_eq!(
        state.window(w1).expect("w1").desired_pose.z_index,
        FLOATING_BASE_Z - 1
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

    // FocusDirection(Left) uses underlying tiled rects to navigate back to w1 and raise it.
    let _ = reduce(&mut state, Action::FocusDirection(Direction::Left));
    assert_eq!(state.focused_window(), Some(w1));
    assert!(
        state.window(w1).expect("w1").desired_pose.z_index
            > state.window(w2).expect("w2").desired_pose.z_index
    );
    assert_eq!(state.windows_back_to_front().last().map(|w| w.id), Some(w1));

    // Workspace switch round-trip preserves w1 focused and on top.
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    let _ = reduce(&mut state, Action::SwitchWorkspace(1));
    assert_eq!(state.focused_window(), Some(w1));
    assert_eq!(state.windows_back_to_front().last().map(|w| w.id), Some(w1));

    // ToggleMaximize on focused w1 must also clear w2's maximize so w1 is not hidden behind w2.
    let _ = reduce(&mut state, Action::ToggleMaximize);
    assert_eq!(state.focused_window(), Some(w1));
    assert!(!state.window(w1).expect("w1").maximized);
    assert!(
        !state.window(w2).expect("w2").maximized,
        "exiting maximize on focused w1 must not leave w2 maximized hiding w1"
    );
}

#[test]
fn closing_focused_maximized_or_floating_window_prefers_peer_maximized() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let w3 = state.allocate_window_id();
    for id in [w1, w2, w3] {
        let _ = reduce(&mut state, Action::WindowAdded { id });
    }

    let _ = reduce(
        &mut state,
        Action::SetMaximized {
            id: w1,
            maximized: true,
        },
    );
    let _ = reduce(
        &mut state,
        Action::SetMaximized {
            id: w3,
            maximized: true,
        },
    );
    assert_eq!(state.focused_window(), Some(w3));

    // Removing focused maximized w3 must focus peer maximized w1 and keep w1 maximized on top.
    let _ = reduce(&mut state, Action::WindowRemoved { id: w3 });
    assert_eq!(state.focused_window(), Some(w1));
    assert!(state.window(w1).expect("w1").maximized);
    assert_eq!(
        state.window(w1).expect("w1").desired_pose.z_index,
        FLOATING_BASE_Z - 1
    );

    // RelocateWindowToWorkspace restores maximized state & last_maximized_focus on active ws.
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    let p = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: p });
    let _ = reduce(&mut state, Action::SwitchWorkspace(1));
    assert_eq!(state.focused_window(), Some(w1));
    assert!(state.window(w1).expect("w1").maximized);
    assert_eq!(state.last_maximized_focus(1), Some(w1));

    let child = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: child });
    assert!(!state.window(w1).expect("w1").maximized);
    let _ = reduce(
        &mut state,
        Action::RelocateWindowToWorkspace {
            windows: vec![child],
            workspace: 2,
            restore_focus: Some(w1),
            restore_fullscreen: Vec::new(),
            restore_last_fullscreen_focus: None,
            restore_maximized: vec![w1],
            restore_last_maximized_focus: Some(w1),
        },
    );
    assert_eq!(state.window(child).expect("child").workspace, 2);
    assert_eq!(state.focused_window(), Some(w1));
    assert!(state.window(w1).expect("w1").maximized);
    assert_eq!(state.last_maximized_focus(1), Some(w1));
    assert_eq!(
        state.window(w1).expect("w1").desired_pose.z_index,
        FLOATING_BASE_Z - 1
    );
}
