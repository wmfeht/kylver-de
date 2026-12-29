// SPDX-License-Identifier: MIT

use std::collections::HashSet;

use kylver_services::DesktopApp;
use rune::Tx;

use crate::pages::launcher::{
    ActivePinnedItemDrag, PIN_DRAG_ACTIVATE_THRESHOLD_PX, PinnedItemDragState, pin_move_down_key,
    pin_move_up_key, pin_shortcut_slots, pinned_move_bounds,
};
use crate::state::{SettingsPage, SettingsState};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HiddenLauncherItemSummary {
    pub desktop_id: String,
    pub label: String,
    pub available: bool,
}

#[derive(Default)]
pub struct LauncherUiState {
    pub hidden_items: Vec<HiddenLauncherItemSummary>,
    pub pinned_item_drag: PinnedItemDragState,
}

#[must_use]
pub fn resolve_hidden_launcher_items(
    hidden_ids: &[String],
    installed_apps: &[DesktopApp],
) -> Vec<HiddenLauncherItemSummary> {
    let mut seen = HashSet::with_capacity(hidden_ids.len());
    let mut out = Vec::with_capacity(hidden_ids.len());
    for raw in hidden_ids {
        let desktop_id = raw.trim();
        if desktop_id.is_empty() || !seen.insert(desktop_id) {
            continue;
        }
        if let Some(app) = installed_apps
            .iter()
            .find(|app| app.desktop_id == desktop_id)
        {
            out.push(HiddenLauncherItemSummary {
                desktop_id: desktop_id.to_owned(),
                label: app.name.clone(),
                available: true,
            });
        } else {
            out.push(HiddenLauncherItemSummary {
                desktop_id: desktop_id.to_owned(),
                label: desktop_id.to_owned(),
                available: false,
            });
        }
    }
    out
}

impl SettingsState {
    #[must_use]
    pub fn has_active_drag(&self) -> bool {
        self.bar_widget_drag.is_active()
            || self.launcher_ui.pinned_item_drag.is_active()
            || self.audio_routing.has_active_drag()
    }

    pub fn cancel_active_drag(&mut self) -> bool {
        self.bar_widget_drag.cancel()
            | self.launcher_ui.pinned_item_drag.cancel()
            | self.audio_routing.cancel_drag().is_some()
    }

    #[must_use]
    pub fn is_drag_auto_scrolling(&self) -> bool {
        (self.page == SettingsPage::Bar && self.bar_widget_drag.is_dragging())
            || (self.page == SettingsPage::Launcher
                && self.launcher_ui.pinned_item_drag.is_dragging())
    }

    pub(crate) fn refresh_hidden_launcher_items(&mut self) {
        self.launcher_ui.hidden_items = if self.shell_config.launcher.hidden_apps.is_empty() {
            Vec::new()
        } else {
            resolve_hidden_launcher_items(
                &self.shell_config.launcher.hidden_apps,
                &self.host.list_installed_apps(),
            )
        };
    }

    pub fn restore_hidden_launcher_item(&mut self, desktop_id: &str, tx: Option<&mut Tx>) {
        let target = desktop_id.trim();
        if target.is_empty() {
            return;
        }
        let label = self
            .launcher_ui
            .hidden_items
            .iter()
            .find(|item| item.desktop_id == target)
            .map_or_else(|| target.to_owned(), |item| item.label.clone());
        let prev_len = self.shell_config.launcher.hidden_apps.len();
        self.update_shell_config(|cfg| {
            cfg.launcher
                .hidden_apps
                .retain(|entry| entry.trim() != target);
        });
        if self.save_error.is_none() && self.shell_config.launcher.hidden_apps.len() < prev_len {
            self.set_status_banner(format!("Restored {label} to launcher"));
        }
        if let Some(tx) = tx {
            self.focus_after_restore(tx);
        }
    }

    pub fn restore_all_hidden_launcher_items(&mut self, tx: Option<&mut Tx>) {
        let count = self.shell_config.launcher.hidden_apps.len();
        if count == 0 {
            return;
        }
        self.update_shell_config(|cfg| {
            cfg.launcher.hidden_apps.clear();
        });
        if self.save_error.is_none() && self.shell_config.launcher.hidden_apps.is_empty() {
            let noun = if count == 1 { "item" } else { "items" };
            self.set_status_banner(format!("Restored {count} hidden {noun} to launcher"));
        }
        if let Some(tx) = tx {
            self.focus_after_restore(tx);
        }
    }

