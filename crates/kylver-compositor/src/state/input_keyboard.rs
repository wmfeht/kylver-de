// SPDX-License-Identifier: MIT

//! Hardware keyboard event routing through IME grab arbitration, VT switching, overview
//! keyboard interception, and Luau workflow keybinds on [`KylverState`].

use std::time::Instant;

use kylver_core::{Action, KeyChord, WindowId};
use kylver_protocol::ipc::KeyboardLockState;
use smithay::{
    backend::input::{KeyState, Keycode},
    input::keyboard::{
        FilterResult, KeyboardTarget, Keysym, KeysymHandle, Layout, ModifiersState, xkb,
    },
    reexports::wayland_server::Resource,
    utils::{SERIAL_COUNTER, Serial},
    wayland::seat::WaylandFocus,
};

use crate::{focus::FocusTarget, ime::ImeKeyRouting};

use super::{
    KylverState, OverviewKeyOutcome,
    input_key_repeat::{WorkflowKeyQuery, keybind_candidate_syms},
    vt_switch_target,
};

#[derive(Default)]
struct KeyFilterOutcome {
    suppressed_release: bool,
    cancel_dnd: bool,
    overview_close_window: Option<WindowId>,
    matched_chord: Option<KeyChord>,
    suppress_idle_wake: bool,
}

struct KeyFilterInput<'a> {
    keycode: Keycode,
    key_state: KeyState,
    is_repeat: bool,
    modifiers: &'a ModifiersState,
}

struct KeyModSync {
    is_virtual: bool,
    prev_modifiers: ModifiersState,
    suppressed_release: bool,
    serial: Serial,
}

struct KeyPostDispatch<'a> {
    keycode: Keycode,
    key_state: KeyState,
    time: u32,
    now: Instant,
    serial: Serial,
    is_repeat: bool,
    outcome: &'a KeyFilterOutcome,
}

const fn is_power_or_sleep_sym(sym: u32) -> bool {
    matches!(
        sym,
        xkb::keysyms::KEY_XF86PowerOff
            | xkb::keysyms::KEY_XF86Sleep
            | xkb::keysyms::KEY_XF86Suspend
            | xkb::keysyms::KEY_XF86Hibernate
    )
}

const fn is_idle_wake_suppressed_key(raw_xkb_keycode: u32, raw_sym: u32, mod_sym: u32) -> bool {
    matches!(raw_xkb_keycode, 124 | 150 | 213)
        || is_power_or_sleep_sym(raw_sym)
        || is_power_or_sleep_sym(mod_sym)
}

pub(super) fn is_escape_key(mod_sym: Keysym, raw_sym: Keysym) -> bool {
    mod_sym.raw() == xkb::keysyms::KEY_Escape || raw_sym.raw() == xkb::keysyms::KEY_Escape
}

fn overview_key_name_for_sym(sym: Keysym) -> String {
    if sym.raw() == xkb::keysyms::KEY_ISO_Left_Tab {
        "ISO_Left_Tab".to_owned()
    } else {
        xkb::keysym_get_name(sym)
    }
}

fn is_capture_only_action_set(actions: &[Action]) -> bool {
    !actions.is_empty()
        && actions.iter().all(|act| {
            matches!(
                act,
                Action::OpenCaptureOverlay { .. } | Action::ToggleScreenRecording
            )
        })
}

impl KylverState {
    /// Processes a raw XKB keycode press or release through held-key tracking, the Wayland IME
    /// grab arbitration layer, VT switcher, overview keyboard interceptor, and Luau workflow
    /// keybind registry.
    pub fn handle_key_event(&mut self, keycode: Keycode, key_state: KeyState, time: u32) {
        self.handle_key_event_at(keycode, key_state, time, Instant::now());
    }

    fn restore_physical_keymap_for_hardware_key(&mut self, is_virtual: bool) {
        if is_virtual || !self.virtual_keyboards.has_active_virtual_keymap() {
            return;
        }
        if !self
            .virtual_keyboards
            .is_active_keymap_held_by_ime_grab(self)
        {
            let _ = crate::virtual_keyboard::restore_physical_keymap_if_virtual_active(self);
        }
    }

