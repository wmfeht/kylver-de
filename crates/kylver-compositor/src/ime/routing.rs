//! Arbitration between compositor shortcuts, physical IME grabs and virtual input.
use super::{ImeKeyRouting, ImeState, KylverState, should_bypass_ime_grab};
use crate::state::vt_switch_target;
use smithay::{
    backend::input::{KeyState, Keycode},
    input::keyboard::{
        FilterResult, KeyboardHandle, KeyboardTarget, Keysym, KeysymHandle, ModifiersState, xkb,
    },
    reexports::wayland_server::{Resource, protocol::wl_keyboard::KeyState as WlKeyState},
    utils::Serial,
    wayland::{input_method::InputMethodKeyboardGrab, seat::WaylandFocus},
};
use std::{
    collections::HashSet,
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
};

/// Smithay tracks keys forwarded to the grab, even when the IME consumes them.
/// Only a press actually delivered to the current focus needs a matching release.
#[derive(Debug, Default)]
pub(crate) struct ClientKeys {
    down: HashSet<Keycode>,
    pending: Vec<PendingRelease>,
    // A quick tap can be physically over before the IME echoes even its press.
    // Consumed taps never get an echo, so keep only a bounded history.
    taps: Vec<(ImeGrabbedKey, PendingRelease)>,
}

#[derive(Debug)]
pub(crate) struct PendingRelease {
    keycode: Keycode,
    time: u32,
    pub(crate) modifiers: Option<ModifiersState>,
}

impl ClientKeys {
    pub(crate) fn reset(&mut self, keys: &[KeysymHandle<'_>]) {
        self.pending.clear();
        self.taps.clear();
        self.down.clear();
        self.down.extend(keys.iter().map(KeysymHandle::raw_code));
    }

    pub(crate) fn record(&mut self, keycode: Keycode, state: KeyState) {
        match state {
            KeyState::Pressed => {
                self.down.insert(keycode);
            }
            KeyState::Released => {
                self.down.remove(&keycode);
                self.pending.retain(|release| release.keycode != keycode);
            }
        }
    }

    fn released(&mut self, release: PendingRelease, press: Option<ImeGrabbedKey>) {
        // If the previous up is still in flight, the visible press belongs
        // to the previous tap, not this one.
        if self.down.contains(&release.keycode) && self.pending_release(release.keycode).is_none() {
            self.queue(release);
        } else if let Some(press) = press {
            if self.taps.len() == MAX_TRACKED_IME_GRABBED_KEYS {
                self.taps.remove(0);
            }
            self.taps.push((press, release));
        }
    }

    fn queue(&mut self, release: PendingRelease) {
        if !self.pending.iter().any(|r| r.keycode == release.keycode) {
            self.pending.push(release);
        }
    }

    pub(crate) fn delayed_press(&mut self, keycode: Keycode, time: u32) -> Option<ImeGrabbedKey> {
        // Fcitx uses the original event timestamp. Allow echoes stamped during
        // the tap, including across the u32 millisecond clock wrap.
        let index = self.taps.iter().position(|(press, release)| {
            press.keycode == keycode
                && time.wrapping_sub(press.time) <= release.time.wrapping_sub(press.time)
        })?;
        let (press, release) = self.taps.remove(index);
        self.queue(release);
        Some(press)
    }

    pub(crate) fn pending_release(&self, keycode: Keycode) -> Option<&PendingRelease> {
        self.pending
            .iter()
            .find(|release| release.keycode == keycode)
    }
}

/// RAII re-entrancy guard incrementing and decrementing `virtual_keyboard_dispatch_depth` around
/// `zwp_virtual_keyboard_v1` dispatch so depth can never leak on early returns or panics.
#[derive(Debug)]
pub struct VirtualKeyboardDispatchGuard {
    depth: Arc<AtomicU32>,
}

impl Drop for VirtualKeyboardDispatchGuard {
    fn drop(&mut self) {
        let _ = self
            .depth
            .try_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                Some(current.saturating_sub(1))
            });
    }
}

