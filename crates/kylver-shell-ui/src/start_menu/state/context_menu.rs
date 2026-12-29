// SPDX-License-Identifier: MIT

use kylver_services::launcher::{DisplayRow, LauncherSnapshot, MenuKind};
use kylver_shell_core::ShellAction;
use rune::{PointerPress, Tx};

use super::selection::Pane;
use super::{
    ContextMenuOrigin, ContextMenuState, HomeFocus, PIN_SHORTCUT_MODIFIER, QUERY_FIELD_KEY,
    StartMenuState, TreeRow, TreeRowKind, UndoablePin, ViewMode, pinned_tile_key, row_element_key,
    tree_row_key,
};

const CONTEXT_MENU_SURFACE_KEY: &str = "startmenu-ctx-menu";

pub(crate) const fn is_pinnable_kind(kind: MenuKind) -> bool {
    !matches!(
        kind,
        MenuKind::Window | MenuKind::RecentFile | MenuKind::Calculator | MenuKind::Command
    )
}

pub(super) struct ContextMenuTarget {
    pub(super) item_id: String,
    label: String,
    is_container: bool,
    origin: ContextMenuOrigin,
    row_key: String,
}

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
    pub fn has_discrete_gpu(&self) -> bool {
        self.gpus.len() > 1 && kylver_protocol::ipc::select_secondary_gpu(&self.gpus).is_some()
    }

    pub fn launch_item_on_discrete_gpu(&mut self, item_id: &str, tx: Option<&mut Tx>) {
        if !self.has_discrete_gpu() {
            return;
        }
        let Some(entry) = self.launcher.menu_tree.get(item_id).cloned() else {
            return;
        };
        let kylver_services::launcher::LauncherActionKind::LaunchApp {
            app_id,
            exec,
            terminal,
        } = entry.action_kind
        else {
            return;
        };
        let argv = kylver_services::launcher::actions::parse_exec_argv(&exec);
        let Some((program, args)) = argv.split_first() else {
            return;
        };
        let desktop_id = (!app_id.trim().is_empty()).then_some(app_id);
        self.dispatch_and_dismiss(
            ShellAction::LaunchAppOnDiscreteGpu {
                program: program.clone(),
                args: args.to_vec(),
                terminal,
                desktop_id,
            },
            tx,
        );
    }

    #[must_use]
    pub fn has_valid_context_menu(&self) -> bool {
        self.context_menu
            .as_ref()
            .is_some_and(|ctx| self.is_context_menu_valid(ctx))
    }

    #[must_use]
    pub fn can_undo_unpin(&self) -> bool {
        self.last_removed_pin.is_some()
            && !self.has_valid_context_menu()
            && self.status_hint.is_some()
    }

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
            && (self.launcher.recent_files != next.recent_files
                || self.launcher.recent_files_status != next.recent_files_status)
    }

    pub(super) fn reconcile_context_menu(&mut self) {
        if let Some(ctx) = &self.context_menu
            && !self.is_context_menu_valid(ctx)
        {
            self.clear_context_menu_raw();
        }
    }

    pub fn pin_item(&mut self, item_id: &str) -> bool {
        let trimmed = item_id.trim();
        if self.launcher.pins.is_pinned(trimmed) {
            return false;
        }
        if self.launcher.menu_tree.get(trimmed).is_some()
            && !self
                .launcher
                .pins
                .can_pin_on_shelf(&self.launcher.menu_tree)
        {
            self.set_status_hint(format!(
                "Pin shelf is full ({}/{}). Unpin an item to add another.",
                kylver_services::launcher::MAX_PIN_SHORTCUT_SLOTS,
                kylver_services::launcher::MAX_PIN_SHORTCUT_SLOTS
            ));
            return false;
        }
        let prev = self.launcher.pins.clone();
        let changed = self.launcher.pins.pin(trimmed);
        if changed {
            self.record_pending_pin_mutation(prev);
            if self.is_searching() || !matches!(self.mode, ViewMode::Home) {
                self.pending_reveal_pin = Some(trimmed.to_owned());
            }
            self.clear_context_menu_raw();
            let saved = self.capture_selections();
            self.rebuild_and_restore(saved);
            self.queue_action(ShellAction::PinItem(trimmed.to_owned()));
        }
        changed
    }

    pub fn pin_item_with_feedback(&mut self, item_id: &str, label: &str) -> bool {
        let trimmed = item_id.trim();
        let changed = self.pin_item(trimmed);
        if changed {
            self.set_status_hint(self.slot_feedback("Pinned", trimmed, label));
        }
        changed
    }

    pub fn toggle_pin_selected(&mut self, tx: Option<&mut Tx>) -> bool {
        let Some(target) = self.selected_context_menu_target() else {
            return false;
        };
        let changed = if self.launcher.pins.is_pinned(&target.item_id) {
            self.unpin_item_with_feedback(&target.item_id, &target.label)
        } else {
            self.pin_item_with_feedback(&target.item_id, &target.label)
        };
        if let Some(tx) = tx {
            tx.focus(QUERY_FIELD_KEY, true);
        }
        changed
    }

    pub(super) fn record_pending_pin_mutation(&mut self, before: kylver_services::PinStore) -> u64 {
        self.pin_mutation_seq = self.pin_mutation_seq.wrapping_add(1);
        let seq = self.pin_mutation_seq;
        self.pending_pin_mutations
            .push_back(super::PendingPinMutation { seq, before });
        seq
    }

    pub(super) fn clear_pending_pin_mutations(&mut self) {
        self.pending_pin_mutations.clear();
    }

    fn take_pending_pin_mutation(&mut self, seq: Option<u64>) -> Option<super::PendingPinMutation> {
        match seq {
            Some(target) => {
                let idx = self
                    .pending_pin_mutations
                    .iter()
                    .position(|entry| entry.seq == target)?;
                let entry = self.pending_pin_mutations.remove(idx);
                self.pending_pin_mutations.drain(..idx);
                entry
            }
            None => self.pending_pin_mutations.pop_front(),
        }
    }

    pub(super) fn ack_pin_mutation(
        &mut self,
        seq: Option<u64>,
        authoritative_pins: Option<kylver_services::PinStore>,
    ) {
        let _ = self.take_pending_pin_mutation(seq);
        let Some(pins) = authoritative_pins else {
            return;
        };
        if !self.pending_pin_mutations.is_empty() {
            return;
        }
        if self.launcher.pins.entries() == pins.entries() {
            return;
        }
        self.launcher.pins = pins;
        self.launcher.apply_app_overrides();
        let saved = self.capture_selections();
        self.rebuild_and_restore(saved);
    }

    pub fn rollback_failed_pin_save(&mut self, error: &str) {
        self.rollback_failed_pin_save_with(None, None, error);
    }

    pub(super) fn rollback_failed_pin_save_with(
        &mut self,
        seq: Option<u64>,
        authoritative_pins: Option<kylver_services::PinStore>,
        error: &str,
    ) {
        let popped = self.take_pending_pin_mutation(seq);
        let target_pins = authoritative_pins.or_else(|| popped.map(|entry| entry.before));
        if let Some(prev) = target_pins
            && self.launcher.pins.entries() != prev.entries()
        {
            self.launcher.pins = prev;
            self.launcher.apply_app_overrides();
            let saved = self.capture_selections();
            self.rebuild_and_restore(saved);
        }
        let detail = error.trim();
        let message = if detail.is_empty() {
            "Could not save pins".to_owned()
        } else {
            format!("Could not save pins: {detail}")
        };
        self.set_status_hint(message);
    }

    pub fn unpin_item(&mut self, item_id: &str) -> bool {
        let label = self.resolve_pin_label(item_id);
        self.unpin_item_inner(item_id, label, false)
    }

    pub fn unpin_item_with_feedback(&mut self, item_id: &str, label: &str) -> bool {
        self.unpin_item_inner(item_id, label.to_owned(), true)
    }

    fn unpin_item_inner(&mut self, item_id: &str, label: String, with_feedback: bool) -> bool {
        let prev_pinned_idx = self.pinned_selected;
        let selected_removed = self.active_pane() == Pane::Pinned
            && self
                .pane_selection(Pane::Pinned)
                .and_then(|idx| self.pinned_tiles.get(idx))
                .is_some_and(|tile| tile.item_id == item_id);
        let prev = self.launcher.pins.clone();
        let Some(removed) = self.launcher.pins.take_item(item_id) else {
            return false;
        };
        self.launcher.apply_app_overrides();
        self.record_pending_pin_mutation(prev);
        if self.pending_reveal_pin.as_deref() == Some(item_id) {
            self.pending_reveal_pin = None;
        }
        self.clear_context_menu_raw();
        let saved = self.capture_selections();
        if selected_removed {
            self.rebuild_after_selected_unpin(prev_pinned_idx);
        } else {
            self.rebuild_and_restore(saved);
        }
        if with_feedback {
            self.set_status_hint(format!("Unpinned {label}"));
            self.last_removed_pin = Some(UndoablePin { removed, label });
        }
        self.queue_action(ShellAction::UnpinItem(item_id.to_owned()));
        true
    }

    pub(super) fn rebuild_after_selected_unpin(&mut self, prev_pinned_idx: usize) {
        self.rebuild_all();
        self.clear_selection_missing(Pane::Pinned);
        self.clear_selection_missing(Pane::Menu);
        self.home_focus = HomeFocus::Pinned;
        if !self.pinned_tiles.is_empty() {
            self.pinned_selected = prev_pinned_idx.min(self.pinned_tiles.len() - 1);
        }
    }

    fn restore_blocked_by_shelf_cap(&self, item_id: &str) -> bool {
        let trimmed = item_id.trim();
        !self.launcher.pins.is_pinned(trimmed)
            && self.launcher.menu_tree.get(trimmed).is_some()
            && !self
                .launcher
                .pins
                .can_pin_on_shelf(&self.launcher.menu_tree)
    }

    fn focus_restored_pin(&mut self, item_id: &str) {
        let Some(pos) = self
            .pinned_tiles
            .iter()
            .position(|tile| tile.item_id == item_id)
        else {
            return;
        };
        self.clear_selection_missing(Pane::Pinned);
        self.home_focus = HomeFocus::Pinned;
        self.pinned_selected = pos;
    }

    pub fn undo_last_unpin(&mut self, tx: Option<&mut Tx>) -> bool {
        let blocked = match self.last_removed_pin.as_ref() {
            Some(entry) => self.restore_blocked_by_shelf_cap(&entry.removed.id),
            None => return false,
        };
        if blocked {
            let pending = self.last_removed_pin.take();
            self.set_status_hint(format!(
                "Pin shelf is full ({}/{}). Unpin an item to restore another.",
                kylver_services::launcher::MAX_PIN_SHORTCUT_SLOTS,
                kylver_services::launcher::MAX_PIN_SHORTCUT_SLOTS
            ));
            self.last_removed_pin = pending;
            return false;
        }
        let Some(entry) = self.last_removed_pin.take() else {
            return false;
        };
        let prev = self.launcher.pins.clone();
        if !self.launcher.pins.restore_item(&entry.removed) {
            self.clear_status_hint();
            return false;
        }
        self.launcher.apply_app_overrides();
        self.record_pending_pin_mutation(prev);
        let from_pinned = self.active_pane() == Pane::Pinned;
        let saved = self.capture_selections();
        self.rebuild_and_restore(saved);
        if from_pinned {
            self.focus_restored_pin(&entry.removed.id);
        }
        self.set_status_hint(self.slot_feedback("Restored", &entry.removed.id, &entry.label));
        self.queue_action(ShellAction::RestorePin(entry.removed));
        if let Some(tx) = tx {
            self.scroll_restored_pin(tx);
            tx.focus(QUERY_FIELD_KEY, true);
        }
        true
    }

    fn scroll_restored_pin(&self, tx: &mut Tx) {
        if self.home_focus == HomeFocus::Pinned && !self.is_searching() {
            self.scroll_pin_selection(tx);
        }
    }

    fn resolve_pin_label(&self, item_id: &str) -> String {
        if let Some(tile) = self.pinned_tiles.iter().find(|t| t.item_id == item_id) {
            return tile.label.clone();
        }
        if let Some(entry) = self.launcher.menu_tree.get(item_id) {
            return entry.label.clone();
        }
        item_id.to_owned()
    }

    pub(super) fn slot_feedback(&self, verb: &str, item_id: &str, label: &str) -> String {
        let Some(pos) = self
            .pinned_tiles
            .iter()
            .position(|tile| tile.item_id == item_id)
        else {
            return format!("{verb} {label}");
        };
        let slot = pos + 1;
        match self.pinned_tiles[pos].shortcut {
            Some(digit) => {
                format!("{verb} {label} to slot {slot} ({PIN_SHORTCUT_MODIFIER}+{digit})")
            }
            None => format!("{verb} {label} to slot {slot}"),
        }
    }

    pub fn toggle_context_menu_for_selection(&mut self, tx: &mut Tx) -> bool {
        if self.context_menu.is_some() {
            self.close_context_menu_with_tx(Some(tx));
            tx.focus(QUERY_FIELD_KEY, true);
            return true;
        }
        let Some(target) = self.selected_context_menu_target() else {
            return false;
        };
        let row_key = target.row_key.clone();
        tx.read_layout(row_key, move |s: &mut StartMenuState, rect, tx| {
            let point = match rect {
                Some([x, y, w, h]) => PointerPress {
                    x: (x + w - 28.0).max(x + 24.0),
                    y: y + h * 0.5,
                },
                None => PointerPress { x: 480.0, y: 260.0 },
            };
            s.open_context_menu(ContextMenuState {
                item_id: target.item_id,
                label: target.label,
                is_container: target.is_container,
                origin: target.origin,
                point,
            });
            s.reconcile_context_menu();
            if s.has_valid_context_menu() {
                tx.focus_when_shown(CONTEXT_MENU_SURFACE_KEY, true);
            }
        });
        true
    }

    pub(super) fn selected_context_menu_target(&self) -> Option<ContextMenuTarget> {
        match self.active_pane() {
            Pane::Pinned => {
                let idx = self.pane_selection(Pane::Pinned)?;
                let tile = self.pinned_tiles.get(idx)?;
                Some(ContextMenuTarget {
                    item_id: tile.item_id.clone(),
                    label: tile.label.clone(),
                    is_container: matches!(tile.kind, MenuKind::Menu | MenuKind::Link),
                    origin: ContextMenuOrigin::PinnedTile { index: idx },
                    row_key: pinned_tile_key(&tile.item_id),
                })
            }
            Pane::Menu => {
                let idx = self.pane_selection(Pane::Menu)?;
                let row = self.tree_rows.get(idx)?;
                if !matches!(row.row_kind, TreeRowKind::Menu) {
                    return None;
                }
                Some(ContextMenuTarget {
                    item_id: row.item_id.clone(),
                    label: row.label.clone(),
                    is_container: row.is_folder,
                    origin: ContextMenuOrigin::MenuItem,
                    row_key: tree_row_key(&row.item_id),
                })
            }
            Pane::Browse => {
                let idx = self.pane_selection(Pane::Browse)?;
                let row = self.browse_rows.get(idx)?;
                display_row_context_target(row, idx)
            }
            Pane::Search => {
                let idx = self.pane_selection(Pane::Search)?;
                let entry = self.search_rows.get(idx)?;
                display_row_context_target(&entry.row, idx)
            }
        }
    }
}

fn display_row_context_target(row: &DisplayRow, idx: usize) -> Option<ContextMenuTarget> {
    if !is_pinnable_kind(row.kind) {
        return None;
    }
    Some(ContextMenuTarget {
        item_id: row.item_id.clone(),
        label: row.label.clone(),
        is_container: matches!(row.kind, MenuKind::Menu | MenuKind::Link),
        origin: ContextMenuOrigin::MenuItem,
        row_key: row_element_key(idx),
    })
}
