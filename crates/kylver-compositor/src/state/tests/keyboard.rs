// SPDX-License-Identifier: MIT

use super::gestures::GestClient;
use super::*;
use smithay::backend::input::TouchSlot;

const EV_LEFTMETA: u32 = 125;
const EV_LEFTSHIFT: u32 = 42;
const EV_O: u32 = 24;
const EV_F: u32 = 33;
const EV_2: u32 = 3;
const EV_RIGHTALT: u32 = 100;
const EV_S: u32 = 31;
const EV_LEFT: u32 = 105;
const EV_LEFTALT: u32 = 56;
const EV_1: u32 = 2;
const EV_LEFTCTRL: u32 = 29;
const EV_RIGHT: u32 = 106;
const EV_F2: u32 = 60;
const EV_ESC: u32 = 1;
const EV_VOL_UP: u32 = 115;
const KEY_CAPSLOCK: u32 = 58 + 8;
const KEY_NUMLOCK: u32 = 69 + 8;
const KEY_SCROLLLOCK: u32 = 70 + 8;

fn keyboard_state(name: &str, size: Size) -> (Display<KylverState>, KylverState) {
    let display = Display::new().expect("create Wayland display");
    let state = KylverState::new(
        display.handle(),
        name.to_owned(),
        size,
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");
    (display, state)
}

fn chord(state: &mut KylverState, mut time: u32, evdev: &[u32]) {
    for &code in evdev {
        state.handle_key_event(Keycode::new(code + 8), KeyState::Pressed, time);
        time += 1;
    }
    for &code in evdev.iter().rev() {
        state.handle_key_event(Keycode::new(code + 8), KeyState::Released, time);
        time += 1;
    }
}

#[test]
fn reset_input_state_for_session_pause_clears_modifiers_touches_and_gestures() {
    let (mut display, mut state) = keyboard_state("kylver-pause-reset-test", Size::new(1280, 720));
    state.headless_mode = true;

    // Configure two keyboard layouts and activate group 1 ("de").
    state
        .update_input_override(|cfg| {
            cfg.keyboard.get_or_insert_with(Default::default).layout = Some("us,de".to_owned());
        })
        .expect("set layouts");
    let switched = state
        .set_keyboard_layout_index(1)
        .expect("switch to group 1");
    assert_eq!(switched.active_index, 1);

    let mut client = GestClient::for_pause(&mut display, &mut state);
    start_active_input(&mut state);
    client.pump(&mut display, &mut state, 4);
    state.reset_input_state_for_session_pause();
    client.pump(&mut display, &mut state, 4);
    check_paused_keyboard(&state);
    check_cancelled_input(&state, &client.data);
}

fn check_paused_keyboard(state: &KylverState) {
    // 1. Pressed keys and depressed/latched modifiers must be clean; CapsLock & layout 1 preserved.
    assert!(
        state.xkb_runtime.pressed_keycodes().is_empty(),
        "pressed keys must be cleared after session pause"
    );
    let mods = state.keyboard.modifier_state();
    assert!(!mods.ctrl && !mods.alt, "Ctrl/Alt must be cleared");
    assert!(mods.caps_lock, "CapsLock locked state must be preserved");
    assert_eq!(
        state.xkb_runtime.snapshot().active_index,
        1,
        "active XKB layout group must be preserved across session pause"
    );
}

fn check_cancelled_input(state: &KylverState, cli: &GestClient) {
    // 2. Active touch slots cancelled and client notified.
    assert!(state.active_touch_points.is_empty());
    assert!(cli.touch_cancels >= 1, "wl_touch::cancel must be delivered");

    // 3. Active pinch gesture cancelled and client notified with cancelled=1.
    assert_eq!(
        (state.active_gesture_owner, cli.pinch_ends.as_slice()),
        (None, [1].as_slice()),
        "pinch gesture must end with cancelled=1 on session pause"
    );
}

fn start_active_input(state: &mut KylverState) {
    // Toggle CapsLock (evdev 58 -> XKB 66) so locked modifier is active.
    state.handle_key_event(Keycode::new(66), KeyState::Pressed, 20);
    state.handle_key_event(Keycode::new(66), KeyState::Released, 25);
    assert!(state.keyboard.modifier_state().caps_lock);

    // Hold Ctrl (evdev 29 -> XKB 37) + Alt (evdev 56 -> XKB 64) + 'a' (evdev 30 -> XKB 38).
    state.handle_key_event(Keycode::new(37), KeyState::Pressed, 30);
    state.handle_key_event(Keycode::new(64), KeyState::Pressed, 31);
    state.handle_key_event(Keycode::new(38), KeyState::Pressed, 32);
    assert!(state.keyboard.modifier_state().ctrl);
    assert!(state.keyboard.modifier_state().alt);

    // Start active touch contact and active client pinch gesture.
    state.handle_touch_down(TouchSlot::from(Some(0)), (200.0, 200.0).into(), 40);
    state.handle_touch_frame();
    assert!(!state.active_touch_points.is_empty());

    state.handle_pinch_begin(2, 50);
    assert_eq!(
        state.active_gesture_owner,
        Some(ActiveGestureOwner::ClientPinch)
    );
}

#[test]
fn non_latin_layout_ru_us_triggers_keybinds_and_overview_toggle() {
    let (_display, mut state) =
        keyboard_state("kylver-non-latin-keybind-test", Size::new(1280, 720));

    let w1 = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: w1 });
    assert_eq!(state.core.focused_window(), Some(w1));

    let keyboard = state.keyboard.clone();
    keyboard
        .set_xkb_config(
            &mut state,
            XkbConfig {
                layout: "ru,us",
                ..XkbConfig::default()
            },
        )
        .expect("compile ru,us XKB keymap");

    // Mod+O must open overview even while Russian (group 0) is active.
    chord(&mut state, 10, &[EV_LEFTMETA, EV_O]);
    assert!(
        state.core.is_overview_active(),
        "Mod+O must open overview when ru,us (Russian) layout is active"
    );

    // Mod+O must also close overview while Russian layout is active.
    chord(&mut state, 20, &[EV_LEFTMETA, EV_O]);
    assert!(
        !state.core.is_overview_active(),
        "Mod+O must close overview when ru,us (Russian) layout is active"
    );

    // Mod+Shift+F must toggle fullscreen on Russian layout (falls back to Latin `f`).
    assert!(!state.core.window(w1).expect("w1 exists").fullscreen);
    chord(&mut state, 30, &[EV_LEFTMETA, EV_LEFTSHIFT, EV_F]);
    assert!(
        state.core.window(w1).expect("w1 exists").fullscreen,
        "Mod+Shift+F must toggle fullscreen while Russian layout is active"
    );

    // Mod+Shift+2 must move the focused window to workspace 2 on Russian layout.
    assert_eq!(state.core.window(w1).expect("w1 exists").workspace, 1);
    chord(&mut state, 40, &[EV_LEFTMETA, EV_LEFTSHIFT, EV_2]);
    assert_eq!(
        state.core.window(w1).expect("w1 exists").workspace,
        2,
        "Mod+Shift+2 must move focused window to workspace 2 while Russian layout is active"
    );
}

