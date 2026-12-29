// SPDX-License-Identifier: MIT

use kylver_services::{
    BarBackgroundMode, BarDisplayMode, BarLayoutConfig, BarPosition, BarZone,
    primary_output_summary,
};
use kylver_tokens::StyleColorRef;
use rune::Tx;

use super::SettingsState;
use crate::host::default_bar_layout;
use crate::pages::bar::{
    ActiveBarWidgetDrag, BAR_DRAG_ACTIVATE_THRESHOLD_PX, zone_visible_for_query,
};
use crate::search::SearchQuery;

impl SettingsState {
    #[must_use]
    pub fn effective_bar_layout(&self) -> BarLayoutConfig {
        self.shell_config
            .bar
            .layout
            .clone()
            .unwrap_or_else(default_bar_layout)
    }

    pub fn set_bar_position(&mut self, pos: BarPosition) {
        self.update_shell_config(|cfg| cfg.bar.position = pos);
    }

    pub fn set_bar_background(&mut self, bg: BarBackgroundMode) {
        self.update_shell_config(|cfg| cfg.bar.background = bg);
    }

    pub fn set_bar_background_color(&mut self, color: Option<StyleColorRef>) {
        self.open_choice = None;
        self.record_host_result(self.host.save_bar_background_color(color.as_ref()), None);
        self.refresh_from_host();
    }

    pub fn arm_reset_bar(&mut self) {
        self.confirm_reset_bar = true;
    }

    pub fn cancel_reset_bar(&mut self) {
        self.confirm_reset_bar = false;
    }

    pub fn confirm_reset_bar_defaults(&mut self) {
        if !self.confirm_reset_bar {
            return;
        }
        self.confirm_reset_bar = false;
        self.reset_defaults(Some("bar"));
    }

    pub fn set_workspace_count(&mut self, count: u32) {
        let clamped = kylver_services::clamp_workspace_count(count);
        self.update_shell_config(|cfg| {
            cfg.workspace_count = clamped;
            let _ = cfg.extensions.set_extension_setting(
                "kylver.workspaces",
                "min_slots",
                serde_json::Value::Null,
            );
        });
    }

    pub fn set_workspace_switching(&mut self, mode: kylver_services::WorkspaceSwitchingMode) {
        self.update_shell_config(|cfg| {
            cfg.workspace_switching = mode;
        });
    }

    pub fn set_bar_visible(&mut self, visible: bool) {
        self.record_host_result(self.host.set_bar_visible(visible), None);
        self.refresh_from_host();
    }

    pub fn set_bar_display_mode(&mut self, mode: BarDisplayMode) {
        let fallback_connector = primary_output_summary(&self.displays.outputs)
            .or_else(|| self.displays.outputs.first())
            .map(|out| out.name.clone());
        self.update_shell_config(|cfg| {
            cfg.bar.display_mode = mode;
            if mode == BarDisplayMode::Output
                && cfg
                    .bar
                    .display_output
                    .as_deref()
                    .is_none_or(|s| s.trim().is_empty())
            {
                cfg.bar.display_output = fallback_connector;
            }
        });
    }

    pub fn set_bar_display_output(&mut self, connector: impl Into<String>) {
        let cleaned = connector.into().trim().to_owned();
        self.update_shell_config(|cfg| {
            cfg.bar.display_mode = BarDisplayMode::Output;
            cfg.bar.display_output = (!cleaned.is_empty()).then_some(cleaned);
        });
    }

    #[must_use]
    pub fn bar_widget_label(&self, widget_id: &str) -> String {
        self.extensions
            .iter()
            .find(|ext| ext.id == widget_id)
            .map(|ext| ext.name.clone())
            .or_else(|| builtin_bar_widget_label(widget_id).map(str::to_owned))
            .unwrap_or_else(|| widget_id.to_owned())
    }

    #[must_use]
    pub fn active_bar_zone(&self, layout: &BarLayoutConfig, query: &SearchQuery) -> BarZone {
        let current = self.bar_widget_drag.selected_zone;
        if query.is_empty()
            || zone_visible_for_query(current, layout.zone(current), &self.extensions, query)
        {
            return current;
        }
        BarZone::ALL
            .into_iter()
            .find(|&zone| zone_visible_for_query(zone, layout.zone(zone), &self.extensions, query))
            .unwrap_or(current)
    }

    #[must_use]
    pub fn active_bar_widget(
        &self,
        layout: &BarLayoutConfig,
        zone: BarZone,
        query: &SearchQuery,
    ) -> Option<(usize, String)> {
        let entries = layout.zone(zone);
        if entries.is_empty() {
            return None;
        }
        if let Some(selected) = self.matching_selected_widget(entries, query) {
            return Some(selected);
        }
        if let Some(matched) = self.first_matching_widget(entries, query) {
            return Some(matched);
        }
        Some((0, entries[0].clone()))
    }

