// SPDX-License-Identifier: MIT

//! Resolve the active pane and translate rows or tiles into navigation and actions.

use kylver_services::launcher::{BuiltInMenuRoute, DisplayRow, LauncherActionKind, MenuKind};
use rune::Tx;

use super::actions::LaunchContext;
use super::selection::{Pane, missing_selection_announcement};
use super::{RELOAD_THEME_ITEM_ID, StartMenuState, TreeRow, TreeRowKind, recent_notice_copy};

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
        self.clear_context_menu_raw();
        match row.row_kind {
            TreeRowKind::RecentFolder => {
                if self.recent_expanded {
                    self.collapse_recent(tx);
                } else {
                    self.expand_recent();
                }
            }
            TreeRowKind::RecentFile(file) => {
                let ctx = LaunchContext {
                    item_id: Some(&row.item_id),
                    label: &file.name,
                    is_recent: true,
                    shift_held,
                };
                self.open_file_path(&file.path, ctx, tx);
            }
            TreeRowKind::RecentNotice(status) => {
                if recent_notice_copy(status).opens_settings {
                    self.open_launcher_settings(tx);
                }
            }
            TreeRowKind::Menu if row.item_id == RELOAD_THEME_ITEM_ID => self.trigger_reload_theme(),
            TreeRowKind::Menu if row.is_folder => self.open_tree_folder(&row, tx),
            TreeRowKind::Menu => {
                let ctx = LaunchContext {
                    item_id: Some(&row.item_id),
                    label: &row.label,
                    is_recent: row.kind == MenuKind::RecentFile,
                    shift_held,
                };
                self.execute_launcher_action(row.action_kind, ctx, tx);
            }
        }
    }

    fn open_tree_folder(&mut self, row: &TreeRow, tx: Option<&mut Tx>) {
        match row.action_kind {
            LauncherActionKind::BuiltInRoute {
                route:
                    route @ (BuiltInMenuRoute::Apps
                    | BuiltInMenuRoute::Windows
                    | BuiltInMenuRoute::Recent),
            } => self.open_route_from_current(route.as_str(), Some(&row.item_id), tx),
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
        self.clear_context_menu_raw();
        if item_id == RELOAD_THEME_ITEM_ID {
            self.trigger_reload_theme();
            return;
        }
        let Some(entry) = self.launcher.menu_tree.get(item_id).cloned() else {
            return;
        };
        if entry.is_container() {
            let target = entry.open_target().to_owned();
            self.open_route_from_current(&target, Some(item_id), tx);
            return;
        }
        if entry.id == RELOAD_THEME_ITEM_ID {
            self.trigger_reload_theme();
        } else {
            let ctx = LaunchContext {
                item_id: Some(&entry.id),
                label: &entry.label,
                is_recent: entry.kind == MenuKind::RecentFile,
                shift_held,
            };
            self.execute_launcher_action(entry.action_kind, ctx, tx);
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
            Pane::Search => {
                if self.runtime_extras.search_rows_gen
                    != Some((self.provider_registry.generation(), self.query_generation))
                {
                    return;
                }
                self.search_rows.get(target.idx).map(|e| e.row.clone())
            }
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
        self.clear_context_menu_raw();
        if row.item_id == RELOAD_THEME_ITEM_ID {
            self.trigger_reload_theme();
            return;
        }
        if matches!(row.kind, MenuKind::Menu | MenuKind::Link) {
            let origin_item_id = row.item_id;
            let target = if row.target.is_empty() {
                origin_item_id.clone()
            } else {
                row.target
            };
            self.push_browse_from_row(&target, &origin_item_id, tx);
            return;
        }
        let ctx = LaunchContext {
            item_id: Some(&row.item_id),
            label: &row.label,
            is_recent: row.kind == MenuKind::RecentFile,
            shift_held,
        };
        self.execute_launcher_action(row.action_kind, ctx, tx);
    }
}
