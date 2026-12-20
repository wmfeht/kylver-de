// SPDX-License-Identifier: MIT

//! XKB workflow keybind candidate resolution and compositor-side key auto-repeat scheduling on
//! [`KylverState`].

use std::time::{Duration, Instant};

use kylver_core::{Action, KeyChord, KeyModifiers};
use smithay::{
    backend::input::Keycode,
    input::keyboard::{Keysym, KeysymHandle, ModifiersState, xkb},
};

use super::{ActiveKeyRepeat, KylverState, MAX_KEY_REPEAT_TICKS_PER_POLL};

pub(super) struct WorkflowKeyQuery<'a> {
    pub(super) modifiers: &'a ModifiersState,
    pub(super) has_active_fullscreen: bool,
    pub(super) locked: bool,
    pub(super) is_repeat: bool,
}

impl WorkflowKeyQuery<'_> {
    fn accepts(&self, key: &str, actions: &[Action]) -> bool {
        // Let nested users exit fullscreen with the same binding that entered it.
        // Other Alt shortcuts still belong to the fullscreen client.
        !self.has_active_fullscreen
            || !self.modifiers.alt
            || is_xf86_hardware_key_name(key)
            || matches!(
                actions,
                [Action::ToggleFullscreen]
                    | [Action::ToggleHdrPopover]
                    | [Action::ToggleFocusedOutputHdr]
            )
    }
}

fn is_xf86_hardware_key_name(key_name: &str) -> bool {
    key_name
        .as_bytes()
        .get(..4)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"xf86"))
}

fn push_unique_keysym(syms: &mut [Keysym; 3], len: &mut usize, sym: Keysym) {
    if sym.raw() == xkb::keysyms::KEY_NoSymbol || syms[..*len].contains(&sym) {
        return;
    }
    syms[*len] = sym;
    *len += 1;
}

pub(super) fn keybind_candidate_syms(keysym_handle: &KeysymHandle<'_>) -> ([Keysym; 3], usize) {
    let mut syms = [Keysym::new(xkb::keysyms::KEY_NoSymbol); 3];
    let mut len = 0_usize;
    push_unique_keysym(&mut syms, &mut len, keysym_handle.modified_sym());
    if let Some(raw_sym) = keysym_handle.raw_syms().first().copied() {
        push_unique_keysym(&mut syms, &mut len, raw_sym);
    }
    if let Some(latin_sym) = keysym_handle.raw_latin_sym_or_raw_current_sym() {
        push_unique_keysym(&mut syms, &mut len, latin_sym);
    }
    (syms, len)
}

fn repeat_schedule_from_kb(
    kb: &kylver_protocol::ipc::KeyboardLayoutSnapshot,
) -> Option<(Duration, Duration)> {
    let rate = u32::try_from(kb.repeat_rate).ok().filter(|&r| r > 0)?;
    let delay_ms = u64::try_from(kb.repeat_delay).unwrap_or(0);
    let interval_us = (1_000_000_u64 / u64::from(rate)).max(1_000);
    Some((
        Duration::from_millis(delay_ms),
        Duration::from_micros(interval_us),
    ))
}

impl KylverState {
    pub(crate) fn is_mod_held(&self) -> bool {
        self.mod_pressed(&self.modifiers)
    }

    fn mod_pressed(&self, mods: &ModifiersState) -> bool {
        mods.logo || (self.nested_alt_mod && mods.alt)
    }

    pub(super) fn shortcut_modifiers(&self, mods: &ModifiersState) -> Option<KeyModifiers> {
        // An unrecognized Alt chord must not fall through to a bare or Ctrl-only binding.
        if mods.alt && !self.nested_alt_mod {
            return None;
        }
        Some(KeyModifiers {
            mod_key: self.mod_pressed(mods),
            shift: mods.shift,
            ctrl: mods.ctrl,
        })
    }

    fn workflow_chord(&self, query: &WorkflowKeyQuery<'_>, key: &str) -> Option<KeyChord> {
        let mut mods = *query.modifiers;
        if is_xf86_hardware_key_name(key) {
            mods.alt = false;
        }
        let modifiers = self.shortcut_modifiers(&mods)?;
        Some(KeyChord::new(modifiers, key))
    }

    pub(super) fn dispatch_workflow_key_candidates(
        &self,
        keysym_handle: &KeysymHandle<'_>,
        query: &WorkflowKeyQuery<'_>,
    ) -> Option<(KeyChord, Keysym, Vec<Action>)> {
        let (candidate_syms, sym_count) = keybind_candidate_syms(keysym_handle);
        self.dispatch_workflow_key_syms(&candidate_syms[..sym_count], query)
    }

