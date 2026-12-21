// SPDX-License-Identifier: MIT

use kylver_services::{
    BarBackgroundMode, BarDisplayMode, BarLayoutConfig, BarPosition, BarZone,
    primary_output_summary,
};

use super::SettingsState;
use crate::host::default_bar_layout;
use crate::pages::bar::{ActiveBarWidgetDrag, BAR_DRAG_ACTIVATE_THRESHOLD_PX};

impl SettingsState {
    /// Returns the effective 5-zone [`BarLayoutConfig`] (configured override or default layout).
    #[must_use]
    pub fn effective_bar_layout(&self) -> BarLayoutConfig {
        self.shell_config
            .bar
            .layout
            .clone()
            .unwrap_or_else(default_bar_layout)
    }

    /// Updates `[bar] position`.
    pub fn set_bar_position(&mut self, pos: BarPosition) {
        self.update_shell_config(|cfg| cfg.bar.position = pos);
    }

    /// Updates `[bar] background`.
    pub fn set_bar_background(&mut self, bg: BarBackgroundMode) {
        self.update_shell_config(|cfg| cfg.bar.background = bg);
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

    /// Updates top-level `workspace_count` (`1..=10`) in `shell.toml` and clears any legacy
    /// extension-local `kylver.workspaces.min_slots` override so the unified workspace count
    /// applies live across the compositor, overview, built-in status bar, and `kylver.workspaces`.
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

    /// Shows or hides the status bar via compositor IPC.
    pub fn set_bar_visible(&mut self, visible: bool) {
        self.record_host_result(self.host.set_bar_visible(visible), None);
        self.refresh_from_host();
    }

    /// Updates `[bar] display_mode` (`"all"`, `"primary"`, or `"output"`).
    ///
    /// When switching to [`BarDisplayMode::Output`] without a configured target connector, seeds
    /// `display_output` with the current primary connected display (if any).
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

    /// Updates `[bar] display_output` and activates [`BarDisplayMode::Output`].
    pub fn set_bar_display_output(&mut self, connector: impl Into<String>) {
        let cleaned = connector.into().trim().to_owned();
        self.update_shell_config(|cfg| {
            cfg.bar.display_mode = BarDisplayMode::Output;
            cfg.bar.display_output = (!cleaned.is_empty()).then_some(cleaned);
        });
    }

    /// Appends `widget_id` to `zone` in `[bar.layout]`, rejecting blanks or duplicates across all
    /// five zones. Returns `true` when added.
    pub fn add_widget_to_zone(&mut self, zone: BarZone, widget_id: &str) -> bool {
        self.edit_bar_layout(|layout| layout.add_to_zone(zone, widget_id))
    }

    /// Removes `widget_id` from `zone` in `[bar.layout]`.
    pub fn remove_widget_from_zone(&mut self, zone: BarZone, widget_id: &str) -> bool {
        self.bar_widget_drag.cancel();
        self.edit_bar_layout(|layout| layout.remove_from_zone(zone, widget_id))
    }

    /// Reorders `widget_id` within `zone` by `delta` (`-1` up, `+1` down).
    pub fn move_widget_in_zone(&mut self, zone: BarZone, widget_id: &str, delta: isize) -> bool {
        self.edit_bar_layout(|layout| layout.move_in_zone(zone, widget_id, delta))
    }

    /// Moves `widget_id` from its current zone to `target`.
    pub fn move_widget_to_zone(&mut self, widget_id: &str, target: BarZone) -> bool {
        self.edit_bar_layout(|layout| layout.move_to_zone(widget_id, target))
    }

    /// Moves `widget_id` to `target_zone` at insertion slot `target_slot` (clamped to bounds),
    /// persisting the updated `[bar.layout]` to `shell.toml` and triggering a live bar reload.
    ///
    /// Returns `true` when the widget's zone or order changed, or `false` on a no-op / missing ID.
    pub fn move_widget_to_zone_at(
        &mut self,
        widget_id: &str,
        target_zone: BarZone,
        target_slot: usize,
    ) -> bool {
        self.edit_bar_layout(|layout| layout.move_to_zone_at(widget_id, target_zone, target_slot))
    }

    fn edit_bar_layout(&mut self, edit: impl FnOnce(&mut BarLayoutConfig) -> bool) -> bool {
        let mut layout = self.effective_bar_layout();
        if !edit(&mut layout) {
            return false;
        }
        self.update_shell_config(|cfg| cfg.bar.layout = Some(layout));
        true
    }

    /// Updates an active bar widget drag session with the latest window-point `pointer_window`.
    ///
    /// Returns `true` when visual drag state changed (crossing the activation threshold, moving
    /// the ghost overlay, or changing the resolved drop target).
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

    /// Completes or cancels the active bar widget drag session on pointer release.
    ///
    /// Persists the reordered layout to `shell.toml` when `!cancelled`, dragging was active, and
    /// `pointer_window` resolves to an effective drop slot. Always clears active drag state.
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

    /// Cancels any active bar widget drag session without mutating `[bar.layout]`.
    pub fn cancel_bar_widget_drag(&mut self) -> bool {
        self.bar_widget_drag.cancel()
    }

    /// Records a bar zone card's measured layout rect and refreshes the active drag drop target
    /// (returning `true` only if the active visual drop target changed).
    pub fn record_bar_zone_rect(&mut self, zone: BarZone, rect: [f32; 4]) -> bool {
        self.bar_widget_drag.record_zone_rect(zone, rect);
        self.refresh_active_bar_drag_target()
    }

    /// Records a bar widget row's measured layout rect and refreshes the active drag drop target
    /// (returning `true` only if the active visual drop target changed).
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
