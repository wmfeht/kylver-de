// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn ssd_hover_and_titlebar_drag_routing_respects_mod_drag() {
    let (_display, mut state) = create_test_state(Size::new(1280, 720));
    state.dispatch(Action::SetAvailableLayouts {
        layouts: vec![
            kylver_core::DEFAULT_LAYOUT_ID.to_owned(),
            kylver_core::FLOATING_LAYOUT_ID.to_owned(),
        ],
        default_layout: kylver_core::FLOATING_LAYOUT_ID.to_owned(),
    });
    let rect = Rect::new(120.0, 90.0, 480.0, 320.0);
    let win_id = add_floating_window(&mut state, rect);

    let tokens = state.theme_store.snapshot().tokens.clone();
    let metrics = SsdMetrics::from_tokens(&tokens);
    let layout = compute_titlebar_layout(rect.width, SsdWindowState::Focused, &metrics);
    let drag_x = f64::from(rect.x + layout.title_rect.x + 14.0);
    let drag_y = f64::from(rect.y + layout.bar_rect.y + layout.bar_rect.height * 0.5);

    let mut input = TestInput::default();
    let adapter = NestedInputAdapter::new(1280, 720, false);

    check_titlebar_move(
        &mut state,
        &mut input,
        &adapter,
        (win_id, PhysicalPosition::new(drag_x, drag_y)),
    );
    // Holding Mod (`Alt`) while left-clicking the SSD float button must bypass SSD action
    // routing so `Mod+LeftDrag` starts a window move grab instead of toggling floating state.
    let float_btn = layout.float_button().expect("float button must fit");
    let float_x = f64::from(rect.x + float_btn.x + float_btn.width * 0.5);
    let float_y = f64::from(rect.y + float_btn.y + float_btn.height * 0.5);
    let _ = input.apply(
        &mut state,
        adapter.translate_cursor_moved(PhysicalPosition::new(float_x, float_y), 130_000),
    );
    assert_eq!(
        input.hover.hovered(),
        (Some(win_id), Some(SsdHitZone::ButtonFloat))
    );
    state.modifiers.alt = true;
    let mod_press = input.apply(
        &mut state,
        adapter.translate_mouse_button(MouseButton::Left, ElementState::Pressed, 140_000),
    );
    assert!(!mod_press.ssd_consumed);
    assert!(
        state.core.active_grab().is_some(),
        "Mod+LeftClick over an SSD button must start a compositor move grab"
    );
    assert!(
        state.core.window(win_id).expect("window").floating,
        "Mod+LeftClick over float button must not toggle floating state via SSD"
    );
    let mod_release = input.apply(
        &mut state,
        adapter.translate_mouse_button(MouseButton::Left, ElementState::Released, 150_000),
    );
    assert!(!mod_release.ssd_consumed);
    state.modifiers.alt = false;
    assert!(state.core.active_grab().is_none());

    check_mod_resize(
        &mut state,
        &mut input,
        &adapter,
        PhysicalPosition::new(drag_x, drag_y),
    );
}

fn check_titlebar_move(
    state: &mut KylverState,
    input: &mut TestInput,
    adapter: &NestedInputAdapter,
    target: (WindowId, PhysicalPosition<f64>),
) {
    let (win_id, position) = target;
    // Moving pointer over titlebar updates `ssd_hover` and returns Grab cursor icon.
    let move_ev = adapter.translate_cursor_moved(position, 100_000);
    let move_out = input.apply(state, move_ev);
    check_titlebar_hover(input, win_id, move_out);
    assert_eq!(map_ssd_cursor_icon(SsdCursorIcon::Grab), CursorIcon::Grab);

    // Left-clicking the titlebar starts an interactive move grab without requiring Mod.
    let press_ev =
        adapter.translate_mouse_button(MouseButton::Left, ElementState::Pressed, 110_000);
    let press_out = input.apply(state, press_ev);
    assert!(press_out.ssd_consumed);
    assert!(
        state.core.active_grab().is_some(),
        "titlebar left click must start an interactive move grab"
    );
    assert_eq!(input.hover.hovered(), (None, None));

    // Releasing left mouse button consumes the matching SSD release, ends the grab, and
    // refreshes SSD hover/cursor back to Grab.
    let release_ev =
        adapter.translate_mouse_button(MouseButton::Left, ElementState::Released, 120_000);
    let release_out = input.apply(state, release_ev);
    assert!(release_out.ssd_consumed);
    assert!(input.buttons.is_empty());
    assert!(state.core.active_grab().is_none());

    check_titlebar_hover(input, win_id, release_out);
}