    fn focus_after_restore(&self, tx: &mut Tx) {
        if let Some(next) = self.launcher_ui.hidden_items.first() {
            tx.focus(format!("launcher-restore-{}", next.desktop_id), true);
        } else {
            tx.focus("launcher-hidden-empty", true);
        }
    }

    pub fn move_pinned_item(&mut self, id: &str, delta: isize, tx: Option<&mut Tx>) {
        if delta == 0 {
            return;
        }
        let prev_idx = self.pinned_items.iter().position(|item| item.id == id);
        let result = self.host.move_pin(id, delta);
        let ok = result.is_ok();
        self.record_host_result(result, None);
        self.refresh_from_host();
        if ok && self.pinned_items.iter().position(|item| item.id == id) != prev_idx {
            self.announce_pinned_position(id);
        }
        if let Some(tx) = tx {
            self.focus_moved_pin_control(id, delta, tx);
        }
    }

    pub fn reorder_pinned_item(&mut self, id: &str, target_id: &str, after: bool) {
        let prev_idx = self.pinned_items.iter().position(|item| item.id == id);
        let result = self.host.reorder_pin(id, target_id, after);
        let ok = result.is_ok();
        self.record_host_result(result, None);
        self.refresh_from_host();
        if ok && self.pinned_items.iter().position(|item| item.id == id) != prev_idx {
            self.announce_pinned_position(id);
        }
    }

    fn announce_pinned_position(&mut self, id: &str) {
        let Some(idx) = self.pinned_items.iter().position(|item| item.id == id) else {
            return;
        };
        let item = &self.pinned_items[idx];
        let shortcut_slot = pin_shortcut_slots(&self.pinned_items)
            .get(idx)
            .copied()
            .flatten();
        let total = self.pinned_items.len();
        let pos = idx + 1;
        let message = match shortcut_slot.and_then(kylver_services::pin_slot_shortcut) {
            Some(shortcut) => {
                format!("Moved {} to slot {pos} of {total} ({shortcut})", item.label)
            }
            None if !item.available => {
                format!(
                    "Moved {} to position {pos} of {total} (unavailable)",
                    item.label
                )
            }
            None => format!("Moved {} to slot {pos} of {total} (off-shelf)", item.label),
        };
        self.set_status_banner(message);
    }

    fn focus_moved_pin_control(&self, id: &str, delta: isize, tx: &mut Tx) {
        let Some(idx) = self.pinned_items.iter().position(|item| item.id == id) else {
            return;
        };
        let (can_up, can_down) = pinned_move_bounds(&self.pinned_items, idx);
        let focus_key = if delta < 0 {
            if can_up {
                pin_move_up_key(id)
            } else {
                pin_move_down_key(id)
            }
        } else if can_down {
            pin_move_down_key(id)
        } else {
            pin_move_up_key(id)
        };
        tx.focus(focus_key, true);
    }

    pub fn begin_pinned_item_drag(&mut self, drag: ActivePinnedItemDrag) {
        self.launcher_ui.pinned_item_drag.active = Some(drag);
    }

    pub fn update_pinned_item_drag(&mut self, pointer_window: [f32; 2]) -> bool {
        let Some(active) = self.launcher_ui.pinned_item_drag.active.as_ref() else {
            return false;
        };
        let should_drag = drag_activated(active, pointer_window);
        let next_target = if should_drag {
            self.launcher_ui.pinned_item_drag.resolve_drop_target(
                active,
                &self.pinned_items,
                pointer_window[1],
            )
        } else {
            None
        };
        let Some(active_mut) = self.launcher_ui.pinned_item_drag.active.as_mut() else {
            return false;
        };
        let changed = active_mut.dragging != should_drag
            || active_mut.drop_target != next_target
            || (should_drag && ghost_moved(active_mut.pointer_window, pointer_window));
        if changed {
            active_mut.dragging = should_drag;
            active_mut.pointer_window = pointer_window;
            active_mut.drop_target = next_target;
        }
        changed
    }

    pub fn finish_pinned_item_drag(&mut self, pointer_window: [f32; 2], cancelled: bool) -> bool {
        let Some(active) = self.launcher_ui.pinned_item_drag.active.take() else {
            return false;
        };
        if cancelled || !active.dragging {
            return active.dragging;
        }
        let target = self
            .launcher_ui
            .pinned_item_drag
            .resolve_drop_target(&active, &self.pinned_items, pointer_window[1])
            .or(active.drop_target);
        if let Some(target) = target
            && target.effective
        {
            self.reorder_pinned_item(&active.item_id, &target.target_id, target.after);
        }
        true
    }

