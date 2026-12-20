// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn keyboard_scancode_and_repeat_translation() {
    let mut adapter = NestedInputAdapter::new(1280, 720, false);
    check_ignored_keys(&mut adapter);
    // Press Tab (Linux evdev scancode 15 -> XKB keycode 23).
    let press = adapter
        .translate_keyboard_input(
            PhysicalKey::Code(KeyCode::Tab),
            ElementState::Pressed,
            false,
            false,
            4_000,
        )
        .expect("Tab press must translate");
    match press {
        NestedEvent::Input(InputEvent::Keyboard { event }) => {
            assert_eq!(
                (event.scancode(), event.key_code()),
                (15, Keycode::from(23_u32))
            );
            assert_eq!((event.state(), event.count()), (KeyState::Pressed, 1));
            assert_eq!(Event::time(&event), 4_000);
        }
        other => panic!("unexpected event variant: {other:?}"),
    }
    assert_eq!(adapter.pressed_key_count(), 1);

    // Release Tab decrements count back to 0.
    let release = adapter
        .translate_keyboard_input(
            PhysicalKey::Code(KeyCode::Tab),
            ElementState::Released,
            false,
            false,
            5_000,
        )
        .expect("Tab release must translate");
    match release {
        NestedEvent::Input(InputEvent::Keyboard { event }) => {
            assert_eq!(event.state(), KeyState::Released);
            assert_eq!(event.count(), 0);
        }
        other => panic!("unexpected event variant: {other:?}"),
    }
    assert_eq!(adapter.pressed_key_count(), 0);
}

fn check_ignored_keys(adapter: &mut NestedInputAdapter) {
    let tab = PhysicalKey::Code(KeyCode::Tab);
    for (key, repeat, synthetic, time) in [
        (tab, true, false, 1_000),
        (tab, false, true, 2_000),
        (
            PhysicalKey::Unidentified(NativeKeyCode::Unidentified),
            false,
            false,
            3_000,
        ),
    ] {
        assert!(
            adapter
                .translate_keyboard_input(key, ElementState::Pressed, repeat, synthetic, time)
                .is_none()
        );
    }
    assert_eq!(adapter.pressed_key_count(), 0);
}

#[test]
fn mouse_button_and_scroll_delta_translation() {
    for (button, x11, expected) in [
        (MouseButton::Left, false, BTN_LEFT),
        (MouseButton::Right, false, BTN_RIGHT),
        (MouseButton::Middle, false, BTN_MIDDLE),
        (MouseButton::Forward, false, BTN_FORWARD),
        (MouseButton::Back, false, BTN_BACK),
        (MouseButton::Other(0x113), false, 0x113),
        (MouseButton::Other(8), true, 0x113),
    ] {
        assert_eq!(map_mouse_button(button, x11), expected);
    }
    let adapter = NestedInputAdapter::new(1280, 720, false);

    // LineDelta -> AxisSource::Wheel with v120 steps and negated sign matching Smithay.
    match adapter.translate_mouse_wheel(MouseScrollDelta::LineDelta(1.5, -2.0), 10_000) {
        NestedEvent::Input(InputEvent::PointerAxis { event }) => {
            assert_eq!(event.source(), AxisSource::Wheel);
            assert_scroll(&event, [None, None], [Some(-180.0), Some(240.0)]);
        }
        other => panic!("unexpected event variant: {other:?}"),
    }

    // PixelDelta -> AxisSource::Continuous with negated pixel amounts and no v120.
    match adapter.translate_mouse_wheel(
        MouseScrollDelta::PixelDelta(PhysicalPosition::new(-12.5, 30.0)),
        20_000,
    ) {
        NestedEvent::Input(InputEvent::PointerAxis { event }) => {
            assert_eq!(event.source(), AxisSource::Continuous);
            assert_scroll(&event, [Some(12.5), Some(-30.0)], [None, None]);
        }
        other => panic!("unexpected event variant: {other:?}"),
    }

    // Mouse button event preserves code and state.
    match adapter.translate_mouse_button(MouseButton::Right, ElementState::Pressed, 30_000) {
        NestedEvent::Input(InputEvent::PointerButton { event }) => {
            assert_eq!(event.button_code(), BTN_RIGHT);
            assert_eq!(event.state(), ButtonState::Pressed);
        }
        other => panic!("unexpected event variant: {other:?}"),
    }
}

