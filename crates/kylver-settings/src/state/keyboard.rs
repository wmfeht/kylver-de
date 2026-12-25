// SPDX-License-Identifier: MIT

use kylver_luau::{
    LockscreenKeybindPolicy, MAX_RESIZE_STEP_PX, MIN_RESIZE_STEP_PX, UniversalCopyPastePolicy,
    format_key_chord, validate_chord,
};
use rune::{Key, KeyEvent, Tx};

use super::SettingsState;
use crate::host::ConfigFileKind;

impl SettingsState {
    /// Window-level fallback keyboard handler (`Esc` cancels recording, dismisses popovers, disarms
    /// confirmations / inline forms, or closes the Settings window; when keybind recording is
    /// active, captures the next non-modifier key chord cleanly).
    pub fn handle_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        if let Some(active_id) = self.recording_keybind.clone() {
            return self.handle_recorded_key(&active_id, ev, tx);
        }
        if !tx.key_repeat() && self.is_search_back_shortcut(ev) {
            return self.return_to_search(tx);
        }
        if ev.key != Key::Escape || tx.key_repeat() {
            return false;
        }
        self.dismiss_topmost(tx);
        true
    }

    fn is_search_back_shortcut(&self, ev: &KeyEvent) -> bool {
        self.search_return().is_some()
            && (ev.key == Key::BrowserBack || (ev.mods.alt && ev.key == Key::Left))
    }

    fn handle_recorded_key(&mut self, active_id: &str, ev: &KeyEvent, tx: &mut Tx) -> bool {
        if self.has_focused_text_input() {
            self.recording_keybind = None;
            return false;
        }
        if tx.key_repeat() {
            return true;
        }
        if ev.key == Key::Escape {
            self.recording_keybind = None;
            return true;
        }
        match classify_key_event(ev) {
            RecordedKey::Chord(chord) => {
                self.set_keybind(active_id, &chord);
            }
            RecordedKey::NeedsModifier => {
                self.set_status_banner(
                    "Shortcut requires Mod (Super) or Ctrl for printable keys \u{2014} press Escape to cancel"
                        .to_owned(),
                );
            }
            RecordedKey::Ignore => {
                // Modifier-only / lock keys wait without finishing recording.
            }
        }
        true
    }

    fn dismiss_topmost(&mut self, tx: &mut Tx) {
        if self.cancel_active_drag() || self.dismiss_popover(tx) {
            return;
        }
        if self.display_revert_pending.is_some() {
            self.revert_display_changes();
            return;
        }
        if self.open_choice.is_some() {
            self.open_choice = None;
            return;
        }
        if self.dismiss_sync_prompt() || self.dismiss_reset_confirmation() {
            return;
        }
        self.dismiss_inline_form_or_close(tx);
    }

    fn dismiss_sync_prompt(&mut self) -> bool {
        if self.sync_preview_modal_open {
            self.close_sync_preview();
            return true;
        }
        if self.sync_revert_conflict.is_some() {
            self.cancel_revert_conflict();
            return true;
        }
        if self.sync_write_confirm.is_some() {
            self.cancel_sync_write();
            return true;
        }
        false
    }

    fn dismiss_reset_confirmation(&mut self) -> bool {
        if self.confirm_reset_all {
            self.confirm_reset_all = false;
            return true;
        }
        if self.confirm_reset_bar {
            self.confirm_reset_bar = false;
            return true;
        }
        false
    }

    fn dismiss_pending_confirm(&mut self) -> bool {
        if self.network_forget_confirm_uuid.is_some() {
            self.cancel_network_forget();
            return true;
        }
        if self.bluetooth_remove_confirm_addr.is_some() {
            self.cancel_bluetooth_remove();
            return true;
        }
        if self.startup.remove_confirm_id.is_some() {
            self.cancel_startup_remove();
            return true;
        }
        false
    }

    fn dismiss_inline_form_or_close(&mut self, tx: &mut Tx) {
        if self.wifi_passphrase_target_ssid.is_some() {
            self.cancel_wifi_passphrase();
            return;
        }
        if self.dismiss_pending_confirm() {
            return;
        }
        if !self.search_query.text.is_empty() {
            self.search_query.clear();
            tx.focus("settings-search", true);
            return;
        }
        if self.page == crate::state::SettingsPage::Startup && self.startup.add_open {
            self.hide_startup_add_form();
            return;
        }
        if self.return_to_search(tx) {
            return;
        }
        self.close(tx);
    }

    fn dismiss_popover(&mut self, tx: &mut Tx) -> bool {
        self.font_picker_sans.close_open_popover(true, tx)
            || self.font_picker_mono.close_open_popover(true, tx)
            || self.startup_app_picker.close_open_popover(true, tx)
    }

    /// Begins or toggles interactive key chord capture for action `id`.
    pub fn start_recording_keybind(&mut self, id: &str) {
        self.open_choice = None;
        self.close_font_pickers();
        self.startup_app_picker.close();
        self.save_error = None;
        self.recording_generation = self.recording_generation.wrapping_add(1);
        self.pending_recording_cancel = None;
        if self.recording_keybind.as_deref() == Some(id) {
            self.recording_keybind = None;
        } else {
            self.recording_keybind = Some(id.to_owned());
        }
    }

    /// Cancels any active keybind chord capture without mutating `keybinds.toml`.
    pub fn cancel_recording_keybind(&mut self) {
        self.recording_keybind = None;
        self.pending_recording_cancel = None;
    }

    /// Validates and persists a chord override for action `id`, refreshing conflicts immediately.
    pub fn set_keybind(&mut self, id: &str, chord: &str) {
        self.recording_keybind = None;
        if !self.guard_config_write(ConfigFileKind::Keybinds) {
            return;
        }
        let parsed = match validate_chord(chord) {
            Ok(parsed) => parsed,
            Err(err) => {
                self.save_error = Some(err.to_string());
                self.clear_status_banner();
                return;
            }
        };
        let canonical = format_key_chord(&parsed);
        self.record_host_result(self.host.set_keybind(id, &canonical), None);
        self.refresh_from_host();

        if self.save_error.is_none() {
            self.show_keybind_conflicts(id);
        }
    }

    fn show_keybind_conflicts(&mut self, id: &str) {
        if let Some(entry) = self.keybinds.iter().find(|kb| kb.id == id)
            && !entry.conflict_with.is_empty()
        {
            let others: Vec<String> = entry
                .conflict_with
                .iter()
                .map(|other_id| {
                    self.keybinds
                        .iter()
                        .find(|kb| kb.id == *other_id)
                        .map_or_else(|| other_id.clone(), |kb| kb.label.clone())
                })
                .collect();
            self.set_status_banner(format!(
                "Chord {} for {} conflicts with: {}",
                entry.current_chord,
                entry.label,
                others.join(", ")
            ));
        }
    }

    /// Restores keybind `id` back to its built-in default chord.
    pub fn reset_keybind(&mut self, id: &str) {
        if self.recording_keybind.as_deref() == Some(id) {
            self.recording_keybind = None;
        }
        if !self.guard_config_write(ConfigFileKind::Keybinds) {
            return;
        }
        self.record_host_result(self.host.reset_keybind(id), None);
        self.refresh_from_host();
    }

    /// Updates window resize step (`16..=160 px`) in `keybinds.toml`.
    pub fn set_resize_step_px(&mut self, px: i32) {
        if !self.guard_config_write(ConfigFileKind::Keybinds) {
            return;
        }
        let clamped = px.clamp(MIN_RESIZE_STEP_PX, MAX_RESIZE_STEP_PX);
        self.record_host_result(self.host.set_resize_step_px(clamped), None);
        self.refresh_from_host();
    }

    /// Updates the `[lockscreen]` hardware keybind allowlist policy in `keybinds.toml`.
    pub fn set_lockscreen_keybind_policy(&mut self, policy: LockscreenKeybindPolicy) {
        if !self.guard_config_write(ConfigFileKind::Keybinds) {
            return;
        }
        self.record_host_result(self.host.set_lockscreen_keybind_policy(policy), None);
        self.refresh_from_host();
    }

    pub fn set_lockscreen_audio_keys_allowed(&mut self, allowed: bool) {
        let mut policy = self.lockscreen_keybind_policy;
        policy.allow_audio_keys = allowed;
        self.set_lockscreen_keybind_policy(policy);
    }

    pub fn set_lockscreen_media_keys_allowed(&mut self, allowed: bool) {
        let mut policy = self.lockscreen_keybind_policy;
        policy.allow_media_keys = allowed;
        self.set_lockscreen_keybind_policy(policy);
    }

    pub fn set_lockscreen_brightness_keys_allowed(&mut self, allowed: bool) {
        let mut policy = self.lockscreen_keybind_policy;
        policy.allow_brightness_keys = allowed;
        self.set_lockscreen_keybind_policy(policy);
    }

    pub fn set_universal_copy_paste_policy(&mut self, policy: UniversalCopyPastePolicy) {
        if !self.guard_config_write(ConfigFileKind::Keybinds) {
            return;
        }
        self.record_host_result(self.host.set_universal_copy_paste_policy(policy), None);
        self.refresh_from_host();
    }

    pub fn set_universal_copy_paste_enabled(&mut self, enabled: bool) {
        let mut policy = self.universal_copy_paste_policy.clone();
        policy.enabled = enabled;
        self.set_universal_copy_paste_policy(policy);
    }

    /// Resets all keybinds and resize step back to built-in defaults.
    pub fn reset_all_keybinds(&mut self) {
        self.recording_keybind = None;
        if !self.guard_config_write(ConfigFileKind::Keybinds) {
            return;
        }
        self.record_host_result(
            self.host.reset_all_keybinds(),
            Some("Reset all keybinds to defaults".to_owned()),
        );
        self.refresh_from_host();
    }

    /// Triggers compositor workflow reload for `keybinds.luau` and `keybinds.toml`.
    pub fn reload_workflows(&mut self) {
        self.record_host_result(
            self.host.reload_workflows(),
            Some("Reloaded Luau workflows and keybinds".to_owned()),
        );
        self.refresh_from_host();
    }
}

