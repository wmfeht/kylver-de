// SPDX-License-Identifier: MIT

//! Resolve the active pane and translate rows or tiles into navigation and actions.

use kylver_services::launcher::{BuiltInMenuRoute, DisplayRow, LauncherActionKind, MenuKind};
use rune::Tx;

use super::selection::Pane;
use super::{QUERY_FIELD_KEY, RELOAD_THEME_ITEM_ID, StartMenuState, TreeRow, TreeRowKind};

impl StartMenuState {
    /// Activates the currently selected item in Search, Home, or Browse mode.
    pub fn activate_selected(&mut self, tx: Option<&mut Tx>) {
        self.activate_selected_with_confirm(false, tx);
    }

    /// Activates the currently selected item in Search, Home, or Browse mode, forwarding
    /// `skip_confirm` (`true` for `Shift+Enter`) to any triggered session/power action.
    pub fn activate_selected_with_confirm(&mut self, skip_confirm: bool, tx: Option<&mut Tx>) {
        match self.active_pane() {
            Pane::Search => {
                self.activate_search_index_with_confirm(self.search_selected, skip_confirm, tx)
            }
            Pane::Browse => {
                self.activate_browse_index_with_confirm(self.browse_selected, skip_confirm, tx)
            }
            Pane::Menu => self.activate_tree_row_with_confirm(self.tree_selected, skip_confirm, tx),
            Pane::Pinned => {
                self.activate_pinned_tile_with_confirm(self.pinned_selected, skip_confirm, tx)
            }
        }
    }

    /// Activates a row in the Home left-column menu tree.
    pub fn activate_tree_row(&mut self, idx: usize, tx: Option<&mut Tx>) {
        self.activate_tree_row_with_confirm(idx, false, tx);
    }

    /// Activates a row in the Home left-column menu tree, forwarding `skip_confirm` to any
    /// triggered session/power action.
    pub fn activate_tree_row_with_confirm(
        &mut self,
        idx: usize,
        skip_confirm: bool,
        tx: Option<&mut Tx>,
    ) {
        let Some(row) = self.tree_rows.get(idx).cloned() else {
            return;
        };
        self.context_menu = None;
        match row.row_kind {
            TreeRowKind::RecentFolder => {
                self.recent_expanded = !self.recent_expanded;
                self.rebuild_tree_rows();
                self.clamp_selections();
            }
            TreeRowKind::RecentFile(file) => {
                self.open_file_path(&file.path, tx);
            }
            TreeRowKind::Menu if row.item_id == RELOAD_THEME_ITEM_ID => self.trigger_reload_theme(),
            TreeRowKind::Menu if row.is_folder => self.open_tree_folder(&row, tx),
            TreeRowKind::Menu => self.execute_launcher_action(row.action_kind, skip_confirm, tx),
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

    /// Activates the pinned quick-launch tile at `idx` (`0..=8` correspond to `Ctrl+1..9`).
    pub fn activate_pinned_tile(&mut self, idx: usize, tx: Option<&mut Tx>) {
        self.activate_pinned_tile_with_confirm(idx, false, tx);
    }

    /// Activates the pinned quick-launch tile at `idx`, forwarding `skip_confirm` to any
    /// triggered session/power action.
    pub fn activate_pinned_tile_with_confirm(
        &mut self,
        idx: usize,
        skip_confirm: bool,
        tx: Option<&mut Tx>,
    ) {
        if let Some(tile) = self.pinned_tiles.get(idx) {
            let item_id = tile.item_id.clone();
            self.activate_item_by_id_with_confirm(&item_id, skip_confirm, tx);
        }
    }

    /// Activates any item in [`kylver_services::launcher::MenuTree`] by its `item_id`.
    pub fn activate_item_by_id(&mut self, item_id: &str, tx: Option<&mut Tx>) {
        self.activate_item_by_id_with_confirm(item_id, false, tx);
    }

    /// Activates any item in [`kylver_services::launcher::MenuTree`] by its `item_id`, forwarding `skip_confirm` to any
    /// triggered session/power action.
    pub fn activate_item_by_id_with_confirm(
        &mut self,
        item_id: &str,
        skip_confirm: bool,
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
            self.execute_launcher_action(entry.action_kind, skip_confirm, tx);
        }
    }

    /// Activates a row in the [`super::ViewMode::Browse`] list.
    pub fn activate_browse_index(&mut self, idx: usize, tx: Option<&mut Tx>) {
        self.activate_browse_index_with_confirm(idx, false, tx);
    }

    /// Activates a row in the [`super::ViewMode::Browse`] list, forwarding `skip_confirm` to any
    /// triggered session/power action.
    pub fn activate_browse_index_with_confirm(
        &mut self,
        idx: usize,
        skip_confirm: bool,
        tx: Option<&mut Tx>,
    ) {
        let row = self.browse_rows.get(idx).cloned();
        self.activate_display_row(row, skip_confirm, tx);
    }

    /// Activates a row in the full-width ranked search list.
    pub fn activate_search_index(&mut self, idx: usize, tx: Option<&mut Tx>) {
        self.activate_search_index_with_confirm(idx, false, tx);
    }

    /// Activates a row in the full-width ranked search list, forwarding `skip_confirm` to any
    /// triggered session/power action.
    pub fn activate_search_index_with_confirm(
        &mut self,
        idx: usize,
        skip_confirm: bool,
        tx: Option<&mut Tx>,
    ) {
        let row = self.search_rows.get(idx).map(|entry| entry.row.clone());
        self.activate_display_row(row, skip_confirm, tx);
    }

    fn activate_display_row(
        &mut self,
        row: Option<DisplayRow>,
        skip_confirm: bool,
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
            self.enter_browse_route(&target, stack);
            self.browse_selected = 0;
            self.active_route_key = Some(self.current_route_key());
            self.rebuild_all();
            if let Some(tx) = tx {
                tx.focus(QUERY_FIELD_KEY, true);
            }
            return;
        }
        self.execute_launcher_action(row.action_kind, skip_confirm, tx);
    }
}
