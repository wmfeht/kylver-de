// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn nested_dpms_render_plan_presents_black_once_then_pauses_until_wake() {
    use NestedDpmsRenderAction::{PauseRedraw, RenderBlackClear, RenderScene};
    for (on, presented, force, expected) in [
        (true, false, false, RenderScene),
        (true, true, false, RenderScene),
        (false, false, false, RenderBlackClear),
        (false, true, false, PauseRedraw),
        (false, true, true, RenderBlackClear),
    ] {
        assert_eq!(plan_nested_dpms_render(on, presented, force), expected);
    }
}

fn dpms_state(name: &str) -> (Display<KylverState>, KylverState) {
    let display: Display<KylverState> = Display::new().expect("create Wayland display");
    let state = KylverState::new(
        display.handle(),
        name.to_owned(),
        Size::new(1280, 720),
        true,
        None,
        None,
        None,
    )
    .expect("init KylverState");
    (display, state)
}

fn key(
    adapter: &mut NestedInputAdapter,
    code: KeyCode,
    state: ElementState,
    time: u64,
) -> Option<NestedEvent> {
    adapter.translate_keyboard_input(PhysicalKey::Code(code), state, false, false, time)
}

#[test]
fn nested_dpms_off_wakes_on_qualifying_input_and_ignores_power_key() {
    let (_display, mut state) = dpms_state("kylver-nested-dpms-test");
    let mut adapter = NestedInputAdapter::new(1280, 720, false);
    let mut controls = TestInput::default();
    // Enter simulated DPMS off.
    state.dispatch(Action::SetDpms(DpmsMode::Off));
    assert!(!state.core.is_dpms_on());

    // Hardware KEY_POWER (evdev 116) must NOT wake DPMS.
    let power_ev = NestedEvent::Input(InputEvent::Keyboard {
        event: NestedKeyboardEvent {
            time_us: 100,
            scancode: 116,
            count: 1,
            state: KeyState::Pressed,
        },
    });
    let power_outcome = controls.apply(&mut state, power_ev);
    assert!(!power_outcome.dpms_woken);
    assert!(!state.core.is_dpms_on());

    // Pointer motion wakes DPMS cleanly back to On and marks redraw.
    let pointer_ev = adapter.translate_cursor_moved(PhysicalPosition::new(320.0, 240.0), 200);
    let pointer_outcome = controls.apply(&mut state, pointer_ev);
    assert!(pointer_outcome.dpms_woken);
    assert!(pointer_outcome.needs_redraw);
    assert!(state.core.is_dpms_on());

    // While locked + DPMS off, a key press wakes DPMS and is swallowed along with its
    // matching release via `DpmsController`, while subsequent keys pass through.
    let mut input = PoweredInput {
        input: controls,
        dpms: DpmsController::new(),
    };
    let t0 = Instant::now();
    state.dispatch(Action::LockSession);
    state.dispatch(Action::SetDpms(DpmsMode::Off));
    let _ = input.dpms.apply_mode(DpmsMode::Off, t0);
    assert!(state.core.is_locked());
    assert!(!state.core.is_dpms_on());

    let key_press =
        key(&mut adapter, KeyCode::KeyA, ElementState::Pressed, 300).expect("translate KeyA press");
    let press_outcome = input.apply(&mut state, key_press, t0);
    assert_eq!(
        (press_outcome.dpms_woken, press_outcome.needs_redraw),
        (true, true)
    );
    assert!(press_outcome.wake_key_swallowed);
    assert!(state.core.is_dpms_on());

    // Matching release of the swallowed wake key MUST also be swallowed.
    let key_release = key(&mut adapter, KeyCode::KeyA, ElementState::Released, 310)
        .expect("translate KeyA release");
    let release_outcome = input.apply(&mut state, key_release, t0 + Duration::from_millis(10));
    assert!(!release_outcome.dpms_woken);
    assert!(release_outcome.wake_key_swallowed);

    // Subsequent key press + release passes through cleanly (not swallowed).
    let next_press =
        key(&mut adapter, KeyCode::KeyB, ElementState::Pressed, 320).expect("translate KeyB press");
    let next_press_outcome = input.apply(&mut state, next_press, t0 + Duration::from_millis(20));
    assert!(!next_press_outcome.wake_key_swallowed);
    assert!(next_press_outcome.needs_redraw);

    let next_release = key(&mut adapter, KeyCode::KeyB, ElementState::Released, 330)
        .expect("translate KeyB release");
    let next_release_outcome =
        input.apply(&mut state, next_release, t0 + Duration::from_millis(30));
    assert!(!next_release_outcome.wake_key_swallowed);
}

