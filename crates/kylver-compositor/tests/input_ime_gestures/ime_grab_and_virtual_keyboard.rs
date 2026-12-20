// SPDX-License-Identifier: MIT

//! Fcitx-style keyboard echoes, including asynchronous releases and grab changes.
use crate::harness::*;
use kylver_compositor::ime::has_ime_keyboard_grab;
use smithay::{backend::input::KeyState, input::keyboard::xkb};
use std::os::unix::net::UnixStream;

const EVDEV_KEY_V: u32 = 47;
const EVDEV_KEY_Z: u32 = 44;

#[test]
fn delayed_paste_press_precedes_ctrl_release_after_regrab() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let mut server = Server::standard(&tmp, "kylver-ime-delayed-paste");
    let (mut ime, mut editor) = grabbed_editor(&mut server);
    let app = &mut editor.app;
    mirror_key(
        &mut server,
        &mut ime,
        (EVDEV_KEY_LEFTCTRL, KeyState::Pressed, 100),
        Some([4, 0, 0, 0]),
    );
    server.send(&mut ime, &wl_msg_u32s(8, 0, &[]));
    server.send(&mut ime, &wl_msg_u32s(6, 5, &[9]));

    // The compositor processes both physical events before receiving either echo.
    server
        .state
        .handle_key_event(xkb_keycode(EVDEV_KEY_V), KeyState::Pressed, 110);
    server
        .state
        .handle_key_event(xkb_keycode(EVDEV_KEY_LEFTCTRL), KeyState::Released, 120);
    server.send(&mut ime, &wl_msg_u32s(7, 1, &[110, EVDEV_KEY_V, 1]));
    server.send(&mut ime, &wl_msg_u32s(7, 1, &[120, EVDEV_KEY_LEFTCTRL, 0]));
    server.send(&mut ime, &wl_msg_u32s(7, 2, &[0; 4]));
    mirror_key(
        &mut server,
        &mut ime,
        (EVDEV_KEY_V, KeyState::Released, 130),
        None,
    );
    app.pump(&mut server);
    assert_shortcut_released(app, EVDEV_KEY_V);
    let letter = &app.events.keys[1];
    assert_eq!((letter.key, letter.mods_depressed), (EVDEV_KEY_V, 4));
}

#[test]
fn delayed_press_after_physical_release_is_completed_on_teardown() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let mut server = Server::standard(&tmp, "kylver-ime-delayed-release");
    let (mut ime, mut editor) = grabbed_editor(&mut server);
    let code = xkb_keycode(EVDEV_KEY_V);
    server.state.handle_key_event(code, KeyState::Pressed, 110);
    server.state.handle_key_event(code, KeyState::Released, 120);
    server.send(&mut ime, &wl_msg_u32s(7, 1, &[110, EVDEV_KEY_V, 1]));
    server.send(&mut ime, &wl_msg_u32s(8, 0, &[]));
    editor.app.pump(&mut server);
    let events: Vec<_> = editor
        .app
        .events
        .keys
        .iter()
        .map(|event| (event.key, event.pressed))
        .collect();
    assert_eq!(events, [(EVDEV_KEY_V, true), (EVDEV_KEY_V, false)]);
    assert!(!server.state.keyboard.pressed_keys().contains(&code));
    assert!(!server.state.virtual_keyboards.any_holds_key(code));
}

#[test]
fn delayed_shift_release_keeps_ctrl_for_paste() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let mut server = Server::standard(&tmp, "kylver-ime-delayed-modifiers");
    let (mut ime, mut editor) = grabbed_editor(&mut server);
    let events = [
        (100, EVDEV_KEY_LEFTCTRL, KeyState::Pressed),
        (110, EVDEV_KEY_LEFTSHIFT, KeyState::Pressed),
        (120, EVDEV_KEY_LEFTSHIFT, KeyState::Released),
        (130, EVDEV_KEY_V, KeyState::Pressed),
        (140, EVDEV_KEY_V, KeyState::Released),
        (150, EVDEV_KEY_LEFTCTRL, KeyState::Released),
    ];
    for (time, key, state) in events {
        server.state.handle_key_event(xkb_keycode(key), state, time);
    }
    // No explicit VK masks: use each transition's state, not the final seat mask.
    for (time, key, state) in events {
        let pressed = u32::from(state == KeyState::Pressed);
        server.send(&mut ime, &wl_msg_u32s(7, 1, &[time, key, pressed]));
    }
    editor.app.pump(&mut server);
    assert_shortcut_released(&editor.app, EVDEV_KEY_V);
    let letter = &editor.app.events.keys[3];
    assert_eq!((letter.key, letter.mods_depressed), (EVDEV_KEY_V, 4));
}

