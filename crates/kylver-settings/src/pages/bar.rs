// SPDX-License-Identifier: MIT

//! Page 2: Bar — edge position, background style, height scale, floating margins, bar border,
//! behavior toggles, and interactive 5-zone widget layout builder.

use kylver_kit::{IconName, KylverLook};
use kylver_services::{BarLayoutConfig, BarZone};
use rune::{El, Tx, row, text};

use crate::controls::{
    RowSpec, action_button, danger_action_button, group_card, option_row, row_desc_font,
    section_heading,
};
use crate::search::{SearchMeta, SearchQuery};
use crate::search_results::SearchResult;
use crate::state::SettingsState;

mod options;
mod zones;

/// Minimum pointer travel in logical pixels before a bar widget press activates dragging.
pub const BAR_DRAG_ACTIVATE_THRESHOLD_PX: f32 = 4.0;
const ZONE_HIT_PAD_Y: f32 = 4.0;

/// Insertion target resolved under the pointer during a bar widget drag gesture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BarDropTarget {
    /// Destination bar zone receiving the dropped widget.
    pub zone: BarZone,
    /// Pre-move insertion slot index (`0..=zone.len()`) in the destination zone.
    pub slot: usize,
}

/// Active pointer drag session for rearranging a bar widget across the 5-zone builder.
#[derive(Clone, Debug, PartialEq)]
pub struct ActiveBarWidgetDrag {
    /// Extension ID of the widget being dragged.
    pub widget_id: String,
    /// Human-readable label rendered inside the floating drag preview card.
    pub widget_label: String,
    /// Zone where the drag originated.
    pub source_zone: BarZone,
    /// Original index of the widget inside [`Self::source_zone`].
    pub source_index: usize,
    /// Pointer coordinates in window points where the press began.
    pub start_window: [f32; 2],
    /// Latest pointer coordinates in window points.
    pub pointer_window: [f32; 2],
    /// Pointer grab offset from the dragged item's top-left corner.
    pub grab_offset: [f32; 2],
    /// Width of the floating preview card in logical pixels.
    pub ghost_width: f32,
    /// Becomes `true` once pointer travel crosses [`BAR_DRAG_ACTIVATE_THRESHOLD_PX`].
    pub dragging: bool,
    /// Currently hovered valid drop destination, or `None` when outside all valid zone drop areas.
    pub drop_target: Option<BarDropTarget>,
}

impl ActiveBarWidgetDrag {
    /// Returns `true` when the drag is active and hovering a drop slot that will actually move the
    /// widget (suppressing same-zone no-op slots `source_index` and `source_index + 1`).
    #[must_use]
    pub fn is_effective_drop(&self) -> bool {
        self.dragging
            && self.drop_target.is_some_and(|target| {
                !(target.zone == self.source_zone
                    && (target.slot == self.source_index || target.slot == self.source_index + 1))
            })
    }
}

/// Transient layout geometry and active drag session owned by [`SettingsState`] for the
/// Settings → Bar 5-zone widget drag-and-drop builder.
#[derive(Clone, Debug, Default)]
pub struct BarWidgetDragState {
    /// Measured window-point rects `[x, y, w, h]` for each rendered zone card.
    pub zone_rects: [Option<[f32; 4]>; 5],
    /// Measured window-point rects `[x, y, w, h]` for each widget row per zone.
    pub row_rects: [Vec<(String, [f32; 4])>; 5],
    /// Measured window-point rect of the scrollable Settings page viewport (`settings-page-scroll`).
    pub viewport_rect: Option<[f32; 4]>,
    /// Active drag gesture, if any.
    pub active: Option<ActiveBarWidgetDrag>,
}

impl BarWidgetDragState {
    /// Canonical `0..5` array index for `zone`.
    #[must_use]
    pub const fn zone_index(zone: BarZone) -> usize {
        match zone {
            BarZone::Left => 0,
            BarZone::CenterBegin => 1,
            BarZone::Center => 2,
            BarZone::CenterEnd => 3,
            BarZone::Right => 4,
        }
    }

