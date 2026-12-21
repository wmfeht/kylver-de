// SPDX-License-Identifier: MIT

use super::*;

fn fullscreen_stack() -> (CompositorState, [WindowId; 3]) {
    let (mut state, ids @ [_, _, w3]) = desktop(Size::new(1280, 720));
    let _ = reduce(
        &mut state,
        Action::SetFullscreen {
            id: w3,
            fullscreen: true,
        },
    );
    assert!(state.window(w3).expect("w3").fullscreen);
    assert_eq!(state.focused_window(), Some(w3));
    (state, ids)
}

fn assert_exited_fullscreen(state: &CompositorState, window: WindowId, effects: &[Effect]) {
    assert!(
        !state
            .window(window)
            .expect("previous fullscreen")
            .fullscreen
    );
    assert!(effects.iter().any(|e| matches!(
        e,
        Effect::ConfigureWindow {
            id,
            fullscreen: false,
            ..
        } if *id == window
    )));
}

#[test]
fn focus_next_reveals_both_tiles_behind_fullscreen() {
    let (mut state, [w1, w2, w3]) = fullscreen_stack();
    // Issue #79 repro: w3 fullscreen, then FocusNext twice -> w3 must exit fullscreen so w1
    // and w2 are never focused behind a z=500 fullscreen window.
    let next1_fx = reduce(&mut state, Action::FocusNext);
    assert_eq!(state.focused_window(), Some(w1));
    assert_exited_fullscreen(&state, w3, &next1_fx);
    assert!(
        state.window(w1).expect("w1").desired_pose.z_index < FULLSCREEN_Z
            && state.window(w3).expect("w3").desired_pose.z_index < FULLSCREEN_Z
    );

    let _ = reduce(&mut state, Action::FocusNext);
    assert_eq!(state.focused_window(), Some(w2));
    assert!(!state.has_active_fullscreen());
}

#[test]
fn focusing_hidden_tiles_exits_fullscreen() {
    let (mut state, [w1, w2, w3]) = fullscreen_stack();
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
    assert_exited_fullscreen(&state, w3, &dir_fx);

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
}

#[test]
fn mapping_a_new_window_exits_fullscreen_and_allows_raising_it() {
    let (mut state, [w1, _, w3]) = fullscreen_stack();
    let w4 = state.allocate_window_id();
    let add_fx = reduce(&mut state, Action::WindowAdded { id: w4 });
    assert_eq!(state.focused_window(), Some(w4));
    assert_exited_fullscreen(&state, w3, &add_fx);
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

fn assert_fullscreen_focus(state: &CompositorState, top: WindowId) {
    let front = state.window(top).expect("top");
    assert!(front.fullscreen);
    assert_eq!(state.focused_window(), Some(top));
    assert_eq!(front.desired_pose.z_index, FULLSCREEN_Z);
    let stack = state.windows_back_to_front();
    assert_eq!(stack.last().map(|w| w.id), Some(top));
}

fn assert_top_fullscreen(state: &CompositorState, top: WindowId, peer: WindowId) {
    assert_fullscreen_focus(state, top);
    let behind = state.window(peer).expect("peer");
    assert!(behind.fullscreen);
    assert!(behind.desired_pose.z_index < FULLSCREEN_Z);
}

#[test]
fn two_fullscreen_windows_stacking_order_follows_focus() {
    let (mut state, [w1, w2]) = desktop(Size::new(1280, 720));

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
    assert_top_fullscreen(&state, w2, w1);

    // FocusWindow(w1) raises w1 strictly above w2 (even though w1.id < w2.id) while keeping
    // both windows fullscreen.
    let _ = reduce(&mut state, Action::FocusWindow { id: w1 });
    assert_top_fullscreen(&state, w1, w2);

    // FocusNext cycles to w2 and raises w2 strictly above w1.
    let _ = reduce(&mut state, Action::FocusNext);
    assert_top_fullscreen(&state, w2, w1);

    // FocusDirection(Left) navigates back to w1 (using underlying tiled rects) and raises w1.
    let _ = reduce(&mut state, Action::FocusDirection(Direction::Left));
    assert_top_fullscreen(&state, w1, w2);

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
    let (mut state, [w1, w2, w3]) = desktop(Size::new(1280, 720));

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
    assert_top_fullscreen(&state, w3, w1);
    assert!(!state.window(w2).expect("w2").fullscreen);

    // Removing focused fullscreen w3 must focus peer fullscreen w1 (not w2) and keep w1
    // fullscreen at FULLSCREEN_Z.
    let _ = reduce(&mut state, Action::WindowRemoved { id: w3 });
    assert_fullscreen_focus(&state, w1);
}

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

#[test]
fn closing_window_respects_layout_focus_override_and_peer_fullscreen_preference() {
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
}

#[test]
fn closing_fullscreen_prefers_most_recent_peer_over_creation_order() {
    let (mut fs_state, [f1, f2, f3]) = desktop(Size::new(1280, 720));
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

fn workspace_with_previous_focus() -> (CompositorState, [WindowId; 2]) {
    let mut state = CompositorState::new(Size::new(1600, 900));
    let p = state.allocate_window_id();
    let w2a = state.allocate_window_id();
    let w2b = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: p });
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    let _ = reduce(&mut state, Action::WindowAdded { id: w2a });
    let _ = reduce(&mut state, Action::WindowAdded { id: w2b });
    let _ = reduce(&mut state, Action::FocusWindow { id: w2a });
    assert_eq!(state.focused_window(), Some(w2a));
    (state, [w2a, w2b])
}