#[test]
fn neo_layer4_modified_sym_triggers_mod_left_bind() {
    let (_display, mut state) =
        keyboard_state("kylver-neo-layer4-keybind-test", Size::new(1920, 1080));

    let _ = state.set_layout("master").expect("switch to master layout");
    let w1 = state.core.allocate_window_id();
    let w2 = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: w1 });
    state.dispatch(Action::WindowAdded { id: w2 });
    assert_eq!(state.core.focused_window(), Some(w2));
    let start_workspace = state.core.active_workspace();

    let keyboard = state.keyboard.clone();
    keyboard
        .set_xkb_config(
            &mut state,
            XkbConfig {
                layout: "de",
                variant: "neo",
                ..XkbConfig::default()
            },
        )
        .expect("compile de(neo) XKB keymap");

    // In de(neo), physical S is `i` on layer 1 and `Left` on layer 4 (Right Alt / Mod4).
    // Super + Right Alt + S must match `Mod+Left` (focus) via modified_sym(), NOT raw `Mod+I`
    // (workspace switch).
    chord(&mut state, 10, &[EV_LEFTMETA, EV_RIGHTALT, EV_S]);

    assert_eq!(
        state.core.active_workspace(),
        start_workspace,
        "Neo layer-4 S (modified `Left`) must not fire raw `Mod+I` workspace switch"
    );
    assert_eq!(state.core.focused_window(), Some(w1));

    // Control check: real Mod+Left produces the same focus change.
    state.dispatch(Action::FocusNext);
    chord(&mut state, 20, &[EV_LEFTMETA, EV_LEFT]);
    assert_eq!(state.core.focused_window(), Some(w1));

    // Also verify Neo layer-4 RightAlt+S (`Left`) navigates selection in overview.
    state.dispatch(Action::FocusNext);
    state.dispatch(Action::OpenOverview);
    let before_sel = state.core.overview().selected;
    chord(&mut state, 30, &[EV_RIGHTALT, EV_S]);
    assert_ne!(
        state.core.overview().selected,
        before_sel,
        "Neo layer-4 RightAlt+S (`Left`) must navigate overview selection"
    );
}

