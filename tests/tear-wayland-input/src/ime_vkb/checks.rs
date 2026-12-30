// SPDX-License-Identifier: MIT

use kylver_compositor::ime::{compute_ime_popup_position, has_ime_keyboard_grab};
use smithay::input::keyboard::ModifiersState;
use smithay::utils::{Rectangle, Size as SmithaySize};
use tear_host::Failure;

use super::engine::{ImeVkbApp, OUTPUT_H, OUTPUT_W};

pub fn verify_clean_keyboard_state(app: &ImeVkbApp) -> Option<Failure> {
    check_seat_keys_clean(app)
        .or_else(|| check_seat_modifiers_clean(app))
        .or_else(|| check_focused_client_clean(app))
        .or_else(|| check_no_dangling_popups(app))
}

fn check_seat_keys_clean(app: &ImeVkbApp) -> Option<Failure> {
    let seat_pressed = app.comp.state.keyboard.pressed_keys();
    if !seat_pressed.is_empty() {
        return Some(Failure::assert(
            "no-stuck-seat-keys",
            format!("seat keyboard still has pressed keys after teardown: {seat_pressed:?}"),
        ));
    }
    let xkb_pressed = app.comp.state.xkb_runtime.pressed_keycodes();
    if !xkb_pressed.is_empty() {
        return Some(Failure::assert(
            "no-stuck-xkb-keys",
            format!("XkbRuntimeState still has pressed keys after teardown: {xkb_pressed:?}"),
        ));
    }
    None
}

fn has_transient_mod(mods: &ModifiersState) -> bool {
    mods.ctrl || mods.alt || mods.shift || mods.logo
}

fn known_bug_with_msg(id: &str, issue: &str, msg: String) -> Failure {
    let mut f = Failure::known_bug(id).with_issue(issue);
    f.message = msg;
    f
}

fn check_seat_modifiers_clean(app: &ImeVkbApp) -> Option<Failure> {
    let mods = app.comp.state.keyboard.modifier_state();
    if !has_transient_mod(&mods) {
        return None;
    }
    let msg = format!(
        "transient modifiers stuck after teardown: {mods:?} (duplicate_mod_press={})",
        app.saw_duplicate_physical_mod_press
    );
    if app.saw_duplicate_physical_mod_press {
        Some(known_bug_with_msg(
            "duplicate-modifier-press-sticks-xkb",
            "#832",
            msg,
        ))
    } else {
        Some(Failure::assert("no-stuck-transient-modifiers", msg))
    }
}

fn check_focused_client_clean(app: &ImeVkbApp) -> Option<Failure> {
    let idx = app.focused_app?;
    let client = &app.apps[idx].state;
    if !client.pressed_keys.is_empty() {
        let msg = format!(
            "focused app {idx} still has stuck wl_keyboard keys after teardown: {:?} (kbd_log={:?}, paused_while_locked={})",
            client.pressed_keys, client.kbd_events, app.paused_while_locked_with_held_keys,
        );
        return if app.paused_while_locked_with_held_keys {
            Some(known_bug_with_msg(
                "xkb-pause-leaks-forwarded-pressed-keys",
                "#831",
                msg,
            ))
        } else {
            Some(Failure::assert("no-stuck-client-keys", msg))
        };
    }
    let cm = &client.modifiers;
    if cm.depressed == 0 && cm.latched == 0 {
        return None;
    }
    let msg = format!(
        "focused app {idx} still has stuck wl_keyboard modifiers after teardown: depressed={} latched={} locked={} group={}",
        cm.depressed, cm.latched, cm.locked, cm.group
    );
    if app.saw_duplicate_physical_mod_press {
        Some(known_bug_with_msg(
            "duplicate-modifier-press-sticks-xkb",
            "#832",
            msg,
        ))
    } else {
        Some(Failure::assert("no-stuck-client-modifiers", msg))
    }
}

fn check_no_dangling_popups(app: &ImeVkbApp) -> Option<Failure> {
    app.comp.state.ime.has_visible_popups().then(|| {
        Failure::assert(
            "no-dangling-ime-popups",
            "visible IME popups remain after IME disconnect",
        )
    })
}

pub fn check_step_invariants(app: &ImeVkbApp) -> Option<Failure> {
    check_ime_presence(app)
        .or_else(|| check_lock_isolation(app))
        .or_else(|| check_popup_bounds(app))
        .or_else(|| check_text_input_focus(app))
        .or_else(|| check_xkb_and_errors(app))
}

