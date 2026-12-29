// SPDX-License-Identifier: MIT

use kylver_services::launcher::MenuKind;
use kylver_shell_core::ShellAction;
use rune::Tx;

use super::selection::Pane;
use super::{QUERY_FIELD_KEY, StartMenuState};

struct HiddenAppTarget {
    item_id: String,
    desktop_id: String,
    label: String,
}

pub(crate) fn is_hideable_app(kind: MenuKind, app_id: &str) -> bool {
    kind == MenuKind::App && !app_id.trim().is_empty()
}

impl StartMenuState {
    pub fn hide_item_with_feedback(&mut self, item_id: &str, tx: Option<&mut Tx>) -> bool {
        let Some(target) = self.hideable_app_target(item_id) else {
            return false;
        };
        let prev_pinned_idx = self.pinned_selected;
        let selected_removed = self.is_selected_pinned_tile(&target);
        let saved = self.capture_selections();
        self.mark_app_hidden(&target);
        self.clear_hidden_pin_state(&target);
        self.clear_context_menu_raw();
        if selected_removed {
            self.rebuild_after_selected_unpin(prev_pinned_idx);
        } else {
            self.rebuild_and_restore(saved);
        }
        self.set_status_hint(format!(
            "Hidden {} — restore in Settings → Launcher",
            target.label
        ));
        self.queue_action(ShellAction::SetAppHidden {
            desktop_id: target.desktop_id,
            hidden: true,
        });
        if let Some(tx) = tx {
            tx.focus(QUERY_FIELD_KEY, true);
        }
        true
    }

    pub fn hide_selected_app(&mut self, tx: Option<&mut Tx>) -> bool {
        let Some(target) = self.selected_context_menu_target() else {
            return false;
        };
        self.hide_item_with_feedback(&target.item_id, tx)
    }

    fn hideable_app_target(&self, item_id: &str) -> Option<HiddenAppTarget> {
        self.launcher
            .menu_tree
            .get(item_id)
            .filter(|entry| is_hideable_app(entry.kind, &entry.app_id))
            .map(|entry| HiddenAppTarget {
                item_id: item_id.to_owned(),
                desktop_id: entry.app_id.trim().to_owned(),
                label: entry.label.clone(),
            })
    }

    fn is_selected_pinned_tile(&self, target: &HiddenAppTarget) -> bool {
        self.active_pane() == Pane::Pinned
            && self
                .pane_selection(Pane::Pinned)
                .and_then(|idx| self.pinned_tiles.get(idx))
                .is_some_and(|tile| tile.item_id == target.item_id)
    }

    fn mark_app_hidden(&mut self, target: &HiddenAppTarget) {
        if !self.config.is_app_hidden(&target.desktop_id) {
            self.config.hidden_apps.push(target.desktop_id.clone());
        }
        self.launcher.apply_hidden_apps(&self.config.hidden_apps);
        self.runtime_extras.launcher_arc = None;
        self.query_generation = self.query_generation.wrapping_add(1);
        self.runtime_extras.search_rows_gen = None;
    }

    fn clear_hidden_pin_state(&mut self, target: &HiddenAppTarget) {
        if self.launcher.pins.is_pinned(&target.item_id) {
            let _ = self.launcher.pins.take_item(&target.item_id);
        }
        if self.pending_reveal_pin.as_deref() == Some(target.item_id.as_str()) {
            self.pending_reveal_pin = None;
        }
        if self
            .last_removed_pin
            .as_ref()
            .is_some_and(|undo| undo.removed.id == target.item_id)
        {
            self.last_removed_pin = None;
        }
    }
}