    fn clear_active_repeat_on_release(&mut self, keycode: Keycode) {
        if self
            .active_key_repeat
            .as_ref()
            .is_some_and(|repeat| repeat.keycode == keycode)
        {
            self.active_key_repeat = None;
        }
    }

    fn update_active_repeat_for_transition(
        &mut self,
        keycode: Keycode,
        key_state: KeyState,
        is_repeat: bool,
    ) {
        match key_state {
            KeyState::Released => self.clear_active_repeat_on_release(keycode),
            KeyState::Pressed if !is_repeat => self.active_key_repeat = None,
            KeyState::Pressed => {}
        }
    }

    fn sync_lock_state_for_key_event(&mut self) {
        if self.core.is_locked() {
            let _ = self.poll_session_lock();
            self.sync_lock_keyboard_focus();
        }
    }

    fn prepare_key_event_state(&mut self, keycode: Keycode, key_state: KeyState) -> (bool, bool) {
        let is_virtual = self.ime.is_virtual_keyboard_dispatching();
        self.restore_physical_keymap_for_hardware_key(is_virtual);
        let is_repeat = !is_virtual
            && key_state == KeyState::Pressed
            && self.xkb_runtime.pressed_keycodes().contains(&keycode);
        self.update_active_repeat_for_transition(keycode, key_state, is_repeat);
        if !is_virtual {
            self.xkb_runtime.record_key_transition(keycode, key_state);
        }
        self.sync_lock_state_for_key_event();
        (is_virtual, is_repeat)
    }

    fn record_locked_media_key_if_recognized(
        &mut self,
        matched_sym: Keysym,
        raw_sym: Keysym,
        mod_sym: Keysym,
    ) {
        let media_key = crate::session_lock::classify_locked_media_key(matched_sym.raw())
            .or_else(|| crate::session_lock::classify_locked_media_key(raw_sym.raw()))
            .or_else(|| crate::session_lock::classify_locked_media_key(mod_sym.raw()));
        if let Some(key) = media_key {
            self.session_lock.record_media_key(key);
        }
    }

    fn evaluate_locked_key_press(
        &mut self,
        input: &KeyFilterInput<'_>,
        keysym_handle: &KeysymHandle<'_>,
        outcome: &mut KeyFilterOutcome,
    ) -> FilterResult<Vec<Action>> {
        let raw_sym = keysym_handle
            .raw_syms()
            .first()
            .copied()
            .unwrap_or_else(|| keysym_handle.modified_sym());
        let mod_sym = keysym_handle.modified_sym();
        if self.session_lock.policy.allow_vt_switch_while_locked
            && let Some(vt) = vt_switch_target(mod_sym.raw())
        {
            self.pending_vt_switch = Some(vt);
            return FilterResult::Intercept(Vec::new());
        }
        if !self.session_lock.policy.allow_media_keys {
            return FilterResult::Forward;
        }
        let query = WorkflowKeyQuery {
            modifiers: input.modifiers,
            has_active_fullscreen: false,
            locked: true,
            is_repeat: input.is_repeat,
        };
        let Some((chord, matched_sym, actions)) =
            self.dispatch_workflow_key_candidates(keysym_handle, &query)
        else {
            return FilterResult::Forward;
        };
        if !actions.is_empty() {
            self.record_locked_media_key_if_recognized(matched_sym, raw_sym, mod_sym);
        }
        outcome.matched_chord = Some(chord);
        FilterResult::Intercept(actions)
    }

