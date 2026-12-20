// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn bundled_layouts_close_restores_mru_focus_and_respects_scroll_override() {
    let mut layouts = Layouts::discover(None);
    for layout_id in TILING {
        close_new_tile(layouts.fresh_workspace(layout_id, HD), layout_id);
        close_focused_tile(layouts.fresh_workspace(layout_id, HD), layout_id);
        close_floating_dialog(layouts.fresh_workspace(layout_id, HD), layout_id);
        close_fullscreen_peer(layouts.fresh_workspace(layout_id, HD), layout_id);
        switch_floating_focus(layouts.fresh_workspace(layout_id, HD), layout_id);
    }
}

fn close_new_tile(mut desk: Desktop<'_>, layout_id: &str) {
    let [w1, w2, _w3] = desk.add_windows();
    let w4 = desk.state.allocate_window_id();
    desk.apply(Action::FocusWindow { id: w1 });
    desk.apply(Action::WindowAdded { id: w4 });
    desk.apply(Action::WindowRemoved { id: w4 });
    let expected = if layout_id == DEFAULT_SCROLL_LAYOUT_ID {
        w2
    } else {
        w1
    };
    assert_eq!(
        desk.state.focused_window(),
        Some(expected),
        "{layout_id}: focus after closing w4"
    );
}

fn close_focused_tile(mut desk: Desktop<'_>, layout_id: &str) {
    let [w1, w2, _w3] = desk.add_windows();
    desk.apply(Action::FocusWindow { id: w2 });
    desk.apply(Action::FocusWindow { id: w1 });
    desk.apply(Action::WindowRemoved { id: w1 });
    assert_eq!(
        desk.state.focused_window(),
        Some(w2),
        "{layout_id}: focus after closing w1"
    );
}

fn close_floating_dialog(mut desk: Desktop<'_>, layout_id: &str) {
    let [w1, _w2, _w3] = desk.add_windows();
    let w4 = desk.state.allocate_window_id();
    desk.apply(Action::FocusWindow { id: w1 });
    desk.apply(Action::WindowAdded { id: w4 });
    desk.apply(Action::ToggleFloating { id: w4 });
    desk.apply(Action::WindowRemoved { id: w4 });
    assert_eq!(
        desk.state.focused_window(),
        Some(w1),
        "{layout_id}: focus after closing floated transient dialog w4"
    );
}

fn close_fullscreen_peer(mut desk: Desktop<'_>, layout_id: &str) {
    let [w1, _w2, w3] = desk.add_windows();
    desk.apply(Action::SetFullscreen {
        id: w1,
        fullscreen: true,
    });
    desk.apply(Action::SetFullscreen {
        id: w3,
        fullscreen: true,
    });
    desk.apply(Action::WindowRemoved { id: w3 });
    assert_eq!(
        desk.state.focused_window(),
        Some(w1),
        "{layout_id}: closing focused fullscreen w3 must focus peer fullscreen w1"
    );
    assert!(
        desk.window(w1).fullscreen,
        "{layout_id}: peer fullscreen w1 must remain fullscreen"
    );
}

fn switch_floating_focus(mut desk: Desktop<'_>, layout_id: &str) {
    let [w1, w2, _w3] = desk.add_windows();
    desk.apply(Action::ToggleFloating { id: w2 });
    desk.apply(Action::FocusWindow { id: w1 });
    desk.apply(Action::SwitchFocusBetweenFloatingAndTiling);
    assert_eq!(desk.state.focused_window(), Some(w2), "{layout_id}");
    desk.apply(Action::SwitchFocusBetweenFloatingAndTiling);
    assert_eq!(desk.state.focused_window(), Some(w1), "{layout_id}");
}
