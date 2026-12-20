// SPDX-License-Identifier: MIT

use super::*;
use kylver_core::Direction;

fn assert_raised(desk: &Desktop<'_>, top: WindowId, below: WindowId, layout_id: &str) {
    assert_eq!(desk.state.focused_window(), Some(top), "{layout_id}");
    assert_drawn_above(desk, top, below, layout_id);
}

fn assert_drawn_above(desk: &Desktop<'_>, top: WindowId, below: WindowId, layout_id: &str) {
    assert!(
        desk.window(top).desired_pose.z_index > desk.window(below).desired_pose.z_index,
        "{layout_id}: {top:?} must stack strictly above {below:?}"
    );
    assert_eq!(
        desk.state.windows_back_to_front().last().map(|w| w.id),
        Some(top),
        "{layout_id}: {top:?} must draw on top"
    );
}

fn assert_focus_stacking(desk: &mut Desktop<'_>, w1: WindowId, w2: WindowId, layout_id: &str) {
    assert_raised(desk, w2, w1, layout_id);
    desk.apply(Action::FocusWindow { id: w1 });
    assert_raised(desk, w1, w2, layout_id);
    desk.apply(Action::FocusNext);
    assert_raised(desk, w2, w1, layout_id);
    desk.apply(Action::FocusDirection(Direction::Left));
    assert_raised(desk, w1, w2, layout_id);
}

#[test]
fn bundled_layouts_two_fullscreen_windows_stacking_follows_focus() {
    for layout_id in TILING {
        let mut layouts = Layouts::discover(None);
        let mut desk = layouts.desktop(layout_id, HD);
        let [w1, w2] = desk.add_windows();
        // Issue #90: SetFullscreen{1, true}, SetFullscreen{2, true}, FocusWindow{1},
        // FocusNext, FocusDirection(Left) across all three bundled layouts.
        desk.apply(Action::SetFullscreen {
            id: w1,
            fullscreen: true,
        });
        desk.apply(Action::SetFullscreen {
            id: w2,
            fullscreen: true,
        });
        assert!(desk.window(w1).fullscreen, "{layout_id}");
        assert!(desk.window(w2).fullscreen, "{layout_id}");

        assert_focus_stacking(&mut desk, w1, w2, layout_id);
    }
}

#[test]
fn bundled_layouts_two_maximized_windows_stacking_follows_focus() {
    for layout_id in TILING {
        let mut layouts = Layouts::discover(None);
        let mut desk = layouts.desktop(layout_id, HD);
        let [w1, w2] = desk.add_windows();
        desk.apply(Action::SetMaximized {
            id: w1,
            maximized: true,
        });
        desk.apply(Action::SetMaximized {
            id: w2,
            maximized: true,
        });
        assert!(desk.window(w1).maximized, "{layout_id}");
        assert!(desk.window(w2).maximized, "{layout_id}");

        assert_focus_stacking(&mut desk, w1, w2, layout_id);
    }
}

#[test]
fn bundled_layouts_fullscreen_focus_cycling_direction_and_new_windows_exit_fullscreen() {
    for layout_id in TILING {
        let mut layouts = Layouts::discover(None);
        let mut desk = layouts.desktop(layout_id, HD);
        let [w1, w2, w3] = desk.add_windows();
        // Issue #79: SetFullscreen{3, true} -> FocusNext twice must exit fullscreen so w1/w2
        // never receive keyboard focus while hidden behind w3.
        desk.apply(Action::SetFullscreen {
            id: w3,
            fullscreen: true,
        });
        assert!(desk.window(w3).fullscreen, "{layout_id}");
        assert_eq!(desk.state.focused_window(), Some(w3), "{layout_id}");

        let next1_fx = desk.apply(Action::FocusNext);
        assert_eq!(desk.state.focused_window(), Some(w1), "{layout_id}");
        assert!(
            !desk.window(w3).fullscreen,
            "{layout_id}: FocusNext must exit fullscreen on w3"
        );
        assert!(
            next1_fx.iter().any(|e| matches!(
                e,
                Effect::ConfigureWindow {
                    id,
                    fullscreen: false,
                    ..
                } if *id == w3
            )),
            "{layout_id}: FocusNext must emit ConfigureWindow(fullscreen=false) for w3"
        );
        desk.apply(Action::FocusNext);
        assert_eq!(desk.state.focused_window(), Some(w2), "{layout_id}");
        assert!(!desk.state.has_active_fullscreen(), "{layout_id}");

        // FocusDirection(Left) from fullscreen w3 must exit fullscreen in master, dwindle, and scroll.
        desk.apply(Action::SetFullscreen {
            id: w3,
            fullscreen: true,
        });
        desk.apply(Action::FocusDirection(Direction::Left));
        assert_ne!(
            desk.state.focused_window(),
            Some(w3),
            "{layout_id}: FocusDirection(Left) from w3 should move focus"
        );
        assert!(
            !desk.window(w3).fullscreen,
            "{layout_id}: FocusDirection must exit fullscreen on w3"
        );

        // WindowAdded{4} during fullscreen must exit fullscreen so w4 is visible both tiled and floating.
        desk.apply(Action::SetFullscreen {
            id: w3,
            fullscreen: true,
        });
        let [w4] = desk.add_windows();
        assert_eq!(desk.state.focused_window(), Some(w4), "{layout_id}");
        assert!(
            !desk.window(w3).fullscreen,
            "{layout_id}: WindowAdded must exit fullscreen on w3"
        );

        desk.apply(Action::ToggleFloating { id: w4 });
        assert!(desk.window(w4).floating, "{layout_id}");
        assert_eq!(
            desk.state.windows_back_to_front().last().map(|w| w.id),
            Some(w4),
            "{layout_id}: floated w4 must stack on top"
        );
    }
}