#[test]
fn alt_is_only_a_compositor_modifier_in_nested_sessions() {
    let (_display, mut state) = keyboard_state("kylver-alt-policy", Size::new(1280, 720));
    chord(&mut state, 10, &[EV_LEFTALT, EV_O]);
    assert!(!state.core.is_overview_active());
    chord(&mut state, 20, &[EV_LEFTMETA, EV_O]);
    assert!(state.core.is_overview_active());
    chord(&mut state, 30, &[EV_LEFTALT, EV_O]);
    assert!(state.core.is_overview_active());

    state.nested_alt_mod = true;
    chord(&mut state, 40, &[EV_LEFTALT, EV_O]);
    assert!(!state.core.is_overview_active());
    chord(&mut state, 50, &[EV_LEFTALT, EV_O]);
    assert!(state.core.is_overview_active());
}

#[test]
fn nested_fullscreen_toggle_round_trips_and_follows_rebindings() {
    let (_display, mut state) = keyboard_state("nested-fullscreen", Size::new(1280, 720));
    state.nested_alt_mod = true;
    let id = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id });
    chord(&mut state, 10, &[EV_LEFTALT, EV_F]);
    assert!(state.core.has_active_fullscreen());
    chord(&mut state, 20, &[EV_LEFTALT, EV_F]);
    assert!(!state.core.has_active_fullscreen());

    let mut overrides = kylver_luau::KeybindOverrides::default();
    overrides
        .bindings
        .insert("window_toggle_fullscreen".into(), "Mod+F2".into());
    state.workflow_registry.set_overrides(overrides);
    chord(&mut state, 30, &[EV_LEFTALT, EV_F2]);
    assert!(state.core.has_active_fullscreen());
    chord(&mut state, 40, &[EV_LEFTALT, EV_F]);
    assert!(state.core.has_active_fullscreen());
    chord(&mut state, 50, &[EV_LEFTALT, EV_F2]);
    assert!(!state.core.has_active_fullscreen());
}

#[test]
fn compositor_snapshot_omits_keybinds_while_active_keybind_summaries_track_overrides() {
    let (_display, mut state) = keyboard_state("snapshot-keybinds", Size::new(1280, 720));

    let snap = state.compositor_snapshot();
    let json = serde_json::to_string(&snap).expect("serialize snapshot");
    assert!(
        !json.contains("\"keybinds\""),
        "CompositorSnapshot must stay free of keybinds payload"
    );
    assert!(
        json.len() <= 3072,
        "CompositorSnapshot must stay inline-sized, got {} bytes",
        json.len()
    );

    let initial = state.active_keybind_summaries();
    assert!(
        initial
            .iter()
            .any(|kb| kb.id == "keybinds_cheatsheet" && kb.chord == "Mod+Slash" && !kb.overridden),
        "live keybind summaries must expose keybinds_cheatsheet"
    );

    let mut overrides = kylver_luau::KeybindOverrides::default();
    overrides
        .bindings
        .insert("keybinds_cheatsheet".into(), "Mod+F1".into());
    state.workflow_registry.set_overrides(overrides);
    let updated = state.active_keybind_summaries();
    assert!(
        updated
            .iter()
            .any(|kb| kb.id == "keybinds_cheatsheet" && kb.chord == "Mod+F1" && kb.overridden)
    );
}