    pub(super) fn dispatch_workflow_key_syms(
        &self,
        candidate_syms: &[Keysym],
        query: &WorkflowKeyQuery<'_>,
    ) -> Option<(KeyChord, Keysym, Vec<Action>)> {
        if candidate_syms.is_empty() {
            return None;
        }

        let ctx = self.workflow_context();
        let mut tried_chords: [Option<KeyChord>; 3] = [None, None, None];
        let mut tried_len = 0_usize;

        for &sym in candidate_syms {
            let key_name = xkb::keysym_get_name(sym);
            if key_name.is_empty() {
                continue;
            }
            let Some(chord) = self.workflow_chord(query, &key_name) else {
                continue;
            };
            if tried_chords[..tried_len]
                .iter()
                .flatten()
                .any(|prev| prev == &chord)
            {
                continue;
            }
            if let Some(actions) = self.workflow_registry.dispatch_key_with_policy(
                &chord,
                &ctx,
                query.locked,
                query.is_repeat,
            ) && query.accepts(&key_name, &actions)
            {
                return Some((chord, sym, actions));
            }
            tried_chords[tried_len] = Some(chord);
            tried_len += 1;
        }
        None
    }

    pub(super) fn arm_key_repeat(&mut self, keycode: Keycode, chord: KeyChord, now: Instant) {
        let kb = self.xkb_runtime.snapshot();
        let Some((delay, interval)) = repeat_schedule_from_kb(kb) else {
            self.active_key_repeat = None;
            return;
        };
        self.active_key_repeat = Some(ActiveKeyRepeat {
            keycode,
            chord,
            next_fire: now + delay,
            interval,
        });
    }

    /// Returns the remaining duration until the next scheduled compositor-side key repeat tick,
    /// or `None` when no repeatable hardware/compositor key is currently held.
    #[must_use]
    pub fn next_key_repeat_deadline(&self, now: Instant) -> Option<Duration> {
        let repeat = self.active_key_repeat.as_ref()?;
        Some(repeat.next_fire.saturating_duration_since(now))
    }

    fn resolve_due_key_repeat_actions(&mut self, repeat: &ActiveKeyRepeat) -> Option<Vec<Action>> {
        if !self
            .xkb_runtime
            .pressed_keycodes()
            .contains(&repeat.keycode)
        {
            self.active_key_repeat = None;
            return None;
        }
        let locked = self.is_session_locked();
        if locked && !self.session_lock.policy.allow_media_keys {
            self.active_key_repeat = None;
            return None;
        }
        let ctx = self.workflow_context();
        let actions = self
            .workflow_registry
            .dispatch_key_with_policy(&repeat.chord, &ctx, locked, true)
            .filter(|acts| !acts.is_empty());
        if actions.is_none() {
            self.active_key_repeat = None;
        }
        actions
    }

    fn poll_single_key_repeat_tick(&mut self, now: Instant) -> (bool, bool) {
        let Some(repeat) = self.active_key_repeat.clone() else {
            return (false, false);
        };
        if now < repeat.next_fire {
            return (false, false);
        }
        let Some(actions) = self.resolve_due_key_repeat_actions(&repeat) else {
            return (false, false);
        };
        for action in actions {
            self.dispatch(action);
        }
        self.notify_user_activity(now);
        let keep_polling = if let Some(active) = self.active_key_repeat.as_mut()
            && active.keycode == repeat.keycode
        {
            active.next_fire = repeat.next_fire + repeat.interval;
            true
        } else {
            false
        };
        (true, keep_polling)
    }

    fn snap_stalled_key_repeat_deadline(&mut self, now: Instant) {
        if let Some(active) = self.active_key_repeat.as_mut()
            && active.next_fire <= now
        {
            active.next_fire = now + active.interval;
        }
    }

    /// Advances the compositor-side key-repeat timer at `now`, dispatching repeatable actions for
    /// any due ticks while re-evaluating live session-lock and workflow keybind policies on every
    /// tick. Returns `true` if at least one repeat tick fired.
    pub fn poll_key_repeat(&mut self, now: Instant) -> bool {
        let mut ticks = 0_usize;
        while ticks < MAX_KEY_REPEAT_TICKS_PER_POLL {
            let (fired, keep_polling) = self.poll_single_key_repeat_tick(now);
            if !fired {
                break;
            }
            ticks += 1;
            if !keep_polling {
                break;
            }
        }
        if ticks == MAX_KEY_REPEAT_TICKS_PER_POLL {
            self.snap_stalled_key_repeat_deadline(now);
        }
        ticks > 0
    }

    /// Disarms any active compositor key-repeat chord whose required modifier is no longer active.
    pub(crate) fn disarm_key_repeat_for_modifiers(&mut self) {
        let Some(ref repeat) = self.active_key_repeat else {
            return;
        };
        let mods = self.keyboard.modifier_state();
        let req = repeat.chord.modifiers;
        let mod_ok = !req.mod_key || self.mod_pressed(&mods);
        let shift_ok = !req.shift || mods.shift;
        let ctrl_ok = !req.ctrl || mods.ctrl;
        let satisfied = mod_ok && shift_ok && ctrl_ok;
        if !satisfied {
            self.active_key_repeat = None;
        }
    }
}