    /// Returns `true` if a pointer press or active drag session is in progress.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.active.is_some()
    }

    /// Returns `true` once pointer travel has crossed [`BAR_DRAG_ACTIVATE_THRESHOLD_PX`].
    #[must_use]
    pub fn is_dragging(&self) -> bool {
        self.active.as_ref().is_some_and(|a| a.dragging)
    }

    /// Returns the widget ID currently owned by the active drag session, if any.
    #[must_use]
    pub fn active_widget_id(&self) -> Option<&str> {
        self.active.as_ref().map(|a| a.widget_id.as_str())
    }

    /// Cancels any active drag session, returning `true` if a session was cleared.
    pub fn cancel(&mut self) -> bool {
        self.active.take().is_some()
    }

    /// Clears cached zone/row geometry rects (e.g. on page navigation or layout reset).
    pub fn clear_geometry(&mut self) {
        self.zone_rects = [None; 5];
        for rows in &mut self.row_rects {
            rows.clear();
        }
    }

    /// Records the measured window-point rect of the scrollable Settings page viewport.
    pub fn set_viewport_rect(&mut self, rect: [f32; 4]) {
        if rect_is_valid(rect) {
            self.viewport_rect = Some(rect);
        }
    }

    /// Records the measured window-point rect of a rendered bar zone card.
    pub fn record_zone_rect(&mut self, zone: BarZone, rect: [f32; 4]) {
        if rect_is_valid(rect) {
            self.zone_rects[Self::zone_index(zone)] = Some(rect);
        }
    }

    /// Records the measured window-point rect of a widget row inside `zone`, removing stale
    /// records for `widget_id` from other zones.
    pub fn record_row_rect(&mut self, zone: BarZone, widget_id: &str, rect: [f32; 4]) {
        if !rect_is_valid(rect) {
            return;
        }
        let target_idx = Self::zone_index(zone);
        for (zi, rows) in self.row_rects.iter_mut().enumerate() {
            if zi != target_idx {
                rows.retain(|(id, _)| id != widget_id);
            }
        }
        let rows = &mut self.row_rects[target_idx];
        if let Some((_, existing)) = rows.iter_mut().find(|(id, _)| id == widget_id) {
            *existing = rect;
        } else {
            rows.push((widget_id.to_owned(), rect));
        }
    }

    /// Returns the last measured window-point rect for `widget_id` in `zone`, if known.
    #[must_use]
    pub fn row_rect(&self, zone: BarZone, widget_id: &str) -> Option<[f32; 4]> {
        self.row_rects[Self::zone_index(zone)]
            .iter()
            .find(|(id, _)| id == widget_id)
            .map(|(_, rect)| *rect)
    }

    /// Resolves which visible bar zone and insertion slot lies under window-point `pointer`.
    ///
    /// Returns `None` when `pointer` is non-finite, outside [`Self::viewport_rect`] (if known),
    /// or outside every visible zone card.
    #[must_use]
    pub fn resolve_drop_target(
        &self,
        pointer: [f32; 2],
        layout: &BarLayoutConfig,
        needle: &str,
    ) -> Option<BarDropTarget> {
        let [px, py] = pointer;
        if !px.is_finite() || !py.is_finite() {
            return None;
        }
        if self
            .viewport_rect
            .is_some_and(|rect| outside_viewport(pointer, rect))
        {
            return None;
        }
        let zone = self.closest_zone(pointer, layout, needle)?;
        let entries = layout.zone(zone);
        let slot = entries
            .iter()
            .position(|id| {
                self.row_rect(zone, id)
                    .is_some_and(|r| py < r[1] + r[3] * 0.5)
            })
            .unwrap_or(entries.len());
        Some(BarDropTarget { zone, slot })
    }

    fn closest_zone(
        &self,
        pointer: [f32; 2],
        layout: &BarLayoutConfig,
        needle: &str,
    ) -> Option<BarZone> {
        let mut best_zone: Option<(BarZone, f32)> = None;
        for zone in BarZone::ALL {
            if !zone_visible_for_search(zone, layout.zone(zone), needle) {
                continue;
            }
            let Some(dist_y) = self.zone_distance(zone, pointer) else {
                continue;
            };
            if best_zone.is_none_or(|(_, best_dist)| dist_y < best_dist) {
                best_zone = Some((zone, dist_y));
            }
        }
        best_zone.map(|(zone, _)| zone)
    }

    fn zone_distance(&self, zone: BarZone, [px, py]: [f32; 2]) -> Option<f32> {
        let [zx, zy, zw, zh] = self.zone_rects[Self::zone_index(zone)]?;
        if px < zx || px > zx + zw {
            return None;
        }
        if py < zy - ZONE_HIT_PAD_Y || py > zy + zh + ZONE_HIT_PAD_Y {
            return None;
        }
        let dist_y = if py < zy {
            zy - py
        } else if py > zy + zh {
            py - (zy + zh)
        } else {
            0.0
        };
        Some(dist_y)
    }
}