#[test]
fn relocating_child_restores_exact_focus_and_allows_silent_off_workspace_floating() {
    let (mut state, [w2a, _]) = workspace_with_previous_focus();
    let child = state.allocate_window_id();
    // Simulate new_toplevel adding child to active ws 2, then relocating to ws 1.
    let _ = reduce(&mut state, Action::WindowAdded { id: child });
    assert_eq!(state.focused_window(), Some(child));

    let effects = reduce(
        &mut state,
        Action::RelocateWindowToWorkspace {
            windows: vec![child],
            output: None,
            workspace: 1,
            restore_focus: Some(w2a),
            restore_fullscreen: Vec::new().into_boxed_slice(),
            restore_last_fullscreen_focus: None,
            restore_maximized: Vec::new().into_boxed_slice(),
            restore_last_maximized_focus: None,
        },
    );
    let moved = state.window(child).expect("child");
    assert_eq!((moved.workspace, moved.activated), (1, false));
    assert_eq!(
        state.focused_window(),
        Some(w2a),
        "relocating child must restore exact previously focused window w2a, not last window w2b"
    );
    assert!(effects.contains(&Effect::SetKeyboardFocus { id: Some(w2a) }));

    // SetFloatingRect on inactive workspace 1 updates floating state silently without
    // emitting active-workspace effects.
    let float_effects = reduce(
        &mut state,
        Action::SetFloatingRect {
            id: child,
            rect: Rect::new(200.0, 150.0, 480.0, 320.0),
        },
    );
    assert!(float_effects.is_empty());
    let floated = state.window(child).expect("child");
    assert!(floated.floating);
    assert_eq!(
        floated.floating_rect,
        Some(Rect::new(200.0, 150.0, 480.0, 320.0))
    );
    assert_eq!(state.focused_window(), Some(w2a));
}

#[test]
fn relocating_transient_restores_fullscreen_until_owner_moves() {
    let (mut state, [w2a, _]) = workspace_with_previous_focus();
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
            output: None,
            workspace: 1,
            restore_focus: Some(w2a),
            restore_fullscreen: vec![w2a].into_boxed_slice(),
            restore_last_fullscreen_focus: Some(w2a),
            restore_maximized: Vec::new().into_boxed_slice(),
            restore_last_maximized_focus: None,
        },
    );
    assert_eq!(state.window(fs_child).expect("fs_child").workspace, 1);
    assert_fullscreen_focus(&state, w2a);
    assert_eq!(state.last_fullscreen_focus(2), Some(w2a));

    // Moving a fullscreen window off ws 2 clears stale last_fullscreen_focus[2].
    let _ = reduce(
        &mut state,
        Action::MoveWindowsToWorkspace {
            windows: vec![w2a],
            workspace: 3,
        },
    );
    assert_eq!(state.last_fullscreen_focus(2), None);
}

#[test]
fn relocating_child_while_locked_cannot_grant_focus() {
    let (mut state, [w2a, w2b]) = workspace_with_previous_focus();
    let _ = reduce(
        &mut state,
        Action::MoveWindowsToWorkspace {
            windows: vec![w2a],
            workspace: 3,
        },
    );
    let _ = reduce(&mut state, Action::LockSession);
    let locked_child = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: locked_child });
    let _ = reduce(
        &mut state,
        Action::RelocateWindowToWorkspace {
            windows: vec![locked_child],
            output: None,
            workspace: 1,
            restore_focus: Some(w2b),
            restore_fullscreen: Vec::new().into_boxed_slice(),
            restore_last_fullscreen_focus: None,
            restore_maximized: Vec::new().into_boxed_slice(),
            restore_last_maximized_focus: None,
        },
    );
    assert_eq!(
        state.window(locked_child).expect("locked_child").workspace,
        1
    );
    assert_eq!(state.focused_window(), None);
}
