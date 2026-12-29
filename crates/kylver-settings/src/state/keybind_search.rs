// SPDX-License-Identifier: MIT

use rune::{TextEdit, Tx};

use super::SettingsState;

impl SettingsState {
    #[must_use]
    pub fn keybind_query(&self) -> &TextEdit {
        &self.nav.keybind_query
    }

    pub fn keybind_query_mut(&mut self) -> &mut TextEdit {
        &mut self.nav.keybind_query
    }

    pub fn clear_keybind_search(&mut self, tx: &mut Tx) {
        self.nav.keybind_query.clear();
        self.reset_keybind_jump();
        tx.focus(crate::pages::keybinds::KEYBIND_SEARCH_KEY, true);
    }

    pub fn reset_keybind_jump(&mut self) {
        self.nav.keybind_search.active_jump = None;
        self.nav.revealed_row_key = None;
    }
}