    fn resolve_overview_key_press_outcome(
        &self,
        modifiers: &ModifiersState,
        keysym_handle: &KeysymHandle<'_>,
    ) -> OverviewKeyOutcome {
        let Some(key_mods) = self.shortcut_modifiers(modifiers) else {
            return OverviewKeyOutcome::Swallow;
        };
        let mod_sym = keysym_handle.modified_sym();
        let no_cmd_mods = !key_mods.ctrl && !key_mods.mod_key;
        let typed_char = no_cmd_mods
            .then(|| mod_sym.key_char())
            .flatten()
            .filter(|ch| !ch.is_control());
        if typed_char.is_some() {
            let key_name = overview_key_name_for_sym(mod_sym);
            return self.overview_key_outcome(&key_name, key_mods, typed_char);
        }
        let (candidate_syms, sym_count) = keybind_candidate_syms(keysym_handle);
        for &cand_sym in &candidate_syms[..sym_count] {
            let key_name = overview_key_name_for_sym(cand_sym);
            if key_name.is_empty() {
                continue;
            }
            let next = self.overview_key_outcome(&key_name, key_mods, None);
            if !matches!(next, OverviewKeyOutcome::Swallow) {
                return next;
            }
        }
        OverviewKeyOutcome::Swallow
    }

    fn evaluate_overview_key_press(
        &self,
        input: &KeyFilterInput<'_>,
        keysym_handle: &KeysymHandle<'_>,
        outcome: &mut KeyFilterOutcome,
    ) -> FilterResult<Vec<Action>> {
        let query = WorkflowKeyQuery {
            modifiers: input.modifiers,
            has_active_fullscreen: false,
            locked: false,
            is_repeat: input.is_repeat,
        };
        let binding = self.dispatch_workflow_key_candidates(keysym_handle, &query);
        let workflow_outcome = binding.and_then(|(chord, _, actions)| {
            if is_capture_only_action_set(&actions) {
                outcome.matched_chord = Some(chord);
                return Some(OverviewKeyOutcome::Actions(actions));
            }
            self.overview_close_binding(&chord, &actions)
        });
        match workflow_outcome.unwrap_or_else(|| {
            self.resolve_overview_key_press_outcome(input.modifiers, keysym_handle)
        }) {
            OverviewKeyOutcome::Actions(actions) => FilterResult::Intercept(actions),
            OverviewKeyOutcome::CloseWindow(win_id) => {
                outcome.overview_close_window = Some(win_id);
                FilterResult::Intercept(Vec::new())
            }
            OverviewKeyOutcome::Swallow => FilterResult::Intercept(Vec::new()),
        }
    }

    fn evaluate_unlocked_key_press(
        &mut self,
        input: &KeyFilterInput<'_>,
        keysym_handle: &KeysymHandle<'_>,
        outcome: &mut KeyFilterOutcome,
    ) -> FilterResult<Vec<Action>> {
        let raw_sym = keysym_handle
            .raw_syms()
            .first()
            .copied()
            .unwrap_or_else(|| keysym_handle.modified_sym());
        let mod_sym = keysym_handle.modified_sym();
        if let Some(vt) = vt_switch_target(mod_sym.raw()) {
            self.pending_vt_switch = Some(vt);
            return FilterResult::Intercept(Vec::new());
        }
        if self.core.is_overview_active() && !self.shell.is_capture_overlay_visible() {
            return self.evaluate_overview_key_press(input, keysym_handle, outcome);
        }
        if is_escape_key(mod_sym, raw_sym) {
            if self.dnd_active {
                outcome.cancel_dnd = true;
                return FilterResult::Intercept(Vec::new());
            }
            if self.core.active_grab().is_some() {
                return FilterResult::Intercept(vec![Action::CancelGrab]);
            }
        }
        let query = WorkflowKeyQuery {
            modifiers: input.modifiers,
            has_active_fullscreen: self.core.has_active_fullscreen(),
            locked: false,
            is_repeat: input.is_repeat,
        };
        if let Some((chord, _, actions)) =
            self.dispatch_workflow_key_candidates(keysym_handle, &query)
        {
            outcome.matched_chord = Some(chord);
            return FilterResult::Intercept(actions);
        }
        FilterResult::Forward
    }