#[test]
fn nested_dpms_key_and_button_releases_never_wake_and_release_modifiers_cleanly() {
    let (_display, mut state) = dpms_state("kylver-nested-dpms-release-test");
    let mut adapter = NestedInputAdapter::new(1280, 720, false);
    let mut input = PoweredInput::default();
    let t0 = Instant::now();

    // Press Left Alt while awake so `state.modifiers.alt == true`.
    let alt_press = key(&mut adapter, KeyCode::AltLeft, ElementState::Pressed, 100)
        .expect("translate AltLeft press");
    let _ = input.apply(&mut state, alt_press, t0);
    assert!(state.modifiers.alt);

    // Engage simulated DPMS off while Alt is still physically held.
    state.dispatch(Action::SetDpms(DpmsMode::Off));
    let _ = input.dpms.apply_mode(DpmsMode::Off, t0);
    assert!(!state.core.is_dpms_on());

    // Releasing Alt while DPMS is off must NOT wake DPMS and must NOT trigger a redraw,
    // yet MUST release the held Alt modifier in `KylverState`.
    let alt_release = key(&mut adapter, KeyCode::AltLeft, ElementState::Released, 200)
        .expect("translate AltLeft release");
    let alt_rel_outcome = input.apply(&mut state, alt_release, t0 + Duration::from_millis(10));
    assert_eq!(
        (alt_rel_outcome.dpms_woken, alt_rel_outcome.needs_redraw),
        (false, false)
    );
    assert!(!state.core.is_dpms_on());
    assert!(
        !state.modifiers.alt,
        "non-swallowed KeyState::Released while DPMS off must still clear held modifiers"
    );

    // Pointer button release while DPMS is off must likewise NOT wake DPMS or request redraw.
    let btn_release =
        adapter.translate_mouse_button(MouseButton::Left, ElementState::Released, 250);
    let btn_rel_outcome = input.apply(&mut state, btn_release, t0 + Duration::from_millis(20));
    assert!(!btn_rel_outcome.dpms_woken);
    assert!(!btn_rel_outcome.needs_redraw);
    assert!(!state.core.is_dpms_on());

    // Pointer wake while locked arms the 150 ms grace window: printable key at +200 ms passes
    // through without being swallowed.
    state.dispatch(Action::LockSession);
    let wake_move = adapter.translate_cursor_moved(PhysicalPosition::new(100.0, 100.0), 300);
    let t_wake = t0 + Duration::from_millis(50);
    let wake_outcome = input.apply(&mut state, wake_move, t_wake);
    assert!(wake_outcome.dpms_woken);
    assert!(state.core.is_dpms_on());
    assert!(input.dpms.has_pending_wake_key_swallow());

    let after_grace_press = key(&mut adapter, KeyCode::KeyA, ElementState::Pressed, 500)
        .expect("translate KeyA after grace");
    let after_grace_outcome = input.apply(
        &mut state,
        after_grace_press,
        t_wake + Duration::from_millis(200),
    );
    assert!(
        !after_grace_outcome.wake_key_swallowed,
        "explicit printable character after 150 ms grace must pass through"
    );
    assert!(after_grace_outcome.needs_redraw);
}

#[test]
fn nested_wait_interval_picks_earliest_idle_logind_or_locker_deadline() {
    use super::super::event_loop::compute_nested_wait_interval;

    let base = Duration::from_millis(16);
    assert_eq!(compute_nested_wait_interval(base, &[None, None]), base);
    assert_eq!(
        compute_nested_wait_interval(
            base,
            &[
                Some(Duration::from_millis(200)),
                Some(Duration::from_millis(5)),
                Some(Duration::from_millis(12)),
            ],
        ),
        Duration::from_millis(5)
    );
}