fn check_ime_presence(app: &ImeVkbApp) -> Option<Failure> {
    if app.comp.state.ime.has_input_method() != app.ime.is_some() {
        return Some(Failure::assert(
            "ime-presence-matches",
            format!(
                "ime.has_input_method()={} but primary ime connected={}",
                app.comp.state.ime.has_input_method(),
                app.ime.is_some()
            ),
        ));
    }
    if app.ime.is_none() && app.comp.state.ime.has_visible_popups() {
        return Some(Failure::assert(
            "ime-disconnect-clears-popups",
            "visible IME popups leaked after IME disconnected",
        ));
    }
    None
}

fn check_lock_isolation(app: &ImeVkbApp) -> Option<Failure> {
    if !app.comp.state.core.is_locked() {
        return None;
    }
    if has_ime_keyboard_grab(&app.comp.state) {
        return Some(Failure::assert(
            "locked-clears-ime-grab",
            "IME keyboard grab remained active while session is locked",
        ));
    }
    if app.comp.state.ime.has_visible_popups() {
        return Some(Failure::assert(
            "locked-clears-ime-popups",
            "IME popup remained visible while session is locked",
        ));
    }
    None
}

fn origin_outside_output(x: i32, y: i32) -> bool {
    x < 0 || y < 0 || x >= OUTPUT_W || y >= OUTPUT_H
}

fn check_popup_bounds(app: &ImeVkbApp) -> Option<Failure> {
    for popup in app.comp.state.ime.visible_popups() {
        if origin_outside_output(popup.origin.x, popup.origin.y) {
            return Some(Failure::assert(
                "ime-popup-clamped",
                format!(
                    "IME popup origin ({}, {}) outside output {}x{}",
                    popup.origin.x, popup.origin.y, OUTPUT_W, OUTPUT_H
                ),
            ));
        }
    }
    let clamped = compute_ime_popup_position(
        Rectangle::new((1200, 680).into(), (400, 300).into()),
        Rectangle::new((100, 60).into(), (2, 18).into()),
        SmithaySize::from((160, 64)),
        SmithaySize::from((OUTPUT_W, OUTPUT_H)),
    );
    let clamped_ok = clamped.x >= 0
        && clamped.y >= 0
        && clamped.x + 160 <= OUTPUT_W
        && clamped.y + 64 <= OUTPUT_H;
    (!clamped_ok).then(|| {
        Failure::assert(
            "compute-popup-clamp-bounds",
            format!("compute_ime_popup_position failed to clamp: {clamped:?}"),
        )
    })
}

fn check_text_input_focus(app: &ImeVkbApp) -> Option<Failure> {
    if app.apps[0].state.text_entered && app.apps[1].state.text_entered {
        return Some(Failure::assert(
            "text-input-single-focus",
            "both text_input clients simultaneously believe they are entered",
        ));
    }
    let any_entered = app.apps[0].state.text_entered || app.apps[1].state.text_entered;
    if app.comp.state.core.is_locked() && any_entered {
        return Some(Failure::assert(
            "text-input-cleared-on-lock",
            "a text_input client remained entered while session is locked",
        ));
    }
    check_focused_text_input_entered(app)
}

fn check_focused_text_input_entered(app: &ImeVkbApp) -> Option<Failure> {
    if app.ime.is_none() || app.comp.state.core.is_locked() {
        return None;
    }
    let idx = app.focused_app?;
    (!app.apps[idx].state.text_entered).then(|| {
        Failure::assert(
            "text-input-matches-focus",
            format!("focused app {idx} did not receive text_input enter with active IME"),
        )
    })
}

fn check_xkb_and_errors(app: &ImeVkbApp) -> Option<Failure> {
    let count = app.comp.state.xkb_runtime.layout_count();
    let active = app.comp.state.xkb_runtime.active_layout_index() as usize;
    if count > 0 && active >= count {
        return Some(Failure::assert(
            "xkb-active-layout-in-bounds",
            format!("active layout index {active} out of bounds for count {count}"),
        ));
    }
    if let Some(ime) = app.ime.as_ref()
        && !ime.display_errors.is_empty()
    {
        return Some(Failure::assert(
            "ime-no-protocol-errors",
            format!(
                "IME client received wl_display.error: {:?}",
                ime.display_errors
            ),
        ));
    }
    check_vkb_protocol_errors(app)
}

fn check_vkb_protocol_errors(app: &ImeVkbApp) -> Option<Failure> {
    let vkb = app.vkb.as_ref()?;
    if vkb.display_errors.is_empty() {
        return None;
    }
    let msg = format!(
        "VKB client received wl_display.error: {:?} (keymap_only_while_locked={})",
        vkb.display_errors, app.vkb_keymap_only_while_locked
    );
    if app.vkb_keymap_only_while_locked {
        Some(known_bug_with_msg(
            "vkb-keymap-dropped-while-locked",
            "#836",
            msg,
        ))
    } else {
        Some(Failure::assert("vkb-no-protocol-errors", msg))
    }
}