/// Maximum number of simultaneously held physical keys tracked while forwarded to an active
/// `zwp_input_method_keyboard_grab_v2`.
const MAX_TRACKED_IME_GRABBED_KEYS: usize = 64;

/// Snapshot of a physically pressed key forwarded to an active `zwp_input_method_keyboard_grab_v2`.
///
/// Captures the XKB keysyms and modifier state computed during the physical press so when the IME
/// daemon echoes the unconsumed key back via `zwp_virtual_keyboard_v1`, the compositor can
/// evaluate compositor keybinds and deliver the key to the focused client without feeding a
/// duplicate `xkb_state_update_key` into `state.keyboard`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ImeGrabbedKey {
    pub(crate) keycode: Keycode,
    time: u32,
    pub(crate) modifiers: ModifiersState,
    pub(crate) mod_sym: Keysym,
    pub(crate) raw_sym: Keysym,
    pub(crate) latin_sym: Option<Keysym>,
    pub(crate) mods_changed: bool,
}

pub(super) const fn is_reserved_key(
    modifiers: &ModifiersState,
    keysym: Keysym,
    dnd_active: bool,
) -> bool {
    let raw = keysym.raw();
    is_vt_switch(modifiers, raw)
        || (dnd_active && raw == xkb::keysyms::KEY_Escape)
        || modifiers.logo
        || is_reserved_hardware_key(raw)
        || is_window_switch(modifiers, raw)
}

const fn is_window_switch(modifiers: &ModifiersState, raw: u32) -> bool {
    modifiers.alt && matches!(raw, xkb::keysyms::KEY_Tab | xkb::keysyms::KEY_ISO_Left_Tab)
}

const fn is_vt_switch(modifiers: &ModifiersState, raw: u32) -> bool {
    vt_switch_target(raw).is_some()
        || (modifiers.ctrl
            && modifiers.alt
            && matches!(raw, xkb::keysyms::KEY_F1..=xkb::keysyms::KEY_F12))
}

const fn is_reserved_hardware_key(raw: u32) -> bool {
    matches!(
        raw,
        xkb::keysyms::KEY_Print
            | xkb::keysyms::KEY_XF86AudioRaiseVolume
            | xkb::keysyms::KEY_XF86AudioLowerVolume
            | xkb::keysyms::KEY_XF86AudioMute
            | xkb::keysyms::KEY_XF86AudioMicMute
            | xkb::keysyms::KEY_XF86AudioPlay
            | xkb::keysyms::KEY_XF86AudioPause
            | xkb::keysyms::KEY_XF86AudioNext
            | xkb::keysyms::KEY_XF86AudioPrev
            | xkb::keysyms::KEY_XF86AudioStop
            | xkb::keysyms::KEY_XF86MonBrightnessUp
            | xkb::keysyms::KEY_XF86MonBrightnessDown
            | xkb::keysyms::KEY_XF86KbdBrightnessUp
            | xkb::keysyms::KEY_XF86KbdBrightnessDown
            | xkb::keysyms::KEY_XF86ScreenSaver
            | xkb::keysyms::KEY_XF86PowerOff
            | xkb::keysyms::KEY_XF86Sleep
            | xkb::keysyms::KEY_XF86Suspend
            | xkb::keysyms::KEY_XF86Hibernate
    )
}

/// Returns `true` when `keyboard` currently has a Smithay [`InputMethodKeyboardGrab`] installed.
#[must_use]
pub fn is_ime_keyboard_grab(keyboard: &KeyboardHandle<KylverState>) -> bool {
    keyboard
        .with_grab(|_, grab| grab.downcast_ref::<InputMethodKeyboardGrab>().is_some())
        .unwrap_or(false)
}

/// Returns `true` when the primary seat keyboard currently has a Smithay
/// [`InputMethodKeyboardGrab`] installed.
#[must_use]
pub fn has_ime_keyboard_grab(state: &KylverState) -> bool {
    is_ime_keyboard_grab(&state.keyboard)
}