enum RecordedKey {
    Chord(String),
    NeedsModifier,
    Ignore,
}

fn classify_key_event(ev: &KeyEvent) -> RecordedKey {
    // The nested Alt override is local to compositor input, not a portable chord.
    if ev.mods.alt {
        return RecordedKey::Ignore;
    }
    let has_mod = ev.mods.logo;
    let has_ctrl = ev.mods.ctrl;
    let has_primary_mod = has_mod || has_ctrl;

    let Some((key_name, requires_primary_mod)) = chord_key(ev) else {
        return RecordedKey::Ignore;
    };
    if requires_primary_mod && !has_primary_mod {
        return RecordedKey::NeedsModifier;
    }

    canonical_chord(&key_name, has_mod, has_ctrl, ev.mods.shift)
}

fn chord_key(ev: &KeyEvent) -> Option<(String, bool)> {
    Some(match &ev.key {
        Key::Enter => ("Return".to_owned(), false),
        Key::Tab => ("Tab".to_owned(), false),
        Key::Backspace => ("BackSpace".to_owned(), false),
        Key::Delete => ("Delete".to_owned(), false),
        Key::Insert => ("Insert".to_owned(), false),
        Key::Left => ("Left".to_owned(), false),
        Key::Right => ("Right".to_owned(), false),
        Key::Up => ("Up".to_owned(), false),
        Key::Down => ("Down".to_owned(), false),
        Key::Home => ("Home".to_owned(), false),
        Key::End => ("End".to_owned(), false),
        Key::PageUp => ("Prior".to_owned(), false),
        Key::PageDown => ("Next".to_owned(), false),
        Key::PrintScreen => ("Print".to_owned(), false),
        Key::Pause => ("Pause".to_owned(), false),
        Key::ContextMenu => ("Menu".to_owned(), false),
        Key::BrowserBack => ("XF86Back".to_owned(), false),
        Key::BrowserForward => ("XF86Forward".to_owned(), false),
        Key::Function(n) => (format!("F{n}"), false),
        Key::Command(ch) => (char_to_chord_key(*ch, ev.mods.shift)?, true),
        Key::Text(txt) => {
            let mut chars = txt.chars();
            let ch = chars.next()?;
            if chars.next().is_some() {
                return None;
            }
            (char_to_chord_key(ch, ev.mods.shift)?, true)
        }
        _ => return None,
    })
}