#[test]
fn shift_chords_and_fullscreen_alt_policy_preserved() {
    let (_display, mut state) =
        keyboard_state("kylver-shift-fullscreen-keybind-test", Size::new(1280, 720));

    let w1 = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: w1 });
    assert_eq!(state.core.window(w1).expect("w1 exists").workspace, 1);

    // Mod+Shift+2 (modified `at`, raw `2`) must match `Mod+Shift+2`.
    chord(&mut state, 10, &[EV_LEFTMETA, EV_LEFTSHIFT, EV_2]);
    assert_eq!(state.core.window(w1).expect("w1 exists").workspace, 2);

    // Switch to workspace 2 and move back via Mod+Shift+1 (modified `exclam`, raw `1`).
    state.dispatch(Action::SwitchWorkspace(2));
    chord(&mut state, 20, &[EV_LEFTMETA, EV_LEFTSHIFT, EV_1]);
    assert_eq!(state.core.window(w1).expect("w1 exists").workspace, 1);

    // Make w1 fullscreen on workspace 1 via Mod+Shift+F.
    state.dispatch(Action::SwitchWorkspace(1));
    chord(&mut state, 30, &[EV_LEFTMETA, EV_LEFTSHIFT, EV_F]);
    assert!(state.core.has_active_fullscreen());

    // Even with the nested override, leave fullscreen clients their Alt shortcuts.
    state.nested_alt_mod = true;
    chord(&mut state, 40, &[EV_LEFTALT, EV_O]);
    assert!(
        !state.core.is_overview_active(),
        "Alt+O must not steal Alt while a fullscreen window is active"
    );

    // Super+O must still work while fullscreen is active.
    chord(&mut state, 50, &[EV_LEFTMETA, EV_O]);
    assert!(
        state.core.is_overview_active(),
        "Super+O must still open overview while a fullscreen window is active"
    );
}

#[test]
fn suppressed_keys_track_all_intercept_paths_and_clear_on_session_pause() {
    let (_display, mut state) =
        keyboard_state("kylver-suppressed-keys-unit-test", Size::new(1280, 720));

    let w1 = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id: w1 });

    check_repeat_suppression(&mut state);
    check_escape_suppression(&mut state);
    check_locked_media_and_vt(&mut state);
}

fn check_repeat_suppression(state: &mut KylverState) {
    // 1. Bound key press inserts into `suppressed_keys`, forwarded modifier does NOT.
    let mod_code = Keycode::new(EV_LEFTMETA + 8);
    let right_code = Keycode::new(EV_RIGHT + 8);
    state.handle_key_event(mod_code, KeyState::Pressed, 10);
    assert!(
        !state.is_key_suppressed(mod_code),
        "forwarded modifier must not be marked suppressed"
    );
    state.handle_key_event(right_code, KeyState::Pressed, 11);
    assert!(
        state.is_key_suppressed(right_code),
        "intercepted Mod+Right must mark Right as suppressed"
    );

    // Releasing Mod while holding Right, followed by a repeat Press of Right, keeps Right suppressed.
    state.handle_key_event(mod_code, KeyState::Released, 12);
    state.handle_key_event(right_code, KeyState::Pressed, 13);
    assert!(
        state.is_key_suppressed(right_code),
        "repeat press of an already-suppressed key must remain suppressed"
    );
    state.handle_key_event(right_code, KeyState::Released, 14);
    assert!(
        !state.is_key_suppressed(right_code),
        "releasing Right must consume and clear its suppressed entry"
    );
}

fn check_escape_suppression(state: &mut KylverState) {
    let mod_code = Keycode::new(EV_LEFTMETA + 8);
    // 2. DnD Escape intercept marks Esc suppressed until released.
    let esc_code = Keycode::new(EV_ESC + 8);
    state.dnd_active = true;
    state.handle_key_event(esc_code, KeyState::Pressed, 20);
    assert!(
        state.is_key_suppressed(esc_code),
        "DnD Escape intercept must mark Esc suppressed"
    );
    state.handle_key_event(esc_code, KeyState::Released, 21);
    assert!(!state.is_key_suppressed(esc_code));

    // 3. Mod+Escape locks the session; releasing Escape AFTER entering lock state must
    //    still consume `suppressed_keys` (so no stray Escape release leaks to lock surface).
    state.handle_key_event(mod_code, KeyState::Pressed, 30);
    state.handle_key_event(esc_code, KeyState::Pressed, 31);
    assert!(state.core.is_locked(), "Mod+Escape must lock the session");
    assert!(
        state.is_key_suppressed(esc_code),
        "Mod+Escape must remain suppressed across lock transition"
    );
    state.handle_key_event(esc_code, KeyState::Released, 32);
    assert!(
        !state.is_key_suppressed(esc_code),
        "releasing Escape while locked must consume its pre-lock suppressed entry"
    );
    state.handle_key_event(mod_code, KeyState::Released, 33);
}

