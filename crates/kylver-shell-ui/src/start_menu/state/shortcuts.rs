// SPDX-License-Identifier: MIT

//! Ctrl shortcuts for pinned slots and menu commands, including physical-key fallbacks.

use kylver_luau::builtin_keybind_by_id;
use kylver_protocol::ipc::KeybindSummary;
pub use kylver_services::launcher::digit_to_pin_index;
use kylver_services::launcher::{LauncherActionKind, MenuKind};
use kylver_shell_core::ShellAction;
use rune::{Key, KeyEvent, PhysicalKeyCode, Tx};

use super::{ClipboardCopyState, PinnedTile, QUERY_FIELD_KEY, StartMenuState};

pub const PIN_SHORTCUT_MODIFIER: &str = "Ctrl";
pub const LAUNCHER_TOGGLE_KEYBIND_ID: &str = "launcher_toggle";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PinShortcutRange {
    pub(crate) label: String,
    pub(crate) count: usize,
}

#[must_use]
pub(crate) fn format_pin_shortcut(digit: &str) -> String {
    format!("{PIN_SHORTCUT_MODIFIER}+{digit}")
}

#[must_use]
pub(crate) fn pin_shortcut_range(tiles: &[PinnedTile]) -> Option<PinShortcutRange> {
    let mut first = None;
    let mut last = None;
    let mut count = 0usize;
    for digit in tiles.iter().filter_map(|tile| tile.shortcut) {
        if first.is_none() {
            first = Some(digit);
        }
        last = Some(digit);
        count += 1;
    }
    let first = first?;
    let last = last?;
    let label = if first == last {
        format_pin_shortcut(first)
    } else {
        format!("{PIN_SHORTCUT_MODIFIER}+{first}–{last}")
    };
    Some(PinShortcutRange { label, count })
}

#[must_use]
pub(crate) fn default_launcher_shortcut() -> Option<String> {
    builtin_keybind_by_id(LAUNCHER_TOGGLE_KEYBIND_ID).map(|spec| spec.default_chord.to_owned())
}

#[must_use]
pub(crate) fn resolve_launcher_shortcut(keybinds: &[KeybindSummary]) -> Option<String> {
    if keybinds.is_empty() {
        return default_launcher_shortcut();
    }
    keybinds
        .iter()
        .find(|kb| kb.id == LAUNCHER_TOGGLE_KEYBIND_ID)
        .map(|kb| kb.chord.trim())
        .filter(|chord| !chord.is_empty())
        .map(str::to_owned)
}

impl StartMenuState {
    pub(super) fn handle_pin_shortcut(&mut self, key: &Key, tx: &mut Tx) -> bool {
        let slot_idx = match key {
            Key::Command(ch) => digit_to_pin_index(*ch),
            Key::Text(ch) if ch.len() == 1 => ch.chars().next().and_then(digit_to_pin_index),
            _ => None,
        }
        .or_else(|| tx.key_base().and_then(digit_to_pin_index))
        .or_else(|| tx.physical_key().and_then(physical_digit_to_pin_index));

        if let Some(slot_idx) = slot_idx {
            if !tx.key_repeat() {
                self.activate_pinned_tile(slot_idx, Some(tx));
            }
            return true;
        }
        false
    }