fn check_mod_resize(
    state: &mut KylverState,
    input: &mut TestInput,
    adapter: &NestedInputAdapter,
    position: PhysicalPosition<f64>,
) {
    // Holding Mod while right-clicking the titlebar must still bypass SSD so `Mod+RightDrag`
    // starts a compositor resize grab.
    state.modifiers.alt = true;
    let _ = input.apply(state, adapter.translate_cursor_moved(position, 160_000));
    let mod_right_press = input.apply(
        state,
        adapter.translate_mouse_button(MouseButton::Right, ElementState::Pressed, 170_000),
    );
    assert!(!mod_right_press.ssd_consumed);
    assert!(
        state.core.active_grab().is_some(),
        "Mod+RightClick over titlebar must start a compositor resize grab"
    );
    let _ = input.apply(
        state,
        adapter.translate_mouse_button(MouseButton::Right, ElementState::Released, 180_000),
    );
    state.modifiers.alt = false;
    assert!(state.core.active_grab().is_none());
}

fn check_titlebar_hover(input: &TestInput, win_id: WindowId, outcome: NestedEventOutcome) {
    assert_eq!(
        input.hover.hovered(),
        (Some(win_id), Some(SsdHitZone::TitlebarDrag))
    );
    assert_eq!(outcome.ssd_cursor_icon, Some(SsdCursorIcon::Grab));
}

#[test]
fn overview_click_over_floating_window_selects_card_instead_of_ssd_grab() {
    let (_display, mut state) = create_test_state(Size::new(1280, 720));
    let win_id = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: win_id });
    state.dispatch(Action::ToggleFloating { id: win_id });
    state.dispatch(Action::OpenOverview);
    for _ in 0..120 {
        state.last_tick = state
            .last_tick
            .checked_sub(Duration::from_millis(16))
            .unwrap_or(state.last_tick);
        if !state.tick_animations() {
            break;
        }
    }
    assert!(state.core.is_overview_active());

    let ov_pose = state.visual_pose(win_id).expect("overview pose");
    let vis_w = ov_pose.rect.width * ov_pose.scale;
    let vis_h = ov_pose.rect.height * ov_pose.scale;
    let cx = ov_pose.rect.x + (ov_pose.rect.width - vis_w) * ov_pose.anchor.x + vis_w * 0.5;
    let cy = ov_pose.rect.y + (ov_pose.rect.height - vis_h) * ov_pose.anchor.y + 8.0;

    let adapter = NestedInputAdapter::new(1280, 720, false);
    let mut input = TestInput::default();

    let move_ev =
        adapter.translate_cursor_moved(PhysicalPosition::new(f64::from(cx), f64::from(cy)), 1);
    let _ = input.apply(&mut state, move_ev);
    assert!(is_ssd_pointer_obstructed(&state));

    let press = adapter.translate_mouse_button(MouseButton::Left, ElementState::Pressed, 2);
    let outcome = input.apply(&mut state, press);
    assert!(
        !outcome.ssd_consumed,
        "overview click must not be consumed by SSD chrome"
    );
    assert!(
        state.core.active_grab().is_none(),
        "overview click must not start an SSD window move/resize grab"
    );
    assert_overview_selection(&state, win_id);
}

fn assert_overview_selection(state: &KylverState, win_id: WindowId) {
    assert!(
        !state.core.is_overview_active(),
        "left click on overview card must select it and exit overview"
    );
    assert_eq!(state.core.focused_window(), Some(win_id));
}
