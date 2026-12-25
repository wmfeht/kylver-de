// SPDX-License-Identifier: MIT

//! Pin and unpin menu targets must still be visible at the anchor after a rebuild.

use kylver_services::launcher::{DisplayRow, LauncherSnapshot, MenuKind};
use kylver_shell_core::ShellAction;

use super::{ContextMenuOrigin, ContextMenuState, StartMenuState, TreeRow, TreeRowKind, ViewMode};

impl ContextMenuState {
    fn matches_display_row(&self, row: &DisplayRow) -> bool {
        row.item_id == self.item_id
            && row.label == self.label
            && matches!(row.kind, MenuKind::Menu | MenuKind::Link) == self.is_container
            && !matches!(row.kind, MenuKind::Window | MenuKind::RecentFile)
    }

    fn matches_tree_row(&self, row: &TreeRow) -> bool {
        matches!(row.row_kind, TreeRowKind::Menu)
            && row.item_id == self.item_id
            && row.label == self.label
            && row.is_folder == self.is_container
            && !matches!(row.kind, MenuKind::Window | MenuKind::RecentFile)
    }
}

impl StartMenuState {
    #[must_use]
    pub fn has_valid_context_menu(&self) -> bool {
        self.context_menu
            .as_ref()
            .is_some_and(|ctx| self.is_context_menu_valid(ctx))
    }

    /// Returns `true` when `ctx` still refers to a valid, matching item in the current state.
    #[must_use]
    pub fn is_context_menu_valid(&self, ctx: &ContextMenuState) -> bool {
        match ctx.origin {
            ContextMenuOrigin::PinnedTile { index } => self.valid_pin_target(ctx, index),
            ContextMenuOrigin::MenuItem => self.valid_item_target(ctx),
        }
    }

    fn valid_pin_target(&self, ctx: &ContextMenuState, index: usize) -> bool {
        !self.is_searching()
            && matches!(self.mode, ViewMode::Home)
            && self.launcher.pins.is_pinned(&ctx.item_id)
            && self.pinned_tiles.get(index).is_some_and(|tile| {
                tile.item_id == ctx.item_id
                    && tile.label == ctx.label
                    && matches!(tile.kind, MenuKind::Menu | MenuKind::Link) == ctx.is_container
            })
    }

    fn valid_item_target(&self, ctx: &ContextMenuState) -> bool {
        let in_tree = self
            .launcher
            .menu_tree
            .get(&ctx.item_id)
            .is_some_and(|entry| {
                entry.label == ctx.label && entry.is_container() == ctx.is_container
            });
        if !in_tree {
            return false;
        }
        if self.is_searching() {
            return self
                .search_rows
                .iter()
                .any(|entry| ctx.matches_display_row(&entry.row));
        }
        match self.mode {
            ViewMode::Home => self.tree_rows.iter().any(|row| ctx.matches_tree_row(row)),
            ViewMode::Browse { .. } => self
                .browse_rows
                .iter()
                .any(|row| ctx.matches_display_row(row)),
        }
    }

    pub(super) fn context_target_shifted(&self, next: &LauncherSnapshot) -> bool {
        let Some(ctx) = &self.context_menu else {
            return false;
        };
        if self.launcher.pins.is_pinned(&ctx.item_id) != next.pins.is_pinned(&ctx.item_id) {
            return true;
        }
        let pins_moved = self.launcher.pins != next.pins;
        match ctx.origin {
            ContextMenuOrigin::PinnedTile { .. } => pins_moved,
            ContextMenuOrigin::MenuItem if self.is_searching() => pins_moved,
            ContextMenuOrigin::MenuItem => self.expanded_recent_changed(next),
        }
    }

    fn expanded_recent_changed(&self, next: &LauncherSnapshot) -> bool {
        self.recent_expanded
            && matches!(self.mode, ViewMode::Home)
            && !self.is_in_subfolder()
            && self.launcher.recent_files != next.recent_files
    }

    pub(super) fn reconcile_context_menu(&mut self) {
        if let Some(ctx) = &self.context_menu
            && !self.is_context_menu_valid(ctx)
        {
            self.clear_context_menu_raw();
        }
    }

    /// Pins `item_id` locally and emits [`ShellAction::PinItem`]. Returns `true` if newly pinned.
    pub fn pin_item(&mut self, item_id: &str) -> bool {
        let changed = self.launcher.pins.pin(item_id);
        self.finish_pin_change(changed, ShellAction::PinItem(item_id.to_owned()))
    }

    /// Unpins `item_id` locally and emits [`ShellAction::UnpinItem`]. Returns `true` if removed.
    pub fn unpin_item(&mut self, item_id: &str) -> bool {
        let changed = self.launcher.pins.unpin(item_id);
        self.finish_pin_change(changed, ShellAction::UnpinItem(item_id.to_owned()))
    }

    fn finish_pin_change(&mut self, changed: bool, action: ShellAction) -> bool {
        if changed {
            self.clear_context_menu_raw();
            let saved = self.capture_selections();
            self.rebuild_and_restore(saved);
            self.queue_action(action);
        }
        changed
    }
}