/// Unsets an active [`InputMethodKeyboardGrab`] on `state.keyboard` without disturbing any other
/// grab type (such as `xdg_popup` grabs). Returns `true` if an IME grab was removed.
pub fn unset_ime_keyboard_grab(state: &mut KylverState) -> bool {
    if has_ime_keyboard_grab(state) {
        let keyboard = state.keyboard.clone();
        keyboard.unset_grab(state);
        finish_keyboard_grab(state);
        true
    } else {
        false
    }
}

pub(super) fn finish_keyboard_grab(state: &mut KylverState) {
    state.ime.clear_grabbed_physical_keys();
    state.ime.client_keys.taps.clear();
    crate::virtual_keyboard::on_ime_keyboard_grab_ended(state);
    // The old grab can no longer echo releases already sent to it. Keys still
    // physically held stay down until the hardware releases them.
    for release in std::mem::take(&mut state.ime.client_keys.pending) {
        // A second press can arrive while the first up is in flight. If the
        // client saw no transition, the next hardware up closes the pair.
        if state
            .xkb_runtime
            .pressed_keycodes()
            .contains(&release.keycode)
        {
            continue;
        }
        if state.ime.client_keys.down.contains(&release.keycode)
            && !state.virtual_keyboards.any_holds_key(release.keycode)
        {
            // The grab is gone; reconcile modifiers with the final live seat.
            state.handle_ime_echoed_release(
                release.keycode,
                release.time,
                release.modifiers.is_some(),
            );
        }
    }
}

fn accepts_physical_input(state: &KylverState) -> bool {
    !state.core.is_locked()
        && !state.shell.is_capture_overlay_visible()
        && !state.ime.is_virtual_keyboard_dispatching()
}

pub(super) struct KeyEvent {
    pub(super) keyboard: KeyboardHandle<KylverState>,
    pub(super) keycode: Keycode,
    pub(super) key_state: KeyState,
    pub(super) serial: Serial,
    pub(super) time: u32,
}

struct PhysicalKeySnapshot {
    modifiers: ModifiersState,
    mod_sym: Keysym,
    raw_sym: Keysym,
    latin_sym: Option<Keysym>,
}

enum InterceptDecision<T> {
    ForwardToIme(PhysicalKeySnapshot),
    Bypass {
        result: FilterResult<T>,
        suppress_ime_forward: bool,
        snapshot: PhysicalKeySnapshot,
    },
}

impl KeyEvent {
    pub(super) fn route<T>(
        &self,
        state: &mut KylverState,
        has_ime_grab: bool,
        compositor_filter: impl FnOnce(
            &mut KylverState,
            &ModifiersState,
            KeysymHandle<'_>,
        ) -> FilterResult<T>,
    ) -> ImeKeyRouting<T> {
        let virtual_input = !state.core.is_locked() && state.ime.is_virtual_keyboard_dispatching();
        if virtual_input && has_ime_grab {
            return self.route_virtual(state, compositor_filter);
        }
        if accepts_physical_input(state) && has_ime_grab {
            return self.route_grabbed(state, compositor_filter);
        }
        ImeKeyRouting::Fallthrough(self.keyboard.input(
            state,
            self.keycode,
            self.key_state,
            self.serial,
            self.time,
            compositor_filter,
        ))
    }