fn assert_scroll(
    event: &NestedPointerAxisEvent,
    amounts: [Option<f64>; 2],
    steps: [Option<f64>; 2],
) {
    assert_eq!(
        [event.amount(Axis::Horizontal), event.amount(Axis::Vertical)],
        amounts
    );
    assert_eq!(
        [
            event.amount_v120(Axis::Horizontal),
            event.amount_v120(Axis::Vertical)
        ],
        steps
    );
}

#[test]
fn nested_events_drive_resize_close_requested_and_alt_focus_cycle() {
    let (_display, mut state) = create_test_state(Size::new(1280, 720));
    let mut input = TestInput::default();
    let mut adapter = NestedInputAdapter::new(1280, 720, false);

    // 1. Resize updates KylverState output size and reports new dimensions for wgpu::Surface.
    let resize_ev = adapter.translate_resize(1600, 900);
    let resize_out = input.apply(&mut state, resize_ev);
    assert_eq!(resize_out.resized, Some((1600, 900)));
    assert!(resize_out.needs_redraw);
    assert_eq!(state.core.output_size(), Size::new(1600, 900));

    // Zero-sized resize clamps cleanly to 1x1 without panicking.
    let zero_out = input.apply(&mut state, adapter.translate_resize(0, 0));
    assert_eq!(zero_out.resized, Some((1, 1)));
    assert_eq!(state.core.output_size(), Size::new(1, 1));
    let _ = input.apply(&mut state, adapter.translate_resize(1280, 720));

    // 2. Nested Alt+Backspace cycles focus between managed windows.
    let w1 = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: w1 });
    let w2 = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: w2 });
    let initial_focus = state.core.focused_window().expect("initial focused window");

    let seq = [
        (PhysicalKey::Code(KeyCode::AltLeft), ElementState::Pressed),
        (PhysicalKey::Code(KeyCode::Backspace), ElementState::Pressed),
        (
            PhysicalKey::Code(KeyCode::Backspace),
            ElementState::Released,
        ),
        (PhysicalKey::Code(KeyCode::AltLeft), ElementState::Released),
    ];
    for (idx, (key, elem_state)) in seq.into_iter().enumerate() {
        let ev = adapter
            .translate_keyboard_input(key, elem_state, false, false, (idx as u64 + 1) * 10_000)
            .expect("shortcut key must translate");
        let out = input.apply(&mut state, ev);
        assert!(out.needs_redraw);
    }
    let next_focus = state.core.focused_window().expect("focused window");
    assert_ne!(
        next_focus, initial_focus,
        "Alt+Backspace must cycle focus to the other managed window"
    );

    // 3. CloseRequested sets `state.should_quit = true`.
    assert!(!state.should_quit);
    let _ = input.apply(&mut state, NestedEvent::CloseRequested);
    assert!(state.should_quit);
}