    pub(super) fn handle_ctrl_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        let key = &ev.key;
        if *key == Key::Enter {
            return self.handle_ctrl_enter(tx);
        }
        match ctrl_shortcut(key, tx) {
            Some('c') => {
                return self.query.anchor == self.query.focus && self.try_copy_calculator_row(tx);
            }
            Some('n' | 'j') => self.step_selection(1, Some(tx)),
            Some('k') => self.step_selection(-1, Some(tx)),
            Some('p') => {
                if !tx.key_repeat() {
                    self.toggle_pin_selected(Some(tx));
                }
            }
            Some('u') => self.clear_query(Some(tx)),
            Some('w') => self.delete_query_word(Some(tx)),
            Some('r' | ',') if tx.key_repeat() => {}
            Some('r') => self.trigger_reload_theme(),
            Some(',') => self.trigger_open_settings(Some(tx)),
            Some('z') => return self.try_undo_last_unpin(ev.mods.shift, tx),
            _ => return false,
        }
        true
    }

    fn handle_ctrl_enter(&mut self, tx: &mut Tx) -> bool {
        if !self.is_searching() || self.search_scope_route().is_none() {
            return false;
        }
        if !tx.key_repeat() {
            self.search_everywhere(Some(tx));
        }
        true
    }

    fn try_undo_last_unpin(&mut self, shift: bool, tx: &mut Tx) -> bool {
        if shift || !self.can_undo_unpin() {
            return false;
        }
        if !tx.key_repeat() {
            self.undo_last_unpin(Some(tx));
        }
        true
    }

    fn try_copy_calculator_row(&mut self, tx: &Tx) -> bool {
        let Some(LauncherActionKind::CopyText { value, feedback }) = self
            .selected_search_row()
            .filter(|entry| entry.row.kind == MenuKind::Calculator)
            .map(|entry| entry.row.action_kind.clone())
        else {
            return false;
        };
        if !tx.key_repeat() {
            self.begin_clipboard_copy(value, feedback);
        }
        true
    }

    fn begin_clipboard_copy(&mut self, text: String, feedback: String) {
        self.status_hint = Some(format!("Copying {text}…"));
        self.copy_state = ClipboardCopyState::Pending {
            text: text.clone(),
            feedback: feedback.clone(),
        };
        self.queue_action(ShellAction::CopyToClipboard { text, feedback });
    }

    pub fn retry_clipboard_copy(&mut self, tx: Option<&mut Tx>) -> bool {
        let ClipboardCopyState::Failed { text, feedback, .. } = &self.copy_state else {
            return false;
        };
        let text = text.clone();
        let feedback = feedback.clone();
        self.begin_clipboard_copy(text, feedback);
        if let Some(tx) = tx {
            tx.focus(QUERY_FIELD_KEY, true);
        }
        true
    }

    pub fn apply_clipboard_copy_result(
        &mut self,
        text: &str,
        feedback: &str,
        outcome: Result<(), &str>,
    ) -> bool {
        let matches_pending = matches!(
            &self.copy_state,
            ClipboardCopyState::Pending { text: pending, .. } if pending == text
        );
        if !matches_pending {
            return false;
        }
        match outcome {
            Ok(()) => self.set_status_hint(feedback.to_owned()),
            Err(error) => {
                let detail = error.trim();
                let hint = if detail.is_empty() {
                    "Copy failed".to_owned()
                } else {
                    format!("Copy failed: {detail}")
                };
                self.status_hint = Some(hint);
                self.copy_state = ClipboardCopyState::Failed {
                    text: text.to_owned(),
                    feedback: feedback.to_owned(),
                    error: detail.to_owned(),
                };
            }
        }
        true
    }
}

// Recognized text takes precedence over layout-independent fallbacks.
fn ctrl_shortcut(key: &Key, tx: &Tx) -> Option<char> {
    if let Key::Text(text) = key
        && let [byte] = text.as_bytes()
    {
        match char::from(byte.to_ascii_lowercase()) {
            '\u{3}' => return Some('c'),
            '\u{1a}' => return Some('z'),
            ch @ ('c' | 'n' | 'j' | 'p' | 'k' | 'u' | 'w' | 'r' | ',' | 'z') => return Some(ch),
            _ => {}
        }
    }
    ctrl_shortcut_fallback(tx)
}

fn ctrl_shortcut_fallback(tx: &Tx) -> Option<char> {
    let key_base = tx.key_base().map(|ch| ch.to_ascii_lowercase());
    let physical = tx.physical_key();
    [
        ('c', PhysicalKeyCode::KeyC),
        ('p', PhysicalKeyCode::KeyP),
        ('z', PhysicalKeyCode::KeyZ),
        (',', PhysicalKeyCode::Comma),
    ]
    .into_iter()
    .find_map(|(ch, code)| (key_base == Some(ch) || physical == Some(code)).then_some(ch))
}

/// Maps physical top-row digit keys `Digit1`..`Digit9` and `Digit0` to pinned tile indices `0..=9`.
#[must_use]
pub const fn physical_digit_to_pin_index(code: PhysicalKeyCode) -> Option<usize> {
    match code {
        PhysicalKeyCode::Digit1 => Some(0),
        PhysicalKeyCode::Digit2 => Some(1),
        PhysicalKeyCode::Digit3 => Some(2),
        PhysicalKeyCode::Digit4 => Some(3),
        PhysicalKeyCode::Digit5 => Some(4),
        PhysicalKeyCode::Digit6 => Some(5),
        PhysicalKeyCode::Digit7 => Some(6),
        PhysicalKeyCode::Digit8 => Some(7),
        PhysicalKeyCode::Digit9 => Some(8),
        PhysicalKeyCode::Digit0 => Some(9),
        _ => None,
    }
}