#[test]
fn two_fast_taps_keep_separate_release_pairs() {
    let (mut server, mut ime, mut editor, _tmp) = second_z_down();
    server
        .state
        .handle_key_event(xkb_keycode(EVDEV_KEY_Z), KeyState::Released, 130);

    // Only the first pair completes through the IME before deactivation.
    server.send(&mut ime, &wl_msg_u32s(7, 1, &[110, EVDEV_KEY_Z, 0]));
    server.send(&mut ime, &wl_msg_u32s(7, 1, &[120, EVDEV_KEY_Z, 1]));
    server.send(&mut ime, &wl_msg_u32s(8, 0, &[]));
    editor.app.pump(&mut server);
    assert_eq!(z_transitions(&editor.app), [true, false, true, false]);
}

#[test]
fn teardown_with_second_z_held_does_not_duplicate_release() {
    let (mut server, mut ime, mut editor, _tmp) = second_z_down();
    // Neither the first up nor the second down reached the client.
    server.send(&mut ime, &wl_msg_u32s(8, 0, &[]));
    editor.app.pump(&mut server);
    assert_eq!(z_transitions(&editor.app), [true]);
    server
        .state
        .handle_key_event(xkb_keycode(EVDEV_KEY_Z), KeyState::Released, 130);
    editor.app.pump(&mut server);
    assert_eq!(z_transitions(&editor.app), [true, false]);
}

fn second_z_down() -> (Server, UnixStream, TextApp, tempfile::TempDir) {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let mut server = Server::standard(&tmp, "kylver-ime-fast-taps");
    let (mut ime, editor) = grabbed_editor(&mut server);
    mirror_key(
        &mut server,
        &mut ime,
        (EVDEV_KEY_Z, KeyState::Pressed, 100),
        None,
    );
    let code = xkb_keycode(EVDEV_KEY_Z);
    server.state.handle_key_event(code, KeyState::Released, 110);
    server.state.handle_key_event(code, KeyState::Pressed, 120);
    (server, ime, editor, tmp)
}

fn z_transitions(app: &App) -> Vec<bool> {
    app.events
        .keys
        .iter()
        .filter(|event| event.key == EVDEV_KEY_Z)
        .map(|event| event.pressed)
        .collect()
}

#[test]
fn ctrl_v_survives_ime_reactivation_while_held() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let mut server = Server::standard(&tmp, "kylver-ime-regrab");
    let (mut ime, mut editor) = grabbed_editor(&mut server);
    let app = &mut editor.app;
    press_shortcut(&mut server, app, &mut ime, EVDEV_KEY_V);

    // Fcitx drops the grab before sending its cleanup release. The same surface
    // can reactivate text input before either physical key comes up.
    server.send(&mut ime, &wl_msg_u32s(8, 0, &[]));
    server.send(&mut ime, &wl_msg_u32s(7, 1, &[110, EVDEV_KEY_V, 0]));
    server.send(&mut ime, &wl_msg_u32s(6, 5, &[9]));
    assert!(has_ime_keyboard_grab(&server.state));
    app.pump(&mut server);
    assert!(app.events.keys.iter().all(|event| event.pressed));
    mirror_key(
        &mut server,
        &mut ime,
        (EVDEV_KEY_V, KeyState::Released, 120),
        None,
    );
    mirror_key(
        &mut server,
        &mut ime,
        (EVDEV_KEY_LEFTCTRL, KeyState::Released, 130),
        Some([0; 4]),
    );
    app.pump(&mut server);
    assert_shortcut_released(app, EVDEV_KEY_V);
}

