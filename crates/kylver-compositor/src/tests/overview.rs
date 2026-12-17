// SPDX-License-Identifier: MIT

use kylver_core::{Action, KeyChord, KeyModifiers, WindowId};
use smithay::{backend::input::KeyState, input::keyboard::Keycode};

use super::{add_named_window, settle, test_state};
use crate::state::KylverState;

const EV_ESC: u32 = 1;
const EV_1: u32 = 2;
const EV_2: u32 = 3;
const EV_BACKSPACE: u32 = 14;
const EV_W: u32 = 17;
const EV_E: u32 = 18;
const EV_U: u32 = 22;
const EV_O: u32 = 24;
const EV_P: u32 = 25;
const EV_ENTER: u32 = 28;
const EV_LEFTCTRL: u32 = 29;
const EV_S: u32 = 31;
const EV_D: u32 = 32;
const EV_H: u32 = 35;
const EV_L: u32 = 38;
const EV_Z: u32 = 44;
const EV_C: u32 = 46;
const EV_N: u32 = 49;
const EV_SPACE: u32 = 57;
const EV_LEFTMETA: u32 = 125;

fn press(state: &mut KylverState, evdev: u32, t: u32) {
    state.handle_key_event(Keycode::new(evdev + 8), KeyState::Pressed, t);
    state.handle_key_event(Keycode::new(evdev + 8), KeyState::Released, t + 1);
}

fn press_mod(state: &mut KylverState, modifier: u32, evdev: u32, t: u32) {
    state.handle_key_event(Keycode::new(modifier + 8), KeyState::Pressed, t);
    press(state, evdev, t + 1);
    state.handle_key_event(Keycode::new(modifier + 8), KeyState::Released, t + 3);
}

fn type_query(state: &mut KylverState, keys: &[u32], start: u32) {
    for (idx, &ev) in keys.iter().enumerate() {
        press(state, ev, start + idx as u32 * 5);
    }
}

#[test]
fn overview_xkb_type_to_filter_two_stage_escape_and_hit_testing() {
    let (_display, mut state) = test_state("kylver-overview-filter-xkb-test");
    let windows = std::array::from_fn(|_| state.core.allocate_window_id());
    let [w_firefox, w_code, w_term] = windows;
    add_named_window(
        &mut state,
        w_firefox,
        "org.mozilla.firefox",
        "Firefox Browser".to_owned(),
    );
    add_named_window(
        &mut state,
        w_code,
        "code-oss",
        "kylver-de — Code".to_owned(),
    );
    add_named_window(
        &mut state,
        w_term,
        "com.mitchellh.ghostty",
        "Ghostty Terminal".to_owned(),
    );

    state.dispatch(Action::OpenOverview);
    assert!(state.core.is_overview_active());
    assert_eq!(state.core.overview().items, vec![w_firefox, w_code, w_term]);
    assert_eq!(state.core.overview().selected, Some(w_term));

    let firefox_center = check_card_hit(&mut state, w_firefox, "firefox pose");
    navigate_without_typing(&mut state, windows);
    filter_and_check_hits(&mut state, w_code, firefox_center);
    edit_and_clear_query(&mut state, windows);
    cancel_empty_results(&mut state, windows);
    reopen_and_switch_workspaces(&mut state, w_firefox);
    select_and_confirm_code(&mut state, w_firefox, w_code);
}

fn check_card_hit(state: &mut KylverState, id: WindowId, label: &str) -> (f32, f32) {
    // Settle the card so it has non-zero opacity for hit-testing.
    settle(state, 80);
    let rect = state.visual_pose(id).expect(label).rect;
    let cx = rect.x + rect.width * 0.5;
    let cy = rect.y + rect.height * 0.5;
    assert_eq!(state.overview_window_at(cx, cy), Some(id));
    (cx, cy)
}

fn navigate_without_typing(state: &mut KylverState, [w_firefox, w_code, w_term]: [WindowId; 3]) {
    // Space when filter_query is empty must be swallowed (no exit, no leading space).
    press(state, EV_SPACE, 100);
    assert!(state.core.is_overview_active());
    assert!(state.core.overview().filter_query.is_empty());

    // Ctrl+H / Ctrl+L / Ctrl+P / Ctrl+N / Ctrl+1 navigate cards without typing into filter.
    press_mod(state, EV_LEFTCTRL, EV_H, 110);
    assert_eq!(state.core.overview().selected, Some(w_code));
    press_mod(state, EV_LEFTCTRL, EV_P, 120);
    assert_eq!(state.core.overview().selected, Some(w_firefox));
    press_mod(state, EV_LEFTCTRL, EV_L, 130);
    assert_eq!(state.core.overview().selected, Some(w_code));
    press_mod(state, EV_LEFTCTRL, EV_N, 140);
    assert_eq!(state.core.overview().selected, Some(w_term));
    press_mod(state, EV_LEFTCTRL, EV_1, 150);
    assert_eq!(state.core.overview().selected, Some(w_firefox));
    assert!(state.core.overview().filter_query.is_empty());
}