#[test]
fn synthetic_key_release_clears_held_alt_while_synthetic_press_is_ignored() {
    let (_display, mut state) = create_test_state(Size::new(1280, 720));
    let mut input = TestInput::default();
    let mut adapter = NestedInputAdapter::new(1280, 720, false);

    // Press AltLeft normally.
    let alt_press = adapter
        .translate_keyboard_input(
            PhysicalKey::Code(KeyCode::AltLeft),
            ElementState::Pressed,
            false,
            false,
            10_000,
        )
        .expect("AltLeft press must translate");
    let _ = input.apply(&mut state, alt_press);
    assert!(state.modifiers.alt);
    assert_eq!(adapter.pressed_key_count(), 1);

    let synthetic = adapter.translate_keyboard_input(
        PhysicalKey::Code(KeyCode::KeyA),
        ElementState::Pressed,
        false,
        true,
        15_000,
    );
    assert!(synthetic.is_none());
    assert_eq!(adapter.pressed_key_count(), 1);

    // Synthetic key release (e.g. host Alt+Tab focus loss) must be forwarded so Alt releases
    // cleanly and `pressed_key_count` returns to 0.
    let alt_synth_release = adapter
        .translate_keyboard_input(
            PhysicalKey::Code(KeyCode::AltLeft),
            ElementState::Released,
            false,
            true,
            20_000,
        )
        .expect("synthetic AltLeft release must translate");
    let _ = input.apply(&mut state, alt_synth_release);
    assert!(!state.modifiers.alt);
    assert_eq!(adapter.pressed_key_count(), 0);
}

#[test]
fn hidpi_pointer_normalization_and_resize_then_move_ordering() {
    let (_display, mut state) = create_test_state(Size::new(1280, 720));
    let mut input = TestInput::default();

    // 1. HiDPI physical window (2560x1440) mapped onto 1280x720 logical output: physical
    //    center (1280, 720) normalizes to (0.5, 0.5) -> logical (640, 360).
    let mut adapter = NestedInputAdapter::new(2560, 1440, false);
    let hidpi_move = adapter.translate_cursor_moved(PhysicalPosition::new(1280.0, 720.0), 10_000);
    let _ = input.apply(&mut state, hidpi_move);
    assert!((state.pointer_location.x - 640.0).abs() < 0.01);
    assert!((state.pointer_location.y - 360.0).abs() < 0.01);

    // 2. Resize-then-move ordering: `translate_resize(1920, 1080)` updates adapter bounds
    //    immediately before subsequent `translate_cursor_moved`, so physical (960, 540)
    //    normalizes to (0.5, 0.5) and maps to (960, 540) after `input.apply(&mut state, resize)`.
    let resize_ev = adapter.translate_resize(1920, 1080);
    let move_after_resize =
        adapter.translate_cursor_moved(PhysicalPosition::new(960.0, 540.0), 20_000);

    let _ = input.apply(&mut state, resize_ev);
    assert_eq!(state.core.output_size(), Size::new(1920, 1080));

    let _ = input.apply(&mut state, move_after_resize);
    assert!((state.pointer_location.x - 960.0).abs() < 0.01);
    assert!((state.pointer_location.y - 540.0).abs() < 0.01);
}

#[test]
fn nested_adapter_translates_touch_phases_and_pinch_gestures_with_nan_safety() {
    let mut adapter = NestedInputAdapter::new(1000, 500, false);
    check_touch_phases(&adapter);
    check_pinch_phases(&mut adapter);
}

fn check_touch_phases(adapter: &NestedInputAdapter) {
    // Touch Started -> TouchDown with normalized coordinates and slot mapping.
    let down = adapter.translate_touch_parts(
        7,
        TouchPhase::Started,
        PhysicalPosition::new(250.0, 125.0),
        10_000,
    );
    match down {
        NestedEvent::Input(InputEvent::TouchDown { event }) => {
            assert_eq!(event.slot(), winit_touch_id_to_slot(7));
            assert!((event.x_transformed(1000) - 250.0).abs() < 1e-6);
            assert!((event.y_transformed(500) - 125.0).abs() < 1e-6);
        }
        other => panic!("expected TouchDown, got {other:?}"),
    }

    // Touch Moved with NaN coordinates sanitizes to (0.0, 0.0).
    let moved = adapter.translate_touch_parts(
        7,
        TouchPhase::Moved,
        PhysicalPosition::new(f64::NAN, 250.0),
        20_000,
    );
    match moved {
        NestedEvent::Input(InputEvent::TouchMotion { event }) => {
            assert_eq!(event.slot(), winit_touch_id_to_slot(7));
            assert!((event.x_transformed(1000) - 0.0).abs() < 1e-6);
            assert!((event.y_transformed(500) - 250.0).abs() < 1e-6);
        }
        other => panic!("expected TouchMotion, got {other:?}"),
    }

    // Touch Ended -> TouchUp, Cancelled -> TouchCancel.
    match adapter.translate_touch_parts(
        7,
        TouchPhase::Ended,
        PhysicalPosition::new(250.0, 250.0),
        30_000,
    ) {
        NestedEvent::Input(InputEvent::TouchUp { event }) => {
            assert_eq!(event.slot(), winit_touch_id_to_slot(7));
        }
        other => panic!("expected TouchUp, got {other:?}"),
    }
    match adapter.translate_touch_parts(
        9,
        TouchPhase::Cancelled,
        PhysicalPosition::new(0.0, 0.0),
        40_000,
    ) {
        NestedEvent::Input(InputEvent::TouchCancel { event }) => {
            assert_eq!(event.slot(), winit_touch_id_to_slot(9));
        }
        other => panic!("expected TouchCancel, got {other:?}"),
    }
}