    fn matching_selected_widget(
        &self,
        entries: &[String],
        query: &SearchQuery,
    ) -> Option<(usize, String)> {
        let id = self.bar_widget_drag.selected_widget_id.as_deref()?;
        let idx = entries.iter().position(|entry| entry == id)?;
        if !self.widget_matches_query(id, query) {
            return None;
        }
        Some((idx, id.to_owned()))
    }

    fn first_matching_widget(
        &self,
        entries: &[String],
        query: &SearchQuery,
    ) -> Option<(usize, String)> {
        if query.is_empty() {
            return None;
        }
        entries
            .iter()
            .enumerate()
            .find(|(_, id)| self.widget_matches_query(id, query))
            .map(|(idx, id)| (idx, id.clone()))
    }

    fn widget_matches_query(&self, widget_id: &str, query: &SearchQuery) -> bool {
        query.is_empty()
            || query.matches_text(widget_id)
            || self.widget_name_matches(widget_id, query)
    }

    fn widget_name_matches(&self, widget_id: &str, query: &SearchQuery) -> bool {
        builtin_bar_widget_label(widget_id).is_some_and(|label| query.matches_text(label))
            || self
                .extensions
                .iter()
                .find(|ext| ext.id == widget_id)
                .is_some_and(|ext| query.matches_text(&ext.name))
    }

    pub fn select_bar_zone(&mut self, zone: BarZone) {
        self.bar_widget_drag.selected_zone = zone;
        let layout = self.effective_bar_layout();
        self.bar_widget_drag.selected_widget_id = layout.zone(zone).first().cloned();
    }

    pub fn select_bar_widget(&mut self, widget_id: &str) -> bool {
        let layout = self.effective_bar_layout();
        let Some(zone) = layout.contains(widget_id) else {
            return false;
        };
        self.bar_widget_drag.selected_zone = zone;
        self.bar_widget_drag.selected_widget_id = Some(widget_id.to_owned());
        true
    }

    pub fn step_selected_bar_zone(&mut self, delta: isize) -> Option<BarZone> {
        let current = BarZone::ALL
            .iter()
            .position(|&z| z == self.bar_widget_drag.selected_zone)?;
        let next = current
            .saturating_add_signed(delta)
            .min(BarZone::ALL.len().saturating_sub(1));
        if next == current {
            return None;
        }
        let zone = BarZone::ALL[next];
        self.select_bar_zone(zone);
        Some(zone)
    }

    pub fn step_selected_bar_widget(&mut self, zone: BarZone, delta: isize) -> Option<String> {
        let layout = self.effective_bar_layout();
        let entries = layout.zone(zone);
        if entries.is_empty() {
            return None;
        }
        let current = self
            .bar_widget_drag
            .selected_widget_id
            .as_deref()
            .and_then(|id| entries.iter().position(|entry| entry == id))
            .unwrap_or(0);
        let next = current
            .saturating_add_signed(delta)
            .min(entries.len().saturating_sub(1));
        if next == current {
            return None;
        }
        let id = entries[next].clone();
        self.bar_widget_drag.selected_zone = zone;
        self.bar_widget_drag.selected_widget_id = Some(id.clone());
        Some(id)
    }

    pub fn add_widget_to_zone(&mut self, zone: BarZone, widget_id: &str) -> bool {
        self.commit_zone_edit(
            ZoneEditMeta::new(zone, widget_id, LayoutEditVerb::Added),
            |layout, id| layout.add_to_zone(zone, id),
        )
    }

    pub fn remove_widget_from_zone(&mut self, zone: BarZone, widget_id: &str) -> bool {
        self.remove_widget_inner(zone, widget_id).is_some()
    }

    pub fn remove_widget_from_zone_with_focus(
        &mut self,
        zone: BarZone,
        widget_id: &str,
        tx: &mut Tx,
    ) -> bool {
        let Some(focus_key) = self.remove_widget_inner(zone, widget_id) else {
            return false;
        };
        tx.focus(focus_key, true);
        true
    }