    pub fn cancel_pinned_item_drag(&mut self) -> bool {
        self.launcher_ui.pinned_item_drag.cancel()
    }

    pub fn record_pinned_item_row_rect(&mut self, id: &str, rect: [f32; 4]) -> bool {
        let changed = self.launcher_ui.pinned_item_drag.record_row_rect(id, rect);
        if changed {
            let _ = self.refresh_active_pin_drag_target();
            return true;
        }
        false
    }

    fn refresh_active_pin_drag_target(&mut self) -> bool {
        let Some(active) = self
            .launcher_ui
            .pinned_item_drag
            .active
            .as_ref()
            .filter(|a| a.dragging)
        else {
            return false;
        };
        let next = self.launcher_ui.pinned_item_drag.resolve_drop_target(
            active,
            &self.pinned_items,
            active.pointer_window[1],
        );
        if let Some(active_mut) = self.launcher_ui.pinned_item_drag.active.as_mut()
            && active_mut.drop_target != next
        {
            active_mut.drop_target = next;
            return true;
        }
        false
    }
}

fn drag_activated(active: &ActivePinnedItemDrag, pointer_window: [f32; 2]) -> bool {
    let dx = pointer_window[0] - active.start_window[0];
    let dy = pointer_window[1] - active.start_window[1];
    active.dragging || dx.hypot(dy) >= PIN_DRAG_ACTIVATE_THRESHOLD_PX
}

fn ghost_moved(prev: [f32; 2], next: [f32; 2]) -> bool {
    (prev[0] - next[0]).abs() > 0.5 || (prev[1] - next[1]).abs() > 0.5
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::host::{InMemorySettingsHost, KylverSettingsHost, PinnedItemSummary};
    use crate::state::{SettingsPage, SettingsState};

    fn pin(id: &str, label: &str, folder: Option<&str>) -> PinnedItemSummary {
        PinnedItemSummary {
            id: id.to_owned(),
            label: label.to_owned(),
            original_label: None,
            icon_override: None,
            color_override: None,
            folder_id: folder.map(str::to_owned),
            folder_name: folder.map(str::to_owned),
            available: true,
        }
    }

    fn setup_state() -> (Arc<InMemorySettingsHost>, SettingsState) {
        let host = Arc::new(InMemorySettingsHost::new());
        host.set_pinned_items(vec![
            pin("apps.a", "Alpha", None),
            pin("apps.f1", "Folder One", Some("work")),
            pin("apps.f2", "Folder Two", Some("work")),
            pin("apps.b", "Beta", None),
        ]);
        let state = SettingsState::new(
            Arc::clone(&host) as Arc<dyn KylverSettingsHost>,
            SettingsPage::Launcher,
        );
        (host, state)
    }

    #[test]
    fn failed_move_and_reorder_set_save_error_without_moved_banner() {
        let (host, mut state) = setup_state();
        host.set_pin_write_error(Some("disk full".to_owned()));

        state.move_pinned_item("apps.a", 1, None);
        assert_eq!(state.save_error.as_deref(), Some("disk full"));
        assert_eq!(state.status_banner, None);
        assert_eq!(state.pinned_items[0].id, "apps.a");

        state.reorder_pinned_item("apps.a", "apps.b", true);
        assert_eq!(state.save_error.as_deref(), Some("disk full"));
        assert_eq!(state.status_banner, None);
        assert_eq!(state.pinned_items[0].id, "apps.a");
    }

    #[test]
    fn resolve_hidden_launcher_items_trims_skips_empty_and_deduplicates() {
        let raw = vec![
            "foot".to_owned(),
            "  foot  ".to_owned(),
            "   ".to_owned(),
            "gone.app".to_owned(),
            "gone.app".to_owned(),
        ];
        let resolved = super::resolve_hidden_launcher_items(&raw, &[]);
        let ids: Vec<&str> = resolved.iter().map(|i| i.desktop_id.as_str()).collect();
        assert_eq!(ids, vec!["foot", "gone.app"]);
    }

    #[test]
    fn noop_move_and_reorder_do_not_announce_moved_banner() {
        let (_host, mut state) = setup_state();

        state.move_pinned_item("apps.a", -1, None);
        assert_eq!(state.save_error, None);
        assert_eq!(state.status_banner, None);

        state.reorder_pinned_item("apps.a", "apps.f1", false);
        assert_eq!(state.save_error, None);
        assert_eq!(state.status_banner, None);

        state.move_pinned_item("apps.b", 1, None);
        assert_eq!(state.save_error, None);
        assert_eq!(state.status_banner, None);
    }
}
