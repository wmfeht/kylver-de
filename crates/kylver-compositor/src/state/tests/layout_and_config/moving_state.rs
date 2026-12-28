// SPDX-License-Identifier: MIT

use std::time::Duration;

use super::*;

#[test]
fn moving_drag_state_tracks_displaced_neighbor_and_ignores_resize_or_workspace_switch() {
    let (_display, mut state) = layout_state("kylver-moving-state-test", None, None);
    let w1 = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: w1 });
    let w2 = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: w2 });
    let mut now = state.last_tick;
    for _ in 0..120 {
        now += Duration::from_millis(16);
        state.tick_animations_at(now);
    }
    assert!(state.moving_drag_windows.is_empty());

    // Resize must never trigger Moving.
    state.dispatch(Action::BeginResize {
        window: w1,
        pointer: (500.0, 300.0),
        edges: None,
    });
    state.dispatch(Action::UpdateGrab {
        pointer: (600.0, 300.0),
    });
    now += Duration::from_millis(16);
    state.tick_animations_at(now);
    assert!(state.moving_drag_windows.is_empty());
    state.dispatch(Action::EndGrab);

    // Tiled move drag over neighbor marks neighbor Moving until settled after drop.
    state.dispatch(Action::BeginMove {
        window: w2,
        pointer: (960.0, 360.0),
    });
    state.dispatch(Action::UpdateGrab {
        pointer: (240.0, 360.0),
    });
    now += Duration::from_millis(16);
    state.tick_animations_at(now);
    assert!(state.moving_drag_windows.contains(&w1));
    assert!(!state.moving_drag_windows.contains(&w2));

    state.dispatch(Action::EndGrab);
    now += Duration::from_millis(16);
    state.tick_animations_at(now);
    assert!(state.moving_drag_windows.contains(&w1));

    for _ in 0..240 {
        now += Duration::from_millis(16);
        if !state.tick_animations_at(now) {
            break;
        }
    }
    assert!(state.moving_drag_windows.is_empty());

    // Workspace switch never marks windows Moving.
    state.dispatch(Action::SwitchWorkspace(2));
    now += Duration::from_millis(16);
    state.tick_animations_at(now);
    assert!(state.moving_drag_windows.is_empty());
}
