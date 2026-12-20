// SPDX-License-Identifier: MIT

//! Ctrl shortcuts for pinned slots and menu commands, including physical-key fallbacks.

use kylver_services::launcher::{LauncherActionKind, MenuKind};
use kylver_shell_core::ShellAction;
use rune::{Key, PhysicalKeyCode, Tx};

use super::StartMenuState;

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

    pub(super) fn handle_ctrl_key(&mut self, key: &Key, tx: &mut Tx) -> bool {
        match ctrl_shortcut(key, tx) {
            Some('c') => {
                return self.query.anchor == self.query.focus && self.try_copy_calculator_row(tx);
            }
            Some('n' | 'j') => self.step_selection(1, Some(tx)),
            Some('p' | 'k') => self.step_selection(-1, Some(tx)),
            Some('u') => self.clear_query(Some(tx)),
            Some('w') => self.delete_query_word(Some(tx)),
            Some('r' | ',') if tx.key_repeat() => {}
            Some('r') => self.trigger_reload_theme(),
            Some(',') => self.trigger_open_settings(Some(tx)),
            _ => return false,
        }
        true
    }

    fn try_copy_calculator_row(&mut self, tx: &Tx) -> bool {
        let Some(entry) = self
            .selected_search_row()
            .filter(|entry| entry.row.kind == MenuKind::Calculator)
            .cloned()
        else {
            return false;
        };
        if !tx.key_repeat() {
            let (value, feedback) = match &entry.row.action_kind {
                LauncherActionKind::CopyText { value, feedback } => {
                    (value.clone(), feedback.clone())
                }
                _ => (
                    entry.row.label.clone(),
                    format!("Copied {}", entry.row.label),
                ),
            };
            self.status_hint = Some(feedback.clone());
            self.queue_action(ShellAction::CopyToClipboard {
                text: value,
                feedback,
            });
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
            ch @ ('c' | 'n' | 'j' | 'p' | 'k' | 'u' | 'w' | 'r' | ',') => return Some(ch),
            _ => {}
        }
    }
    if matches!(tx.key_base(), Some('c' | 'C')) || tx.physical_key() == Some(PhysicalKeyCode::KeyC)
    {
        return Some('c');
    }
    (tx.key_base() == Some(',') || tx.physical_key() == Some(PhysicalKeyCode::Comma)).then_some(',')
}

/// Maps `Ctrl+1`..`Ctrl+9` characters to pinned tile indices `0..=8`.
#[must_use]
pub const fn digit_to_pin_index(ch: char) -> Option<usize> {
    match ch {
        '1'..='9' => Some((ch as u8 - b'1') as usize),
        _ => None,
    }
}

/// Maps physical top-row digit keys `Digit1`..`Digit9` to pinned tile indices `0..=8`.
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
        _ => None,
    }
}
