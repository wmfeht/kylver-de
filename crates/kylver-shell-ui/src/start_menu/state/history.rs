// SPDX-License-Identifier: MIT

use rune::Tx;

use super::selection::{Pane, PaneScrollRestore, SelectionKey};
use super::{ContextMenuOrigin, HomeFocus, StartMenuState, ViewMode};

#[derive(Clone, Debug)]
struct HomeOrigin {
    menu_folder: String,
    menu_stack: Vec<(String, String)>,
    menu_scroll_stack: Vec<f32>,
    recent_expanded: bool,
    recent_origin_scroll_y: Option<f32>,
}

#[derive(Clone, Debug)]
pub(super) struct NavOrigin {
    pub(super) route: String,
    home: Option<HomeOrigin>,
    query: Option<String>,
    pane: Pane,
    selection: Option<SelectionKey>,
    selected_index: usize,
    scroll_y: f32,
}

#[derive(Clone, Debug)]
pub(super) struct ContextReturnOrigin {
    route: String,
    is_home: bool,
    menu_folder: String,
    pane: Pane,
    selection: SelectionKey,
    selected_index: usize,
    scroll_y: f32,
}

impl ContextReturnOrigin {
    fn matches_state(&self, state: &StartMenuState) -> bool {
        self.route == state.active_menu
            && self.is_home == matches!(state.mode, ViewMode::Home)
            && self.menu_folder == state.menu_folder
            && (self.pane == Pane::Search) == state.is_searching()
    }
}

impl StartMenuState {
    pub(super) fn capture_nav_origin(&self, explicit_item_id: Option<&str>) -> NavOrigin {
        let pane = self.active_pane();
        let selected_index = self.pane_selection_ref(pane);
        let selection = explicit_item_id
            .map(|id| self.selection_key_for_item(pane, id))
            .or_else(|| {
                self.pane_entry_identity(pane, selected_index)
                    .map(|(k, _)| k)
            });
        let home = matches!(self.mode, ViewMode::Home).then(|| HomeOrigin {
            menu_folder: self.menu_folder.clone(),
            menu_stack: self.menu_stack.clone(),
            menu_scroll_stack: self.menu_scroll_stack.clone(),
            recent_expanded: self.recent_expanded,
            recent_origin_scroll_y: self.recent_origin_scroll_y,
        });
        let query = self.is_searching().then(|| self.query.text.clone());
        NavOrigin {
            route: self.active_menu.clone(),
            home,
            query,
            pane,
            selection,
            selected_index,
            scroll_y: self.pane_scroll_offset(pane),
        }
    }

    pub(super) fn restore_nav_origin(&mut self, origin: NavOrigin, tx: Option<&mut Tx>) {
        let prev_pane = self.active_pane();
        self.clear_context_menu_raw();
        self.clear_status_hint();
        self.clear_all_selection_missing();
        self.last_pointer_pos = None;

        match origin.home {
            Some(home) => self.restore_home_origin(home),
            None => self.restore_browse_route(&origin.route),
        }
        match origin.query {
            Some(query) => self.query.replace_text(query),
            None => self.query.clear(),
        }
        self.apply_home_focus_for_pane(origin.pane);
        self.active_route_key = Some(self.current_route_key());
        self.rebuild_all();
        let item_moved = self.restore_origin_selection(
            origin.pane,
            origin.selection.as_ref(),
            origin.selected_index,
        );
        self.sync_announcement_for_pane_switch(prev_pane, self.active_pane());
        if let Some(tx) = tx {
            self.restore_pane_scroll(
                PaneScrollRestore {
                    pane: origin.pane,
                    scroll_y: origin.scroll_y,
                    item_moved,
                },
                tx,
            );
            tx.focus(super::QUERY_FIELD_KEY, true);
        }
    }

    fn restore_home_origin(&mut self, home: HomeOrigin) {
        self.select_root();
        self.menu_folder = home.menu_folder;
        self.menu_stack = home.menu_stack;
        self.menu_scroll_stack = home.menu_scroll_stack;
        self.recent_expanded = home.recent_expanded;
        self.recent_origin_scroll_y = home.recent_origin_scroll_y;
    }

    fn apply_home_focus_for_pane(&mut self, pane: Pane) {
        if !matches!(self.mode, ViewMode::Home) {
            return;
        }
        self.home_focus = match pane {
            Pane::Pinned => HomeFocus::Pinned,
            _ => HomeFocus::Menu,
        };
    }

    fn restore_origin_selection(
        &mut self,
        pane: Pane,
        selection: Option<&SelectionKey>,
        previous_index: usize,
    ) -> bool {
        let Some(key) = selection else {
            return false;
        };
        let found = self
            .find_pane_key(pane, key)
            .or_else(|| self.find_pane_item_id(pane, &key.item_id));
        if let Some(idx) = found {
            *self.selection(pane) = idx;
            idx != previous_index
        } else {
            false
        }
    }

    fn selection_key_for_item(&self, pane: Pane, item_id: &str) -> SelectionKey {
        if let Some(idx) = self.find_pane_item_id(pane, item_id)
            && let Some((key, _)) = self.pane_entry_identity(pane, idx)
        {
            return key;
        }
        SelectionKey::menu_tree(item_id)
    }

    pub(super) fn capture_context_menu_origin(
        &self,
        item_id: &str,
        origin: ContextMenuOrigin,
    ) -> ContextReturnOrigin {
        let pane = match origin {
            ContextMenuOrigin::PinnedTile { .. } => Pane::Pinned,
            ContextMenuOrigin::MenuItem if self.is_searching() => Pane::Search,
            ContextMenuOrigin::MenuItem if matches!(self.mode, ViewMode::Browse { .. }) => {
                Pane::Browse
            }
            ContextMenuOrigin::MenuItem => Pane::Menu,
        };
        let selection = self.selection_key_for_item(pane, item_id);
        let selected_index = self
            .find_pane_key(pane, &selection)
            .or_else(|| self.find_pane_item_id(pane, item_id))
            .unwrap_or_else(|| self.pane_selection_ref(pane));
        ContextReturnOrigin {
            route: self.active_menu.clone(),
            is_home: matches!(self.mode, ViewMode::Home),
            menu_folder: self.menu_folder.clone(),
            pane,
            selection,
            selected_index,
            scroll_y: self.pane_scroll_offset(pane),
        }
    }

    pub(super) fn restore_context_menu_origin(
        &mut self,
        origin: ContextReturnOrigin,
        tx: Option<&mut Tx>,
    ) {
        if !origin.matches_state(self) {
            return;
        }
        let prev_pane = self.active_pane();
        self.clear_selection_missing(origin.pane);
        self.apply_home_focus_for_pane(origin.pane);
        let item_moved = self.restore_origin_selection(
            origin.pane,
            Some(&origin.selection),
            origin.selected_index,
        );
        self.sync_announcement_for_pane_switch(prev_pane, self.active_pane());
        if let Some(tx) = tx {
            self.restore_pane_scroll(
                PaneScrollRestore {
                    pane: origin.pane,
                    scroll_y: origin.scroll_y,
                    item_moved,
                },
                tx,
            );
        }
    }
}