#[test]
fn ctrl_z_survives_ime_teardown_with_releases_in_flight() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let mut server = Server::standard(&tmp, "kylver-ime-teardown");
    let (mut ime, mut editor) = grabbed_editor(&mut server);
    let app = &mut editor.app;
    press_shortcut(&mut server, app, &mut ime, EVDEV_KEY_Z);

    // Both physical releases went to the old grab, but the IME deactivated
    // before it could echo them. No further hardware event will stop repeat.
    for key in [EVDEV_KEY_Z, EVDEV_KEY_LEFTCTRL] {
        server
            .state
            .handle_key_event(xkb_keycode(key), KeyState::Released, 120);
    }
    server.send(&mut ime, &wl_msg_u32s(8, 0, &[]));
    server.send(&mut ime, &wl_msg_u32s(7, 1, &[110, EVDEV_KEY_Z, 0]));
    app.pump(&mut server);
    assert_shortcut_released(app, EVDEV_KEY_Z);
}

#[test]
fn ime_teardown_skips_consumed_keys_and_completed_pairs() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let mut server = Server::standard(&tmp, "kylver-ime-consumed");
    let (mut ime, mut editor) = grabbed_editor(&mut server);
    let app = &mut editor.app;
    press_shortcut(&mut server, app, &mut ime, EVDEV_KEY_V);
    mirror_key(
        &mut server,
        &mut ime,
        (EVDEV_KEY_LEFTCTRL, KeyState::Released, 115),
        Some([0; 4]),
    );
    // The IME consumes A, then drops the grab with only V awaiting an echo.
    for (key, state) in [
        (EVDEV_KEY_A, KeyState::Pressed),
        (EVDEV_KEY_A, KeyState::Released),
        (EVDEV_KEY_V, KeyState::Released),
    ] {
        server.state.handle_key_event(xkb_keycode(key), state, 120);
    }
    server.send(&mut ime, &wl_msg_u32s(8, 0, &[]));
    app.pump(&mut server);
    assert_shortcut_released(app, EVDEV_KEY_V);
    assert!(app.events.keys.iter().all(|event| event.key != EVDEV_KEY_A));
}

fn press_shortcut(server: &mut Server, app: &mut App, ime: &mut UnixStream, key: u32) {
    app.events.keys.clear();
    mirror_key(
        server,
        ime,
        (EVDEV_KEY_LEFTCTRL, KeyState::Pressed, 100),
        Some([4, 0, 0, 0]),
    );
    mirror_key(server, ime, (key, KeyState::Pressed, 110), None);
    app.pump(server);
    let letter = app.events.keys.last().expect("shortcut delivered");
    assert_eq!(
        (letter.key, letter.pressed, letter.mods_depressed),
        (key, true, 4)
    );
}

fn assert_shortcut_released(app: &App, letter: u32) {
    for key in [letter, EVDEV_KEY_LEFTCTRL] {
        let transitions: Vec<_> = app
            .events
            .keys
            .iter()
            .filter(|event| event.key == key)
            .map(|event| event.pressed)
            .collect();
        assert_eq!(
            transitions,
            [true, false],
            "evdev {key}: {:?}",
            app.events.keys
        );
    }
    assert_eq!(app.events.last_mods.depressed, 0);
}

pub(super) fn check_forwarding(mut server: Server) {
    let (mut im_cli, mut editor) = grabbed_editor(&mut server);
    let app = &mut editor.app;
    press_while_grabbed(&mut server, app, &mut im_cli);
    forward_held_key(&mut server, app, &mut im_cli);
    release_forwarded_key(&mut server, app, &mut im_cli);
    forward_shift_a(&mut server, app, &mut im_cli);
    release_shift_a(&mut server, app, &mut im_cli);
    check_caps_lock(&mut server, app, &mut im_cli);
    release_grab_before_super(&mut server, &mut im_cli);
}