    fn finalize_key_filter_suppression(
        &mut self,
        keycode: Keycode,
        is_repeat: bool,
        result: FilterResult<Vec<Action>>,
    ) -> FilterResult<Vec<Action>> {
        match result {
            FilterResult::Intercept(actions) => {
                self.suppressed_keys.insert(keycode);
                FilterResult::Intercept(actions)
            }
            FilterResult::Forward => {
                if is_repeat && self.suppressed_keys.contains(&keycode) {
                    FilterResult::Intercept(Vec::new())
                } else {
                    self.suppressed_keys.remove(&keycode);
                    FilterResult::Forward
                }
            }
        }
    }

    fn first_raw_or_modified_sym(keysym_handle: &KeysymHandle<'_>) -> (Keysym, Keysym) {
        let mod_sym = keysym_handle.modified_sym();
        let raw_sym = keysym_handle.raw_syms().first().copied().unwrap_or(mod_sym);
        (raw_sym, mod_sym)
    }

    fn evaluate_key_press(
        &mut self,
        input: &KeyFilterInput<'_>,
        keysym_handle: &KeysymHandle<'_>,
        outcome: &mut KeyFilterOutcome,
    ) -> FilterResult<Vec<Action>> {
        if self.is_session_locked() {
            self.evaluate_locked_key_press(input, keysym_handle, outcome)
        } else {
            self.evaluate_unlocked_key_press(input, keysym_handle, outcome)
        }
    }

    fn filter_hardware_key_event(
        &mut self,
        input: &KeyFilterInput<'_>,
        keysym_handle: &KeysymHandle<'_>,
        outcome: &mut KeyFilterOutcome,
    ) -> FilterResult<Vec<Action>> {
        self.modifiers = *input.modifiers;
        if input.key_state == KeyState::Released {
            if self.suppressed_keys.remove(&input.keycode) {
                outcome.suppressed_release = true;
                return FilterResult::Intercept(Vec::new());
            }
            return FilterResult::Forward;
        }
        let (raw_sym, mod_sym) = Self::first_raw_or_modified_sym(keysym_handle);
        if is_idle_wake_suppressed_key(input.keycode.raw(), raw_sym.raw(), mod_sym.raw()) {
            outcome.suppress_idle_wake = true;
        }
        let result = self.evaluate_key_press(input, keysym_handle, outcome);
        self.finalize_key_filter_suppression(input.keycode, input.is_repeat, result)
    }

    fn broadcast_suppressed_modifier_change(
        &mut self,
        sync: &KeyModSync,
        mod_state: ModifiersState,
    ) {
        if !sync.suppressed_release || sync.prev_modifiers.serialized == mod_state.serialized {
            return;
        }
        let Some(focus) = self.keyboard.current_focus() else {
            return;
        };
        if self.core.is_locked() && !matches!(focus, FocusTarget::LockSurface(_)) {
            return;
        }
        let seat = self.seat.clone();
        KeyboardTarget::modifiers(&focus, &seat, self, mod_state, sync.serial);
    }

    fn sync_virtual_keyboard_physical_mods(&mut self, is_virtual: bool, mod_state: ModifiersState) {
        if is_virtual {
            return;
        }
        let xkb_runtime = &self.xkb_runtime;
        self.virtual_keyboards
            .sync_physical_mods_after_physical_key(
                mod_state,
                xkb_runtime.pressed_keycodes(),
                || xkb_runtime.compile_physical_keymap(),
            );
    }

    fn update_cached_keyboard_locks(&mut self, mod_state: ModifiersState) -> bool {
        let next_locks = KeyboardLockState {
            caps_lock: mod_state.caps_lock,
            num_lock: mod_state.num_lock,
        };
        let changed = self.keyboard_locks != next_locks;
        if changed {
            self.keyboard_locks = next_locks;
        }
        changed
    }

    fn sync_keyboard_locks_and_suppressed_mods(&mut self, sync: &KeyModSync) {
        let mod_state = self.keyboard.modifier_state();
        self.sync_virtual_keyboard_physical_mods(sync.is_virtual, mod_state);
        let locks_changed = self.update_cached_keyboard_locks(mod_state);
        if !self.virtual_keyboards.has_active_virtual_keymap() {
            let active_group = Layout(mod_state.serialized.layout_effective);
            if self.xkb_runtime.sync_active_layout_from_xkb(active_group) || locks_changed {
                self.push_shell_state_snapshot();
            }
        }
        self.broadcast_suppressed_modifier_change(sync, mod_state);
    }