fn outside_viewport([px, py]: [f32; 2], [vx, vy, vw, vh]: [f32; 4]) -> bool {
    px < vx || px > vx + vw || py < vy || py > vy + vh
}

fn rect_is_valid(rect: [f32; 4]) -> bool {
    rect.iter().all(|v| v.is_finite()) && rect[2] > 0.0 && rect[3] > 0.0
}

const ZONE_META: SearchMeta = SearchMeta::new(
    "bar-zone",
    "Bar Layout (5 Zones)",
    "Drag widgets by their grip handle to reorder within a zone or drop into any zone.",
    "bar layout zone zones widget widgets add remove reorder move drag drop rearrange reset",
);
const RESET_BAR_META: SearchMeta = SearchMeta::new(
    "bar-reset-all",
    "Reset all bar settings",
    "Restore bar position, floating, margin, background, and appearance defaults.",
    "bar reset all defaults restore position floating margin background appearance confirm cancel",
);

#[must_use]
pub(crate) fn zone_visible_for_search(zone: BarZone, entries: &[String], needle: &str) -> bool {
    zone_visible_for_query(zone, entries, &SearchQuery::parse(needle))
}

#[must_use]
pub(crate) fn zone_visible_for_query(
    zone: BarZone,
    entries: &[String],
    query: &SearchQuery,
) -> bool {
    ZONE_META.matches(query)
        || query.matches_text(zone.label())
        || entries.iter().any(|id| query.matches_text(id))
}

/// Searchable keywords for global settings search across the Bar page.
pub const SEARCH_KEYWORDS: &str = "bar position edge top bottom left right background opaque glassy transparent height scale floating margin border decoration shadow glow inherit show status bar monitors monitor display displays single primary specific output target screen multi-monitor workspaces workspace count slots number clock window title fullscreen passthrough display cutouts notch layout zones left center begin end right widgets add remove reorder move drag drop rearrange reset defaults restore confirm cancel";

#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    matches_query(state, &SearchQuery::parse(needle))
}

#[must_use]
pub fn search_hits(state: &SettingsState, query: &SearchQuery) -> Vec<SearchResult> {
    if query.is_empty() {
        return Vec::new();
    }
    options::search_hits(state, query)
}

#[must_use]
pub fn matches_query(state: &SettingsState, query: &SearchQuery) -> bool {
    if query.is_empty() {
        return true;
    }
    if options::matches_query(state, query) {
        return true;
    }
    if RESET_BAR_META.matches(query) {
        return true;
    }
    let layout = state.effective_bar_layout();
    BarZone::ALL
        .into_iter()
        .any(|zone| zone_visible_for_query(zone, layout.zone(zone), query))
}

fn output_matches(state: &SettingsState, query: &SearchQuery) -> bool {
    state
        .displays
        .outputs
        .iter()
        .any(|o| query.matches_text(&o.name))
        || state
            .shell_config
            .bar
            .display_output
            .as_deref()
            .is_some_and(|name| query.matches_text(name))
}

