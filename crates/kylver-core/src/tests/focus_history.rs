// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn focus_next_cycles_through_windows() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();

    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
    assert_eq!(state.focused_window(), Some(w2));

    let effects = reduce(&mut state, Action::FocusNext);
    assert_eq!(state.focused_window(), Some(w1));
    assert!(effects.contains(&Effect::SetKeyboardFocus { id: Some(w1) }));
}

fn three_tiles() -> (CompositorState, [WindowId; 3]) {
    desktop(Size::new(1280, 720))
}

#[test]
fn closing_windows_unwinds_the_full_focus_history() {
    let (mut state, [w1, w2, w3]) = three_tiles();
    let w4 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::FocusWindow { id: w1 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w4 });
    assert_eq!(state.focused_window(), Some(w4));

    let fx = reduce(&mut state, Action::WindowRemoved { id: w4 });
    assert_eq!(state.focused_window(), Some(w1));
    assert!(fx.contains(&Effect::SetKeyboardFocus { id: Some(w1) }));

    // Continuing to close unwinds the full MRU stack: 1 -> 3 -> 2 -> None.
    let _ = reduce(&mut state, Action::WindowRemoved { id: w1 });
    assert_eq!(state.focused_window(), Some(w3));
    let _ = reduce(&mut state, Action::WindowRemoved { id: w3 });
    assert_eq!(state.focused_window(), Some(w2));
    let _ = reduce(&mut state, Action::WindowRemoved { id: w2 });
    assert_eq!(state.focused_window(), None);
}

#[test]
fn last_explicit_focus_wins_over_creation_order() {
    let (mut state, [w1, w2, w3]) = three_tiles();
    let _ = reduce(&mut state, Action::FocusWindow { id: w2 });
    let _ = reduce(&mut state, Action::FocusWindow { id: w1 });

    let _ = reduce(&mut state, Action::WindowRemoved { id: w1 });
    assert_eq!(state.focused_window(), Some(w2));

    let _ = reduce(&mut state, Action::WindowRemoved { id: w2 });
    assert_eq!(state.focused_window(), Some(w3));
}

#[test]
fn closing_a_dialog_restores_tiled_focus_and_preserves_layer_switching() {
    let (mut state, [w1, w2, _]) = three_tiles();
    let w4 = state.allocate_window_id();
    let w5 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::FocusWindow { id: w1 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w4 });
    let _ = reduce(&mut state, Action::ToggleFloating { id: w4 });
    assert_eq!(state.focused_window(), Some(w4));

    let _ = reduce(&mut state, Action::WindowRemoved { id: w4 });
    assert_eq!(state.focused_window(), Some(w1));

    // Floating/tiling toggle still uses last_floating_focus / last_tiled_focus.
    let _ = reduce(&mut state, Action::WindowAdded { id: w5 });
    let _ = reduce(&mut state, Action::ToggleFloating { id: w5 });
    let _ = reduce(&mut state, Action::FocusWindow { id: w2 });
    let _ = reduce(&mut state, Action::SwitchFocusBetweenFloatingAndTiling);
    assert_eq!(state.focused_window(), Some(w5));
    let _ = reduce(&mut state, Action::SwitchFocusBetweenFloatingAndTiling);
    assert_eq!(state.focused_window(), Some(w2));
}

#[test]
fn moving_focused_window_workspace_switch_and_unlock_restore_mru_focus_history() {
    // Moving the focused window to another workspace returns source workspace focus to MRU.
    let (mut state, [w1, w2, _]) = three_tiles();
    let w4 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::FocusWindow { id: w1 });
    let _ = reduce(&mut state, Action::WindowAdded { id: w4 });
    assert_eq!(state.focused_window(), Some(w4));

    let _ = reduce(&mut state, Action::MoveFocusedToWorkspace(2));
    assert_eq!(state.window(w4).expect("w4").workspace, 2);
    assert_eq!(state.focused_window(), Some(w1));

    // Background removal of the previously focused window on an inactive workspace restores
    // the next MRU window when switching back.
    let _ = reduce(&mut state, Action::FocusWindow { id: w2 });
    let _ = reduce(&mut state, Action::FocusWindow { id: w1 });
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    let _ = reduce(&mut state, Action::WindowRemoved { id: w1 });
    let _ = reduce(&mut state, Action::SwitchWorkspace(1));
    assert_eq!(state.focused_window(), Some(w2));

    // Closing the pre-lock focused window while locked restores the MRU window on unlock.
    let w5 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w5 });
    assert_eq!(state.focused_window(), Some(w5));
    let _ = reduce(&mut state, Action::LockSession);
    let _ = reduce(&mut state, Action::WindowRemoved { id: w5 });
    let _ = reduce(&mut state, Action::SessionUnlocked);
    assert_eq!(state.focused_window(), Some(w2));
}