    fn maybe_record_forwarded_key_serial(
        &mut self,
        post: &KeyPostDispatch<'_>,
        intercepted_actions: Option<&Vec<Action>>,
    ) {
        let forwarded_press = post.key_state == KeyState::Pressed
            && !self.core.is_locked()
            && !post.outcome.cancel_dnd
            && post.outcome.overview_close_window.is_none()
            && intercepted_actions.is_none();
        if !forwarded_press {
            return;
        }
        if let Some(client_id) = self
            .keyboard
            .current_focus()
            .and_then(|f| f.wl_surface().and_then(|s| s.client()).map(|c| c.id()))
        {
            self.record_input_serial(post.serial, client_id, post.now);
        }
    }

    fn execute_intercepted_key_actions(
        &mut self,
        post: &KeyPostDispatch<'_>,
        actions: Vec<Action>,
    ) {
        let had_actions = !actions.is_empty();
        let should_arm = post.key_state == KeyState::Pressed
            && !post.is_repeat
            && actions.iter().any(kylver_luau::action_is_repeatable);
        if should_arm && let Some(ref chord) = post.outcome.matched_chord {
            self.arm_key_repeat(post.keycode, chord.clone(), post.now);
        }
        for action in actions {
            self.dispatch(action);
        }
        if had_actions && self.dnd_active {
            self.refresh_pointer_focus(post.time);
        }
    }

    fn execute_key_post_dispatch(
        &mut self,
        post: &KeyPostDispatch<'_>,
        intercepted_actions: Option<Vec<Action>>,
    ) {
        self.maybe_record_forwarded_key_serial(post, intercepted_actions.as_ref());
        if post.outcome.cancel_dnd {
            self.cancel_dnd(post.serial, post.time);
            return;
        }
        if let Some(win_id) = post.outcome.overview_close_window {
            let _ = self.close_window(win_id);
            return;
        }
        if let Some(actions) = intercepted_actions {
            self.execute_intercepted_key_actions(post, actions);
        }
    }

    /// Clock-injected implementation of [`Self::handle_key_event`] used by production input
    /// dispatch and deterministic key-repeat unit tests.
    pub fn handle_key_event_at(
        &mut self,
        keycode: Keycode,
        key_state: KeyState,
        time: u32,
        now: Instant,
    ) {
        let (is_virtual, is_repeat) = self.prepare_key_event_state(keycode, key_state);
        let serial = SERIAL_COUNTER.next_serial();
        let prev_modifiers = self.modifiers;
        let mut outcome = KeyFilterOutcome {
            suppress_idle_wake: matches!(keycode.raw(), 124 | 150 | 213),
            ..KeyFilterOutcome::default()
        };

        let routing = crate::ime::route_hardware_key_with_ime::<Vec<Action>, _>(
            self,
            keycode,
            key_state,
            serial,
            time,
            |state, modifiers, keysym_handle| {
                let input = KeyFilterInput {
                    keycode,
                    key_state,
                    is_repeat,
                    modifiers,
                };
                state.filter_hardware_key_event(&input, &keysym_handle, &mut outcome)
            },
        );

        if key_state == KeyState::Released {
            self.disarm_key_repeat_for_modifiers();
        }
        self.sync_keyboard_locks_and_suppressed_mods(&KeyModSync {
            is_virtual,
            prev_modifiers,
            suppressed_release: outcome.suppressed_release,
            serial,
        });
        if key_state == KeyState::Pressed && !outcome.suppress_idle_wake {
            self.notify_user_activity(now);
        }
        let ImeKeyRouting::Fallthrough(intercepted_actions) = routing else {
            return;
        };
        let post = KeyPostDispatch {
            keycode,
            key_state,
            time,
            now,
            serial,
            is_repeat,
            outcome: &outcome,
        };
        self.execute_key_post_dispatch(&post, intercepted_actions);
    }
}
