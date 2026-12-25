// SPDX-License-Identifier: MIT

//! Resolve the active pane and translate rows or tiles into navigation and actions.

use kylver_services::launcher::{BuiltInMenuRoute, DisplayRow, LauncherActionKind, MenuKind};
use rune::Tx;

use super::selection::{Pane, missing_selection_announcement};
use super::{QUERY_FIELD_KEY, RELOAD_THEME_ITEM_ID, StartMenuState, TreeRow, TreeRowKind};

struct ListTarget {
    pane: Pane,
    idx: usize,
    shift_held: bool,
}

impl ListTarget {
    const fn browse(idx: usize, shift_held: bool) -> Self {
        Self {
            pane: Pane::Browse,
            idx,
            shift_held,
        }
    }

    const fn search(idx: usize, shift_held: bool) -> Self {
        Self {
            pane: Pane::Search,
            idx,
            shift_held,
        }
    }
}

impl StartMenuState {
    pub fn activate_selected(&mut self, tx: Option<&mut Tx>) {
        self.activate_selected_with_shift(false, tx);
    }

    pub fn activate_selected_with_shift(&mut self, shift_held: bool, tx: Option<&mut Tx>) {
        let pane = self.active_pane();
        if let Some(label) = self.missing_selection_label(pane).map(str::to_owned) {
            self.set_status_hint(missing_selection_announcement(&label));
            return;
        }
        match pane {
            Pane::Search => {
                self.activate_search_index_with_shift(self.search_selected, shift_held, tx)
            }
            Pane::Browse => {
                self.activate_browse_index_with_shift(self.browse_selected, shift_held, tx)
            }
            Pane::Menu => self.activate_tree_row_with_shift(self.tree_selected, shift_held, tx),
            Pane::Pinned => {
                self.activate_pinned_tile_with_shift(self.pinned_selected, shift_held, tx)
            }
        }
    }

    pub fn activate_tree_row(&mut self, idx: usize, tx: Option<&mut Tx>) {
        self.activate_tree_row_with_shift(idx, false, tx);
    }

    pub fn activate_tree_row_with_shift(
        &mut self,
        idx: usize,
        shift_held: bool,
        tx: Option<&mut Tx>,
    ) {
        let Some(row) = self.tree_rows.get(idx).cloned() else {
            return;
        };
        self.clear_selection_missing(Pane::Menu);
        self.context_menu = None;
        match row.row_kind {
            TreeRowKind::RecentFolder => {
                self.recent_expanded = !self.recent_expanded;
                self.rebuild_tree_rows();
                self.clamp_selections();
                self.guard_resting_pointer();
            }
            TreeRowKind::RecentFile(file) => {
                self.open_file_path(&file.path, tx);
            }
            TreeRowKind::Menu if row.item_id == RELOAD_THEME_ITEM_ID => self.trigger_reload_theme(),
            TreeRowKind::Menu if row.is_folder => self.open_tree_folder(&row, tx),
            TreeRowKind::Menu => self.execute_launcher_action(row.action_kind, shift_held, tx),
        }
    }

    fn open_tree_folder(&mut self, row: &TreeRow, tx: Option<&mut Tx>) {
        match row.action_kind {
            LauncherActionKind::BuiltInRoute {
                route:
                    route @ (BuiltInMenuRoute::Apps
                    | BuiltInMenuRoute::Windows
                    | BuiltInMenuRoute::Recent),
            } => self.open_route(route.as_str(), tx),
            _ => self.enter_menu_folder(&row.target, &row.item_id, tx),
        }
    }

    pub fn activate_pinned_tile(&mut self, idx: usize, tx: Option<&mut Tx>) {
        self.activate_pinned_tile_with_shift(idx, false, tx);
    }

    pub fn activate_pinned_tile_with_shift(
        &mut self,
        idx: usize,
        shift_held: bool,
        tx: Option<&mut Tx>,
    ) {
        if let Some(item_id) = self.pinned_tiles.get(idx).map(|tile| tile.item_id.clone()) {
            self.clear_selection_missing(Pane::Pinned);
            self.activate_item_by_id_with_shift(&item_id, shift_held, tx);
        }
    }

    pub fn activate_item_by_id(&mut self, item_id: &str, tx: Option<&mut Tx>) {
        self.activate_item_by_id_with_shift(item_id, false, tx);
    }

    pub fn activate_item_by_id_with_shift(
        &mut self,
        item_id: &str,
        shift_held: bool,
        tx: Option<&mut Tx>,
    ) {
        self.context_menu = None;
        if item_id == RELOAD_THEME_ITEM_ID {
            self.trigger_reload_theme();
            return;
        }
        let Some(entry) = self.launcher.menu_tree.get(item_id).cloned() else {
            return;
        };
        if entry.is_container() {
            let target = entry.open_target().to_owned();
            self.open_route(&target, tx);
            return;
        }
        if entry.id == RELOAD_THEME_ITEM_ID {
            self.trigger_reload_theme();
        } else {
            self.execute_launcher_action(entry.action_kind, shift_held, tx);
        }
    }

    pub fn activate_browse_index(&mut self, idx: usize, tx: Option<&mut Tx>) {
        self.activate_browse_index_with_shift(idx, false, tx);
    }

    pub fn activate_browse_index_with_shift(
        &mut self,
        idx: usize,
        shift_held: bool,
        tx: Option<&mut Tx>,
    ) {
        self.activate_list_row(ListTarget::browse(idx, shift_held), tx);
    }

    pub fn activate_search_index(&mut self, idx: usize, tx: Option<&mut Tx>) {
        self.activate_search_index_with_shift(idx, false, tx);
    }

    pub fn activate_search_index_with_shift(
        &mut self,
        idx: usize,
        shift_held: bool,
        tx: Option<&mut Tx>,
    ) {
        self.activate_list_row(ListTarget::search(idx, shift_held), tx);
    }

    fn activate_list_row(&mut self, target: ListTarget, tx: Option<&mut Tx>) {
        let row = match target.pane {
            Pane::Browse => self.browse_rows.get(target.idx).cloned(),
            Pane::Search => self.search_rows.get(target.idx).map(|e| e.row.clone()),
            Pane::Menu | Pane::Pinned => None,
        };
        let Some(row) = row else {
            return;
        };
        self.clear_selection_missing(target.pane);
        self.activate_display_row(Some(row), target.shift_held, tx);
    }

    fn activate_display_row(
        &mut self,
        row: Option<DisplayRow>,
        shift_held: bool,
        tx: Option<&mut Tx>,
    ) {
        let Some(row) = row else {
            return;
        };
        self.context_menu = None;
        if row.item_id == RELOAD_THEME_ITEM_ID {
            self.trigger_reload_theme();
            return;
        }
        if matches!(row.kind, MenuKind::Menu | MenuKind::Link) {
            let target = if row.target.is_empty() {
                row.item_id
            } else {
                row.target
            };
            let prev = self.active_menu.clone();
            let mut stack = std::mem::take(&mut self.nav_stack);
            if stack.last().map(String::as_str) != Some(prev.as_str()) {
                stack.push(prev);
            }
            self.query.clear();
            self.clear_selection_missing(Pane::Search);
            self.clear_selection_missing(Pane::Browse);
            self.enter_browse_route(&target, stack);
            self.browse_selected = 0;
            self.guard_resting_pointer();
            self.active_route_key = Some(self.current_route_key());
            self.rebuild_all();
            if let Some(tx) = tx {
                tx.focus(QUERY_FIELD_KEY, true);
            }
            return;
        }
        self.execute_launcher_action(row.action_kind, shift_held, tx);
    }
}