fn grabbed_editor(server: &mut Server) -> (UnixStream, TextApp) {
    let mut im_cli = connect_forwarding_ime(server);
    // Upload `us` XKB keymap to Mock-IME's `zwp_virtual_keyboard_v1` (id=7).
    let xkb_ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let us_keymap = compile_keymap(&xkb_ctx, "us", "compile us XKB keymap");

    let _vk_file =
        VirtualKeymap::new(&us_keymap).upload(server, &mut im_cli, VirtualDevice::ForwardingIme);
    let _ = drain_raw_events(&mut im_cli);
    let mut editor = TextApp::connect(server, false);
    install_grab(server, &mut editor, &mut im_cli);
    (im_cli, editor)
}

fn connect_forwarding_ime(server: &mut Server) -> UnixStream {
    let (mut im_cli, im_globals) = server.connect_ime();

    let seat_g = im_globals.get("wl_seat").expect("wl_seat");
    let im_mgr_g = im_globals
        .get("zwp_input_method_manager_v2")
        .expect("zwp_input_method_manager_v2");
    let vk_mgr_g = im_globals
        .get("zwp_virtual_keyboard_manager_v1")
        .expect("zwp_virtual_keyboard_manager_v1");

    // Object IDs (must be sequential):
    // 2: wl_registry, 3: wl_seat, 4: zwp_input_method_manager_v2,
    // 5: zwp_virtual_keyboard_manager_v1, 6: zwp_input_method_v2,
    // 7: zwp_virtual_keyboard_v1, 8: zwp_input_method_keyboard_grab_v2
    let mut im_setup = Vec::new();
    im_setup.extend_from_slice(&seat_g.bind(7, 3));
    im_setup.extend_from_slice(&im_mgr_g.bind(1, 4));
    im_setup.extend_from_slice(&vk_mgr_g.bind(1, 5));
    im_setup.extend_from_slice(&wl_msg_u32s(4, 0, &[3, 6])); // get_input_method(seat=3, id=6)
    im_setup.extend_from_slice(&wl_msg_u32s(5, 0, &[3, 7])); // create_virtual_keyboard(seat=3, id=7)
    server.send(&mut im_cli, &im_setup);
    let _ = drain_raw_events(&mut im_cli);

    im_cli
}

fn install_grab(server: &mut Server, editor: &mut TextApp, im_cli: &mut UnixStream) {
    let app = &mut editor.app;
    let text_input = &editor.input;
    text_input.enable();
    text_input.commit();
    app.pump(server);
    let _ = drain_raw_events(im_cli);

    // Mock-IME calls `zwp_input_method_v2::grab_keyboard(8)`.
    server.send(im_cli, &wl_msg_u32s(6, 5, &[8]));
    let _ = drain_raw_events(im_cli);
    assert!(
        has_ime_keyboard_grab(&server.state),
        "Mock-IME grab_keyboard must install InputMethodKeyboardGrab"
    );
}

fn press_while_grabbed(server: &mut Server, app: &mut App, im_cli: &mut UnixStream) {
    // 3. Normal key round trip (the exact `fcitx5` path):
    //    Physical `EVDEV_KEY_A` Pressed -> goes to Mock-IME grab -> Mock-IME echoes
    //    `zwp_virtual_keyboard_v1::key(EVDEV_KEY_A, 1)` WHILE physical `EVDEV_KEY_A` is still held!
    app.events.keys.clear();
    server
        .state
        .handle_key_event(xkb_keycode(EVDEV_KEY_A), KeyState::Pressed, 100);
    app.pump(server);
    assert!(
        app.events.keys.is_empty(),
        "grabbed physical key press must go to IME first, not directly to Client A"
    );
    let ime_events = drain_raw_events(im_cli);
    assert!(
        grabbed_key(&ime_events, 8, EVDEV_KEY_A, KeyState::Pressed),
        "Mock-IME keyboard grab must receive physical EVDEV_KEY_A press; got {ime_events:?}"
    );
}