    fn remove_widget_inner(&mut self, zone: BarZone, widget_id: &str) -> Option<String> {
        self.bar_widget_drag.cancel();
        let trimmed = widget_id.trim();
        let mut layout = self.effective_bar_layout();
        let removed_idx = layout.zone(zone).iter().position(|id| id == trimmed)?;
        let prev_selected = self.bar_widget_drag.selected_widget_id.clone().or_else(|| {
            (self.bar_widget_drag.selected_zone == zone)
                .then(|| layout.zone(zone).first().cloned())
                .flatten()
        });
        if !layout.remove_from_zone(zone, trimmed) {
            return None;
        }
        let label = self.bar_widget_label(trimmed);
        let remaining = layout.zone(zone);
        let (focus_key, banner) = if remaining.is_empty() {
            self.bar_widget_drag.selected_widget_id = None;
            (
                format!("settings-choice-bar-zone-add-{}-toggle", zone.key()),
                format!("Removed {label} from {} (zone is now empty)", zone.label()),
            )
        } else {
            let next_idx = removed_idx.min(remaining.len() - 1);
            let next_id = remaining[next_idx].clone();
            let keep_selected = prev_selected
                .filter(|id| id != trimmed)
                .filter(|id| remaining.iter().any(|entry| entry == id));
            self.bar_widget_drag.selected_widget_id =
                Some(keep_selected.unwrap_or_else(|| next_id.clone()));
            (
                format!("bar-widget-drag-{next_id}"),
                format!("Removed {label} from {}", zone.label()),
            )
        };
        self.bar_widget_drag.selected_zone = zone;
        self.update_shell_config(|cfg| cfg.bar.layout = Some(layout));
        self.set_status_banner(banner);
        Some(focus_key)
    }

    pub fn move_widget_in_zone(&mut self, zone: BarZone, widget_id: &str, delta: isize) -> bool {
        self.commit_zone_edit(
            ZoneEditMeta::new(zone, widget_id, LayoutEditVerb::Reordered),
            |layout, id| layout.move_in_zone(zone, id, delta),
        )
    }