    fn route_virtual<T>(
        &self,
        state: &mut KylverState,
        filter: impl FnOnce(&mut KylverState, &ModifiersState, KeysymHandle<'_>) -> FilterResult<T>,
    ) -> ImeKeyRouting<T> {
        let (decision, mods_changed) =
            self.keyboard
                .input_intercept(state, self.keycode, self.key_state, filter);
        match decision {
            FilterResult::Intercept(val) => ImeKeyRouting::Fallthrough(Some(val)),
            FilterResult::Forward => {
                self.send_to_client(state, mods_changed);
                ImeKeyRouting::Fallthrough(None)
            }
        }
    }

    fn send_to_client(&self, state: &mut KylverState, mods_changed: bool) {
        let keyboard = &self.keyboard;
        let Some(focus) = keyboard.current_focus() else {
            return;
        };
        let Some(surface) = focus.wl_surface() else {
            return;
        };
        let Some(client) = surface.client() else {
            return;
        };
        let Self {
            keycode,
            key_state,
            serial,
            time,
            ..
        } = *self;
        let wl_state: WlKeyState = key_state.into();
        let evdev = keycode.raw().saturating_sub(8);
        state.ime.client_keys.record(keycode, key_state);
        for kbd in keyboard.client_keyboards(&client) {
            kbd.key(serial.into(), time, evdev, wl_state);
        }
        if mods_changed {
            let seat = state.seat.clone();
            let mods = keyboard.modifier_state();
            KeyboardTarget::modifiers(&focus, &seat, state, mods, serial);
        }
    }

    fn route_grabbed<T>(
        &self,
        state: &mut KylverState,
        compositor_filter: impl FnOnce(
            &mut KylverState,
            &ModifiersState,
            KeysymHandle<'_>,
        ) -> FilterResult<T>,
    ) -> ImeKeyRouting<T> {
        let keycode = self.keycode;
        let (decision, mods_changed) = self.keyboard.input_intercept(
            state,
            keycode,
            self.key_state,
            |state, modifiers, keysym_handle| {
                state.modifiers = *modifiers;
                let mod_sym = keysym_handle.modified_sym();
                let raw_sym = keysym_handle.raw_syms().first().copied().unwrap_or(mod_sym);
                let latin_sym = keysym_handle.raw_latin_sym_or_raw_current_sym();
                let snapshot = PhysicalKeySnapshot {
                    modifiers: *modifiers,
                    mod_sym,
                    raw_sym,
                    latin_sym,
                };
                let overview_active = state.core.is_overview_active();
                let dnd_active = state.dnd_active;
                let session_locked = state.core.is_locked();

                let bypass = state.is_key_suppressed(keycode)
                    || should_bypass_ime_grab(
                        modifiers,
                        mod_sym,
                        overview_active,
                        dnd_active,
                        session_locked,
                    )
                    || should_bypass_ime_grab(
                        modifiers,
                        raw_sym,
                        overview_active,
                        dnd_active,
                        session_locked,
                    );
                if bypass {
                    InterceptDecision::Bypass {
                        result: compositor_filter(state, modifiers, keysym_handle),
                        suppress_ime_forward: overview_active || dnd_active,
                        snapshot,
                    }
                } else {
                    InterceptDecision::ForwardToIme(snapshot)
                }
            },
        );

        self.apply_decision(state, decision, mods_changed)
    }

    fn apply_decision<T>(
        &self,
        state: &mut KylverState,
        decision: InterceptDecision<T>,
        mods_changed: bool,
    ) -> ImeKeyRouting<T> {
        let Self {
            keycode, key_state, ..
        } = *self;
        match decision {
            InterceptDecision::ForwardToIme(snapshot) => {
                self.forward_grabbed(state, snapshot, mods_changed);
                ImeKeyRouting::HandledByIme
            }
            InterceptDecision::Bypass {
                result: FilterResult::Intercept(val),
                ..
            } => {
                if key_state == KeyState::Released {
                    state.ime.remove_grabbed_physical_key(keycode);
                }
                ImeKeyRouting::Fallthrough(Some(val))
            }
            InterceptDecision::Bypass {
                result: FilterResult::Forward,
                suppress_ime_forward,
                snapshot,
            } => {
                if state.core.is_locked() {
                    let _ = unset_ime_keyboard_grab(state);
                    self.forward(state, mods_changed);
                } else if !suppress_ime_forward {
                    self.forward_grabbed(state, snapshot, mods_changed);
                } else if key_state == KeyState::Pressed {
                    state.suppress_key(keycode);
                } else {
                    state.ime.remove_grabbed_physical_key(keycode);
                }
                ImeKeyRouting::Fallthrough(None)
            }
        }
    }

    fn forward_grabbed(
        &self,
        state: &mut KylverState,
        snapshot: PhysicalKeySnapshot,
        mods_changed: bool,
    ) {
        let Self {
            keycode, key_state, ..
        } = *self;
        match key_state {
            KeyState::Pressed => {
                state.ime.record_grabbed_physical_key(ImeGrabbedKey {
                    keycode,
                    time: self.time,
                    modifiers: snapshot.modifiers,
                    mod_sym: snapshot.mod_sym,
                    raw_sym: snapshot.raw_sym,
                    latin_sym: snapshot.latin_sym,
                    mods_changed,
                });
            }
            KeyState::Released => {
                let press = state.ime.grabbed_physical_key(keycode);
                state.ime.remove_grabbed_physical_key(keycode);
                // Even a key held across a re-grab must wait its turn: sending
                // Ctrl-up here can overtake a V-down still being processed.
                let release = PendingRelease {
                    keycode,
                    time: self.time,
                    modifiers: mods_changed.then_some(snapshot.modifiers),
                };
                state.ime.client_keys.released(release, press);
            }
        }
        self.forward(state, mods_changed);
    }

    fn forward(&self, state: &mut KylverState, mods_changed: bool) {
        self.keyboard.input_forward(
            state,
            self.keycode,
            self.key_state,
            self.serial,
            self.time,
            mods_changed,
        );
    }
}

impl ImeState {
    /// Records a physically pressed key that was forwarded to the active IME keyboard grab.
    pub(crate) fn record_grabbed_physical_key(&mut self, entry: ImeGrabbedKey) {
        if let Some(existing) = self
            .grabbed_physical_keys
            .iter_mut()
            .find(|k| k.keycode == entry.keycode)
        {
            *existing = entry;
            return;
        }
        if self.grabbed_physical_keys.len() >= MAX_TRACKED_IME_GRABBED_KEYS {
            self.grabbed_physical_keys.remove(0);
        }
        self.grabbed_physical_keys.push(entry);
    }