fn check_pinch_phases(adapter: &mut NestedInputAdapter) {
    // PinchGesture: Started -> Moved(+0.25) -> Moved(NaN ignored) -> Moved(-5.0 clamped) -> Cancelled.
    match adapter.translate_pinch_gesture(0.0, TouchPhase::Started, 50_000) {
        NestedEvent::Input(InputEvent::GesturePinchBegin { event }) => {
            assert_eq!(event.fingers(), 2);
        }
        other => panic!("expected GesturePinchBegin, got {other:?}"),
    }
    match adapter.translate_pinch_gesture(0.25, TouchPhase::Moved, 60_000) {
        NestedEvent::Input(InputEvent::GesturePinchUpdate { event }) => {
            assert!((event.scale() - 1.25).abs() < 1e-6);
        }
        other => panic!("expected GesturePinchUpdate, got {other:?}"),
    }
    match adapter.translate_pinch_gesture(f64::NAN, TouchPhase::Moved, 70_000) {
        NestedEvent::Input(InputEvent::GesturePinchUpdate { event }) => {
            assert!((event.scale() - 1.25).abs() < 1e-6);
        }
        other => panic!("expected GesturePinchUpdate after NaN, got {other:?}"),
    }
    match adapter.translate_pinch_gesture(-5.0, TouchPhase::Moved, 80_000) {
        NestedEvent::Input(InputEvent::GesturePinchUpdate { event }) => {
            assert!((event.scale() - 0.01).abs() < 1e-6);
        }
        other => panic!("expected clamped GesturePinchUpdate, got {other:?}"),
    }
    match adapter.translate_pinch_gesture(0.0, TouchPhase::Cancelled, 90_000) {
        NestedEvent::Input(InputEvent::GesturePinchEnd { event }) => {
            assert!(event.cancelled());
        }
        other => panic!("expected cancelled GesturePinchEnd, got {other:?}"),
    }
    check_pinch_reset(adapter);
}

fn check_pinch_reset(adapter: &mut NestedInputAdapter) {
    // Subsequent pinch starts fresh at scale 1.0 + 0.5 = 1.5 and ends uncancelled.
    let _ = adapter.translate_pinch_gesture(0.0, TouchPhase::Started, 100_000);
    match adapter.translate_pinch_gesture(0.5, TouchPhase::Moved, 110_000) {
        NestedEvent::Input(InputEvent::GesturePinchUpdate { event }) => {
            assert!((event.scale() - 1.5).abs() < 1e-6);
        }
        other => panic!("expected reset GesturePinchUpdate, got {other:?}"),
    }
    match adapter.translate_pinch_gesture(0.0, TouchPhase::Ended, 120_000) {
        NestedEvent::Input(InputEvent::GesturePinchEnd { event }) => {
            assert!(!event.cancelled());
        }
        other => panic!("expected uncancelled GesturePinchEnd, got {other:?}"),
    }
}