    #[must_use]
    pub fn move_widget_in_zone_with_focus(
        &mut self,
        zone: BarZone,
        widget_id: &str,
        delta: isize,
    ) -> Option<&'static str> {
        if !self.move_widget_in_zone(zone, widget_id, delta) {
            return None;
        }
        let layout = self.effective_bar_layout();
        let entries = layout.zone(zone);
        if entries.len() <= 1 {
            return None;
        }
        let trimmed = widget_id.trim();
        let pos = entries.iter().position(|id| id == trimmed)?;
        if delta < 0 && pos == 0 {
            Some("bar-selected-move-down")
        } else if delta > 0 && pos + 1 == entries.len() {
            Some("bar-selected-move-up")
        } else {
            None
        }
    }

    pub fn move_widget_to_zone(&mut self, widget_id: &str, target: BarZone) -> bool {
        self.commit_zone_edit(
            ZoneEditMeta::new(target, widget_id, LayoutEditVerb::Moved),
            |layout, id| layout.move_to_zone(id, target),
        )
    }

    pub fn move_widget_to_zone_at(
        &mut self,
        widget_id: &str,
        target_zone: BarZone,
        target_slot: usize,
    ) -> bool {
        self.commit_zone_edit(
            ZoneEditMeta::new(target_zone, widget_id, LayoutEditVerb::Moved),
            |layout, id| layout.move_to_zone_at(id, target_zone, target_slot),
        )
    }

    fn commit_zone_edit(
        &mut self,
        meta: ZoneEditMeta<'_>,
        edit: impl FnOnce(&mut BarLayoutConfig, &str) -> bool,
    ) -> bool {
        let trimmed = meta.widget_id.trim();
        let mut layout = self.effective_bar_layout();
        if !edit(&mut layout, trimmed) {
            return false;
        }
        let entries = layout.zone(meta.target);
        let total = entries.len();
        let pos = entries
            .iter()
            .position(|id| id == trimmed)
            .map_or(total, |idx| idx + 1);
        let label = self.bar_widget_label(trimmed);
        self.bar_widget_drag.selected_zone = meta.target;
        self.bar_widget_drag.selected_widget_id = Some(trimmed.to_owned());
        self.update_shell_config(|cfg| cfg.bar.layout = Some(layout));
        self.set_status_banner(meta.verb.format(&label, meta.target, (pos, total)));
        true
    }

    pub fn record_bar_active_list_rect(&mut self, zone: BarZone, rect: [f32; 4]) -> bool {
        self.bar_widget_drag.record_active_list_rect(zone, rect);
        self.refresh_active_bar_drag_target()
    }

    pub fn update_bar_widget_drag(&mut self, pointer_window: [f32; 2]) -> bool {
        let Some(active) = self.bar_widget_drag.active.as_ref() else {
            return false;
        };
        let should_drag = drag_activated(active, pointer_window);
        let next_target = if should_drag {
            let layout = self.effective_bar_layout();
            let needle = self.search_query.text.trim().to_ascii_lowercase();
            self.bar_widget_drag
                .resolve_drop_target(pointer_window, &layout, &needle)
        } else {
            None
        };

        let Some(active_mut) = self.bar_widget_drag.active.as_mut() else {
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

    pub fn finish_bar_widget_drag(&mut self, pointer_window: [f32; 2], cancelled: bool) -> bool {
        let Some(active) = self.bar_widget_drag.active.take() else {
            return false;
        };
        if cancelled || !active.dragging {
            return false;
        }
        let layout = self.effective_bar_layout();
        let needle = self.search_query.text.trim().to_ascii_lowercase();
        let resolved = if pointer_window[0].is_finite() && pointer_window[1].is_finite() {
            self.bar_widget_drag
                .resolve_drop_target(pointer_window, &layout, &needle)
        } else {
            active.drop_target
        };
        let Some(target) = resolved else {
            return false;
        };
        self.move_widget_to_zone_at(&active.widget_id, target.zone, target.slot)
    }

    pub fn cancel_bar_widget_drag(&mut self) -> bool {
        self.bar_widget_drag.cancel()
    }

    pub fn record_bar_zone_rect(&mut self, zone: BarZone, rect: [f32; 4]) -> bool {
        self.bar_widget_drag.record_zone_rect(zone, rect);
        self.refresh_active_bar_drag_target()
    }

    pub fn record_bar_widget_row_rect(
        &mut self,
        zone: BarZone,
        widget_id: &str,
        rect: [f32; 4],
    ) -> bool {
        self.bar_widget_drag.record_row_rect(zone, widget_id, rect);
        self.refresh_active_bar_drag_target()
    }

    fn refresh_active_bar_drag_target(&mut self) -> bool {
        let Some(pointer) = self
            .bar_widget_drag
            .active
            .as_ref()
            .filter(|a| a.dragging)
            .map(|a| a.pointer_window)
        else {
            return false;
        };
        let layout = self.effective_bar_layout();
        let needle = self.search_query.text.trim().to_ascii_lowercase();
        let next_target = self
            .bar_widget_drag
            .resolve_drop_target(pointer, &layout, &needle);
        if let Some(active) = self.bar_widget_drag.active.as_mut()
            && active.drop_target != next_target
        {
            active.drop_target = next_target;
            return true;
        }
        false
    }
}

fn drag_activated(active: &ActiveBarWidgetDrag, pointer_window: [f32; 2]) -> bool {
    let dx = pointer_window[0] - active.start_window[0];
    let dy = pointer_window[1] - active.start_window[1];
    active.dragging || dx.hypot(dy) >= BAR_DRAG_ACTIVATE_THRESHOLD_PX
}

fn ghost_moved(previous: [f32; 2], next: [f32; 2]) -> bool {
    (previous[0] - next[0]).abs() > 0.25 || (previous[1] - next[1]).abs() > 0.25
}

#[must_use]
pub(crate) fn builtin_bar_widget_label(widget_id: &str) -> Option<&'static str> {
    match widget_id {
        "kylver.workspaces" => Some("Workspaces"),
        "kylver.clock" => Some("Clock"),
        "kylver.capture" => Some("Capture"),
        "kylver.indicators" => Some("Status Indicators"),
        "kylver.stay-awake" => Some("Stay Awake"),
        "kylver.perf" => Some("Performance"),
        "kylver.media" => Some("Media Player"),
        "kylver.tray" => Some("System Tray"),
        "kylver.keyboard-layout" => Some("Keyboard Layout"),
        "kylver.bluetooth" => Some("Bluetooth"),
        "kylver.audio" => Some("Audio"),
        "kylver.network" => Some("Network"),
        "kylver.notifications" => Some("Notifications"),
        "kylver.power" => Some("Power"),
        "kylver.monitor" => Some("Monitor"),
        _ => None,
    }
}

struct ZoneEditMeta<'a> {
    target: BarZone,
    widget_id: &'a str,
    verb: LayoutEditVerb,
}

impl<'a> ZoneEditMeta<'a> {
    const fn new(target: BarZone, widget_id: &'a str, verb: LayoutEditVerb) -> Self {
        Self {
            target,
            widget_id,
            verb,
        }
    }
}

#[derive(Clone, Copy)]
enum LayoutEditVerb {
    Added,
    Reordered,
    Moved,
}

impl LayoutEditVerb {
    fn format(self, label: &str, target: BarZone, (pos, total): (usize, usize)) -> String {
        match self {
            Self::Added => format!("Added {label} to {} ({pos} of {total})", target.label()),
            Self::Reordered => format!(
                "Moved {label} to position {pos} of {total} in {}",
                target.label()
            ),
            Self::Moved => format!("Moved {label} to {} ({pos} of {total})", target.label()),
        }
    }
}