    /// Looks up a physically held key that was forwarded to the active IME keyboard grab.
    #[must_use]
    pub(crate) fn grabbed_physical_key(&self, keycode: Keycode) -> Option<ImeGrabbedKey> {
        self.grabbed_physical_keys
            .iter()
            .find(|k| k.keycode == keycode)
            .copied()
    }

    /// Removes `keycode` from the tracked IME-grabbed physical key set on physical key release.
    pub(crate) fn remove_grabbed_physical_key(&mut self, keycode: Keycode) {
        self.grabbed_physical_keys.retain(|k| k.keycode != keycode);
    }

    /// Clears all tracked IME-grabbed physical keys (called when the IME keyboard grab ends).
    pub(crate) fn clear_grabbed_physical_keys(&mut self) {
        self.grabbed_physical_keys.clear();
    }

    /// Returns the current nested `zwp_virtual_keyboard_v1` dispatch depth.
    #[must_use]
    pub fn virtual_keyboard_dispatch_depth(&self) -> u32 {
        self.virtual_keyboard_dispatch_depth.load(Ordering::Acquire)
    }

    /// Returns `true` while executing inside a `zwp_virtual_keyboard_v1` dispatch frame.
    #[must_use]
    pub fn is_virtual_keyboard_dispatching(&self) -> bool {
        self.virtual_keyboard_dispatch_depth() > 0
    }

    /// Enters a `zwp_virtual_keyboard_v1` dispatch scope, returning an RAII guard that decrements
    /// the depth counter automatically on drop.
    #[must_use]
    pub fn enter_virtual_keyboard_dispatch(&self) -> VirtualKeyboardDispatchGuard {
        let _ = self.virtual_keyboard_dispatch_depth.try_update(
            Ordering::AcqRel,
            Ordering::Acquire,
            |current| Some(current.saturating_add(1)),
        );
        VirtualKeyboardDispatchGuard {
            depth: Arc::clone(&self.virtual_keyboard_dispatch_depth),
        }
    }
}
