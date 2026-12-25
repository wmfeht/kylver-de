// SPDX-License-Identifier: MIT

//! Pointer and keyboard selection across the four selectable panes.

use rune::{PointerPress, Tx};

use super::{
    HomeFocus, LIST_VIEWPORT_KEY, MENU_VIEWPORT_KEY, PINNED_VIEWPORT_KEY, QUERY_FIELD_KEY,
    StartMenuState, ViewMode, pinned_tile_key, row_element_key, tree_row_key,
};

#[derive(Clone, Copy)]
pub(super) enum Pane {
    Menu,
    Pinned,
    Browse,
    Search,
}

impl StartMenuState {
    pub(super) fn active_pane(&self) -> Pane {
        if self.is_searching() {
            return Pane::Search;
        }
        match (&self.mode, self.home_focus) {
            (ViewMode::Browse { .. }, _) => Pane::Browse,
            (ViewMode::Home, HomeFocus::Menu) => Pane::Menu,
            (ViewMode::Home, HomeFocus::Pinned) => Pane::Pinned,
        }
    }

    fn pane_len(&self, pane: Pane) -> usize {
        match pane {
            Pane::Menu => self.tree_rows.len(),
            Pane::Pinned => self.pinned_tiles.len(),
            Pane::Browse => self.browse_rows.len(),
            Pane::Search => self.search_rows.len(),
        }
    }

    fn selection(&mut self, pane: Pane) -> &mut usize {
        match pane {
            Pane::Menu => &mut self.tree_selected,
            Pane::Pinned => &mut self.pinned_selected,
            Pane::Browse => &mut self.browse_selected,
            Pane::Search => &mut self.search_selected,
        }
    }

    /// Returns the number of visible selectable items in the currently active view.
    #[must_use]
    pub fn current_item_count(&self) -> usize {
        self.pane_len(self.active_pane())
    }

    pub(super) fn clamp_selections(&mut self) {
        for pane in [Pane::Menu, Pane::Pinned, Pane::Browse, Pane::Search] {
            let last = self.pane_len(pane).saturating_sub(1);
            let selected = self.selection(pane);
            *selected = (*selected).min(last);
        }
        if self.pinned_tiles.is_empty() {
            self.home_focus = HomeFocus::Menu;
        }
    }

    fn pointer_moved(&mut self, pos: PointerPress) -> bool {
        let next = (pos.x, pos.y);
        let dead_zone = if self.keyboard_selection { 1.0 } else { 0.0 };
        if self
            .last_pointer_pos
            .is_some_and(|(x, y)| (pos.x - x).abs().max((pos.y - y).abs()) <= dead_zone)
        {
            return false;
        }
        self.last_pointer_pos = Some(next);
        self.keyboard_selection = false;
        true
    }

    fn hover(&mut self, pane: Pane, idx: usize, pos: PointerPress) -> bool {
        if !self.pointer_moved(pos) || idx >= self.pane_len(pane) {
            return false;
        }
        let previous_focus = self.home_focus;
        match pane {
            Pane::Menu => self.home_focus = HomeFocus::Menu,
            Pane::Pinned => self.home_focus = HomeFocus::Pinned,
            Pane::Browse | Pane::Search => {}
        }
        let previous = std::mem::replace(self.selection(pane), idx);
        previous != idx || previous_focus != self.home_focus
    }

    /// Updates Home tree selection on genuine pointer motion.
    pub fn hover_tree_row(&mut self, idx: usize, pos: PointerPress) -> bool {
        self.hover(Pane::Menu, idx, pos)
    }

    /// Updates Home pinned grid selection on genuine pointer motion.
    pub fn hover_pinned_tile(&mut self, idx: usize, pos: PointerPress) -> bool {
        self.hover(Pane::Pinned, idx, pos)
    }

    /// Updates Browse selection on genuine pointer motion.
    pub fn hover_browse_row(&mut self, idx: usize, pos: PointerPress) -> bool {
        self.hover(Pane::Browse, idx, pos)
    }

    /// Updates Search selection on genuine pointer motion.
    pub fn hover_search_row(&mut self, idx: usize, pos: PointerPress) -> bool {
        self.hover(Pane::Search, idx, pos)
    }

    /// Moves selection by `delta` (`-1` up, `+1` down, or `±PAGE_STEP`) in the active view.
    pub fn step_selection(&mut self, delta: isize, tx: Option<&mut Tx>) {
        let is_page = delta.abs() > 1;
        let pane = self.active_pane();
        let len = self.pane_len(pane);
        if len == 0 {
            return;
        }
        let current = *self.selection(pane);
        let next = if is_page {
            clamp_step(current, len, delta)
        } else {
            wrap_step(current, len, delta)
        };
        *self.selection(pane) = next;
        self.keyboard_selection = true;
        if let Some(tx) = tx {
            match pane {
                Pane::Menu => self.scroll_menu_selection(tx),
                Pane::Pinned => self.scroll_pin_selection(tx),
                Pane::Browse | Pane::Search => {
                    tx.scroll_into_view_in(LIST_VIEWPORT_KEY, row_element_key(next))
                }
            }
        }
    }

    pub(crate) fn switch_home_focus(&mut self, focus: HomeFocus, tx: Option<&mut Tx>) {
        let next = if focus == HomeFocus::Pinned && self.pinned_tiles.is_empty() {
            HomeFocus::Menu
        } else {
            focus
        };
        self.home_focus = next;
        if let Some(tx) = tx {
            match next {
                HomeFocus::Menu => self.scroll_menu_selection(tx),
                HomeFocus::Pinned => self.scroll_pin_selection(tx),
            }
            tx.focus(QUERY_FIELD_KEY, true);
        }
    }

    pub(super) fn scroll_menu_selection(&self, tx: &mut Tx) {
        if let Some(row) = self.tree_rows.get(self.tree_selected) {
            tx.scroll_into_view_in(MENU_VIEWPORT_KEY, tree_row_key(&row.item_id));
        }
    }

    pub(super) fn scroll_pin_selection(&self, tx: &mut Tx) {
        if let Some(tile) = self.pinned_tiles.get(self.pinned_selected) {
            tx.scroll_into_view_in(PINNED_VIEWPORT_KEY, pinned_tile_key(&tile.item_id));
        }
    }
}

fn wrap_step(current: usize, len: usize, delta: isize) -> usize {
    if len == 0 {
        return 0;
    }
    if delta < 0 {
        (current + len - 1) % len
    } else {
        (current + 1) % len
    }
}

fn clamp_step(current: usize, len: usize, delta: isize) -> usize {
    if len == 0 {
        return 0;
    }
    if delta < 0 {
        current.saturating_sub(delta.unsigned_abs())
    } else {
        current.saturating_add(delta.unsigned_abs()).min(len - 1)
    }
}
