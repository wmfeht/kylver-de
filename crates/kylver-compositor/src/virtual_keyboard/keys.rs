// SPDX-License-Identifier: MIT

//! Per-device key tracking and first-press / last-release delivery to the seat.

use smithay::{
    backend::input::{KeyState, Keycode},
    input::keyboard::{FilterResult, xkb},
    utils::SERIAL_COUNTER,
};

use super::{
    MAX_TRACKED_VK_PRESSED_KEYS, VirtualKeyboardId, VirtualKeyboardInstance,
    apply_effective_modifiers,
};
use crate::{
    ime::{ImeGrabbedKey, has_ime_keyboard_grab},
    state::KylverState,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyOrigin {
    Virtual,
    /// Seat XKB already saw the physical transition. Remember whether to sync modifiers on
    /// release even if the IME omits explicit `zwp_virtual_keyboard_v1::modifiers` updates.
    ImeEcho {
        mods_changed: bool,
    },
}

#[derive(Debug, Clone, Copy)]
pub(super) struct PressedVirtualKey {
    keycode: Keycode,
    origin: KeyOrigin,
}

impl VirtualKeyboardInstance {
    pub(super) fn holds_key(&self, keycode: Keycode) -> bool {
        self.pressed_keys.iter().any(|key| key.keycode == keycode)
    }

    pub(super) fn forget_ime_echoes(&mut self) {
        self.pressed_keys
            .retain(|key| key.origin == KeyOrigin::Virtual);
    }

    fn track_press(&mut self, key: PressedVirtualKey) {
        if self.holds_key(key.keycode) {
            return;
        }
        if self.pressed_keys.len() >= MAX_TRACKED_VK_PRESSED_KEYS {
            self.pressed_keys.remove(0);
        }
        self.pressed_keys.push(key);
        self.update_xkb(key, xkb::KeyDirection::Down);
    }

    fn take_press(&mut self, keycode: Keycode) -> Option<KeyOrigin> {
        let pos = self
            .pressed_keys
            .iter()
            .position(|key| key.keycode == keycode)?;
        let key = self.pressed_keys.remove(pos);
        self.update_xkb(key, xkb::KeyDirection::Up);
        Some(key.origin)
    }

    fn update_xkb(&mut self, key: PressedVirtualKey, direction: xkb::KeyDirection) {
        if key.origin == KeyOrigin::Virtual
            && let Some(xkb) = self.xkb_state.as_mut()
        {
            let _ = xkb.update_key(key.keycode, direction);
            self.modifiers.mods.update_with(xkb);
        }
    }
}

fn owns_grab(state: &KylverState, id: VirtualKeyboardId) -> bool {
    let Some(inst) = state.virtual_keyboards.instances.get(&id) else {
        return false;
    };
    state.ime.input_method_client_id() == Some(&inst.client_id) && has_ime_keyboard_grab(state)
}

fn echo_snapshot(
    state: &mut KylverState,
    id: VirtualKeyboardId,
    keycode: Keycode,
    time: u32,
) -> Option<ImeGrabbedKey> {
    if !owns_grab(state, id) {
        return None;
    }
    state
        .ime
        .client_keys
        .delayed_press(keycode, time)
        .or_else(|| state.ime.grabbed_physical_key(keycode))
}

pub(super) fn press(state: &mut KylverState, id: VirtualKeyboardId, keycode: Keycode, time: u32) {
    let has_grab = has_ime_keyboard_grab(state);
    let held_by_vk = state.virtual_keyboards.any_holds_key(keycode);
    let snapshot = echo_snapshot(state, id, keycode, time);
    let Some(inst) = state.virtual_keyboards.instances.get_mut(&id) else {
        return;
    };
    let physically_held = state.xkb_runtime.pressed_keycodes().contains(&keycode);
    let origin = match &snapshot {
        Some(snap) => KeyOrigin::ImeEcho {
            mods_changed: snap.mods_changed,
        },
        None if has_grab && physically_held => KeyOrigin::ImeEcho {
            mods_changed: false,
        },
        None => KeyOrigin::Virtual,
    };
    inst.track_press(PressedVirtualKey { keycode, origin });
    if held_by_vk {
        return;
    }
    match origin {
        KeyOrigin::ImeEcho { .. } => {
            state.handle_ime_echoed_press(keycode, time, snapshot.as_ref());
        }
        KeyOrigin::Virtual if !physically_held => {
            state.handle_key_event(keycode, KeyState::Pressed, time);
        }
        KeyOrigin::Virtual => {}
    }
}

fn release_origin(
    state: &mut KylverState,
    id: VirtualKeyboardId,
    keycode: Keycode,
) -> Option<KeyOrigin> {
    let tracked = state
        .virtual_keyboards
        .instances
        .get_mut(&id)
        .and_then(|inst| inst.take_press(keycode));
    // After a re-grab the new VK never saw the press, but the focused client
    // did. Complete it at the IME's position in the event stream.
    if tracked.is_some() || !owns_grab(state, id) {
        return tracked;
    }
    let release = state.ime.client_keys.pending_release(keycode)?;
    Some(KeyOrigin::ImeEcho {
        mods_changed: release.modifiers.is_some(),
    })
}

pub(super) fn release(state: &mut KylverState, id: VirtualKeyboardId, keycode: Keycode, time: u32) {
    let origin = release_origin(state, id, keycode);
    let held_by_vk = state.virtual_keyboards.any_holds_key(keycode);
    if let Some(KeyOrigin::ImeEcho { mods_changed }) = origin {
        if !held_by_vk {
            state.handle_ime_echoed_release(keycode, time, mods_changed);
        }
        return;
    }

    if !held_by_vk && should_release_seat_key(state, keycode, origin.is_some()) {
        state.handle_key_event(keycode, KeyState::Released, time);
    }
    apply_effective_modifiers(state, true);
}

fn should_release_seat_key(state: &KylverState, keycode: Keycode, tracked: bool) -> bool {
    if state.xkb_runtime.pressed_keycodes().contains(&keycode) {
        return false;
    }
    // A press may have aged out of the bounded device list while still down on the seat.
    tracked || state.keyboard.pressed_keys().contains(&keycode)
}

impl PressedVirtualKey {
    pub(super) fn release_on_disconnect(self, state: &mut KylverState) {
        let keycode = self.keycode;
        if state.virtual_keyboards.any_holds_key(keycode) {
            return;
        }
        if let KeyOrigin::ImeEcho { mods_changed } = self.origin {
            state.handle_ime_echoed_release(keycode, 0, mods_changed);
            return;
        }
        if state.xkb_runtime.pressed_keycodes().contains(&keycode) {
            return;
        }
        if !state.core.is_locked() {
            state.handle_key_event(keycode, KeyState::Released, 0);
            return;
        }

        // Clear seat state without leaking the pre-lock key to the lock surface.
        let keyboard = state.keyboard.clone();
        let _ = keyboard.input::<(), _>(
            state,
            keycode,
            KeyState::Released,
            SERIAL_COUNTER.next_serial(),
            0,
            |state, modifiers, _| {
                state.modifiers = *modifiers;
                let _ = state.take_suppressed_key(keycode);
                FilterResult::Intercept(())
            },
        );
    }
}
