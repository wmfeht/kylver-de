//! Delivery and compositor-shortcut interception for `zwp_virtual_keyboard_v1` keystrokes echoed
//! back from an active `zwp_input_method_keyboard_grab_v2` (e.g. `fcitx5`) on [`KylverState`].

use std::time::Instant;

use kylver_core::Action;
use smithay::{
    backend::input::{KeyState, Keycode},
    input::keyboard::{KeyboardTarget, Keysym, xkb},
    reexports::wayland_server::{
        Resource, backend::ClientId, protocol::wl_keyboard::KeyState as WlKeyState,
    },
    utils::{SERIAL_COUNTER, Serial},
    wayland::seat::WaylandFocus,
};

use super::{KylverState, input_key_repeat::WorkflowKeyQuery, input_keyboard::is_escape_key};

struct EchoedKeyDelivery {
    keycode: Keycode,
    key_state: KeyState,
    time: u32,
    serial: Serial,
    sync_modifiers: bool,
}

fn collect_snapshot_candidate_syms(snap: &crate::ime::ImeGrabbedKey) -> ([Keysym; 3], usize) {
    let mut syms = [Keysym::new(xkb::keysyms::KEY_NoSymbol); 3];
    let mut len = 0_usize;
    for sym in [Some(snap.mod_sym), Some(snap.raw_sym), snap.latin_sym]
        .into_iter()
        .flatten()
    {
        if sym.raw() != xkb::keysyms::KEY_NoSymbol && !syms[..len].contains(&sym) {
            syms[len] = sym;
            len += 1;
        }
    }
    (syms, len)
}

impl KylverState {
    fn deliver_ime_echoed_key_to_focused_client(
        &mut self,
        delivery: &EchoedKeyDelivery,
    ) -> Option<ClientId> {
        let keyboard = self.keyboard.clone();
        let focus = keyboard.current_focus()?;
        let surface = focus.wl_surface()?;
        let client = surface.client()?;
        let wl_state: WlKeyState = delivery.key_state.into();
        let evdev = delivery.keycode.raw().saturating_sub(8);
        for kbd in keyboard.client_keyboards(&client) {
            kbd.key(delivery.serial.into(), delivery.time, evdev, wl_state);
        }
        if delivery.sync_modifiers {
            let seat = self.seat.clone();
            let mods = keyboard.modifier_state();
            KeyboardTarget::modifiers(&focus, &seat, self, mods, delivery.serial);
        }
        Some(client.id())
    }

    fn try_intercept_ime_echoed_escape(
        &mut self,
        snap: &crate::ime::ImeGrabbedKey,
        delivery: &EchoedKeyDelivery,
    ) -> bool {
        if !is_escape_key(snap.mod_sym, snap.raw_sym) {
            return false;
        }
        if self.dnd_active {
            self.suppressed_keys.insert(delivery.keycode);
            self.cancel_dnd(delivery.serial, delivery.time);
            return true;
        }
        if self.core.active_grab().is_some() {
            self.suppressed_keys.insert(delivery.keycode);
            self.dispatch(Action::CancelGrab);
            return true;
        }
        false
    }

    fn try_intercept_ime_echoed_press(
        &mut self,
        snap: &crate::ime::ImeGrabbedKey,
        delivery: &EchoedKeyDelivery,
    ) -> bool {
        if self.try_intercept_ime_echoed_escape(snap, delivery) {
            return true;
        }
        let (candidate_syms, sym_count) = collect_snapshot_candidate_syms(snap);
        let query = WorkflowKeyQuery {
            modifiers: &snap.modifiers,
            has_active_fullscreen: self.core.has_active_fullscreen(),
            locked: false,
            is_repeat: false,
        };
        let Some((_chord, _, actions)) =
            self.dispatch_workflow_key_syms(&candidate_syms[..sym_count], &query)
        else {
            return false;
        };
        self.suppressed_keys.insert(delivery.keycode);
        let had_actions = !actions.is_empty();
        for action in actions {
            self.dispatch(action);
        }
        if had_actions && self.dnd_active {
            self.refresh_pointer_focus(delivery.time);
        }
        true
    }

    /// Delivers a `zwp_virtual_keyboard_v1` key event that echoes a physically held key forwarded
    /// through an active `zwp_input_method_keyboard_grab_v2` (e.g. `fcitx5` passing through an
    /// unconsumed keystroke) directly to compositor keybind evaluation / the focused Wayland
    /// client without mutating `state.keyboard`'s XKB state a second time.
    pub(crate) fn handle_ime_echoed_virtual_key(
        &mut self,
        keycode: Keycode,
        key_state: KeyState,
        time: u32,
        grabbed_snapshot: Option<crate::ime::ImeGrabbedKey>,
        sync_modifiers_on_delivery: bool,
    ) {
        if self.core.is_locked() {
            return;
        }
        let delivery = EchoedKeyDelivery {
            keycode,
            key_state,
            time,
            serial: SERIAL_COUNTER.next_serial(),
            sync_modifiers: sync_modifiers_on_delivery,
        };
        if key_state == KeyState::Released {
            if !self.suppressed_keys.remove(&keycode) {
                let _ = self.deliver_ime_echoed_key_to_focused_client(&delivery);
            }
            return;
        }
        if let Some(ref snap) = grabbed_snapshot
            && self.try_intercept_ime_echoed_press(snap, &delivery)
        {
            return;
        }
        if let Some(client_id) = self.deliver_ime_echoed_key_to_focused_client(&delivery) {
            self.record_input_serial(delivery.serial, client_id, Instant::now());
        }
    }
}
