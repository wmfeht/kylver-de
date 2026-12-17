// SPDX-License-Identifier: MIT

mod input;

use std::path::Path;

use kylver_core::{Action, Size, WindowId};
use smithay::{
    backend::input::{ButtonState, KeyState, Keycode},
    reexports::wayland_server::Display,
};

use super::{add_named_window, settle};
use crate::state::KylverState;
use input::{SWIPE, TOUCHPAD};

fn scroll_state(name: &str, workflows: Option<&Path>) -> (Display<KylverState>, KylverState) {
    let display = Display::new().expect("create Wayland display");
    let layouts_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
    let state = KylverState::new(
        display.handle(),
        name.to_owned(),
        Size::new(1280, 720),
        false,
        Some(&layouts_dir),
        workflows,
        Some("kylver.scroll"),
    )
    .expect("init KylverState with kylver.scroll");
    (display, state)
}

#[test]
fn touchpad_gestures_mod_wheel_and_overview_pointer_controls_work_end_to_end() {
    let workflows_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../workflows");
    let (_display, mut state) = scroll_state("kylver-gestures-unit-test", Some(&workflows_dir));
    let windows = std::array::from_fn(|_| state.core.allocate_window_id());
    for id in windows {
        add_named_window(&mut state, id, "foot", format!("Term {}", id.0));
    }
    let [w1, _, w3, w4, w5] = windows;
    assert_eq!(state.core.focused_window(), Some(w5));

    focus_left_with_mod_wheel(&mut state, w4, w3);
    open_and_navigate_overview(&mut state, w1, w5, w3);
    pan_filtered_row(&mut state, w3);
    confirm_then_cancel_overview(&mut state, w3, w1);
    swipe_between_columns(&mut state, w3);
    interrupt_swipe_with_overview(&mut state);
    click_occluded_tab(&mut state, w1, w4, w5);
}

fn focus_left_with_mod_wheel(state: &mut KylverState, w4: WindowId, w3: WindowId) {
    state.modifiers.logo = true;
    state.handle_input_event(TOUCHPAD.wheel(0.0, -15.0, 100));
    assert_eq!(
        state.core.focused_window(),
        Some(w4),
        "Mod+Wheel negative delta must focus column left"
    );
    state.handle_input_event(TOUCHPAD.wheel(0.0, -15.0, 110));
    assert_eq!(state.core.focused_window(), Some(w3));
    state.modifiers.logo = false;
}

fn open_and_navigate_overview(state: &mut KylverState, w1: WindowId, w5: WindowId, w3: WindowId) {
    state.handle_input_event(TOUCHPAD.begin(4, 200));
    state.handle_input_event(TOUCHPAD.update(0.0, -60.0, 220));
    state.handle_input_event(TOUCHPAD.end(240));
    assert!(
        state.core.is_overview_active(),
        "4-finger swipe up must open overview"
    );

    // Home, End and Ctrl+3 select first, last and third (evdev + 8 for XKB).
    state.handle_key_event(Keycode::new(102 + 8), KeyState::Pressed, 250);
    assert_eq!(state.core.overview().selected, Some(w1));
    state.handle_key_event(Keycode::new(107 + 8), KeyState::Pressed, 260);
    assert_eq!(state.core.overview().selected, Some(w5));
    state.handle_key_event(Keycode::new(29 + 8), KeyState::Pressed, 265);
    state.handle_key_event(Keycode::new(4 + 8), KeyState::Pressed, 270);
    state.handle_key_event(Keycode::new(29 + 8), KeyState::Released, 275);
    assert_eq!(state.core.overview().selected, Some(w3));
}