fn check_locked_media_and_vt(state: &mut KylverState) {
    // 4. Locked-session allowlisted media key marks key suppressed until released.
    let vol_up_code = Keycode::new(EV_VOL_UP + 8);
    state.handle_key_event(vol_up_code, KeyState::Pressed, 40);
    assert!(
        state.is_key_suppressed(vol_up_code),
        "locked-session media key must be marked suppressed"
    );
    state.handle_key_event(vol_up_code, KeyState::Released, 41);
    assert!(!state.is_key_suppressed(vol_up_code));

    // 5. VT switch (Ctrl+Alt+F2) marks F2 suppressed while Ctrl/Alt stay unsuppressed;
    //    session pause clears `suppressed_keys`.
    let ctrl_code = Keycode::new(EV_LEFTCTRL + 8);
    let alt_code = Keycode::new(EV_LEFTALT + 8);
    let f2_code = Keycode::new(EV_F2 + 8);
    state.handle_key_event(ctrl_code, KeyState::Pressed, 50);
    state.handle_key_event(alt_code, KeyState::Pressed, 51);
    state.handle_key_event(f2_code, KeyState::Pressed, 52);
    assert_eq!(state.take_pending_vt_switch(), Some(2));
    for modifier in [ctrl_code, alt_code] {
        assert!(
            !state.is_key_suppressed(modifier),
            "VT switch suppressed modifier {modifier:?}"
        );
    }
    assert!(state.is_key_suppressed(f2_code));

    state.reset_input_state_for_session_pause();
    assert!(
        !state.is_key_suppressed(f2_code),
        "reset_input_state_for_session_pause must clear suppressed_keys"
    );
}

#[test]
fn seat_handler_led_state_changed_tracks_caps_num_scroll_lock_and_keymap_reload() {
    let (_display, mut state) = keyboard_state("kylver-led-state-test", Size::new(1280, 720));

    // Startup state has no active lock LEDs and no pending update yet.
    assert_eq!(state.take_pending_led_state(), None);
    assert_leds_off(state.current_led_state());

    // 1. Toggle Caps Lock ON through handle_key_event -> SeatHandler::led_state_changed fires.
    state.handle_key_event(Keycode::new(KEY_CAPSLOCK), KeyState::Pressed, 10);
    state.handle_key_event(Keycode::new(KEY_CAPSLOCK), KeyState::Released, 11);
    let pending_caps = state
        .take_pending_led_state()
        .expect("pressing Caps Lock must queue a pending LedState update");
    assert_eq!(pending_caps.caps, Some(true));
    assert!(
        !pending_caps.num.unwrap_or(false) && !pending_caps.scroll.unwrap_or(false),
        "only Caps should be lit: {pending_caps:?}"
    );
    check_pending_led_drained(&mut state, pending_caps);

    // 2. Toggle Num Lock ON -> both Caps and Num active.
    state.handle_key_event(Keycode::new(KEY_NUMLOCK), KeyState::Pressed, 20);
    state.handle_key_event(Keycode::new(KEY_NUMLOCK), KeyState::Released, 21);
    let pending_num = state
        .take_pending_led_state()
        .expect("pressing Num Lock must queue a pending LedState update");
    assert_eq!(pending_num.caps, Some(true));
    assert_eq!(pending_num.num, Some(true));
    assert_eq!(state.current_led_state(), pending_num);

    check_scroll_lock(&mut state);
    // 4. Toggle Caps Lock OFF -> Caps becomes false while Num remains true.
    state.handle_key_event(Keycode::new(KEY_CAPSLOCK), KeyState::Pressed, 40);
    state.handle_key_event(Keycode::new(KEY_CAPSLOCK), KeyState::Released, 41);
    let pending_caps_off = state
        .take_pending_led_state()
        .expect("toggling Caps Lock off must queue a pending LedState update");
    assert_eq!(pending_caps_off.caps, Some(false));
    assert_eq!(pending_caps_off.num, Some(true));

    check_led_resync(&mut state);
}

fn check_scroll_lock(state: &mut KylverState) {
    // 3. Toggle Scroll Lock ON (if mapped in the system XKB keymap) and also verify direct
    //    SeatHandler::led_state_changed delivery for Scroll Lock.
    state.handle_key_event(Keycode::new(KEY_SCROLLLOCK), KeyState::Pressed, 30);
    state.handle_key_event(Keycode::new(KEY_SCROLLLOCK), KeyState::Released, 31);
    if let Some(pending_scroll) = state.take_pending_led_state() {
        assert_eq!(pending_scroll.scroll, Some(true));
        assert_eq!(state.current_led_state(), pending_scroll);
    } else {
        let seat = state.seat.clone();
        let scroll_on = LedState {
            num: Some(true),
            caps: Some(true),
            scroll: Some(true),
        };
        SeatHandler::led_state_changed(state, &seat, scroll_on);
        assert_eq!(state.current_led_state(), scroll_on);
        assert_eq!(state.take_pending_led_state(), Some(scroll_on));
        assert_eq!(state.take_pending_led_state(), None);
    }
}

