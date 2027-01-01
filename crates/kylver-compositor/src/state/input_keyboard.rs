// SPDX-License-Identifier: MIT

use std::sync::PoisonError;
use std::time::Instant;

use kylver_core::{Action, KeyChord, WindowId};
use kylver_luau::{UniversalCopyPasteAction, UniversalCopyPasteDecision};
use kylver_protocol::ipc::KeyboardLockState;
use smithay::{
    backend::input::{KeyState, Keycode},
    input::keyboard::{
        FilterResult, KeyboardTarget, Keysym, KeysymHandle, Layout, ModifiersState, SerializedMods,
        xkb,
    },
    reexports::wayland_server::Resource,
    utils::{SERIAL_COUNTER, Serial},
    wayland::seat::WaylandFocus,
};

use crate::{
    focus::{FocusTarget, SynthesizedKey},
    ime::ImeKeyRouting,
};

use super::{
    KylverState, OverviewKeyOutcome,
    input_inhibit::{InhibitedKeyDecision, ShortcutOwnership, classify_inhibited_key},
    input_key_repeat::{WorkflowKeyQuery, keybind_candidate_syms},
    surface_geometry::{managed_window_metadata, wayland_toplevel_metadata},
    vt_switch_target,
};

#[derive(Clone, Copy)]
struct TranslatedCopyPaste {
    synth_mods: ModifiersState,
    restore_mods: ModifiersState,
}

#[derive(Default)]
struct KeyFilterOutcome {
    suppressed_release: bool,
    cancel_dnd: bool,
    release_shortcuts_inhibit: bool,
    release_input_capture: bool,
    forward_input_capture_key: Option<(Keycode, KeyState, u32)>,
    overview_close_window: Option<WindowId>,
    matched_chord: Option<KeyChord>,
    translated_copy_paste: Option<TranslatedCopyPaste>,
    suppress_idle_wake: bool,
    hotkey_actions: Vec<crate::hotkeys::HotkeyAction>,
}

struct KeyFilterInput<'a> {
    keycode: Keycode,
    key_state: KeyState,
    is_repeat: bool,
    modifiers: &'a ModifiersState,
    time: u32,
}

struct KeyModSync {
    is_virtual: bool,
    prev_modifiers: ModifiersState,
    suppressed_release: bool,
    skip_capture_mods: bool,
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

fn filter_overview_repeat_outcome(
    outcome: OverviewKeyOutcome,
    is_repeat: bool,
) -> OverviewKeyOutcome {
    if !is_repeat {
        return outcome;
    }
    match outcome {
        OverviewKeyOutcome::Actions(mut actions) => {
            actions.retain(kylver_luau::action_is_repeatable);
            if actions.is_empty() {
                OverviewKeyOutcome::Swallow
            } else {
                OverviewKeyOutcome::Actions(actions)
            }
        }
        OverviewKeyOutcome::CloseWindow(_) | OverviewKeyOutcome::Swallow => {
            OverviewKeyOutcome::Swallow
        }
    }
}

fn overview_key_name_for_sym(sym: Keysym) -> String {
    if sym.raw() == xkb::keysyms::KEY_ISO_Left_Tab {
        "ISO_Left_Tab".to_owned()
    } else {
        xkb::keysym_get_name(sym)
    }
}

fn copy_paste_action_from_candidates(
    keysym_handle: &KeysymHandle<'_>,
) -> Option<UniversalCopyPasteAction> {
    let (candidate_syms, sym_count) = keybind_candidate_syms(keysym_handle);
    for &sym in &candidate_syms[..sym_count] {
        let key_name = xkb::keysym_get_name(sym);
        if let Some(action) = UniversalCopyPasteAction::from_key_name(&key_name) {
            return Some(action);
        }
    }
    None
}

const EV_V: u32 = 47;

#[expect(
    unsafe_code,
    reason = "Smithay exposes xkb::State only via unsafe fn state() to forbid cloning its ref-count past the Xkb lock"
)]
fn serialize_modifiers_with_xkb_guard(
    xkb: &smithay::input::keyboard::Xkb,
    mods: &ModifiersState,
) -> SerializedMods {
    // SAFETY: `serialize_back` borrows `&xkb::State` strictly inside the caller's `Xkb` mutex
    // guard and never clones its reference count past this scope.
    let state = unsafe { xkb.state() };
    mods.serialize_back(state)
}

