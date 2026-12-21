// SPDX-License-Identifier: MIT

use super::*;

fn tiled_workspace() -> (CompositorState, [WindowId; 3]) {
    desktop(Size::new(1600, 900))
}

#[test]
fn focus_navigation_unmaximizes_obstructing_tile() {
    let (mut state, [w1, w2, w3]) = tiled_workspace();
    let _ = maximize_window(&mut state, w3);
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
    let _ = maximize_window(&mut state, w1);
    assert!(state.window(w1).expect("w1").maximized);
    let _ = reduce(&mut state, Action::FocusPrev);
    assert_eq!(state.focused_window(), Some(w3));
    assert!(!state.window(w1).expect("w1").maximized);

    // FocusDirection from maximized w1 (master slot on left) to right stack exits maximize.
    let _ = maximize_window(&mut state, w1);
    let _ = reduce(&mut state, Action::FocusDirection(Direction::Right));
    assert_ne!(state.focused_window(), Some(w1));
    assert!(!state.window(w1).expect("w1").maximized);

    // FocusWindow to tiled w2 exits maximize on w1.
    let _ = maximize_window(&mut state, w1);
    let _ = reduce(&mut state, Action::FocusWindow { id: w2 });
    assert_eq!(state.focused_window(), Some(w2));
    assert!(!state.window(w1).expect("w1").maximized);
}

#[test]
fn mapping_or_confirming_another_tile_exits_maximize() {
    let (mut state, [w1, w2, _]) = tiled_workspace();
    let _ = maximize_window(&mut state, w2);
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
    let _ = maximize_window(&mut state, w1);
    let _ = select_in_overview(&mut state, w4, CloseOverviewMode::Confirm);
    assert_eq!(state.focused_window(), Some(w4));
    assert!(!state.window(w1).expect("w1").maximized);
}

#[test]
fn floating_focus_preserves_maximized_tile_until_return_to_tiling() {
    let (mut state, [w1, _, _, w4]) = desktop(Size::new(1600, 900));
    let _ = reduce(&mut state, Action::ToggleFloating { id: w4 });
    let _ = maximize_window(&mut state, w1);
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
    let _ = maximize_window(&mut state, w4);
    assert!(state.window(w4).expect("w4").maximized);
    let _ = reduce(&mut state, Action::FocusWindow { id: w1 });
    let w4_after = state.window(w4).expect("w4");
    assert!(!w4_after.maximized);
    assert_eq!(w4_after.floating_rect, Some(orig_float));
    assert_eq!(w4_after.desired_pose.rect, orig_float);
}

#[test]
fn focusing_tile_behind_fullscreen_clears_preserved_maximize() {
    let (mut state, [w1, w2, _]) = tiled_workspace();
    let _ = maximize_window(&mut state, w1);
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

fn assert_maximized_focus(state: &CompositorState, id: WindowId) {
    assert_eq!(state.focused_window(), Some(id));
    let win = state.window(id).expect("maximized");
    assert!(win.maximized);
    assert_eq!(win.desired_pose.z_index, FLOATING_BASE_Z - 1);
}

#[test]
fn closing_maximized_window_prefers_maximized_peer_and_relocation_restores_it() {
    let (mut state, [w1, _, w3]) = desktop(Size::new(1280, 720));
    let _ = maximize_window(&mut state, w1);
    let _ = maximize_window(&mut state, w3);
    assert_eq!(state.focused_window(), Some(w3));

    // Removing focused maximized w3 must focus peer maximized w1 and keep w1 maximized on top.
    let _ = reduce(&mut state, Action::WindowRemoved { id: w3 });
    assert_maximized_focus(&state, w1);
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
            output: None,
            workspace: 2,
            restore_focus: Some(w1),
            restore_fullscreen: Vec::new().into_boxed_slice(),
            restore_last_fullscreen_focus: None,
            restore_maximized: vec![w1].into_boxed_slice(),
            restore_last_maximized_focus: Some(w1),
        },
    );
    assert_eq!(state.window(child).expect("child").workspace, 2);
    assert_maximized_focus(&state, w1);
    assert_eq!(state.last_maximized_focus(1), Some(w1));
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
fn maximize_uses_owning_output_usable_rect_in_multi_output_setup() {
    let mut state = CompositorState::new(Size::new(1920, 1080));
    let secondary = OutputCoreState {
        id: OutputId(2),
        name: "DP-2".to_owned(),
        logical_rect: Rect::new(1920.0, 0.0, 2560.0, 1440.0),
        scale_120: 120,
        transform: 0,
        insets: OutputInsets::new(36, 0, 0, 0),
        active_workspace: 2,
        prev_workspace: 2,
        mirror_of: None,
        enabled: true,
    };
    let _ = reduce(&mut state, Action::OutputAdded(secondary));
    let _ = reduce(&mut state, Action::FocusOutput { id: OutputId(2) });

    let w_sec = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w_sec });
    let _ = maximize_window(&mut state, w_sec);
    assert_eq!(
        state.window(w_sec).expect("w_sec").desired_pose.rect,
        Rect::new(1920.0, 36.0, 2560.0, 1404.0)
    );
}

#[test]
fn floating_layout_preserves_maximize_until_switch_to_tiling() {
    let mut float_state = CompositorState::new(Size::new(1600, 900));
    let _ = reduce(
        &mut float_state,
        Action::SetAvailableLayouts {
            layouts: vec![DEFAULT_LAYOUT_ID.to_owned(), FLOATING_LAYOUT_ID.to_owned()],
            default_layout: FLOATING_LAYOUT_ID.to_owned(),
        },
    );
    let fa = float_state.allocate_window_id();
    let fb = float_state.allocate_window_id();
    let _ = reduce(&mut float_state, Action::WindowAdded { id: fa });
    let _ = maximize_window(&mut float_state, fa);
    let _ = reduce(&mut float_state, Action::WindowAdded { id: fb });
    assert_eq!(float_state.focused_window(), Some(fb));
    assert!(
        float_state.window(fa).expect("fa").maximized,
        "floating layout must preserve maximized state when another window opens"
    );

    let _ = reduce(
        &mut float_state,
        Action::SetWorkspaceLayout(DEFAULT_LAYOUT_ID.to_owned()),
    );
    assert_eq!(float_state.focused_window(), Some(fb));
    assert!(
        !float_state.window(fa).expect("fa").maximized,
        "switching from floating to tiling layout must unmaximize unfocused fa covering focused fb"
    );
}