fn check_led_resync(state: &mut KylverState) {
    // 5. Keymap reload resets XKB state and queues updated LedState via Smithay's
    //    update_xkb_state -> SeatHandler::led_state_changed.
    let reloaded_cfg = KeyboardConfig {
        layout: "us,de".to_owned(),
        ..KeyboardConfig::default()
    };
    state
        .apply_keyboard_config_live(&reloaded_cfg)
        .expect("valid keymap reload must succeed");
    let pending_reload = state
        .take_pending_led_state()
        .expect("keymap reload resetting active Num Lock must queue a pending LedState update");
    assert_leds_off(pending_reload);
    assert!(!state.keyboard_locks.caps_lock && !state.keyboard_locks.num_lock);

    // 6. Direct KeyboardHandle::set_modifier_state (which does not invoke SeatHandler) is
    //    reconciled by sync_led_state_from_keyboard.
    let _ = state.keyboard.set_modifier_state(ModifiersState {
        caps_lock: true,
        num_lock: true,
        ..ModifiersState::default()
    });
    assert_eq!(state.take_pending_led_state(), None);
    assert!(state.sync_led_state_from_keyboard());
    let pending_synced = state
        .take_pending_led_state()
        .expect("sync_led_state_from_keyboard must queue changed LED state");
    assert_eq!(pending_synced.caps, Some(true));
    assert_eq!(pending_synced.num, Some(true));
    assert!(!state.sync_led_state_from_keyboard());
}

fn assert_leds_off(leds: LedState) {
    assert!(!leds.caps.unwrap_or(false));
    assert!(!leds.num.unwrap_or(false));
    assert!(!leds.scroll.unwrap_or(false));
}

fn check_pending_led_drained(state: &mut KylverState, pending_caps: LedState) {
    assert_eq!(state.current_led_state(), pending_caps);
    assert_eq!(
        state.take_pending_led_state(),
        None,
        "pending LedState must drain to None once consumed"
    );
}

#[test]
fn duplicate_modifier_press_clears_on_single_release() {
    let (_display, mut state) =
        keyboard_state("kylver-dup-modifier-unit-test", Size::new(1280, 720));

    let modifiers = [
        (EV_LEFTSHIFT, "shift"),
        (EV_LEFTCTRL, "ctrl"),
        (EV_LEFTALT, "alt"),
        (EV_LEFTMETA, "logo"),
    ];
    let mut t = 10;
    for (evdev, name) in modifiers {
        let code = Keycode::new(evdev + 8);
        state.handle_key_event(code, KeyState::Pressed, t);
        state.handle_key_event(code, KeyState::Pressed, t + 1);
        state.handle_key_event(code, KeyState::Released, t + 2);
        t += 10;

        let mods = state.keyboard.modifier_state();
        assert!(
            !mods.shift && !mods.ctrl && !mods.alt && !mods.logo,
            "{name} stayed stuck after duplicate press + single release: {mods:?}"
        );
        assert_eq!(mods.serialized.depressed, 0, "{name} depressed != 0");
    }

    let caps = Keycode::new(KEY_CAPSLOCK);
    state.handle_key_event(caps, KeyState::Pressed, t);
    state.handle_key_event(caps, KeyState::Pressed, t + 1);
    assert!(
        state.keyboard.modifier_state().caps_lock,
        "duplicate CapsLock press while held must not double-toggle off"
    );
    state.handle_key_event(caps, KeyState::Released, t + 2);
    assert!(state.keyboard.modifier_state().caps_lock);
}

#[test]
fn duplicate_press_still_forwards_repeatable_volume_key() {
    let workflows_root =
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../workflows");
    let display = Display::<KylverState>::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-dup-repeat-unit-test".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        Some(&workflows_root),
        None,
    )
    .expect("state");
    state.headless_mode = true;

    let vol_up = Keycode::new(EV_VOL_UP + 8);
    state.handle_key_event(vol_up, KeyState::Pressed, 10);
    assert!(state.is_key_suppressed(vol_up));
    state.handle_key_event(vol_up, KeyState::Pressed, 11);
    assert!(state.is_key_suppressed(vol_up));
    assert!(state.keyboard.pressed_keys().contains(&vol_up));
    state.handle_key_event(vol_up, KeyState::Released, 12);
    assert!(!state.is_key_suppressed(vol_up));
}