fn forward_held_key(server: &mut Server, app: &mut App, im_cli: &mut UnixStream) {
    // Mock-IME forwards unconsumed `EVDEV_KEY_A` press via virtual keyboard while physical key is
    // STILL physically held in `state.xkb_runtime.pressed_keycodes()`.
    server.send(im_cli, &wl_msg_u32s(7, 1, &[101, EVDEV_KEY_A, 1]));
    app.pump(server);
    assert!(
        app.events.keys.iter().any(|k| k.key == EVDEV_KEY_A
            && k.pressed
            && k.keysym_raw == Some(xkb::keysyms::KEY_a)),
        "IME-forwarded EVDEV_KEY_A press while physical key is held MUST reach Client A as 'a'; got {:?}",
        app.events.keys
    );
    let ime_echo_check = drain_raw_events(im_cli);
    assert!(
        !ime_echo_check
            .iter()
            .any(|(obj, op, _)| *obj == 8 && *op == 1),
        "IME-forwarded virtual key must never recurse back into IME keyboard grab; got {ime_echo_check:?}"
    );
}

fn release_forwarded_key(server: &mut Server, app: &mut App, im_cli: &mut UnixStream) {
    // Physical `EVDEV_KEY_A` Released -> Mock-IME echoes release -> Client A receives release.
    mirror_key(server, im_cli, (EVDEV_KEY_A, KeyState::Released, 110), None);
    app.pump(server);
    assert!(
        app.events
            .keys
            .iter()
            .any(|k| k.key == EVDEV_KEY_A && !k.pressed),
        "IME-forwarded EVDEV_KEY_A release must reach Client A; got {:?}",
        app.events.keys
    );
}

fn forward_shift_a(server: &mut Server, app: &mut App, im_cli: &mut UnixStream) {
    // 4. `Shift + a` -> `'A'` and clean `Shift` release:
    //    Client A must receive `wl_keyboard::modifiers(depressed=1)` on press and `depressed=0`
    //    on release even though `state.keyboard` already updated on the physical Shift transition.
    app.events.keys.clear();
    app.events.modifiers_log.clear();
    mirror_key(
        server,
        im_cli,
        (EVDEV_KEY_LEFTSHIFT, KeyState::Pressed, 200),
        Some([1, 0, 0, 0]),
    );

    mirror_key(server, im_cli, (EVDEV_KEY_A, KeyState::Pressed, 210), None);
    app.pump(server);
    assert!(
        app.events.keys.iter().any(|k| {
            k.key == EVDEV_KEY_A
                && k.pressed
                && k.keysym_raw == Some(xkb::keysyms::KEY_A)
                && (k.mods_depressed & 1) != 0
        }),
        "IME-forwarded Shift+A must deliver uppercase 'A' with Shift modifier active; got keys={:?}, mods={:?}",
        app.events.keys,
        app.events.modifiers_log
    );
}

fn release_shift_a(server: &mut Server, app: &mut App, im_cli: &mut UnixStream) {
    // Release `A` then `Shift` -> Client A must receive `mods_depressed == 0` (Shift not stuck).
    mirror_key(server, im_cli, (EVDEV_KEY_A, KeyState::Released, 220), None);
    mirror_key(
        server,
        im_cli,
        (EVDEV_KEY_LEFTSHIFT, KeyState::Released, 230),
        Some([0, 0, 0, 0]),
    );
    app.pump(server);
    assert_eq!(
        app.events.last_mods.depressed, 0,
        "Client A must receive cleared Shift modifier after IME-forwarded Shift release; log={:?}",
        app.events.modifiers_log
    );
}

fn mirror_caps_lock(server: &mut Server, im_cli: &mut UnixStream, time: u32, locked: u32) {
    mirror_key(
        server,
        im_cli,
        (EVDEV_KEY_CAPSLOCK, KeyState::Pressed, time),
        Some([0, 0, locked, 0]),
    );
    mirror_key(
        server,
        im_cli,
        (EVDEV_KEY_CAPSLOCK, KeyState::Released, time + 10),
        None,
    );
}