fn serialize_modifiers_with_xkb(
    keysym_handle: &KeysymHandle<'_>,
    mods: &ModifiersState,
) -> SerializedMods {
    let xkb = keysym_handle
        .xkb()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    serialize_modifiers_with_xkb_guard(&xkb, mods)
}

fn compute_copy_paste_modifiers(
    keysym_handle: &KeysymHandle<'_>,
    base: &ModifiersState,
    shift: bool,
    nested_alt_mod: bool,
) -> ModifiersState {
    let mut synth = *base;
    synth.logo = false;
    if nested_alt_mod {
        synth.alt = false;
    }
    synth.ctrl = true;
    synth.shift = shift;
    synth.serialized = serialize_modifiers_with_xkb(keysym_handle, &synth);
    synth
}

pub(super) fn is_modifier_or_lock_keysym(sym: Keysym) -> bool {
    matches!(
        sym.raw(),
        xkb::keysyms::KEY_Shift_L..=xkb::keysyms::KEY_Hyper_R
            | xkb::keysyms::KEY_ISO_Lock..=xkb::keysyms::KEY_ISO_Last_Group_Lock
            | xkb::keysyms::KEY_ISO_Level5_Shift..=xkb::keysyms::KEY_ISO_Level5_Lock
            | xkb::keysyms::KEY_Mode_switch
            | xkb::keysyms::KEY_Num_Lock
            | xkb::keysyms::KEY_Scroll_Lock
    )
}