fn filter_and_check_hits(
    state: &mut KylverState,
    w_code: WindowId,
    (firefox_cx, firefox_cy): (f32, f32),
) {
    type_query(
        state,
        &[EV_C, EV_O, EV_D, EV_E, EV_SPACE, EV_O, EV_S, EV_S],
        200,
    );
    assert_eq!(state.core.overview().filter_query, "code oss");
    assert_eq!(state.core.overview().items, vec![w_code]);
    assert_eq!(state.core.overview().selected, Some(w_code));

    // The old card must stop accepting hits even before its fade-out finishes.
    assert_eq!(
        state.overview_window_at(firefox_cx, firefox_cy),
        None,
        "filtered-out window must never be hit-testable in overview_window_at"
    );
    check_card_hit(state, w_code, "code pose");
}

fn edit_and_clear_query(state: &mut KylverState, [w_firefox, w_code, w_term]: [WindowId; 3]) {
    // BackSpace pops one char; Ctrl+W pops the trailing word; Ctrl+U clears the query.
    press(state, EV_BACKSPACE, 300);
    assert_eq!(state.core.overview().filter_query, "code os");
    press_mod(state, EV_LEFTCTRL, EV_W, 310);
    assert_eq!(state.core.overview().filter_query, "code ");
    press_mod(state, EV_LEFTCTRL, EV_U, 320);
    assert!(state.core.overview().filter_query.is_empty());
    assert_eq!(state.core.overview().items, vec![w_firefox, w_code, w_term]);
}

fn cancel_empty_results(state: &mut KylverState, [w_firefox, w_code, w_term]: [WindowId; 3]) {
    type_query(state, &[EV_Z, EV_Z, EV_Z], 350);
    assert_eq!(state.core.overview().filter_query, "zzz");
    assert!(state.core.overview().items.is_empty());
    assert_eq!(state.core.overview().selected, None);
    press(state, EV_ENTER, 370);
    assert!(
        state.core.is_overview_active(),
        "Return with 0 matches must stay in overview"
    );

    // Two-stage Escape: first Escape clears filter while staying in overview; second cancels!
    press(state, EV_ESC, 380);
    assert!(state.core.is_overview_active());
    assert!(state.core.overview().filter_query.is_empty());
    assert_eq!(state.core.overview().items, vec![w_firefox, w_code, w_term]);

    press(state, EV_ESC, 390);
    assert!(!state.core.is_overview_active());
    assert_eq!(state.core.focused_window(), Some(w_term));
}

fn reopen_and_switch_workspaces(state: &mut KylverState, w_firefox: WindowId) {
    state.dispatch(Action::OpenOverview);
    for key in ["f", "i"] {
        assert!(state.trigger_key_chord(&KeyChord::new(KeyModifiers::default(), key)));
    }
    assert_eq!(state.core.overview().filter_query, "fi");
    assert_eq!(state.core.overview().items, vec![w_firefox]);

    // Mod+2 clears the active filter while staying in overview.
    press_mod(state, EV_LEFTMETA, EV_2, 410);
    assert!(state.core.is_overview_active());
    assert_eq!(state.core.active_workspace(), 2);
    assert!(state.core.overview().filter_query.is_empty());

    // Mod+1 returns to WS 1 while staying in overview.
    press_mod(state, EV_LEFTMETA, EV_1, 420);
    assert_eq!(state.core.active_workspace(), 1);
}

fn select_and_confirm_code(state: &mut KylverState, w_firefox: WindowId, w_code: WindowId) {
    // Ctrl+H / Ctrl+L step selection horizontally across cards in global overview.
    state.dispatch(Action::OverviewSelectWindow(w_firefox));
    press_mod(state, EV_LEFTCTRL, EV_L, 430);
    assert_eq!(state.core.overview().selected, Some(w_code));
    press_mod(state, EV_LEFTCTRL, EV_H, 440);
    assert_eq!(state.core.overview().selected, Some(w_firefox));

    type_query(state, &[EV_C, EV_O, EV_D, EV_E], 460);
    assert_eq!(state.core.overview().selected, Some(w_code));
    press(state, EV_ENTER, 490);
    assert!(!state.core.is_overview_active());
    assert_eq!(state.core.focused_window(), Some(w_code));
}