/// Applies `[bar] bar_height_scale` (`0.50..=2.00×`) to `shell.toml`.
pub fn apply_bar_height_scale(state: &mut SettingsState, scale: f64, _tx: &mut Tx) {
    let clamped = scale.clamp(0.5, 2.0) as f32;
    state.update_shell_config(|cfg| cfg.bar.bar_height_scale = clamped);
}

#[must_use]
pub fn build(state: &SettingsState, menu_layer: &mut Vec<El>) -> Vec<El> {
    let look = &state.look;
    let query = SearchQuery::parse(&state.search_query.text);

    let mut out = Vec::new();
    let mut first = true;

    if let Some(card) = options::placement_section(state, look, &query) {
        out.push(section_heading(look, "PLACEMENT & CHROME", first));
        first = false;
        out.push(card);
    }

    if let Some(card) = options::behavior_section(state, &query, menu_layer) {
        out.push(section_heading(look, "BEHAVIOR & DISPLAYS", first));
        first = false;
        out.push(card);
    }

    let layout_cards = zones::zone_builder_sections(state, look, &query, menu_layer);
    if !layout_cards.is_empty() {
        push_layout_section(look, layout_cards, &mut first, &mut out);
    }

    push_reset_section(state, &query, first, &mut out);

    if let Some(active) = state.bar_widget_drag.active.as_ref()
        && active.dragging
    {
        menu_layer.push(zones::drag_ghost_overlay(look, active));
    }

    out
}

fn push_layout_section(
    look: &KylverLook,
    layout_cards: Vec<El>,
    first: &mut bool,
    out: &mut Vec<El>,
) {
    out.push(section_heading(look, "BAR LAYOUT (5 ZONES)", *first));
    *first = false;
    out.push(
        text(
            "Drag widgets by their grip handle to reorder within a zone or drop into any zone, including empty zones. Press Esc or right-click to cancel.",
        )
        .key("bar-layout-drag-hint")
        .font(row_desc_font(look))
        .color(look.kit.c.text_muted)
        .pb(10.0)
        .wrap(),
    );
    out.extend(layout_cards);
}

fn push_reset_section(state: &SettingsState, query: &SearchQuery, first: bool, out: &mut Vec<El>) {
    if !RESET_BAR_META.matches(query) {
        return;
    }
    let look = &state.look;
    if let Some(card) = reset_all_bar_section(state, look) {
        out.push(section_heading(look, "RESET", first));
        out.push(card);
    }
}

fn reset_all_bar_section(state: &SettingsState, look: &KylverLook) -> Option<El> {
    let controls = if state.confirm_reset_bar {
        row()
            .gap(8.0)
            .items_center()
            .child(action_button(
                look,
                "bar-reset-all-cancel".to_owned(),
                "Cancel",
                None,
                false,
                false,
                |s, _| s.cancel_reset_bar(),
            ))
            .child(danger_action_button(
                look,
                "bar-reset-all-confirm".to_owned(),
                "Confirm Reset",
                Some(IconName::Trash),
                false,
                |s, _| s.confirm_reset_bar_defaults(),
            ))
    } else {
        action_button(
            look,
            "bar-reset-all".to_owned(),
            "Reset All Bar Settings",
            Some(IconName::Trash),
            false,
            false,
            |s, _| s.arm_reset_bar(),
        )
    };

    let desc = if state.confirm_reset_bar {
        "Confirm resetting position, background, size, floating margins, behavior toggles, and widget layout to defaults."
    } else {
        "Restore position, background, size, floating margins, behavior toggles, and widget layout to defaults (requires confirmation)."
    };

    group_card(
        look,
        vec![Some(option_row(
            look,
            RowSpec::new("bar-reset-all", "Reset all bar settings", desc),
            controls,
        ))],
    )
}

#[cfg(test)]
mod reset_tests;
#[cfg(test)]
mod tests;
