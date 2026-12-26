// SPDX-License-Identifier: MIT

//! Rune keyboard routing. Composing text belongs to the input method; Escape
//! takes precedence over shortcuts, even when a modifier is held.

use kylver_services::launcher::MenuKind;
use rune::{Key, KeyEvent, Tx};

use super::selection::Pane;
use super::{HomeFocus, QUERY_FIELD_KEY, StartMenuState, TreeRowKind};

#[derive(PartialEq, Eq)]
enum Chord {
    PlainOrShift,
    Ctrl,
    Alt,
    Other,
}

fn chord(ev: &KeyEvent) -> Chord {
    let mods = ev.mods;
    match (mods.ctrl, mods.alt, mods.cmd, mods.logo) {
        (false, false, false, false) => Chord::PlainOrShift,
        // On Wayland Rune mirrors Ctrl into cmd.
        (true, false, _, false) => Chord::Ctrl,
        (false, true, false, false) => Chord::Alt,
        _ => Chord::Other,
    }
}

impl StartMenuState {
    /// Primary keyboard handler invoked from the focused search `text_input`.
    pub fn handle_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        if self.query.is_composing() {
            return false;
        }

        if ev.key == Key::Escape {
            self.escape(tx);
            return true;
        }
        match chord(ev) {
            Chord::PlainOrShift => self.handle_navigation_key(ev, tx),
            Chord::Ctrl => self.handle_pin_shortcut(&ev.key, tx) || self.handle_ctrl_key(ev, tx),
            Chord::Alt => self.handle_alt_key(&ev.key, tx),
            Chord::Other => false,
        }
    }

    fn handle_alt_key(&mut self, key: &Key, tx: &mut Tx) -> bool {
        if *key == Key::Home && self.is_nested_view() {
            if !tx.key_repeat() {
                self.return_home(Some(tx));
            }
            return true;
        }
        false
    }

    fn escape(&mut self, tx: &mut Tx) {
        if tx.key_repeat() {
            return;
        }
        if self.context_menu.is_some() {
            self.close_context_menu_with_tx(Some(tx));
            tx.focus(QUERY_FIELD_KEY, true);
        } else if !self.query.text.is_empty() {
            self.clear_query(Some(tx));
        } else {
            self.dismiss(Some(tx));
        }
    }

    fn handle_navigation_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        match ev.key {
            Key::Tab => self.handle_tab(ev.mods.shift, tx),
            Key::Down => self.step_selection(1, Some(tx)),
            Key::Up => self.step_selection(-1, Some(tx)),
            Key::PageDown => self.page_selection(true, Some(tx)),
            Key::PageUp => self.page_selection(false, Some(tx)),
            Key::Enter => {
                if !tx.key_repeat() {
                    self.confirm_enter(ev.mods.shift, tx);
                }
            }
            Key::ContextMenu => return self.handle_context_menu_key(tx),
            Key::Function(10) if ev.mods.shift => return self.handle_context_menu_key(tx),
            _ if self.query.text.is_empty() => return self.handle_empty_query_key(&ev.key, tx),
            _ => return false,
        }
        true
    }

    fn focus_home_by_key(&mut self, focus: HomeFocus, tx: &mut Tx) {
        self.switch_home_focus(focus, Some(tx));
        self.keyboard_selection = true;
    }

    fn handle_context_menu_key(&mut self, tx: &mut Tx) -> bool {
        if tx.key_repeat() {
            return true;
        }
        self.toggle_context_menu_for_selection(tx)
    }

    fn confirm_enter(&mut self, shift: bool, tx: &mut Tx) {
        if self.is_empty_disabled_provider_search() {
            self.open_launcher_settings(Some(tx));
        } else if self.is_empty_scoped_search() {
            self.search_everywhere(Some(tx));
        } else {
            self.activate_selected_with_shift(shift, Some(tx));
        }
    }

    fn handle_tab(&mut self, shift: bool, tx: &mut Tx) {
        let delta = if shift { -1 } else { 1 };
        match self.active_pane() {
            Pane::Search if self.is_command_mode() && !shift => {
                if !tx.key_repeat() {
                    self.complete_command_runner(Some(tx));
                }
            }
            Pane::Menu if !self.pinned_tiles.is_empty() => {
                self.focus_home_by_key(HomeFocus::Pinned, tx);
            }
            Pane::Menu | Pane::Pinned => self.focus_home_by_key(HomeFocus::Menu, tx),
            Pane::Search | Pane::Browse => self.step_selection(delta, Some(tx)),
        }
    }

    fn handle_empty_query_key(&mut self, key: &Key, tx: &mut Tx) -> bool {
        match key {
            Key::Right => self.handle_right_nav(tx),
            Key::Left => self.handle_left_nav(tx),
            Key::Backspace => {
                if !tx.key_repeat() {
                    self.navigate_back(Some(tx));
                }
                true
            }
            _ => false,
        }
    }

    /// Fallback Rune `on_key` handler invoked when a key arrives while [`QUERY_FIELD_KEY`] does not
    /// yet hold focus (for example, on the very first keypress after showing the panel).
    pub fn handle_fallback_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        tx.focus(QUERY_FIELD_KEY, true);
        if self.handle_key(ev, tx) {
            return true;
        }
        match (chord(ev), &ev.key) {
            (Chord::PlainOrShift, Key::Text(ch)) if !ch.chars().all(char::is_control) => {
                self.append_query_text(ch);
                true
            }
            (Chord::PlainOrShift, Key::Backspace) => self.pop_query_char_with_tx(Some(tx)),
            _ => false,
        }
    }

    fn handle_right_nav(&mut self, tx: &mut Tx) -> bool {
        match self.active_pane() {
            Pane::Menu => self.enter_tree_or_pins(tx),
            Pane::Pinned => {
                if let Some(selected) = self.pane_selection(Pane::Pinned)
                    && selected + 1 < self.pinned_tiles.len()
                {
                    self.pinned_selected = selected + 1;
                    self.keyboard_selection = true;
                    self.scroll_pin_selection(tx);
                }
                true
            }
            Pane::Browse => self.enter_browse_folder(tx),
            Pane::Search => false,
        }
    }

    fn enter_tree_or_pins(&mut self, tx: &mut Tx) -> bool {
        let Some(selected) = self.pane_selection(Pane::Menu) else {
            return false;
        };
        let can_enter = self
            .tree_rows
            .get(selected)
            .is_some_and(|row| match row.row_kind {
                TreeRowKind::RecentFolder => !self.recent_expanded,
                TreeRowKind::Menu => row.is_folder,
                TreeRowKind::RecentFile(_) | TreeRowKind::RecentNotice(_) => false,
            });
        if can_enter {
            self.activate_tree_row(selected, Some(tx));
        } else if !self.pinned_tiles.is_empty() {
            self.focus_home_by_key(HomeFocus::Pinned, tx);
        } else {
            return false;
        }
        true
    }

    fn enter_browse_folder(&mut self, tx: &mut Tx) -> bool {
        let Some(selected) = self.pane_selection(Pane::Browse) else {
            return false;
        };
        let kind = self.browse_rows.get(selected).map(|row| row.kind);
        if !matches!(kind, Some(MenuKind::Menu | MenuKind::Link)) {
            return false;
        }
        self.activate_browse_index(selected, Some(tx));
        true
    }

    fn handle_left_nav(&mut self, tx: &mut Tx) -> bool {
        if !matches!(self.active_pane(), Pane::Pinned) {
            return self.navigate_back(Some(tx));
        }
        if self.pinned_selected.is_multiple_of(self.pinned_cols()) {
            self.focus_home_by_key(HomeFocus::Menu, tx);
        } else {
            self.pinned_selected -= 1;
            self.keyboard_selection = true;
            self.scroll_pin_selection(tx);
        }
        true
    }
}