fn canonical_chord(key_name: &str, has_mod: bool, has_ctrl: bool, shift: bool) -> RecordedKey {
    let mut parts: Vec<&str> = Vec::with_capacity(4);
    if has_mod {
        parts.push("Mod");
    }
    if has_ctrl {
        parts.push("Ctrl");
    }
    if shift {
        parts.push("Shift");
    }
    parts.push(key_name);
    let raw = parts.join("+");
    let Ok(parsed) = validate_chord(&raw) else {
        return RecordedKey::Ignore;
    };
    RecordedKey::Chord(format_key_chord(&parsed))
}

/// Converts a Rune [`KeyEvent`] into a canonical keybind chord string (e.g. `"Mod+Shift+D"`),
/// returning `None` for modifier-only / lock keys or bare printable characters without `Mod`/`Ctrl`.
#[must_use]
pub fn key_event_to_chord(ev: &KeyEvent) -> Option<String> {
    match classify_key_event(ev) {
        RecordedKey::Chord(chord) => Some(chord),
        RecordedKey::NeedsModifier | RecordedKey::Ignore => None,
    }
}

fn char_to_chord_key(ch: char, shift: bool) -> Option<String> {
    if ch.is_control() {
        return None;
    }
    if shift {
        let unshifted = match ch {
            '!' => Some("1"),
            '@' => Some("2"),
            '#' => Some("3"),
            '$' => Some("4"),
            '%' => Some("5"),
            '^' => Some("6"),
            '&' => Some("7"),
            '*' => Some("8"),
            '(' => Some("9"),
            ')' => Some("0"),
            _ => None,
        };
        if let Some(digit) = unshifted {
            return Some(digit.to_owned());
        }
    }
    match ch {
        ' ' => Some("Space".to_owned()),
        ',' | '<' => Some("Comma".to_owned()),
        '.' | '>' => Some("Period".to_owned()),
        '-' | '_' => Some("Minus".to_owned()),
        '=' | '+' => Some("Equal".to_owned()),
        '`' | '~' => Some("Grave".to_owned()),
        '[' | '{' => Some("BracketLeft".to_owned()),
        ']' | '}' => Some("BracketRight".to_owned()),
        ';' | ':' => Some("Semicolon".to_owned()),
        '\'' | '"' => Some("Apostrophe".to_owned()),
        '/' | '?' => Some("Slash".to_owned()),
        '\\' | '|' => Some("Backslash".to_owned()),
        c if c.is_ascii_alphanumeric() => Some(c.to_ascii_uppercase().to_string()),
        _ => None,
    }
}