fn check_caps_lock(server: &mut Server, app: &mut App, im_cli: &mut UnixStream) {
    // 5. `CapsLock` toggle ON and OFF must NOT double-toggle XKB state!
    app.events.keys.clear();
    app.events.modifiers_log.clear();
    mirror_caps_lock(server, im_cli, 300, 2);
    app.pump(server);
    assert!(
        server.state.modifiers.caps_lock && server.state.keyboard_locks.caps_lock,
        "IME-forwarded CapsLock press must toggle CapsLock ON once (not double-toggle off); got {:?}",
        server.state.modifiers
    );
    assert_eq!(
        app.events.modifiers_log.last().map(|m| m.locked & 2),
        Some(2),
        "Client A must receive CapsLock locked modifier; log={:?}",
        app.events.modifiers_log
    );

    type_with_caps(server, app, im_cli);

    // Toggle CapsLock OFF cleanly.
    mirror_caps_lock(server, im_cli, 340, 0);
    app.pump(server);
    assert!(
        !server.state.modifiers.caps_lock && !server.state.keyboard_locks.caps_lock,
        "second IME-forwarded CapsLock press must toggle CapsLock OFF cleanly; got {:?}",
        server.state.modifiers
    );
    assert_eq!(
        app.events.modifiers_log.last().map(|m| m.locked),
        Some(0),
        "Client A must receive cleared CapsLock locked modifier; log={:?}",
        app.events.modifiers_log
    );
}

fn type_with_caps(server: &mut Server, app: &mut App, im_cli: &mut UnixStream) {
    // Type `a` under CapsLock -> uppercase 'A'.
    mirror_key(server, im_cli, (EVDEV_KEY_A, KeyState::Pressed, 320), None);
    mirror_key(server, im_cli, (EVDEV_KEY_A, KeyState::Released, 330), None);
    app.pump(server);
    assert!(
        app.events.keys.iter().any(|k| k.key == EVDEV_KEY_A
            && k.pressed
            && k.keysym_raw == Some(xkb::keysyms::KEY_A)),
        "IME-forwarded EVDEV_KEY_A under CapsLock must decode as uppercase 'A'; got {:?}",
        app.events.keys
    );
}

fn release_grab_before_super(server: &mut Server, im_cli: &mut UnixStream) {
    // 6. Pressing `Super` while IME grab is active, having IME mirror `Super` on its virtual
    //    keyboard, releasing the IME grab before physical `Super` release (e.g. `Super+W` closing
    //    the window), and then releasing physical `Super` must NOT leave `Super` stuck!
    mirror_key(
        server,
        im_cli,
        (EVDEV_KEY_LEFTMETA, KeyState::Pressed, 400),
        Some([0x40, 0, 0, 0]),
    );

    // Mock-IME releases `zwp_input_method_keyboard_grab_v2` (id=8, opcode=0 = release).
    server.send(im_cli, &wl_msg_u32s(8, 0, &[]));
    assert!(
        !has_ime_keyboard_grab(&server.state),
        "releasing zwp_input_method_keyboard_grab_v2 must unset InputMethodKeyboardGrab"
    );

    // Physical `Super` release clears Logo completely without stuck virtual modifier state.
    server
        .state
        .handle_key_event(xkb_keycode(EVDEV_KEY_LEFTMETA), KeyState::Released, 410);
    assert!(
        !server.state.modifiers.logo && server.state.modifiers.serialized.depressed == 0,
        "Super modifier must not stay stuck after IME grab release + physical Super release; got {:?}",
        server.state.modifiers
    );
}

// Send each mirrored key one millisecond later. Modifiers, when present,
// travel in the same write; the caller controls when the app is pumped.
fn mirror_key(
    server: &mut Server,
    im_cli: &mut UnixStream,
    (key, state, time): (u32, KeyState, u32),
    modifiers: Option<[u32; 4]>,
) {
    server.state.handle_key_event(xkb_keycode(key), state, time);
    let _ = drain_raw_events(im_cli);
    let pressed = u32::from(state == KeyState::Pressed);
    let mut bytes = wl_msg_u32s(7, 1, &[time + 1, key, pressed]);
    if let Some(mask) = modifiers {
        bytes.extend_from_slice(&wl_msg_u32s(7, 2, &mask));
    }
    server.send(im_cli, &bytes);
}