#[test]
fn bundled_layouts_maximized_focus_cycling_direction_and_new_windows_visibility() {
    for layout_id in TILING {
        let mut layouts = Layouts::discover(None);
        let mut desk = layouts.desktop(layout_id, Size::new(1600, 900));
        let [w1, _, w3] = desk.add_windows();
        assert_maximized_focus_changes(&mut desk, w1, w3, layout_id);
        assert_new_window_visibility(&mut desk, w3, layout_id);
    }
    assert_floating_maximized_stack();
}

fn assert_maximized_focus_changes(
    desk: &mut Desktop<'_>,
    w1: WindowId,
    w3: WindowId,
    layout_id: &str,
) {
    // Maximize w3; FocusNext must move focus to w1 and unmaximize w3.
    desk.apply(Action::SetMaximized {
        id: w3,
        maximized: true,
    });
    assert!(desk.window(w3).maximized, "{layout_id}");
    assert_eq!(desk.state.focused_window(), Some(w3), "{layout_id}");

    let next_fx = desk.apply(Action::FocusNext);
    assert_eq!(desk.state.focused_window(), Some(w1), "{layout_id}");
    assert!(
        !desk.window(w3).maximized,
        "{layout_id}: FocusNext must unmaximize obstructing w3"
    );
    assert!(
        next_fx.iter().any(|e| matches!(
            e,
            Effect::ConfigureWindow {
                id,
                maximized: false,
                ..
            } if *id == w3
        )),
        "{layout_id}: FocusNext must emit ConfigureWindow(maximized=false) for w3"
    );

    // Maximize w3 again; FocusPrev must unmaximize w3.
    desk.apply(Action::SetMaximized {
        id: w3,
        maximized: true,
    });
    desk.apply(Action::FocusPrev);
    assert_ne!(desk.state.focused_window(), Some(w3), "{layout_id}");
    assert!(
        !desk.window(w3).maximized,
        "{layout_id}: FocusPrev must unmaximize obstructing w3"
    );

    // Maximize w3 again; FocusDirection(Left) must move focus and unmaximize w3.
    desk.apply(Action::SetMaximized {
        id: w3,
        maximized: true,
    });
    desk.apply(Action::FocusDirection(Direction::Left));
    assert_ne!(
        desk.state.focused_window(),
        Some(w3),
        "{layout_id}: FocusDirection(Left) from w3 should move focus"
    );
    assert!(
        !desk.window(w3).maximized,
        "{layout_id}: FocusDirection must unmaximize obstructing w3"
    );
}

fn assert_new_window_visibility(desk: &mut Desktop<'_>, w3: WindowId, layout_id: &str) {
    // Maximize w3 again; WindowAdded(w4) must unmaximize w3 so w4 is visible.
    desk.apply(Action::SetMaximized {
        id: w3,
        maximized: true,
    });
    let [w4] = desk.add_windows();
    assert_eq!(desk.state.focused_window(), Some(w4), "{layout_id}");
    assert!(
        !desk.window(w3).maximized,
        "{layout_id}: WindowAdded must unmaximize obstructing w3"
    );

    // Floating window w4 focused over maximized w3 keeps w3 maximized and sits on top!
    desk.apply(Action::ToggleFloating { id: w4 });
    desk.apply(Action::SetMaximized {
        id: w3,
        maximized: true,
    });
    desk.apply(Action::FocusWindow { id: w4 });
    assert_eq!(desk.state.focused_window(), Some(w4), "{layout_id}");
    assert!(
        desk.window(w3).maximized,
        "{layout_id}: focusing floating w4 must keep w3 maximized"
    );

    assert_drawn_above(desk, w4, w3, layout_id);
}

fn assert_floating_maximized_stack() {
    // In `kylver.floating`, adding/focusing windows keeps maximized windows maximized and
    // raises the focused window strictly above them via MRU z-order.

    let mut layouts = Layouts::discover(None);
    let mut desk = layouts.desktop(DEFAULT_FLOATING_LAYOUT_ID, Size::new(1600, 900));
    let f1 = desk.state.allocate_window_id();
    let f2 = desk.state.allocate_window_id();
    desk.apply(Action::WindowAdded { id: f1 });
    desk.apply(Action::SetMaximized {
        id: f1,
        maximized: true,
    });
    desk.apply(Action::WindowAdded { id: f2 });
    assert_eq!(desk.state.focused_window(), Some(f2));
    assert!(
        desk.window(f1).maximized,
        "floating layout must keep f1 maximized when f2 opens"
    );

    assert_drawn_above(&desk, f2, f1, DEFAULT_FLOATING_LAYOUT_ID);
    desk.apply(Action::FocusNext);
    assert_eq!(desk.state.focused_window(), Some(f1));
    assert!(desk.window(f1).maximized);
    assert_eq!(
        desk.state.windows_back_to_front().last().map(|w| w.id),
        Some(f1)
    );

    desk.apply(Action::FocusNext);
    assert_eq!(desk.state.focused_window(), Some(f2));
    assert!(desk.window(f1).maximized);
    assert_eq!(
        desk.state.windows_back_to_front().last().map(|w| w.id),
        Some(f2)
    );
}
