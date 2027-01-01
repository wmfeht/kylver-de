// SPDX-License-Identifier: MIT

use std::collections::HashMap;

use kylver_tokens::{
    DEFAULT_RELEASE_CHORD, InputConfigSnapshot, ReleaseChord, ReleaseModifiers,
    canonicalize_release_key_name,
};
use smithay::{
    input::{
        Seat,
        keyboard::{Keysym, ModifiersState, xkb},
    },
    reexports::wayland_server::{Resource, backend::ObjectId, protocol::wl_surface::WlSurface},
    wayland::keyboard_shortcuts_inhibit::{
        KeyboardShortcutsInhibitor, KeyboardShortcutsInhibitorSeat,
    },
};
use tracing::warn;

use crate::focus::FocusTarget;

use super::KylverState;

pub(crate) const RELEASE_HINT_OSD_TIMEOUT_MS: u32 = 2_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ShortcutOwnership {
    Compositor,
    ClientInhibited,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InhibitedKeyDecision {
    ForwardToClient,
    ReleaseInhibitor,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReleaseOsdKind {
    ShortcutsInhibited,
    ShortcutsRestored,
    InputCaptureActive,
    InputCaptureReleased,
}

#[derive(Debug, Clone)]
pub(crate) struct ConfiguredReleaseChord {
    label: String,
    chord: ReleaseChord,
}

impl Default for ConfiguredReleaseChord {
    fn default() -> Self {
        Self {
            label: DEFAULT_RELEASE_CHORD.to_owned(),
            chord: ReleaseChord::default_chord(),
        }
    }
}

fn validate_release_chord_key(key: &str) -> Result<(), String> {
    let canonical = canonicalize_release_key_name(key);
    let sym = xkb::keysym_from_name(&canonical, xkb::KEYSYM_CASE_INSENSITIVE);
    if sym.raw() == xkb::keysyms::KEY_NoSymbol {
        return Err(format!("unknown XKB keysym `{key}`"));
    }
    if super::input_keyboard::is_modifier_or_lock_keysym(sym) {
        return Err(format!("release chord key `{key}` cannot be a modifier"));
    }
    Ok(())
}

impl ConfiguredReleaseChord {
    #[must_use]
    pub(crate) fn from_config(raw: &str) -> Self {
        let trimmed = raw.trim();
        let parsed = ReleaseChord::parse(trimmed).and_then(|chord| {
            validate_release_chord_key(&chord.key)?;
            Ok(chord)
        });
        match parsed {
            Ok(chord) => Self {
                label: trimmed.to_owned(),
                chord,
            },
            Err(err) => {
                warn!(
                    release_chord = %trimmed,
                    error = %err,
                    fallback = DEFAULT_RELEASE_CHORD,
                    "invalid [shortcuts].release_chord; falling back to default"
                );
                Self::default()
            }
        }
    }

    #[must_use]
    pub(crate) fn from_snapshot(snapshot: &InputConfigSnapshot) -> Self {
        if let Some(rejected) = snapshot.rejected_release_chord.as_deref() {
            return Self::from_config(rejected);
        }
        Self::from_config(&snapshot.config.shortcuts.release_chord)
    }

    #[must_use]
    pub(crate) fn label(&self) -> &str {
        &self.label
    }

    #[must_use]
    pub(crate) const fn chord(&self) -> &ReleaseChord {
        &self.chord
    }
}

#[must_use]
pub(crate) const fn release_modifiers_from_state(mods: &ModifiersState) -> ReleaseModifiers {
    ReleaseModifiers {
        super_key: mods.logo,
        ctrl: mods.ctrl,
        alt: mods.alt,
        shift: mods.shift,
    }
}

#[must_use]
pub(crate) fn keysyms_match_release_chord(
    chord: &ReleaseChord,
    mods: &ModifiersState,
    candidate_syms: &[Keysym],
    nested_alt_mod: bool,
) -> bool {
    let pressed = release_modifiers_from_state(mods);
    candidate_syms.iter().any(|&sym| {
        let key_name = xkb::keysym_get_name(sym);
        !key_name.is_empty() && chord.matches(pressed, &key_name, nested_alt_mod)
    })
}

#[must_use]
pub(crate) fn classify_inhibited_key(
    chord: &ReleaseChord,
    mods: &ModifiersState,
    candidate_syms: &[Keysym],
    nested_alt_mod: bool,
) -> InhibitedKeyDecision {
    if keysyms_match_release_chord(chord, mods, candidate_syms, nested_alt_mod) {
        InhibitedKeyDecision::ReleaseInhibitor
    } else {
        InhibitedKeyDecision::ForwardToClient
    }
}

#[derive(Debug, Clone)]
struct ActiveShortcutInhibitor {
    inhibitor: KeyboardShortcutsInhibitor,
    surface_id: ObjectId,
}

#[derive(Debug, Clone)]
struct ReleasedShortcutInhibitor {
    inhibitor: KeyboardShortcutsInhibitor,
    surface_id: ObjectId,
}

#[derive(Debug, Default)]
pub(crate) struct InputShortcutsInhibitState {
    active_by_seat: HashMap<String, ActiveShortcutInhibitor>,
    released_by_seat: HashMap<String, ReleasedShortcutInhibitor>,
}

impl InputShortcutsInhibitState {
    #[must_use]
    pub(crate) fn is_active_for_seat(&self, seat_name: &str) -> bool {
        self.active_by_seat.contains_key(seat_name)
    }

    fn active_surface_for_seat(&self, seat_name: &str) -> Option<&ObjectId> {
        self.active_by_seat
            .get(seat_name)
            .map(|entry| &entry.surface_id)
    }

    fn is_released_on_seat(&self, seat_name: &str, surface_id: &ObjectId) -> bool {
        self.released_by_seat
            .get(seat_name)
            .is_some_and(|entry| entry.surface_id == *surface_id)
    }

    fn clear_released_unless_surface(&mut self, seat_name: &str, surface_id: &ObjectId) {
        if self
            .released_by_seat
            .get(seat_name)
            .is_some_and(|entry| entry.surface_id != *surface_id)
        {
            self.released_by_seat.remove(seat_name);
        }
    }

    fn deactivate_seat_silently(&mut self, seat_name: &str) -> bool {
        self.active_by_seat.remove(seat_name).is_some()
    }

    fn release_seat_via_chord(&mut self, seat_name: &str) -> Option<KeyboardShortcutsInhibitor> {
        let active = self.active_by_seat.remove(seat_name)?;
        self.released_by_seat.insert(
            seat_name.to_owned(),
            ReleasedShortcutInhibitor {
                inhibitor: active.inhibitor.clone(),
                surface_id: active.surface_id,
            },
        );
        Some(active.inhibitor)
    }

    fn remove_for_surface(&mut self, surface_id: &ObjectId) {
        self.active_by_seat
            .retain(|_, entry| entry.surface_id != *surface_id);
        self.released_by_seat
            .retain(|_, entry| entry.surface_id != *surface_id);
    }

    fn remove_inhibitor(&mut self, inhibitor: &KeyboardShortcutsInhibitor) {
        self.active_by_seat
            .retain(|_, entry| entry.inhibitor != *inhibitor);
        self.released_by_seat
            .retain(|_, entry| entry.inhibitor != *inhibitor);
    }

    fn clear_all_active_silently(&mut self) {
        self.active_by_seat.clear();
    }
}

impl KylverState {
    #[must_use]
    pub(crate) fn shortcut_ownership(&self) -> ShortcutOwnership {
        if !self.is_session_locked()
            && !self.core.is_overview_active()
            && self.shortcuts_inhibit.is_active_for_seat(self.seat.name())
        {
            ShortcutOwnership::ClientInhibited
        } else {
            ShortcutOwnership::Compositor
        }
    }

    #[must_use]
    pub(crate) fn input_owner(&self) -> crate::input_capture::InputOwner {
        use crate::input_capture::InputOwner;
        if self.is_session_locked() {
            InputOwner::SessionLocked
        } else if self.portal_bridge.input_capture.is_active() {
            InputOwner::PortalInputCapture
        } else if self.shortcut_ownership() == ShortcutOwnership::ClientInhibited {
            InputOwner::ShortcutInhibited
        } else {
            InputOwner::Compositor
        }
    }

    pub(crate) fn clear_active_key_repeat(&mut self) {
        self.active_key_repeat = None;
    }

    #[must_use]
    pub(crate) fn should_bypass_ime_for_release_chord(
        &self,
        modifiers: &ModifiersState,
        keysym_handle: &smithay::input::keyboard::KeysymHandle<'_>,
    ) -> bool {
        if !matches!(
            self.input_owner(),
            crate::input_capture::InputOwner::ShortcutInhibited
                | crate::input_capture::InputOwner::PortalInputCapture
        ) {
            return false;
        }
        let (candidate_syms, sym_count) =
            super::input_key_repeat::keybind_candidate_syms(keysym_handle);
        keysyms_match_release_chord(
            self.release_chord.chord(),
            modifiers,
            &candidate_syms[..sym_count],
            self.nested_alt_mod,
        )
    }

    #[must_use]
    pub(crate) fn should_bypass_ime_for_input_capture(&self) -> bool {
        self.is_input_capture_active() && self.portal_bridge.input_capture.active_has_keyboard()
    }

    pub(crate) fn show_release_chord_osd(&mut self, kind: ReleaseOsdKind) {
        if !self.shell.is_connected() {
            return;
        }
        let label = match kind {
            ReleaseOsdKind::ShortcutsInhibited => {
                format!(
                    "Shortcuts inhibited — press {} to release",
                    self.release_chord.label()
                )
            }
            ReleaseOsdKind::ShortcutsRestored => "Shortcuts restored".to_owned(),
            ReleaseOsdKind::InputCaptureActive => {
                format!(
                    "Input captured — press {} to release",
                    self.release_chord.label()
                )
            }
            ReleaseOsdKind::InputCaptureReleased => "Input capture released".to_owned(),
        };
        let args_json = serde_json::json!([{
            "icon": "keyboard",
            "label": label,
            "timeout_ms": RELEASE_HINT_OSD_TIMEOUT_MS,
        }])
        .to_string();
        self.shell.send_hardware_command("osd", "show", &args_json);
    }

    fn focus_target_inhibitable_surface(&self, focused: &FocusTarget) -> Option<WlSurface> {
        let wl = match focused {
            FocusTarget::Wayland(surface) => {
                if self
                    .resolve_surface_root(surface)
                    .is_some_and(|root| self.layer_shell.contains_root(&root.id()))
                {
                    return None;
                }
                surface.clone()
            }
            FocusTarget::X11(x11) => x11.wl_surface()?,
            FocusTarget::ShellPanel(_)
            | FocusTarget::LayerSurface(_)
            | FocusTarget::LockSurface(_) => return None,
        };
        if !wl.is_alive() || self.unmapped_wayland_toplevels.contains_key(&wl.id()) {
            return None;
        }
        Some(wl)
    }

    fn activate_shortcut_inhibitor(
        &mut self,
        seat_name: &str,
        surface_id: ObjectId,
        inhibitor: KeyboardShortcutsInhibitor,
    ) {
        inhibitor.activate();
        self.shortcuts_inhibit.active_by_seat.insert(
            seat_name.to_owned(),
            ActiveShortcutInhibitor {
                inhibitor,
                surface_id,
            },
        );
        self.active_key_repeat = None;
        self.show_release_chord_osd(ReleaseOsdKind::ShortcutsInhibited);
        self.needs_redraw = true;
    }

    pub(crate) fn on_shortcuts_inhibit_surface_leave(
        &mut self,
        seat: &Seat<Self>,
        surface: &WlSurface,
    ) {
        let seat_name = seat.name();
        let surface_id = surface.id();
        if self
            .shortcuts_inhibit
            .active_surface_for_seat(seat_name)
            .is_some_and(|active_id| active_id == &surface_id)
        {
            let _ = self.shortcuts_inhibit.deactivate_seat_silently(seat_name);
        }
        if self
            .shortcuts_inhibit
            .released_by_seat
            .get(seat_name)
            .is_some_and(|entry| entry.surface_id == surface_id)
        {
            self.shortcuts_inhibit.released_by_seat.remove(seat_name);
        }
    }

    pub(crate) fn sync_shortcuts_inhibit_on_focus(
        &mut self,
        seat: &Seat<Self>,
        focused: Option<&FocusTarget>,
    ) {
        let seat_name = seat.name().to_owned();
        if self.is_session_locked() {
            // Per keyboard-shortcuts-inhibit-v1, focus loss restores shortcuts without `inactive`.
            let _ = self.shortcuts_inhibit.deactivate_seat_silently(&seat_name);
            self.shortcuts_inhibit.released_by_seat.remove(&seat_name);
            return;
        }
        let Some(wl) = focused.and_then(|target| self.focus_target_inhibitable_surface(target))
        else {
            let _ = self.shortcuts_inhibit.deactivate_seat_silently(&seat_name);
            self.shortcuts_inhibit.released_by_seat.remove(&seat_name);
            return;
        };
        let surface_id = wl.id();
        if self
            .shortcuts_inhibit
            .active_surface_for_seat(&seat_name)
            .is_some_and(|active_id| active_id != &surface_id)
        {
            let _ = self.shortcuts_inhibit.deactivate_seat_silently(&seat_name);
        }
        self.shortcuts_inhibit
            .clear_released_unless_surface(&seat_name, &surface_id);
        if self.core.is_overview_active() {
            return;
        }
        if self.shortcuts_inhibit.is_active_for_seat(&seat_name) {
            return;
        }
        let Some(inhibitor) = seat.keyboard_shortcuts_inhibitor_for_surface(&wl) else {
            return;
        };
        if self
            .shortcuts_inhibit
            .is_released_on_seat(&seat_name, &surface_id)
        {
            return;
        }
        self.activate_shortcut_inhibitor(&seat_name, surface_id, inhibitor);
    }

    pub(super) fn sync_shortcuts_inhibit_for_current_focus(&mut self) {
        let seat = self.seat.clone();
        let focused = self.keyboard.current_focus();
        self.sync_shortcuts_inhibit_on_focus(&seat, focused.as_ref());
    }

    pub(super) fn on_new_shortcuts_inhibitor(&mut self, inhibitor: KeyboardShortcutsInhibitor) {
        let Some(wl_seat) = inhibitor.seat(&self.display_handle) else {
            return;
        };
        let Some(seat) = Seat::<Self>::from_resource(&wl_seat) else {
            return;
        };
        if seat != self.seat || self.is_session_locked() || self.core.is_overview_active() {
            return;
        }
        let Some(focused) = self.keyboard.current_focus() else {
            return;
        };
        let Some(focused_wl) = self.focus_target_inhibitable_surface(&focused) else {
            return;
        };
        if focused_wl != *inhibitor.wl_surface() {
            return;
        }
        let seat_name = seat.name().to_owned();
        let surface_id = focused_wl.id();
        if self
            .shortcuts_inhibit
            .active_surface_for_seat(&seat_name)
            .is_some_and(|active_id| active_id == &surface_id)
            || self
                .shortcuts_inhibit
                .is_released_on_seat(&seat_name, &surface_id)
        {
            return;
        }
        self.activate_shortcut_inhibitor(&seat_name, surface_id, inhibitor);
    }

    pub(super) fn on_shortcuts_inhibitor_destroyed(
        &mut self,
        inhibitor: KeyboardShortcutsInhibitor,
    ) {
        self.shortcuts_inhibit.remove_inhibitor(&inhibitor);
    }

    pub(crate) fn release_shortcuts_inhibit_via_chord(&mut self) {
        let seat_name = self.seat.name().to_owned();
        let Some(inhibitor) = self.shortcuts_inhibit.release_seat_via_chord(&seat_name) else {
            return;
        };
        inhibitor.inactivate();
        self.active_key_repeat = None;
        self.show_release_chord_osd(ReleaseOsdKind::ShortcutsRestored);
        self.needs_redraw = true;
    }

    pub(crate) fn deactivate_shortcuts_inhibit_for_focus_loss(&mut self) {
        self.shortcuts_inhibit.clear_all_active_silently();
    }

    pub(crate) fn on_shortcuts_inhibit_surface_gone(&mut self, surface_id: &ObjectId) {
        self.shortcuts_inhibit.remove_for_surface(surface_id);
    }
}