impl KylverState {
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
            // Resolve workflow bindings before repeat filtering so held non-repeatable
            // overrides swallow instead of falling through to local navigation.
            is_repeat: false,
        };
        let binding = self.dispatch_workflow_key_candidates(keysym_handle, &query);
        let workflow_outcome = binding.and_then(|(chord, _, actions)| {
            let resolved = filter_overview_repeat_outcome(
                self.overview_workflow_outcome(&chord, actions)?,
                input.is_repeat,
            );
            if matches!(resolved, OverviewKeyOutcome::Actions(_)) {
                outcome.matched_chord = Some(chord);
            }
            Some(resolved)
        });
        let raw = workflow_outcome.unwrap_or_else(|| {
            self.resolve_overview_key_press_outcome(input.modifiers, keysym_handle)
        });
        match self.guard_overview_target_outcome(raw, input.is_repeat) {
            OverviewKeyOutcome::Actions(actions) => FilterResult::Intercept(actions),
            OverviewKeyOutcome::CloseWindow(win_id) => {
                outcome.overview_close_window = Some(win_id);
                FilterResult::Intercept(Vec::new())
            }
            OverviewKeyOutcome::Swallow => FilterResult::Intercept(Vec::new()),
        }
    }

    pub(super) fn focused_target_app_id(&self, target: &FocusTarget) -> String {
        match target {
            FocusTarget::X11(x11) => x11.class(),
            FocusTarget::Wayland(surface) => {
                if self
                    .resolve_surface_root(surface)
                    .is_some_and(|root| self.layer_shell.contains_root(&root.id()))
                {
                    return String::new();
                }
                let (app_id, _) = wayland_toplevel_metadata(surface);
                if !app_id.is_empty() {
                    return app_id;
                }
                self.core
                    .focused_window()
                    .and_then(|id| self.windows.get(&id))
                    .map(|window| managed_window_metadata(window).0)
                    .unwrap_or_default()
            }
            FocusTarget::ShellPanel(_)
            | FocusTarget::LayerSurface(_)
            | FocusTarget::LockSurface(_) => String::new(),
        }
    }

    fn is_plain_super_shortcut(&self, modifiers: &ModifiersState) -> bool {
        self.shortcut_modifiers(modifiers)
            .is_some_and(|key_mods| key_mods.mod_key && !key_mods.ctrl && !key_mods.shift)
    }

    fn evaluate_universal_copy_paste(
        &self,
        input: &KeyFilterInput<'_>,
        keysym_handle: &KeysymHandle<'_>,
        outcome: &mut KeyFilterOutcome,
    ) -> Option<FilterResult<Vec<Action>>> {
        let policy = &self.workflow_registry.overrides().universal_copy_paste;
        if !policy.enabled || !self.is_plain_super_shortcut(input.modifiers) {
            return None;
        }
        let action = copy_paste_action_from_candidates(keysym_handle)?;
        let focus = self.keyboard.current_focus()?;
        let app_id = self.focused_target_app_id(&focus);
        match policy.classify(&app_id, action) {
            UniversalCopyPasteDecision::Passthrough => None,
            UniversalCopyPasteDecision::Swallow => Some(FilterResult::Intercept(Vec::new())),
            UniversalCopyPasteDecision::Translate { shift } => {
                let synth_mods = compute_copy_paste_modifiers(
                    keysym_handle,
                    input.modifiers,
                    shift,
                    self.nested_alt_mod,
                );
                outcome.translated_copy_paste = Some(TranslatedCopyPaste {
                    synth_mods,
                    restore_mods: *input.modifiers,
                });
                Some(FilterResult::Intercept(Vec::new()))
            }
        }
    }

    fn try_emergency_patch_cancel(
        &mut self,
        modifiers: &ModifiersState,
        keysym_handle: &KeysymHandle<'_>,
    ) -> Option<FilterResult<Vec<Action>>> {
        let (raw_sym, mod_sym) = Self::first_raw_or_modified_sym(keysym_handle);
        if !is_escape_key(mod_sym, raw_sym) {
            return None;
        }
        let is_emergency_patch_cancel = self
            .shortcut_modifiers(modifiers)
            .is_some_and(|m| m.mod_key && m.shift && !m.ctrl);
        if is_emergency_patch_cancel && self.hdr_store.calibration().has_any_active_patch() {
            let _ = self.hdr_store.force_clear_all_calibration_patches();
            self.needs_redraw = true;
            return Some(FilterResult::Intercept(Vec::new()));
        }
        None
    }

    fn evaluate_unlocked_escape(
        &mut self,
        keysym_handle: &KeysymHandle<'_>,
        outcome: &mut KeyFilterOutcome,
    ) -> Option<FilterResult<Vec<Action>>> {
        let (raw_sym, mod_sym) = Self::first_raw_or_modified_sym(keysym_handle);
        if !is_escape_key(mod_sym, raw_sym) {
            return None;
        }
        if self.dnd_active {
            outcome.cancel_dnd = true;
            return Some(FilterResult::Intercept(Vec::new()));
        }
        if self.core.active_grab().is_some() {
            return Some(FilterResult::Intercept(vec![Action::CancelGrab]));
        }
        None
    }

    fn evaluate_unlocked_bindings(
        &self,
        input: &KeyFilterInput<'_>,
        keysym_handle: &KeysymHandle<'_>,
        outcome: &mut KeyFilterOutcome,
    ) -> FilterResult<Vec<Action>> {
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
        if let Some(copy_paste) = self.evaluate_universal_copy_paste(input, keysym_handle, outcome)
        {
            return copy_paste;
        }
        FilterResult::Forward
    }

    fn evaluate_app_hotkey_press(
        &mut self,
        input: &KeyFilterInput<'_>,
        keysym_handle: &KeysymHandle<'_>,
        outcome: &mut KeyFilterOutcome,
    ) -> bool {
        let (candidate_syms, sym_count) = keybind_candidate_syms(keysym_handle);
        let raw_syms: [u32; 3] = [
            candidate_syms[0].raw(),
            candidate_syms[1].raw(),
            candidate_syms[2].raw(),
        ];
        let scope = self.hotkey_scope();
        let mods = crate::hotkeys::HotkeyModifiers::from_modifiers_state(input.modifiers);
        let hk = self.hotkeys.on_key_press(
            input.keycode.raw(),
            input.is_repeat,
            &raw_syms[..sym_count],
            mods,
            scope,
            input.time,
        );
        if !hk.actions.is_empty() {
            outcome.hotkey_actions.extend(hk.actions);
        }
        hk.consume
    }

    fn evaluate_inhibited_key_press(
        &self,
        input: &KeyFilterInput<'_>,
        keysym_handle: &KeysymHandle<'_>,
        outcome: &mut KeyFilterOutcome,
    ) -> Option<FilterResult<Vec<Action>>> {
        if self.shortcut_ownership() != ShortcutOwnership::ClientInhibited {
            return None;
        }
        let (candidate_syms, sym_count) = keybind_candidate_syms(keysym_handle);
        match classify_inhibited_key(
            self.release_chord.chord(),
            input.modifiers,
            &candidate_syms[..sym_count],
            self.nested_alt_mod,
        ) {
            InhibitedKeyDecision::ReleaseInhibitor => {
                outcome.release_shortcuts_inhibit = true;
                Some(FilterResult::Intercept(Vec::new()))
            }
            InhibitedKeyDecision::ForwardToClient => Some(FilterResult::Forward),
        }
    }

    fn evaluate_input_capture_key(
        &self,
        input: &KeyFilterInput<'_>,
        keysym_handle: &KeysymHandle<'_>,
        outcome: &mut KeyFilterOutcome,
    ) -> Option<FilterResult<Vec<Action>>> {
        if self.input_owner() != crate::input_capture::InputOwner::PortalInputCapture {
            return None;
        }
        let (candidate_syms, sym_count) = keybind_candidate_syms(keysym_handle);
        if super::input_inhibit::keysyms_match_release_chord(
            self.release_chord.chord(),
            input.modifiers,
            &candidate_syms[..sym_count],
            self.nested_alt_mod,
        ) {
            outcome.release_input_capture = true;
            return Some(FilterResult::Intercept(Vec::new()));
        }
        if self.portal_bridge.input_capture.active_has_keyboard() {
            outcome.forward_input_capture_key =
                Some((input.keycode, KeyState::Pressed, input.time));
            return Some(FilterResult::Intercept(Vec::new()));
        }
        None
    }

    fn evaluate_unlocked_key_press(
        &mut self,
        input: &KeyFilterInput<'_>,
        keysym_handle: &KeysymHandle<'_>,
        outcome: &mut KeyFilterOutcome,
    ) -> FilterResult<Vec<Action>> {
        let mod_sym = keysym_handle.modified_sym();
        if let Some(vt) = vt_switch_target(mod_sym.raw()) {
            self.hotkeys.taint_lone_modifiers();
            self.pending_vt_switch = Some(vt);
            return FilterResult::Intercept(Vec::new());
        }
        if let Some(cancel) = self.try_emergency_patch_cancel(input.modifiers, keysym_handle) {
            self.hotkeys.taint_lone_modifiers();
            return cancel;
        }
        if let Some(captured) = self.evaluate_input_capture_key(input, keysym_handle, outcome) {
            self.hotkeys.taint_lone_modifiers();
            return captured;
        }
        if self.core.is_overview_active() && !self.shell.is_capture_overlay_visible() {
            self.hotkeys.taint_lone_modifiers();
            return self.evaluate_overview_key_press(input, keysym_handle, outcome);
        }
        if let Some(escape) = self.evaluate_unlocked_escape(keysym_handle, outcome) {
            self.hotkeys.taint_lone_modifiers();
            return escape;
        }
        if let Some(inhibited) = self.evaluate_inhibited_key_press(input, keysym_handle, outcome) {
            self.hotkeys.taint_lone_modifiers();
            return inhibited;
        }
        // Keep held release-chord repeats swallowed after inhibition deactivates.
        if input.is_repeat && self.suppressed_keys.contains(&input.keycode) {
            return FilterResult::Intercept(Vec::new());
        }
        let compositor_res = self.evaluate_unlocked_bindings(input, keysym_handle, outcome);
        if !matches!(compositor_res, FilterResult::Forward) {
            self.hotkeys.taint_lone_modifiers();
            return compositor_res;
        }
        if self.evaluate_app_hotkey_press(input, keysym_handle, outcome) {
            return FilterResult::Intercept(Vec::new());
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
            if self
                .portal_bridge
                .input_capture
                .take_captured_key(input.keycode)
            {
                self.suppressed_keys.remove(&input.keycode);
                outcome.suppressed_release = true;
                outcome.forward_input_capture_key =
                    Some((input.keycode, KeyState::Released, input.time));
                return FilterResult::Intercept(Vec::new());
            }
            let scope = self.hotkey_scope();
            let hk = self
                .hotkeys
                .on_key_release(input.keycode.raw(), scope, input.time);
            if !hk.actions.is_empty() {
                outcome.hotkey_actions.extend(hk.actions);
            }
            let was_suppressed = self.suppressed_keys.remove(&input.keycode);
            if was_suppressed || hk.consume {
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
        if self.is_input_capture_active() && !sync.skip_capture_mods {
            self.portal_bridge
                .input_capture
                .forward_keyboard_modifiers(mod_state.serialized);
        }
    }

    fn maybe_record_forwarded_key_serial(
        &mut self,
        post: &KeyPostDispatch<'_>,
        intercepted_actions: Option<&Vec<Action>>,
    ) {
        let forwarded_press = post.key_state == KeyState::Pressed
            && !self.core.is_locked()
            && !post.outcome.cancel_dnd
            && !post.outcome.release_shortcuts_inhibit
            && !post.outcome.release_input_capture
            && post.outcome.forward_input_capture_key.is_none()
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
            if matches!(action, Action::LockSession) {
                let _ = self.request_managed_session_lock();
            } else {
                self.dispatch(action);
            }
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
        if post.outcome.release_shortcuts_inhibit {
            self.release_shortcuts_inhibit_via_chord();
            return;
        }
        if post.outcome.release_input_capture {
            self.release_input_capture_via_chord();
            return;
        }
        if let Some((keycode, key_state, time)) = post.outcome.forward_input_capture_key {
            let mods = self.keyboard.modifier_state().serialized;
            let _ = self
                .portal_bridge
                .input_capture
                .forward_keyboard_key(keycode, key_state, time, mods);
            return;
        }
        if let Some(win_id) = post.outcome.overview_close_window {
            self.core.clear_overview_reveal_action();
            let _ = self.close_window(win_id);
            return;
        }
        if let Some(synth) = post.outcome.translated_copy_paste {
            if let Some(focus) = self.keyboard.current_focus() {
                let seat = self.seat.clone();
                let key = SynthesizedKey {
                    keycode: post.keycode,
                    synth_mods: synth.synth_mods,
                    restore_mods: synth.restore_mods,
                    time: post.time,
                };
                if let Some((press_serial, client_id)) =
                    focus.send_synthesized_copy_paste(&seat, self, key)
                {
                    self.record_input_serial(press_serial, client_id, post.now);
                }
            }
            return;
        }
        if let Some(actions) = intercepted_actions {
            self.execute_intercepted_key_actions(post, actions);
        }
    }

    #[expect(
        unsafe_code,
        reason = "Smithay exposes xkb::Keymap only via unsafe fn keymap() to forbid cloning its ref-count past the Xkb lock"
    )]
    fn is_non_repeatable_or_modifier_key(&mut self, keycode: Keycode) -> bool {
        self.keyboard.clone().with_xkb_state(self, |ctx| {
            let xkb = ctx.xkb().lock().unwrap_or_else(PoisonError::into_inner);
            // SAFETY: The borrowed keymap is used only to inspect key_repeats inside the lock.
            let keymap = unsafe { xkb.keymap() };
            if !keymap.key_repeats(keycode) {
                return true;
            }
            let layout = xkb.active_layout();
            xkb.raw_syms_for_key_in_layout(keycode, layout)
                .iter()
                .any(|&sym| is_modifier_or_lock_keysym(sym))
        })
    }

    pub fn handle_key_event_at(
        &mut self,
        keycode: Keycode,
        key_state: KeyState,
        time: u32,
        now: Instant,
    ) {
        let already_pressed_on_seat =
            key_state == KeyState::Pressed && self.keyboard.pressed_keys().contains(&keycode);
        let (is_virtual, is_repeat) = self.prepare_key_event_state(keycode, key_state);
        if already_pressed_on_seat && self.is_non_repeatable_or_modifier_key(keycode) {
            return;
        }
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
                    time,
                };
                state.filter_hardware_key_event(&input, &keysym_handle, &mut outcome)
            },
        );

        let hotkey_actions = std::mem::take(&mut outcome.hotkey_actions);
        if !hotkey_actions.is_empty() {
            self.dispatch_hotkey_actions(hotkey_actions);
        }
        if key_state == KeyState::Released {
            self.disarm_key_repeat_for_modifiers();
        }
        self.sync_keyboard_locks_and_suppressed_mods(&KeyModSync {
            is_virtual,
            prev_modifiers,
            suppressed_release: outcome.suppressed_release,
            skip_capture_mods: outcome.release_input_capture
                || outcome.forward_input_capture_key.is_some(),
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

    pub fn paste_window(&mut self, id: WindowId) -> bool {
        if self.core.is_locked() || self.core.is_window_stashed(id) {
            return false;
        }
        if !self.focus_window(id) {
            return false;
        }
        let (Some(target), Some(focus)) =
            (self.focused_window_target(), self.keyboard.current_focus())
        else {
            return false;
        };
        if focus != target {
            return false;
        }
        self.send_paste_chord_to_focus(&focus)
    }

    fn send_paste_chord_to_focus(&mut self, focus: &FocusTarget) -> bool {
        let app_id = self.focused_target_app_id(focus);
        let shift = self
            .workflow_registry
            .overrides()
            .universal_copy_paste
            .is_terminal(&app_id);
        let restore_mods = self.modifiers;
        let (keycode, synth_mods) = self.resolve_paste_key_and_mods(restore_mods, shift);
        let seat = self.seat.clone();
        let key = SynthesizedKey {
            keycode,
            synth_mods,
            restore_mods,
            time: self.elapsed_ms(),
        };
        let Some((press_serial, client_id)) = focus.send_synthesized_copy_paste(&seat, self, key)
        else {
            return false;
        };
        self.record_input_serial(press_serial, client_id, Instant::now());
        true
    }

    fn resolve_paste_key_and_mods(
        &mut self,
        base: ModifiersState,
        shift: bool,
    ) -> (Keycode, ModifiersState) {
        let keyboard = self.keyboard.clone();
        let sym_v = Keysym::new(xkb::keysyms::KEY_v);
        keyboard.with_xkb_state(self, |ctx| {
            let xkb = ctx.xkb().lock().unwrap_or_else(PoisonError::into_inner);
            let layout = xkb.active_layout();
            let keycode = (8..=255_u32)
                .map(Keycode::new)
                .find(|&code| {
                    xkb.raw_syms_for_key_in_layout(code, layout)
                        .contains(&sym_v)
                })
                .unwrap_or(Keycode::new(EV_V + 8));
            let mut synth = base;
            synth.logo = false;
            synth.alt = false;
            synth.ctrl = true;
            synth.shift = shift;
            synth.serialized = serialize_modifiers_with_xkb_guard(&xkb, &synth);
            (keycode, synth)
        })
    }
}