fn pan_filtered_row(state: &mut KylverState, w3: WindowId) {
    state.dispatch(Action::OverviewSetFilter("foot".to_owned()));
    state.dispatch(Action::OverviewSelectWindow(w3));
    let cam_before = state.core.overview().camera_x;
    state.apply_pointer_motion((500.0, 360.0).into(), 280);
    state.apply_pointer_button(0x111, ButtonState::Pressed, 285);
    state.apply_pointer_motion((420.0, 360.0).into(), 295);
    assert!(state.core.overview().manual_pan);
    let cam_after_drag = state.core.overview().camera_x;
    assert!(
        cam_after_drag > cam_before + 10.0,
        "right-drag left must increase overview camera_x ({cam_before} -> {cam_after_drag})"
    );
    state.apply_pointer_button(0x111, ButtonState::Released, 300);
    state.apply_pointer_motion((300.0, 360.0).into(), 305);
    assert_eq!(
        state.core.overview().camera_x,
        cam_after_drag,
        "pointer motion after BTN_RIGHT release must not continue panning overview camera"
    );

    // Dominant-axis wheel selection in overview: small horizontal noise must not beat vertical.
    state.handle_input_event(TOUCHPAD.wheel(2.0, -30.0, 308));
    assert!(
        state.core.overview().camera_x < cam_after_drag,
        "dominant vertical negative wheel must pan overview camera left"
    );
    state.dispatch(Action::OverviewFilterClear);
    state.dispatch(Action::OverviewSelectWindow(w3));
}

fn confirm_then_cancel_overview(state: &mut KylverState, w3: WindowId, w1: WindowId) {
    state.handle_input_event(TOUCHPAD.begin(4, 310));
    state.handle_input_event(TOUCHPAD.update(0.0, 65.0, 330));
    state.handle_input_event(TOUCHPAD.end(350));
    assert!(
        !state.core.is_overview_active(),
        "4-finger swipe down must confirm and close overview"
    );
    assert_eq!(state.core.focused_window(), Some(w3));

    // Clicking the empty backdrop restores the original focus.
    state.dispatch(Action::OpenOverview);
    assert!(state.core.is_overview_active());
    state.dispatch(Action::OverviewSelectWindow(w1));
    settle(state, 80);
    state.apply_pointer_motion((5.0, 5.0).into(), 400);
    assert_eq!(state.overview_window_at(5.0, 5.0), None);
    state.apply_pointer_button(0x110, ButtonState::Pressed, 405);
    assert!(
        !state.core.is_overview_active(),
        "clicking empty overview backdrop must cancel overview"
    );
    assert_eq!(
        state.core.focused_window(),
        Some(w3),
        "empty backdrop cancel must restore origin focused window"
    );
}

fn swipe_between_columns(state: &mut KylverState, w3: WindowId) {
    let w3_x_before = state.core.window(w3).expect("w3").desired_pose.rect.x;
    state.handle_input_event(TOUCHPAD.begin(3, 500));
    assert!(state.core.snap_tiled_springs());
    state.handle_input_event(TOUCHPAD.update(280.0, 0.0, 540));
    let w3_x_mid = state.core.window(w3).expect("w3").desired_pose.rect.x;
    assert!(
        w3_x_mid > w3_x_before,
        "swiping 3 fingers right must move windows right ({w3_x_before} -> {w3_x_mid})"
    );
    state.handle_input_event(TOUCHPAD.end(560));
    assert!(!state.core.snap_tiled_springs());
    let focused_after_right = state
        .core
        .focused_window()
        .expect("focused after right swipe");
    assert!(
        focused_after_right.0 < w3.0,
        "swiping 3 fingers right from w3 must focus a column to the left, got {focused_after_right:?}"
    );

    // Swipe LEFT (`delta.x < 0`) to move back to a column to the right.
    state.handle_input_event(TOUCHPAD.begin(3, 600));
    state.handle_input_event(TOUCHPAD.update(-320.0, 0.0, 640));
    state.handle_input_event(TOUCHPAD.end(660));
    let focused_after_left = state
        .core
        .focused_window()
        .expect("focused after left swipe");
    assert!(
        focused_after_left.0 > focused_after_right.0,
        "swiping 3 fingers left from {focused_after_right:?} must focus a column to the right, got {focused_after_left:?}"
    );
}

