// SPDX-License-Identifier: MIT

use super::*;
use kylver_core::{KeyChord, KeyModifiers};
use kylver_protocol::ipc::CaptureAction;
use smithay::backend::input::{ButtonState, KeyState, Keycode};
use wayland_client::protocol::wl_output::WlOutput;

pub(super) fn desktop(
    server: &mut Server,
    app: &mut Peer,
) -> ((File, WlShmPool, WlBuffer), WlOutput) {
    let app_comp = app.events.compositor.clone().expect("app comp");
    let app_shm = app.events.shm.clone().expect("app shm");
    let app_wm = app.events.wm_base.clone().expect("app wm_base");
    let app_out = app.events.output.clone().expect("app output");
    let app_surf = app.toplevel(server, &app_comp, &app_wm);
    let desktop = create_solid_shm_buffer(&app_shm, &app.qh, (640, 480), [200, 30, 30, 255]);
    app_surf.attach(Some(&desktop.2), 0, 0);
    app_surf.commit();
    app.pump(server);
    assert!(
        app.events.kb_enters >= 1,
        "app must receive initial keyboard focus"
    );
    (desktop, app_out)
}

pub(super) fn competing_client(server: &mut Server) -> Peer {
    let mut l2 = server.locker();
    let _lock = l2.request_lock(server);
    assert_eq!(
        l2.events.finished_events, 1,
        "competing second lock client must receive Finished"
    );
    assert_eq!(
        l2.events.locked_events, 0,
        "competing second lock client must never receive Locked"
    );
    l2
}

pub(super) fn route_input(server: &mut Server, l1: &mut Peer, app: &mut Peer) {
    let state = &mut server.state;
    assert!(state.is_session_lock_secure());
    assert!(
        matches!(
            state.surface_under_pointer(),
            Some((FocusTarget::LockSurface(_), _))
        ),
        "pointer hit-test while locked must target LockSurface only"
    );

    app.events.keys_received.clear();
    app.events.ptr_buttons.clear();
    app.events.ptr_motions = 0;

    // Pointer motion & click go strictly to Locker 1, never to underlying app.
    state.apply_pointer_motion((120.0, 90.0).into(), 10);
    state.apply_pointer_button(0x110, ButtonState::Pressed, 11);
    state.apply_pointer_button(0x110, ButtonState::Released, 12);
    // Typing key 'a' (evdev 30 -> XKB keycode 38) goes strictly to Locker 1.
    state.handle_key_event(Keycode::new(38), KeyState::Pressed, 13);
    state.handle_key_event(Keycode::new(38), KeyState::Released, 14);
    l1.pump(server);
    app.pump(server);
    let l1 = &l1.events;
    assert!(l1.ptr_enters >= 1 && !l1.ptr_buttons.is_empty());
    assert!(
        l1.keys_received.iter().any(|&(k, _)| k == 30),
        "locker must receive typed keys, got {:?}",
        l1.keys_received
    );
    assert_app_isolated(&app.events);
}

fn assert_app_isolated(app: &TestClient) {
    assert!(
        app.keys_received.is_empty(),
        "underlying app must receive ZERO keys while locked"
    );
    assert!(
        app.ptr_buttons.is_empty() && app.ptr_motions == 0,
        "underlying app must receive ZERO pointer events while locked"
    );
}

pub(super) fn shortcuts(state: &mut KylverState) {
    // Keybind suppression: injected workflow key chord must do nothing while locked.
    assert!(
        !state.trigger_key_chord(&KeyChord::new(
            KeyModifiers {
                mod_key: true,
                shift: false,
                ctrl: false,
            },
            "2",
        )),
        "workflow key chords must be suppressed while locked"
    );
    assert_eq!(state.core.active_workspace(), 1);

    // VT switch policy + reset_keyboard_modifiers verification:
    // Press LeftCtrl (evdev 29 -> 37) + LeftAlt (evdev 56 -> 64) + F2 (evdev 60 -> 68).
    state.handle_key_event(Keycode::new(37), KeyState::Pressed, 20);
    state.handle_key_event(Keycode::new(64), KeyState::Pressed, 21);
    state.handle_key_event(Keycode::new(68), KeyState::Pressed, 22);
    assert_eq!(
        state.take_pending_vt_switch(),
        Some(2),
        "Ctrl+Alt+F2 must trigger VT switch when allow_vt_switch_while_locked is true"
    );
    assert!(state.modifiers.ctrl && state.modifiers.alt);
    state.reset_keyboard_modifiers();
    assert!(
        state.keyboard.pressed_keys().is_empty(),
        "reset_keyboard_modifiers must release all pressed keys"
    );
    assert!(
        !state.modifiers.ctrl
            && !state.modifiers.alt
            && !state.modifiers.shift
            && !state.modifiers.logo,
        "reset_keyboard_modifiers must zero depressed modifiers"
    );

    // Disabling allow_vt_switch_while_locked blocks Ctrl+Alt+F2.
    state.session_lock.policy.allow_vt_switch_while_locked = false;
    state.handle_key_event(Keycode::new(37), KeyState::Pressed, 30);
    state.handle_key_event(Keycode::new(64), KeyState::Pressed, 31);
    state.handle_key_event(Keycode::new(68), KeyState::Pressed, 32);
    assert_eq!(
        state.take_pending_vt_switch(),
        None,
        "VT switch must be blocked when allow_vt_switch_while_locked is false"
    );
    state.reset_keyboard_modifiers();

    // Opt-in media key (evdev KEY_VOLUMEUP = 115 -> XKB keycode 123) is intercepted.
    state.handle_key_event(Keycode::new(123), KeyState::Pressed, 40);
    state.handle_key_event(Keycode::new(123), KeyState::Released, 41);
    assert_eq!(
        state.session_lock.take_pending_media_keys(),
        vec![LockedMediaKey::AudioRaiseVolume]
    );
}

pub(super) fn assert_crashed(state: &mut KylverState) {
    let _ = state.poll_session_lock();
    assert_eq!(
        state.core.session_lock_phase(),
        SessionLockPhase::LockedCrashed,
        "locker crash must transition to LockedCrashed, NEVER Unlocked"
    );
    assert!(state.core.is_locked());
    assert!(!state.is_session_lock_secure());
    assert_input_and_capture_blocked(state);
}

fn assert_input_and_capture_blocked(state: &mut KylverState) {
    assert!(state.keyboard.current_focus().is_none());
    assert!(state.surface_under_pointer().is_none());
    assert_eq!(
        state.execute_capture_action(CaptureAction::Status),
        Err("session is locked".to_owned())
    );
}
