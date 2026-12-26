// SPDX-License-Identifier: MIT

//! Rune keyboard routing. Composing text belongs to the input method; Escape
//! takes precedence over shortcuts, even when a modifier is held.

use kylver_services::launcher::MenuKind;
use rune::{Key, KeyEvent, Tx};

use super::selection::Pane;
use super::{HomeFocus, QUERY_FIELD_KEY, SHELF_COLUMNS, StartMenuState, TreeRowKind, ViewMode};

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
        if self.customize.is_some() {
            return self.handle_customize_key(ev, tx);
        }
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

    fn alt_shelf_move_delta(key: &Key) -> Option<isize> {
        match key {
            Key::Left => Some(-1),
            Key::Right => Some(1),
            Key::Up => Some(-(SHELF_COLUMNS as isize)),
            Key::Down => Some(SHELF_COLUMNS as isize),
            _ => None,
        }
    }

    fn is_on_home_shelf(&self) -> bool {
        matches!(self.mode, ViewMode::Home) && self.query.text.is_empty()
    }

    fn handle_alt_key(&mut self, key: &Key, tx: &mut Tx) -> bool {
        if *key == Key::Home && self.is_nested_view() {
            if !tx.key_repeat() {
                self.return_home(Some(tx));
            }
            return true;
        }
        let Some(delta) = self
            .is_on_home_shelf()
            .then(|| Self::alt_shelf_move_delta(key))
            .flatten()
        else {
            return false;
        };
        if !tx.key_repeat() {
            let _ = self.move_selected_shelf_pin(delta, Some(tx));
        }
        true
    }

    fn escape(&mut self, tx: &mut Tx) {
        if tx.key_repeat() {
            return;
        }
        if self.shelf_drag.cancel() {
            tx.focus(QUERY_FIELD_KEY, true);
        } else if self.context_menu.is_some() {
            self.close_context_menu_with_tx(Some(tx));
            tx.focus(QUERY_FIELD_KEY, true);
        } else if !self.query.text.is_empty() {
            self.clear_query(Some(tx));
        } else if self.exit_edit_pins() {
            tx.focus(QUERY_FIELD_KEY, true);
        } else if matches!(self.mode, ViewMode::Browse { .. }) {
            let _ = self.navigate_back(Some(tx));
        } else {
            self.dismiss(Some(tx));
        }
    }

    fn handle_navigation_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        if self.is_on_home_shelf() {
            return self.handle_shelf_nav_key(ev, tx);
        }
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

    fn activate_focused_shelf_tile(&mut self, shift: bool, tx: &mut Tx) {
        if tx.key_repeat() || self.edit_pins {
            return;
        }
        if let Some(idx) = self.pane_selection(Pane::Pinned) {
            self.activate_pinned_tile_with_shift(idx, shift, Some(tx));
        }
    }

    fn handle_shelf_nav_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        match ev.key {
            Key::Right => self.move_shelf_focus_linear(1),
            Key::Left => self.move_shelf_focus_linear(-1),
            Key::Down => self.move_shelf_focus_row(1),
            Key::Up => self.move_shelf_focus_row(-1),
            Key::Tab => return false,
            Key::Enter => self.activate_focused_shelf_tile(ev.mods.shift, tx),
            Key::ContextMenu => return self.handle_context_menu_key(tx),
            Key::Function(10) if ev.mods.shift => return self.handle_context_menu_key(tx),
            _ => return false,
        }
        true
    }

    fn clamp_linear_slot(current: usize, len: usize, delta: isize) -> usize {
        if delta > 0 {
            (current + 1).min(len - 1)
        } else {
            current.saturating_sub(1)
        }
    }

    fn clamp_row_slot(current: usize, len: usize, row_delta: isize) -> usize {
        let target = current.checked_add_signed(row_delta * SHELF_COLUMNS as isize);
        target.filter(|&idx| idx < len).unwrap_or(current)
    }

    fn move_shelf_focus_linear(&mut self, delta: isize) {
        let len = self.pinned_tiles.len();
        if len == 0 {
            return;
        }
        let was_missing = self.clear_selection_missing(Pane::Pinned);
        self.home_focus = HomeFocus::Pinned;
        self.pinned_selected = if was_missing {
            usize::from(delta < 0) * (len - 1)
        } else {
            Self::clamp_linear_slot(self.pinned_selected, len, delta)
        };
        self.keyboard_selection = true;
    }

    fn move_shelf_focus_row(&mut self, row_delta: isize) {
        let len = self.pinned_tiles.len();
        if len == 0 {
            return;
        }
        let was_missing = self.clear_selection_missing(Pane::Pinned);
        self.home_focus = HomeFocus::Pinned;
        self.pinned_selected = if was_missing {
            usize::from(row_delta < 0) * (len - 1)
        } else {
            Self::clamp_row_slot(self.pinned_selected, len, row_delta)
        };
        self.keyboard_selection = true;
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
        if self.customize.is_some() {
            return self.handle_customize_key(ev, tx);
        }
        if ev.key == Key::Tab && self.is_on_home_shelf() {
            return false;
        }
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