fn interrupt_swipe_with_overview(state: &mut KylverState) {
    state.handle_input_event(TOUCHPAD.begin(3, 700));
    state.handle_input_event(TOUCHPAD.update(120.0, 0.0, 720));
    assert!(state.core.snap_tiled_springs());
    state.dispatch(Action::OpenOverview);
    assert!(state.core.is_overview_active());
    assert!(!state.core.snap_tiled_springs());
    let ov_cam_before_stray = state.core.overview().camera_x;
    state.handle_input_event(TOUCHPAD.update(-150.0, 0.0, 740));
    assert_eq!(
        state.core.overview().camera_x,
        ov_cam_before_stray,
        "stray update from pre-overview swipe must be ignored after overview transition"
    );
    state.handle_input_event(TOUCHPAD.end(760));
    state.dispatch(Action::CloseOverview {
        mode: kylver_core::CloseOverviewMode::Cancel,
    });
    assert!(!state.core.snap_tiled_springs());
}

fn click_occluded_tab(state: &mut KylverState, w1: WindowId, w4: WindowId, w5: WindowId) {
    state.dispatch(Action::FocusWindow { id: w5 });
    state.dispatch(Action::LayoutCommand {
        command: "consume_or_expel_left".to_owned(),
        args: std::collections::BTreeMap::new(),
    });
    state.dispatch(Action::LayoutCommand {
        command: "toggle_column_tabbed_display".to_owned(),
        args: std::collections::BTreeMap::new(),
    });
    settle(state, 80);
    let w5_pose = state.visual_pose(w5).expect("w5 pose");
    let tab_spec = state
        .core
        .window(w5)
        .expect("w5")
        .desired_pose
        .tab_strip
        .clone()
        .expect("w5 must expose tab_strip");
    let compiled_tab = state
        .ssd_engine
        .compile_tab_indicator(
            &tab_spec,
            w5_pose.rect.width.round().max(1.0) as u32,
            w5_pose.rect.height.round().max(1.0) as u32,
            &state.theme_store.snapshot().tokens,
            0,
        )
        .expect("compile tab strip");
    let w4_seg = compiled_tab
        .segments
        .iter()
        .find(|(id, _)| *id == w4)
        .expect("w4 tab segment")
        .1;
    let seg_x = f64::from(w5_pose.rect.x + w4_seg.x + w4_seg.width * 0.5);
    let seg_y = f64::from(w5_pose.rect.y + w4_seg.y + w4_seg.height * 0.5);

    // Place floating `w1` over the tab strip region -> click must hit `w1`, NOT hidden tab `w4`!
    state.dispatch(Action::SetFloatingRect {
        id: w1,
        rect: kylver_core::Rect::new(0.0, 0.0, 1280.0, 720.0),
    });
    state.dispatch(Action::FocusWindow { id: w5 });
    settle(state, 80);
    state.apply_pointer_motion((seg_x, seg_y).into(), 800);
    state.apply_pointer_button(0x110, ButtonState::Pressed, 805);
    assert_eq!(
        state.core.focused_window(),
        Some(w1),
        "floating window covering a lower-z tab strip must occlude tab clicks"
    );
}

fn add_terminals<const N: usize>(state: &mut KylverState, start: usize) -> [WindowId; N] {
    std::array::from_fn(|i| {
        let id = state.core.allocate_window_id();
        add_named_window(state, id, "foot", format!("Term {}", start + i));
        id
    })
}

#[test]
fn overview_three_finger_vertical_swipe_switches_workspaces() {
    let (_display, mut state) = scroll_state("kylver-overview-vswipe-test", None);
    let ws1_wins = add_terminals::<3>(&mut state, 0);
    state.dispatch(Action::SwitchWorkspace(2));
    let ws2_wins = add_terminals::<2>(&mut state, 3);
    state.dispatch(Action::SwitchWorkspace(1));

    state.dispatch(Action::OpenOverview);
    state.dispatch(Action::OverviewSelectWindow(ws1_wins[0]));
    assert_eq!(state.core.overview().selected, Some(ws1_wins[0]));

    swipe_between_sections(&mut state, ws1_wins[0], ws2_wins[0]);
    keep_horizontal_lock_on_vertical_drift(&mut state);
    swipe_after_horizontal_jitter(&mut state, ws2_wins[0]);
}

