// SPDX-License-Identifier: MIT

use kylver_luau::{
    LockscreenKeybindPolicy, MAX_RESIZE_STEP_PX, MIN_RESIZE_STEP_PX, UniversalCopyPastePolicy,
    format_key_chord, validate_chord,
};
use rune::{Key, KeyEvent, Tx};

use super::{SettingRowLink, SettingsPage, SettingsState};
use crate::host::ConfigFileKind;
use crate::pages::input::replace_xkb_option_group;
use crate::shortcut_conflicts::{
    LAYOUT_SWITCH_CHOICE_FOCUS_KEY, LAYOUT_SWITCH_CLEAR_FOCUS_KEY, LAYOUT_SWITCH_ROW_KEY,
    LAYOUT_SWITCH_TOKENS, LAYOUT_SWITCH_WRAP_KEY, apply_shortcut_conflicts, conflict_display_label,
    format_display_chord, layout_switch_conflicts, xkb_layout_count,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KeybindFilter {
    #[default]
    All,
    Changed,
    Conflicting,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeybindSearchState {
    pub recording: bool,
    pub chord: Option<String>,
    pub filter: KeybindFilter,
    pub active_jump: Option<&'static str>,
}

impl SettingsState {
    pub fn handle_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        if let Some(active_id) = self.recording_keybind.clone() {
            return self.handle_recorded_key(Some(&active_id), ev, tx);
        }
        if let Some((app_id, shortcut_id)) = self.recording_app_shortcut.clone() {
            return self.handle_recorded_app_shortcut(&app_id, &shortcut_id, ev, tx);
        }
        if self.nav.keybind_search.recording {
            return self.handle_recorded_key(None, ev, tx);
        }
        if !tx.key_repeat() && self.is_back_shortcut(ev) {
            if self.return_to_link(tx) {
                return true;
            }
            return self.return_to_search(tx);
        }
        if ev.key != Key::Escape || tx.key_repeat() {
            return false;
        }
        self.dismiss_topmost(tx);
        true
    }

    fn is_back_shortcut(&self, ev: &KeyEvent) -> bool {
        (self.search_return().is_some() || self.nav.link_return.is_some())
            && (ev.key == Key::BrowserBack || (ev.mods.alt && ev.key == Key::Left))
    }

    fn handle_recorded_key(&mut self, active_id: Option<&str>, ev: &KeyEvent, tx: &Tx) -> bool {
        if self.has_focused_text_input() {
            self.cancel_recording_keybind();
            return false;
        }
        if tx.key_repeat() {
            return true;
        }
        if ev.key == Key::Escape {
            self.cancel_recording_keybind();
            return true;
        }
        match classify_key_event(ev) {
            RecordedKey::Chord(chord) => {
                if let Some(id) = active_id {
                    self.set_keybind(id, &chord);
                } else {
                    self.set_keybind_search_chord(Some(chord));
                }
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
        if self.dismiss_audio_routing(tx) {
            return;
        }
        if self.cancel_active_drag() || self.dismiss_popover(tx) {
            return;
        }
        if self.dismiss_modal_dialog(tx) {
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

    fn dismiss_modal_dialog(&mut self, tx: &mut Tx) -> bool {
        if self.display_revert_pending.is_some() {
            self.revert_display_changes();
            return true;
        }
        if self.window_styles_ui.custom_color_modal.is_some() {
            self.close_custom_color_picker(tx);
            return true;
        }
        if self.theme_ownership_ui.reset_modal.is_some() {
            self.cancel_reset_stock_modal(tx);
            return true;
        }
        if self.theme_ownership_ui.clone_modal.is_some() {
            self.cancel_clone_theme_modal(tx);
            return true;
        }
        false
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
            self.cancel_wifi_passphrase_with_focus(tx);
            return;
        }
        if self.dismiss_pending_confirm() {
            return;
        }
        if !self.search_query.text.is_empty() {
            self.clear_search_and_refocus(tx);
            return;
        }
        if self.dismiss_open_subview(tx) {
            return;
        }
        if self.return_to_link(tx) || self.return_to_search(tx) {
            return;
        }
        self.close(tx);
    }

    fn dismiss_open_subview(&mut self, _tx: &mut Tx) -> bool {
        if self.page == crate::state::SettingsPage::Startup && self.startup.add_open {
            self.hide_startup_add_form();
            return true;
        }
        false
    }

    fn dismiss_popover(&mut self, tx: &mut Tx) -> bool {
        self.font_picker_sans.close_open_popover(true, tx)
            || self.font_picker_mono.close_open_popover(true, tx)
            || self.startup_app_picker.close_open_popover(true, tx)
    }

    #[must_use]
    pub fn is_recording_shortcut(&self) -> bool {
        self.recording_keybind.is_some()
            || self.recording_app_shortcut.is_some()
            || self.nav.keybind_search.recording
    }

    #[must_use]
    pub fn keybind_search_state(&self) -> &KeybindSearchState {
        &self.nav.keybind_search
    }

    pub fn start_recording_keybind(&mut self, id: &str) {
        self.open_choice = None;
        self.close_font_pickers();
        self.startup_app_picker.close();
        self.save_error = None;
        self.recording_generation = self.recording_generation.wrapping_add(1);
        self.pending_recording_cancel = None;
        self.recording_app_shortcut = None;
        self.nav.keybind_search.recording = false;
        if self.recording_keybind.as_deref() == Some(id) {
            self.recording_keybind = None;
        } else {
            self.recording_keybind = Some(id.to_owned());
        }
    }

    pub fn start_recording_keybind_search(&mut self) {
        self.open_choice = None;
        self.close_font_pickers();
        self.startup_app_picker.close();
        self.save_error = None;
        self.recording_generation = self.recording_generation.wrapping_add(1);
        self.pending_recording_cancel = None;
        self.recording_keybind = None;
        self.recording_app_shortcut = None;
        self.nav.keybind_search.recording = !self.nav.keybind_search.recording;
    }

    pub fn set_keybind_search_chord(&mut self, chord: Option<String>) {
        self.nav.keybind_search.recording = false;
        self.nav.keybind_search.active_jump = None;
        self.nav.revealed_row_key = None;
        self.nav.keybind_search.chord = chord.and_then(|raw| {
            validate_chord(&raw)
                .ok()
                .map(|parsed| format_key_chord(&parsed))
        });
    }

    pub fn set_keybind_filter(&mut self, filter: KeybindFilter) {
        self.cancel_recording_keybind();
        self.nav.keybind_search.filter = filter;
        self.nav.keybind_search.active_jump = None;
        self.nav.revealed_row_key = None;
    }

    pub fn clear_keybind_filters(&mut self) {
        self.cancel_recording_keybind();
        self.nav.keybind_query.clear();
        self.nav.keybind_search.filter = KeybindFilter::All;
        self.nav.keybind_search.chord = None;
        self.nav.keybind_search.active_jump = None;
        self.nav.revealed_row_key = None;
    }

    pub fn mark_keybind_jump(&mut self, jump_key: &'static str, reveal_row_key: &str) {
        self.cancel_recording_keybind();
        self.nav.keybind_search.active_jump = Some(jump_key);
        self.nav.revealed_row_key = Some(reveal_row_key.to_owned());
    }

    pub fn sync_shortcut_conflicts(&mut self) {
        apply_shortcut_conflicts(&mut self.keybinds, &self.input_config.config.keyboard);
    }

    pub fn clear_layout_switch_shortcut(&mut self) {
        self.update_input_config(|cfg| {
            cfg.keyboard.options =
                replace_xkb_option_group(&cfg.keyboard.options, LAYOUT_SWITCH_TOKENS, None);
        });
    }

    pub fn open_input_layout_switch(&mut self, tx: &mut Tx) {
        self.cancel_recording_keybind();
        self.search_query.clear();
        let kb = &self.input_config.config.keyboard;
        let has_conflicts = !layout_switch_conflicts(&self.keybinds, kb).is_empty();
        let (scroll_key, focus_key) = if xkb_layout_count(&kb.layout) > 1 {
            let scroll = if has_conflicts {
                LAYOUT_SWITCH_WRAP_KEY
            } else {
                LAYOUT_SWITCH_ROW_KEY
            };
            (scroll, LAYOUT_SWITCH_CHOICE_FOCUS_KEY)
        } else {
            (LAYOUT_SWITCH_ROW_KEY, LAYOUT_SWITCH_CLEAR_FOCUS_KEY)
        };
        self.open_setting_row(
            SettingRowLink {
                page: SettingsPage::Input,
                scroll_key,
                focus_key,
            },
            tx,
        );
    }

    pub fn open_keybind_action(&mut self, id: &str, tx: &mut Tx) {
        self.clear_keybind_filters();
        self.search_query.clear();
        self.navigate_to(SettingsPage::Keybinds);
        self.nav.rail.pending_scroll = true;
        self.nav.page_scroll.pending_offset = None;
        self.nav.page_scroll.mark_awaiting_sync();
        let scroll_key = format!("settings-row-{id}");
        self.nav.revealed_row_key = Some(scroll_key.clone());
        self.pending_scroll_target = Some(scroll_key);
        self.nav.pending_focus_target = Some(format!("keybind-capture-{id}"));
        self.flush_pending_page_scroll(tx);
        self.flush_pending_rail_scroll(tx);
        self.flush_pending_focus(tx);
    }

    pub fn cancel_recording_keybind(&mut self) {
        self.recording_keybind = None;
        self.recording_app_shortcut = None;
        self.nav.keybind_search.recording = false;
        self.pending_recording_cancel = None;
    }

    pub fn start_recording_app_shortcut(&mut self, app_id: &str, shortcut_id: &str) {
        self.open_choice = None;
        self.close_font_pickers();
        self.startup_app_picker.close();
        self.save_error = None;
        self.recording_keybind = None;
        self.nav.keybind_search.recording = false;
        self.recording_generation = self.recording_generation.wrapping_add(1);
        self.pending_recording_cancel = None;
        let target = (app_id.to_owned(), shortcut_id.to_owned());
        if self.recording_app_shortcut.as_ref() == Some(&target) {
            self.recording_app_shortcut = None;
        } else {
            self.recording_app_shortcut = Some(target);
        }
    }

    fn handle_recorded_app_shortcut(
        &mut self,
        app_id: &str,
        shortcut_id: &str,
        ev: &KeyEvent,
        tx: &Tx,
    ) -> bool {
        if self.has_focused_text_input() {
            self.cancel_recording_keybind();
            return false;
        }
        if tx.key_repeat() {
            return true;
        }
        if ev.key == Key::Escape {
            self.cancel_recording_keybind();
            return true;
        }
        match classify_app_shortcut_event(ev) {
            RecordedKey::Chord(xdg_trigger) => {
                self.rebind_app_shortcut(app_id, shortcut_id, &xdg_trigger);
            }
            RecordedKey::NeedsModifier => {
                self.set_status_banner(
                    "Shortcut requires Ctrl, Alt, or Super for this key \u{2014} press Escape to cancel"
                        .to_owned(),
                );
            }
            RecordedKey::Ignore => {}
        }
        true
    }

    pub fn rebind_app_shortcut(&mut self, app_id: &str, shortcut_id: &str, trigger: &str) {
        self.recording_app_shortcut = None;
        let mut next = self.app_shortcuts.clone();
        if !next.rebind(app_id, shortcut_id, trigger.trim().to_owned()) {
            return;
        }
        self.persist_app_shortcuts(next, "Updated app shortcut");
    }

    pub fn set_app_shortcut_enabled(&mut self, app_id: &str, shortcut_id: &str, enabled: bool) {
        self.recording_app_shortcut = None;
        let mut next = self.app_shortcuts.clone();
        if !next.set_enabled(app_id, shortcut_id, enabled) {
            return;
        }
        let msg = if enabled {
            "Enabled app shortcut"
        } else {
            "Disabled app shortcut"
        };
        self.persist_app_shortcuts(next, msg);
    }

    pub fn revoke_saved_app_shortcut(&mut self, app_id: &str, shortcut_id: &str) {
        self.recording_app_shortcut = None;
        let mut next = self.app_shortcuts.clone();
        if !next.remove_shortcut(app_id, shortcut_id) {
            return;
        }
        if !self.persist_app_shortcuts(next, "Removed app shortcut") {
            return;
        }
        let active_ids: Vec<u64> = self
            .active_app_hotkeys
            .iter()
            .filter(|hk| {
                hk.source == kylver_protocol::ipc::AppHotkeySource::Portal
                    && hk.app_id == app_id
                    && hk.shortcut_id == shortcut_id
            })
            .map(|hk| hk.id)
            .collect();
        if !active_ids.is_empty() {
            for id in active_ids {
                let _ = self.host.revoke_active_app_hotkey(id);
            }
            self.active_app_hotkeys = self.host.active_app_hotkeys();
        }
    }

    pub fn revoke_active_app_hotkey(&mut self, id: u64) {
        self.recording_app_shortcut = None;
        match self.host.revoke_active_app_hotkey(id) {
            Ok(()) => {
                self.active_app_hotkeys = self.host.active_app_hotkeys();
                self.save_error = None;
                self.set_status_banner("Revoked active app shortcut".to_owned());
            }
            Err(err) => {
                self.save_error = Some(err);
            }
        }
    }

    fn persist_app_shortcuts(
        &mut self,
        next: kylver_tokens::AppShortcutsConfig,
        ok_message: &str,
    ) -> bool {
        match self.host.save_app_shortcuts_config(&next) {
            Ok(()) => {
                self.app_shortcuts = next;
                self.save_error = None;
                self.set_status_banner(ok_message.to_owned());
                true
            }
            Err(err) => {
                self.save_error = Some(err);
                false
            }
        }
    }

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
                .map(|other_id| conflict_display_label(other_id, &self.keybinds))
                .collect();
            self.set_status_banner(format!(
                "Chord {} for {} conflicts with: {}",
                format_display_chord(&entry.current_chord),
                entry.label,
                others.join(", ")
            ));
        }
    }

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

    pub fn set_resize_step_px(&mut self, px: i32) {
        if !self.guard_config_write(ConfigFileKind::Keybinds) {
            return;
        }
        let clamped = px.clamp(MIN_RESIZE_STEP_PX, MAX_RESIZE_STEP_PX);
        self.record_host_result(self.host.set_resize_step_px(clamped), None);
        self.refresh_from_host();
    }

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

fn classify_app_shortcut_event(ev: &KeyEvent) -> RecordedKey {
    let Some((key_name, requires_mod)) = chord_key(ev) else {
        return RecordedKey::Ignore;
    };
    let has_cmd = ev.mods.ctrl || ev.mods.alt || ev.mods.logo;
    let needs_cmd = requires_mod || matches!(key_name.as_str(), "Return" | "Tab" | "BackSpace");
    if needs_cmd && !has_cmd {
        return RecordedKey::NeedsModifier;
    }
    let mut parts: Vec<String> = Vec::with_capacity(5);
    if ev.mods.ctrl {
        parts.push("CTRL".to_owned());
    }
    if ev.mods.alt {
        parts.push("ALT".to_owned());
    }
    if ev.mods.shift {
        parts.push("SHIFT".to_owned());
    }
    if ev.mods.logo {
        parts.push("LOGO".to_owned());
    }
    parts.push(key_name);
    RecordedKey::Chord(parts.join("+"))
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