fn swipe_between_sections(state: &mut KylverState, ws1: WindowId, ws2: WindowId) {
    let cam_before = state.core.overview().camera_x;
    let cam_y_ws1 = state.core.overview().camera_y;
    state.handle_input_event(SWIPE.begin(3, 10));
    state.handle_input_event(SWIPE.update(5.0, -65.0, 30));
    assert_eq!(
        state.core.overview().camera_x,
        cam_before,
        "vertical-dominant 3-finger swipe must not pan horizontal overview camera"
    );
    state.handle_input_event(SWIPE.end(50));
    assert!(state.core.is_overview_active());
    assert_eq!(state.core.overview().selected, Some(ws2));
    assert!(
        state.core.overview().camera_y > cam_y_ws1,
        "jumping down to WS 2 section must advance overview camera_y"
    );

    // Cancelling a vertical swipe preserves the section selection.
    state.handle_input_event(SWIPE.begin(3, 100));
    state.handle_input_event(SWIPE.update(0.0, 70.0, 120));
    state.handle_input_event(SWIPE.cancel(140));
    assert_eq!(state.core.overview().selected, Some(ws2));

    // Completing the downward swipe jumps back to the WS 1 section.
    state.handle_input_event(SWIPE.begin(3, 200));
    state.handle_input_event(SWIPE.update(2.0, 70.0, 220));
    state.handle_input_event(SWIPE.end(240));
    assert!(state.core.is_overview_active());
    assert_eq!(state.core.overview().selected, Some(ws1));
}

fn keep_horizontal_lock_on_vertical_drift(state: &mut KylverState) {
    state.dispatch(Action::OverviewSetFilter("foot".to_owned()));
    state.dispatch(Action::OverviewSelectIndex(0));
    let cam_h_before = state.core.overview().camera_x;
    state.handle_input_event(SWIPE.begin(3, 300));
    state.handle_input_event(SWIPE.update(-30.0, -2.0, 320));
    assert!(
        state.core.overview().camera_x > cam_h_before,
        "horizontal-dominant 3-finger swipe must pan overview camera ({cam_h_before} -> {})",
        state.core.overview().camera_x
    );
    // Subsequent large vertical drift must remain locked to horizontal and NOT switch WS.
    state.handle_input_event(SWIPE.update(-5.0, -85.0, 340));
    state.handle_input_event(SWIPE.end(360));
    assert_eq!(
        state.core.active_workspace(),
        1,
        "horizontally-locked pan that later drifts vertically must not switch workspaces"
    );
    state.dispatch(Action::OverviewFilterClear);
}

fn swipe_after_horizontal_jitter(state: &mut KylverState, ws2: WindowId) {
    state.dispatch(Action::OverviewSelectIndex(0));
    assert!(!state.core.overview().manual_pan);
    let cam_jitter_before = state.core.overview().camera_x;
    state.handle_input_event(SWIPE.begin(3, 400));
    state.handle_input_event(SWIPE.update(-4.0, 0.0, 410));
    assert_eq!(
        state.core.overview().camera_x,
        cam_jitter_before,
        "sub-deadzone horizontal jitter (< 8px) must not pan camera_x"
    );
    assert!(
        !state.core.overview().manual_pan,
        "sub-deadzone horizontal jitter must not set manual_pan"
    );
    state.handle_input_event(SWIPE.update(0.0, -60.0, 430));
    assert_eq!(state.core.overview().camera_x, cam_jitter_before);
    assert!(!state.core.overview().manual_pan);
    state.handle_input_event(SWIPE.end(450));
    assert!(state.core.is_overview_active());
    assert_eq!(
        state.core.overview().selected,
        Some(ws2),
        "vertical swipe after sub-deadzone horizontal jitter must jump to the next section"
    );
}
