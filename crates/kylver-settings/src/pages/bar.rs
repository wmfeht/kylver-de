//! Page 2: Bar — edge position, background style, height scale, floating margins, bar border,
//! behavior toggles, and interactive 5-zone widget layout builder.

use std::borrow::Cow;
use std::rc::Rc;

use kylver_kit::{IconName, KylverLook};
use kylver_services::{
    BarBackgroundMode, BarDisplayMode, BarLayoutConfig, BarPosition, BarZone,
    DEFAULT_WORKSPACE_COUNT, MAX_WORKSPACE_COUNT, MIN_WORKSPACE_COUNT, clamp_workspace_count,
    primary_output_summary,
};
use kylver_tokens::SurfaceEffectsOverride;
use rune::{Color, Cursor, Drag, El, Phase, Tx, col, el, row, text};

use crate::controls::{
    BadgeTone, ChoiceOption, ChoiceSpec, PickHandler, Range, RowSpec, action_button, badge_pill,
    body_font, card_surface, choice_menu, group_card, icon_button, keyed_number_stepper,
    option_row, panel_border, readable_accent_ink, row_desc_font, row_title_font, section_heading,
    segmented_toggles, slider_field_el, small_medium_font, switch_row,
};
use crate::state::SettingsState;

const SCALE_SNAPS: &[f64] = &[1.0];

/// Minimum pointer travel in logical pixels before a bar widget press activates dragging.
pub const BAR_DRAG_ACTIVATE_THRESHOLD_PX: f32 = 4.0;
const ZONE_HIT_PAD_Y: f32 = 4.0;
const GHOST_MIN_WIDTH: f32 = 220.0;
const GHOST_MAX_WIDTH: f32 = 360.0;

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
        if let Some([vx, vy, vw, vh]) = self.viewport_rect
            && (px < vx || px > vx + vw || py < vy || py > vy + vh)
        {
            return None;
        }

        let mut best_zone: Option<(BarZone, f32)> = None;
        for zone in BarZone::ALL {
            if !zone_visible_for_search(zone, layout.zone(zone), needle) {
                continue;
            }
            let Some([zx, zy, zw, zh]) = self.zone_rects[Self::zone_index(zone)] else {
                continue;
            };
            if px < zx || px > zx + zw {
                continue;
            }
            if py < zy - ZONE_HIT_PAD_Y || py > zy + zh + ZONE_HIT_PAD_Y {
                continue;
            }
            let dist_y = if py < zy {
                zy - py
            } else if py > zy + zh {
                py - (zy + zh)
            } else {
                0.0
            };
            if best_zone.is_none_or(|(_, best_dist)| dist_y < best_dist) {
                best_zone = Some((zone, dist_y));
            }
        }

        let (zone, _) = best_zone?;
        let entries = layout.zone(zone);
        if entries.is_empty() {
            return Some(BarDropTarget { zone, slot: 0 });
        }

        let zi = Self::zone_index(zone);
        for (idx, widget_id) in entries.iter().enumerate() {
            if let Some((_, rect)) = self.row_rects[zi].iter().find(|(id, _)| id == widget_id) {
                let mid_y = rect[1] + rect[3] * 0.5;
                if py < mid_y {
                    return Some(BarDropTarget { zone, slot: idx });
                }
            }
        }
        Some(BarDropTarget {
            zone,
            slot: entries.len(),
        })
    }
}

fn rect_is_valid(rect: [f32; 4]) -> bool {
    rect.iter().all(|v| v.is_finite()) && rect[2] > 0.0 && rect[3] > 0.0
}

/// Returns `true` if `zone` should be displayed in the 5-zone builder for lowercased search
/// query `needle`.
#[must_use]
pub(crate) fn zone_visible_for_search(zone: BarZone, entries: &[String], needle: &str) -> bool {
    let generic_match = needle.is_empty()
        || "bar layout zone zones widget widgets add remove reorder move drag drop rearrange reset"
            .contains(needle);
    generic_match
        || zone.label().to_ascii_lowercase().contains(needle)
        || entries
            .iter()
            .any(|id| id.to_ascii_lowercase().contains(needle))
}

/// Searchable keywords for global settings search across the Bar page.
pub const SEARCH_KEYWORDS: &str = "bar position edge top bottom left right background opaque glassy transparent height scale floating margin border decoration shadow glow inherit show status bar monitors monitor display displays single primary specific output target screen multi-monitor workspaces workspace count slots number clock window title fullscreen passthrough display cutouts notch layout zones left center begin end right widgets add remove reorder move drag drop rearrange reset";

/// Returns `true` if `needle` (already lowercased) matches any bar setting, connected/target
/// monitor connector, or placed widget ID.
#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    if needle.is_empty() || SEARCH_KEYWORDS.contains(needle) {
        return true;
    }
    if state
        .displays
        .outputs
        .iter()
        .any(|o| o.name.to_ascii_lowercase().contains(needle))
        || state
            .shell_config
            .bar
            .display_output
            .as_deref()
            .is_some_and(|name| name.to_ascii_lowercase().contains(needle))
    {
        return true;
    }
    let layout = state.effective_bar_layout();
    BarZone::ALL.into_iter().any(|zone| {
        layout
            .zone(zone)
            .iter()
            .any(|id| id.to_ascii_lowercase().contains(needle))
    })
}

/// Applies `[bar] bar_height_scale` (`0.50..=2.00×`) to `shell.toml`.
pub fn apply_bar_height_scale(state: &mut SettingsState, scale: f64, _tx: &mut Tx) {
    let clamped = scale.clamp(0.5, 2.0) as f32;
    state.update_shell_config(|cfg| cfg.bar.bar_height_scale = clamped);
}

/// Builds all visible Bar page sections filtered by `state.search_query`.
#[must_use]
pub fn build(state: &SettingsState, menu_layer: &mut Vec<El>) -> Vec<El> {
    let look = &state.look;
    let needle = state.search_query.text.trim().to_ascii_lowercase();
    let matches = |keywords: &str| needle.is_empty() || keywords.contains(&needle);

    let mut out = Vec::new();
    let mut first = true;

    if let Some(card) = placement_section(state, look, &matches) {
        out.push(section_heading(look, "PLACEMENT & CHROME", first));
        first = false;
        out.push(card);
    }

    if let Some(card) = behavior_section(state, look, &matches, &needle, menu_layer) {
        out.push(section_heading(look, "BEHAVIOR & DISPLAYS", first));
        first = false;
        out.push(card);
    }

    let layout_cards = zone_builder_sections(state, look, &needle, menu_layer);
    if !layout_cards.is_empty() {
        out.push(section_heading(look, "BAR LAYOUT (5 ZONES)", first));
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

    if let Some(active) = state.bar_widget_drag.active.as_ref()
        && active.dragging
    {
        menu_layer.push(drag_ghost_overlay(look, active));
    }

    out
}

fn placement_section(
    state: &SettingsState,
    look: &KylverLook,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let mut rows = Vec::new();
    let bar = &state.shell_config.bar;

    if matches("bar position edge top bottom left right dock") {
        let pos = bar.position;
        let control = segmented_toggles(
            look,
            "settings-bar-position",
            vec![
                (
                    "Top",
                    pos == BarPosition::Top,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.set_bar_position(BarPosition::Top);
                    }) as PickHandler,
                ),
                (
                    "Bottom",
                    pos == BarPosition::Bottom,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.set_bar_position(BarPosition::Bottom);
                    }),
                ),
                (
                    "Left",
                    pos == BarPosition::Left,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.set_bar_position(BarPosition::Left);
                    }),
                ),
                (
                    "Right",
                    pos == BarPosition::Right,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.set_bar_position(BarPosition::Right);
                    }),
                ),
            ],
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "bar-position",
                "Edge position",
                "Screen edge where the status bar attaches and reserves exclusive space.",
            ),
            control,
        )));
    }

    if matches("bar background style opaque glassy transparent chrome") {
        let bg = bar.background;
        let control = segmented_toggles(
            look,
            "settings-bar-background",
            vec![
                (
                    "Opaque",
                    bg == BarBackgroundMode::Opaque,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.set_bar_background(BarBackgroundMode::Opaque);
                    }) as PickHandler,
                ),
                (
                    "Glassy",
                    bg == BarBackgroundMode::Glassy,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.set_bar_background(BarBackgroundMode::Glassy);
                    }),
                ),
                (
                    "Transparent",
                    bg == BarBackgroundMode::Transparent,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.set_bar_background(BarBackgroundMode::Transparent);
                    }),
                ),
            ],
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "bar-background",
                "Background style",
                "Choose solid opaque fill, frosted glassy bar, or fully transparent chrome.",
            ),
            control,
        )));
    }

    if matches("bar height scale thickness size multiplier") {
        let slider = slider_field_el(
            state,
            look,
            "settings-bar-height-scale",
            "Bar height scale",
            |s| &s.bar_height_scale,
            |s| &mut s.bar_height_scale,
            SCALE_SNAPS,
            false,
            apply_bar_height_scale,
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "bar-height-scale",
                "Bar height scale",
                "Multiplier applied to the theme's base status bar height (0.50–2.00×).",
            ),
            slider,
        )));
    }

    if matches("bar floating island mode detached") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "bar-floating",
                "Floating bar",
                "Detach the bar from the screen edge as a floating island with outer margins.",
            ),
            bar.floating,
            |s, on, _| {
                s.update_shell_config(|cfg| cfg.bar.floating = on);
            },
        )));
    }

    if matches("bar floating horizontal margin x spacing") {
        let disabled = !bar.floating;
        let ctrl = keyed_number_stepper(
            look,
            "bar-floating-margin-x".to_owned(),
            "Floating horizontal margin".to_owned(),
            f64::from(bar.floating_margin_x),
            Range::new(0.0, 48.0, 2.0),
            "px",
            disabled,
            |s, v, _| {
                s.update_shell_config(|cfg| cfg.bar.floating_margin_x = v as f32);
            },
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "bar-floating-mx",
                "Floating horizontal margin",
                "Horizontal inset applied on both ends when floating mode is active (0–48 px).",
            )
            .indented()
            .disabled(disabled),
            ctrl,
        )));
    }

    if matches("bar floating vertical margin y spacing") {
        let disabled = !bar.floating;
        let ctrl = keyed_number_stepper(
            look,
            "bar-floating-margin-y".to_owned(),
            "Floating vertical margin".to_owned(),
            f64::from(bar.floating_margin_y),
            Range::new(0.0, 32.0, 2.0),
            "px",
            disabled,
            |s, v, _| {
                s.update_shell_config(|cfg| cfg.bar.floating_margin_y = v as f32);
            },
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "bar-floating-my",
                "Floating vertical margin",
                "Outer edge offset applied when floating mode is active (0–32 px).",
            )
            .indented()
            .disabled(disabled),
            ctrl,
        )));
    }

    if matches("bar border chrome edge outline") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "bar-border",
                "Bar border",
                "Draw a 1px border along the bar's inner edge when docked, or all sides when floating.",
            ),
            state.theme_snapshot.tokens.effects.bar_border,
            |s, on, _| {
                s.patch_effects(SurfaceEffectsOverride {
                    bar_border: Some(on),
                    ..SurfaceEffectsOverride::default()
                });
            },
        )));
    }

    if matches("bar decoration drop shadow glow effects inherit window pack chrome") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "bar-decoration-effects",
                "Inherit decoration shadow & glow",
                "Apply drop shadow and glow effects from the active window decoration pack to docked and floating bars.",
            ),
            state.theme_snapshot.tokens.effects.bar_decoration_effects,
            |s, on, _| {
                s.patch_effects(SurfaceEffectsOverride {
                    bar_decoration_effects: Some(on),
                    ..SurfaceEffectsOverride::default()
                });
            },
        )));
    }

    group_card(look, rows)
}

fn format_output_choice_label(connector: &str, is_primary: bool, enabled: bool) -> String {
    match (is_primary, enabled) {
        (true, true) => format!("{connector} (Primary)"),
        (true, false) => format!("{connector} (Primary, Disabled)"),
        (false, true) => connector.to_owned(),
        (false, false) => format!("{connector} (Disabled)"),
    }
}

fn behavior_section(
    state: &SettingsState,
    look: &KylverLook,
    matches: &impl Fn(&str) -> bool,
    needle: &str,
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    let mut rows = Vec::new();
    let bar = &state.shell_config.bar;

    if matches("show status bar visibility hide toggle") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "bar-visible",
                "Show status bar",
                "Toggle status bar visibility and exclusive-zone reservation across outputs.",
            ),
            !state.diagnostics.bar_hidden,
            |s, visible, _| s.set_bar_visible(visible),
        )));
    }

    if matches(
        "bar display displays monitors monitor all single primary specific output target screen multi-monitor",
    ) {
        let mode = bar.display_mode;
        let control = segmented_toggles(
            look,
            "settings-bar-display-mode",
            vec![
                (
                    "All monitors",
                    mode == BarDisplayMode::All,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.set_bar_display_mode(BarDisplayMode::All);
                    }) as PickHandler,
                ),
                (
                    "Primary",
                    mode == BarDisplayMode::Primary,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.set_bar_display_mode(BarDisplayMode::Primary);
                    }),
                ),
                (
                    "Specific",
                    mode == BarDisplayMode::Output,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.set_bar_display_mode(BarDisplayMode::Output);
                    }),
                ),
            ],
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "bar-display-mode",
                "Display on monitors",
                "Show the status bar on every connected monitor, only the primary monitor, or a single selected display.",
            ),
            control,
        )));
    }

    let output_matches_needle = !needle.is_empty()
        && (state
            .displays
            .outputs
            .iter()
            .any(|o| o.name.to_ascii_lowercase().contains(needle))
            || bar
                .display_output
                .as_deref()
                .is_some_and(|o| o.to_ascii_lowercase().contains(needle)));
    if output_matches_needle
        || matches("bar target monitor specific output display connector screen single primary")
    {
        let disabled = bar.display_mode != BarDisplayMode::Output;
        let primary_name = primary_output_summary(&state.displays.outputs).map(|o| o.name.as_str());
        let saved_target = bar.display_output.as_deref();
        let target_connected = saved_target.is_some_and(|target| {
            state
                .displays
                .outputs
                .iter()
                .any(|o| o.name == target && o.enabled && o.mirror_of.is_none())
        });
        let target_disconnected = saved_target.is_some() && !target_connected;

        let current_label = match saved_target {
            Some(target) => {
                if let Some(found) = state.displays.outputs.iter().find(|o| o.name == target) {
                    format_output_choice_label(
                        &found.name,
                        primary_name == Some(found.name.as_str()),
                        found.enabled,
                    )
                } else {
                    format!("{target} (disconnected)")
                }
            }
            None => primary_name
                .map(|p| format!("{p} (Primary)"))
                .unwrap_or_else(|| "Primary monitor".to_owned()),
        };

        let control = if state.displays.outputs.is_empty() {
            badge_pill(
                look,
                saved_target.map_or_else(
                    || "No displays detected".to_owned(),
                    |target| format!("{target} (disconnected)"),
                ),
                BadgeTone::Muted,
            )
        } else {
            let options: Vec<ChoiceOption> = state
                .displays
                .outputs
                .iter()
                .map(|out| {
                    let conn = out.name.clone();
                    let label = format_output_choice_label(
                        &out.name,
                        primary_name == Some(out.name.as_str()),
                        out.enabled,
                    );
                    let selected = saved_target == Some(out.name.as_str());
                    ChoiceOption::new(label, selected, move |s, _| {
                        s.set_bar_display_output(&conn);
                    })
                })
                .collect();
            choice_menu(
                state,
                look,
                ChoiceSpec {
                    id: Cow::Borrowed("settings-bar-display-output"),
                    title: Cow::Borrowed("Target monitor"),
                    current: current_label,
                    disabled,
                    options,
                },
                menu_layer,
            )
        };

        let desc = if !disabled && target_disconnected {
            "Selected display is currently unavailable — falling back to the primary monitor until reconnected."
        } else {
            "Monitor connector that hosts the status bar in Specific mode (falls back to primary if disconnected)."
        };
        rows.push(Some(option_row(
            look,
            RowSpec::new("bar-display-output", "Target monitor", desc)
                .indented()
                .disabled(disabled),
            control,
        )));
    }

    if matches("workspaces workspace count slots number bar strip overview") {
        let count = clamp_workspace_count(state.shell_config.workspace_count);
        let ctrl = keyed_number_stepper(
            look,
            "bar-workspace-count".to_owned(),
            "Workspaces".to_owned(),
            f64::from(count),
            Range::new(
                f64::from(MIN_WORKSPACE_COUNT),
                f64::from(MAX_WORKSPACE_COUNT),
                1.0,
            ),
            "",
            false,
            |s, v, _| {
                s.set_workspace_count(v.round().max(1.0) as u32);
            },
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "bar-workspace-count",
                "Workspaces",
                "Number of workspace slots shown in the status bar and compositor workspace list (1–10). Windows on higher workspaces remain accessible.",
            )
            .overridden(count != DEFAULT_WORKSPACE_COUNT),
            ctrl,
        )));
    }

    if matches("show center clock time date") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "bar-show-clock",
                "Show center clock",
                "Display the live time and date widget in the bar's center section.",
            ),
            bar.show_clock,
            |s, on, _| {
                s.update_shell_config(|cfg| cfg.bar.show_clock = on);
            },
        )));
    }

    if matches("show focused window title app") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "bar-show-window-title",
                "Show focused window title",
                "Display the active window's title beside workspaces in the status bar.",
            ),
            bar.show_window_title,
            |s, on, _| {
                s.update_shell_config(|cfg| cfg.bar.show_window_title = on);
            },
        )));
    }

    if matches("fullscreen click passthrough pointer input") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "bar-fullscreen-passthrough",
                "Fullscreen click passthrough",
                "Forward pointer input through the bar region while a fullscreen window is active.",
            ),
            bar.fullscreen_passthrough,
            |s, on, _| {
                s.update_shell_config(|cfg| cfg.bar.fullscreen_passthrough = on);
            },
        )));
    }

    if matches("adapt display cutouts notch camera height") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "bar-display-cutouts",
                "Adapt for display cutouts",
                "Automatically adjust bar height and center alignment around display notches.",
            ),
            bar.display_cutouts_enabled,
            |s, on, _| {
                s.update_shell_config(|cfg| cfg.bar.display_cutouts_enabled = on);
            },
        )));
    }

    group_card(look, rows)
}

fn zone_builder_sections(
    state: &SettingsState,
    look: &KylverLook,
    needle: &str,
    menu_layer: &mut Vec<El>,
) -> Vec<El> {
    let kit = &look.kit;
    let c = &kit.c;
    let layout = state.effective_bar_layout();
    let active_drag = state.bar_widget_drag.active.as_ref();
    let is_any_dragging = active_drag.is_some_and(|a| a.dragging);
    let effective_target =
        active_drag.and_then(|a| a.is_effective_drop().then_some(a.drop_target?));

    let installed_widgets: Vec<(String, String)> = state
        .extensions
        .iter()
        .filter(|ext| ext.is_bar_widget)
        .map(|ext| (ext.id.clone(), ext.name.clone()))
        .collect();

    let mut cards = Vec::new();

    for zone in BarZone::ALL {
        let entries = layout.zone(zone);
        let zone_label = zone.label();
        let zone_key = zone.key();

        if !zone_visible_for_search(zone, entries, needle) {
            continue;
        }

        let target_slot_in_zone = effective_target.and_then(|t| (t.zone == zone).then_some(t.slot));
        let is_drop_zone = target_slot_in_zone.is_some();

        let mut zone_rows: Vec<El> = Vec::new();

        let add_options: Vec<ChoiceOption> = installed_widgets
            .iter()
            .filter(|(ext_id, _)| layout.contains(ext_id).is_none())
            .map(|(ext_id, ext_name)| {
                let target_id = ext_id.clone();
                ChoiceOption::new(format!("{ext_name} ({ext_id})"), false, move |s, _| {
                    let _ = s.add_widget_to_zone(zone, &target_id);
                })
            })
            .collect();

        let add_control = if installed_widgets.is_empty() {
            badge_pill(look, "No bar widgets", BadgeTone::Muted)
        } else if add_options.is_empty() {
            badge_pill(look, "All placed", BadgeTone::Muted)
        } else {
            choice_menu(
                state,
                look,
                ChoiceSpec {
                    id: Cow::Owned(format!("bar-zone-add-{zone_key}")),
                    title: Cow::Owned(format!("Add widget to {zone_label}")),
                    current: "+ Add widget".to_owned(),
                    disabled: false,
                    options: add_options,
                },
                menu_layer,
            )
        };

        let count_text = if entries.len() == 1 {
            "1 widget".to_owned()
        } else {
            format!("{} widgets", entries.len())
        };

        let header_fill = if is_drop_zone {
            kit.alpha(c.bg_accent, 0.08)
        } else {
            Color::TRANSPARENT
        };
        let header = row()
            .key(format!("bar-zone-header-{zone_key}"))
            .w_full()
            .px(18.0)
            .py(12.0)
            .gap(look.space.md)
            .items_center()
            .fill(header_fill)
            .child(
                row()
                    .grow(1.0)
                    .gap(look.space.sm)
                    .items_center()
                    .child(
                        text(zone_label.to_owned())
                            .font(row_title_font(look))
                            .color(if is_drop_zone {
                                readable_accent_ink(
                                    look,
                                    card_surface(look),
                                    header_fill,
                                    c.text_accent,
                                )
                            } else {
                                c.text_base
                            }),
                    )
                    .child(badge_pill(
                        look,
                        count_text,
                        if is_drop_zone {
                            BadgeTone::Accent
                        } else {
                            BadgeTone::Muted
                        },
                    )),
            )
            .child(add_control);
        zone_rows.push(header);

        if entries.is_empty() {
            zone_rows.push(empty_zone_drop_row(
                look,
                zone_key,
                zone_label,
                is_any_dragging,
                is_drop_zone,
            ));
        } else {
            let total = entries.len();
            for (idx, widget_id) in entries.iter().enumerate() {
                let ext_label = state
                    .extensions
                    .iter()
                    .find(|e| e.id == *widget_id)
                    .map_or_else(|| widget_id.clone(), |e| e.name.clone());
                let has_ext = state.extensions.iter().any(|e| e.id == *widget_id);
                let is_this_dragging =
                    is_any_dragging && active_drag.is_some_and(|a| a.widget_id == *widget_id);
                let show_top_indicator = target_slot_in_zone == Some(idx);
                let show_bottom_indicator = idx + 1 == total && target_slot_in_zone == Some(total);

                let move_options: Vec<ChoiceOption> = BarZone::ALL
                    .into_iter()
                    .filter(|&dest| dest != zone)
                    .map(|dest| {
                        let id_move = widget_id.clone();
                        ChoiceOption::new(dest.label(), false, move |s, _| {
                            let _ = s.move_widget_to_zone(&id_move, dest);
                        })
                    })
                    .collect();

                let move_picker = choice_menu(
                    state,
                    look,
                    ChoiceSpec {
                        id: Cow::Owned(format!("bar-zone-move-{zone_key}-{idx}")),
                        title: Cow::Owned(format!("Move {ext_label} to zone")),
                        current: "Move\u{2026}".to_owned(),
                        disabled: false,
                        options: move_options,
                    },
                    menu_layer,
                );

                let id_up = widget_id.clone();
                let up_btn = icon_button(
                    look,
                    format!("bar-zone-{zone_key}-{idx}-up"),
                    format!("Move {ext_label} up"),
                    IconName::ChevronUp,
                    idx == 0,
                    move |s, _| {
                        let _ = s.move_widget_in_zone(zone, &id_up, -1);
                    },
                );
                let id_down = widget_id.clone();
                let down_btn = icon_button(
                    look,
                    format!("bar-zone-{zone_key}-{idx}-down"),
                    format!("Move {ext_label} down"),
                    IconName::ChevronDown,
                    idx + 1 >= total,
                    move |s, _| {
                        let _ = s.move_widget_in_zone(zone, &id_down, 1);
                    },
                );
                let id_settings = widget_id.clone();
                let settings_btn = icon_button(
                    look,
                    format!("bar-zone-{zone_key}-{idx}-settings"),
                    format!("Configure {ext_label}"),
                    IconName::Settings,
                    !has_ext,
                    move |s, _| {
                        s.open_extension_settings(&id_settings);
                    },
                );
                let id_remove = widget_id.clone();
                let remove_btn = icon_button(
                    look,
                    format!("bar-zone-{zone_key}-{idx}-remove"),
                    format!("Remove {ext_label}"),
                    IconName::Trash,
                    false,
                    move |s, _| {
                        let _ = s.remove_widget_from_zone(zone, &id_remove);
                    },
                );

                let id_drag = widget_id.clone();
                let label_drag = ext_label.clone();
                let drag_handle = row()
                    .key(format!("bar-widget-drag-{widget_id}"))
                    .role("button")
                    .label(format!(
                        "Drag {ext_label} to reorder or move between bar zones"
                    ))
                    .grow(1.0)
                    .min_w(0.0)
                    .px(6.0)
                    .py(10.0)
                    .gap(10.0)
                    .items_center()
                    .radius(look.round(6.0))
                    .cursor(if is_this_dragging {
                        Cursor::Grabbing
                    } else {
                        Cursor::Grab
                    })
                    .hover(if is_any_dragging {
                        Color::TRANSPARENT
                    } else {
                        c.hover
                    })
                    .on_drag(move |s: &mut SettingsState, d: &mut Drag, tx: &mut Tx| {
                        match d.phase {
                            Phase::Down => {
                                let grab_offset =
                                    [d.start_x.clamp(12.0, 120.0), d.start_y.clamp(8.0, 28.0)];
                                let row_w = s
                                    .bar_widget_drag
                                    .row_rect(zone, &id_drag)
                                    .map_or(d.w + 48.0, |r| r[2] * 0.55);
                                s.begin_bar_widget_drag(
                                    zone,
                                    idx,
                                    id_drag.clone(),
                                    label_drag.clone(),
                                    d.window_point(),
                                    grab_offset,
                                    row_w,
                                );
                            }
                            Phase::Move => {
                                if s.bar_widget_drag.active_widget_id() != Some(id_drag.as_str()) {
                                    tx.live_only();
                                    return;
                                }
                                if !s.update_bar_widget_drag(d.window_point()) {
                                    tx.live_only();
                                }
                            }
                            Phase::Up => {
                                if s.bar_widget_drag.active_widget_id() != Some(id_drag.as_str()) {
                                    tx.live_only();
                                    return;
                                }
                                let _ = s.finish_bar_widget_drag(d.window_point(), d.cancelled());
                            }
                        }
                    })
                    .child(
                        el().key(format!("bar-widget-grip-{widget_id}"))
                            .size(18.0, 22.0)
                            .center()
                            .a11y_hidden()
                            .child(look.icon_el(
                                IconName::GripVertical,
                                15.0,
                                if is_this_dragging {
                                    c.icon_accent
                                } else {
                                    c.text_muted
                                },
                            )),
                    )
                    .child(
                        col()
                            .grow(1.0)
                            .min_w(0.0)
                            .gap(2.0)
                            .child(
                                text(ext_label)
                                    .font(body_font(look))
                                    .color(c.text_base)
                                    .truncate(),
                            )
                            .child(
                                text(widget_id.clone())
                                    .font(row_desc_font(look))
                                    .color(c.text_muted)
                                    .truncate(),
                            ),
                    );

                let id_layout = widget_id.clone();
                let mut item_row = row()
                    .key(format!("bar-zone-{zone_key}-item-{idx}-{widget_id}"))
                    .w_full()
                    .pl(12.0)
                    .pr(18.0)
                    .py(2.0)
                    .gap(8.0)
                    .items_center()
                    .fill(if is_this_dragging {
                        kit.alpha(c.bg_accent, 0.08)
                    } else {
                        Color::TRANSPARENT
                    })
                    .on_layout_tx(move |s: &mut SettingsState, rect: [f32; 4], tx: &mut Tx| {
                        if !s.record_bar_widget_row_rect(zone, &id_layout, rect) {
                            tx.live_only();
                        }
                    })
                    .child(drag_handle)
                    .child(move_picker)
                    .child(up_btn)
                    .child(down_btn)
                    .child(settings_btn)
                    .child(remove_btn);

                if is_this_dragging {
                    item_row = item_row.layer_opacity(0.45);
                }
                if show_top_indicator {
                    item_row = item_row.child(drop_insertion_indicator(look, true));
                }
                if show_bottom_indicator {
                    item_row = item_row.child(drop_insertion_indicator(look, false));
                }

                zone_rows.push(item_row);
            }
        }

        let card = bar_zone_card(look, zone, is_drop_zone, zone_rows);
        cards.push(
            col()
                .key(format!("bar-zone-slot-{zone_key}"))
                .w_full()
                .pb(12.0)
                .child(card),
        );
    }

    if !cards.is_empty() {
        let reset_row = row()
            .key("bar-layout-reset-row")
            .w_full()
            .pt(4.0)
            .justify_end()
            .child(action_button(
                look,
                "bar-layout-reset".to_owned(),
                "Reset bar layout to defaults",
                Some(IconName::Refresh),
                false,
                false,
                |s, _| s.reset_defaults(Some("bar")),
            ));
        cards.push(reset_row);
    }

    cards
}

fn bar_zone_card(look: &KylverLook, zone: BarZone, is_drop_zone: bool, rows: Vec<El>) -> El {
    let divider = panel_border(look);
    let border_color = if is_drop_zone {
        look.border_accent
    } else {
        divider
    };
    let mut card = col()
        .key(format!("bar-zone-card-{}", zone.key()))
        .w_full()
        .min_w(0.0)
        .radius(look.round(10.0))
        .fill(card_surface(look))
        .border(1.0, border_color)
        .on_layout_tx(move |s: &mut SettingsState, rect: [f32; 4], tx: &mut Tx| {
            if !s.record_bar_zone_rect(zone, rect) {
                tx.live_only();
            }
        });
    if is_drop_zone {
        card = card.outline(2.0, -2.0, look.border_accent);
    }

    for (idx, item) in rows.into_iter().enumerate() {
        let row_key = item.key_ref().map(|k| format!("card-row-{k}"));
        let wrapped = if idx > 0 {
            let mut slot = col()
                .w_full()
                .min_w(0.0)
                .border_sides([1.0, 0.0, 0.0, 0.0], divider);
            if let Some(key) = row_key {
                slot = slot.key(key);
            }
            slot.child(item)
        } else if let Some(key) = row_key {
            col().key(key).w_full().min_w(0.0).child(item)
        } else {
            item
        };
        card = card.child(wrapped);
    }
    card
}

fn empty_zone_drop_row(
    look: &KylverLook,
    zone_key: &str,
    zone_label: &str,
    is_any_dragging: bool,
    is_drop_zone: bool,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;

    // Keep an identical 56px height across idle, dragging, and hovered drop-target states so
    // starting or moving a drag never shifts lower zone cards underneath the pointer.
    if is_drop_zone {
        let fill = kit.alpha(c.bg_accent, 0.14);
        let ink = readable_accent_ink(look, card_surface(look), fill, c.text_accent);
        return row()
            .key(format!("bar-zone-empty-drop-{zone_key}"))
            .w_full()
            .h(56.0)
            .px(18.0)
            .items_center()
            .child(
                row()
                    .w_full()
                    .h(36.0)
                    .px(12.0)
                    .gap(8.0)
                    .items_center()
                    .radius(look.round(8.0))
                    .fill(fill)
                    .border(1.5, look.border_accent)
                    .child(look.icon_el(IconName::Plus, 14.0, ink))
                    .child(
                        text(format!("Drop here to place in {zone_label}"))
                            .font(small_medium_font(look))
                            .color(ink),
                    ),
            );
    }

    if is_any_dragging {
        return row()
            .key(format!("bar-zone-empty-ready-{zone_key}"))
            .w_full()
            .h(56.0)
            .px(18.0)
            .items_center()
            .child(
                row()
                    .w_full()
                    .h(36.0)
                    .px(12.0)
                    .gap(8.0)
                    .items_center()
                    .radius(look.round(8.0))
                    .fill(kit.alpha(c.bg_accent, 0.04))
                    .border(1.0, kit.alpha(look.border_accent, 0.45))
                    .child(
                        text(format!("Drop a widget here to place in {zone_label}"))
                            .font(row_desc_font(look))
                            .color(c.text_muted),
                    ),
            );
    }

    row()
        .key(format!("bar-zone-empty-{zone_key}"))
        .w_full()
        .h(56.0)
        .px(18.0)
        .items_center()
        .child(
            text("No widgets placed in this zone.")
                .font(row_desc_font(look))
                .color(c.text_muted),
        )
}

fn drop_insertion_indicator(look: &KylverLook, at_top: bool) -> El {
    let accent = look.kit.c.bg_accent;
    el().key(if at_top {
        "bar-drop-indicator-top"
    } else {
        "bar-drop-indicator-bottom"
    })
    .pin(
        Some(14.0),
        at_top.then_some(0.0),
        Some(14.0),
        (!at_top).then_some(0.0),
    )
    .h(3.0)
    .radius(1.5)
    .fill(accent)
    .a11y_hidden()
    .child(
        el().pin(Some(-3.0), Some(-2.0), None, None)
            .size(7.0, 7.0)
            .radius(3.5)
            .fill(accent)
            .a11y_hidden(),
    )
}

fn drag_ghost_overlay(look: &KylverLook, active: &ActiveBarWidgetDrag) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let ghost_w = active.ghost_width.clamp(GHOST_MIN_WIDTH, GHOST_MAX_WIDTH);
    let ghost_x = (active.pointer_window[0] - active.grab_offset[0]).max(8.0);
    let ghost_y = (active.pointer_window[1] - active.grab_offset[1]).max(8.0);

    let (status_label, status_tone) = if active.is_effective_drop()
        && let Some(target) = active.drop_target
    {
        if target.zone == active.source_zone {
            ("Reorder".to_owned(), BadgeTone::Accent)
        } else {
            (
                format!("\u{2192} {}", target.zone.label()),
                BadgeTone::Accent,
            )
        }
    } else if active.drop_target.is_some() {
        ("Same slot".to_owned(), BadgeTone::Muted)
    } else {
        ("Cancel".to_owned(), BadgeTone::Muted)
    };

    row()
        .key("bar-widget-drag-ghost")
        .absolute(ghost_x, ghost_y)
        .w(ghost_w)
        .px(12.0)
        .py(8.0)
        .gap(10.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(look.transparency.opaque(c.surface_raised))
        .border(1.5, look.border_accent)
        .shadow(6.0, 16.0, kit.alpha(c.bg_base, 0.65))
        .layer_opacity(0.94)
        .a11y_hidden()
        .child(look.icon_el(IconName::GripVertical, 15.0, c.icon_accent))
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(1.0)
                .child(
                    text(active.widget_label.clone())
                        .font(body_font(look))
                        .color(c.text_base)
                        .truncate(),
                )
                .child(
                    text(active.widget_id.clone())
                        .font(row_desc_font(look))
                        .color(c.text_muted)
                        .truncate(),
                ),
        )
        .child(badge_pill(look, status_label, status_tone))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use kylver_protocol::ipc::OutputSummary;
    use kylver_protocol::shm_ring::PanelGlassSpec;
    use kylver_shell_core::CpuPanelRuntime;
    use rune::FontSmoothing;

    use super::*;
    use crate::host::{InMemorySettingsHost, KylverSettingsHost};
    use crate::state::{SettingsPage, SettingsState};
    use crate::{APP_ID, SETTINGS_HEIGHT, SETTINGS_WIDTH, view};

    #[test]
    fn bar_display_mode_controls_update_and_persist_shell_config() {
        let host = Arc::new(InMemorySettingsHost::new());
        let trait_host: Arc<dyn KylverSettingsHost> =
            Arc::clone(&host) as Arc<dyn KylverSettingsHost>;
        let mut state = SettingsState::new(trait_host, SettingsPage::Bar);

        // Seed two connected monitors with eDP-1 as primary at (0, 0).
        state.displays.outputs = vec![
            OutputSummary {
                name: "eDP-1".to_owned(),
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
                enabled: true,
                ..OutputSummary::default()
            },
            OutputSummary {
                name: "HDMI-A-1".to_owned(),
                x: 1920,
                y: 0,
                width: 2560,
                height: 1440,
                enabled: true,
                ..OutputSummary::default()
            },
        ];

        assert_eq!(state.shell_config.bar.display_mode, BarDisplayMode::All);
        assert_eq!(state.shell_config.bar.display_output, None);

        // Switch to Primary mode.
        state.set_bar_display_mode(BarDisplayMode::Primary);
        assert_eq!(state.shell_config.bar.display_mode, BarDisplayMode::Primary);
        assert_eq!(
            host.shell_config().bar.display_mode,
            BarDisplayMode::Primary
        );

        // Switch to Specific mode with no prior connector -> auto-seeds primary connected output.
        state.set_bar_display_mode(BarDisplayMode::Output);
        assert_eq!(state.shell_config.bar.display_mode, BarDisplayMode::Output);
        assert_eq!(
            state.shell_config.bar.display_output.as_deref(),
            Some("eDP-1")
        );
        assert_eq!(
            host.shell_config().bar.display_output.as_deref(),
            Some("eDP-1")
        );

        // Select a specific external connector -> updates both display_mode and display_output.
        state.set_bar_display_output("  HDMI-A-1  ");
        assert_eq!(state.shell_config.bar.display_mode, BarDisplayMode::Output);
        assert_eq!(
            state.shell_config.bar.display_output.as_deref(),
            Some("HDMI-A-1")
        );
        assert_eq!(
            host.shell_config().bar.display_output.as_deref(),
            Some("HDMI-A-1")
        );

        // Switching to All preserves the saved output choice if the user toggles back later.
        state.set_bar_display_mode(BarDisplayMode::All);
        assert_eq!(state.shell_config.bar.display_mode, BarDisplayMode::All);
        assert_eq!(host.shell_config().bar.display_mode, BarDisplayMode::All);

        // Search keywords & connector names match and render cleanly.
        for word in ["monitors", "primary", "specific", "hdmi-a-1", "target"] {
            assert!(matches_search(&state, word), "must match `{word}`");
            state.search_query.replace_text(word.to_owned());
            let mut menu_layer = Vec::new();
            assert!(!build(&state, &mut menu_layer).is_empty());
        }
    }

    #[test]
    fn headless_cpu_panel_runtime_renders_bar_page_across_display_modes() {
        for (mode, output, with_displays) in [
            (BarDisplayMode::All, None, true),
            (BarDisplayMode::Primary, None, true),
            (BarDisplayMode::Output, Some("HDMI-A-1"), true),
            (BarDisplayMode::Output, Some("DP-9"), true),
            (BarDisplayMode::Output, Some("DP-9"), false),
        ] {
            let host = Arc::new(InMemorySettingsHost::new());
            let trait_host: Arc<dyn KylverSettingsHost> =
                Arc::clone(&host) as Arc<dyn KylverSettingsHost>;
            let mut state = SettingsState::new(trait_host, SettingsPage::Bar);
            if !with_displays {
                state.displays.outputs.clear();
            }
            state.update_shell_config(|cfg| {
                cfg.bar.display_mode = mode;
                cfg.bar.display_output = output.map(str::to_owned);
            });

            let mut rt =
                CpuPanelRuntime::new(APP_ID, state, view, (SETTINGS_WIDTH, SETTINGS_HEIGHT), 1.0)
                    .expect("create CpuPanelRuntime for Bar");
            assert_eq!(rt.font_smoothing(), FontSmoothing::Off);

            let commit = rt
                .step_frame(0.0, PanelGlassSpec::default())
                .expect("step Bar page frame")
                .expect("Bar page frame commit");
            assert!(commit.instance_count > 10);
            rt.on_frame_done(commit.slot_idx, commit.frame_seq);
        }
    }

    fn seed_drag_geometry(state: &mut SettingsState) {
        let layout = state.effective_bar_layout();
        state.bar_widget_drag.clear_geometry();
        state
            .bar_widget_drag
            .set_viewport_rect([250.0, 56.0, 710.0, 1400.0]);

        let mut y = 100.0_f32;
        for zone in BarZone::ALL {
            let entries = layout.zone(zone);
            let header_h = 44.0_f32;
            let row_h = 48.0_f32;
            let body_h = if entries.is_empty() {
                40.0
            } else {
                entries.len() as f32 * row_h
            };
            let card_h = header_h + body_h;
            state
                .bar_widget_drag
                .record_zone_rect(zone, [282.0, y, 646.0, card_h]);
            for (idx, widget_id) in entries.iter().enumerate() {
                let ry = y + header_h + idx as f32 * row_h;
                state
                    .bar_widget_drag
                    .record_row_rect(zone, widget_id, [282.0, ry, 646.0, row_h]);
            }
            y += card_h + 12.0;
        }
    }

    #[test]
    fn bar_widget_drag_intra_zone_reorders_and_ignores_noop_slots() {
        let host = Arc::new(InMemorySettingsHost::new());
        let trait_host: Arc<dyn KylverSettingsHost> =
            Arc::clone(&host) as Arc<dyn KylverSettingsHost>;
        let mut state = SettingsState::new(trait_host, SettingsPage::Bar);
        state.update_shell_config(|cfg| {
            cfg.bar.layout = Some(BarLayoutConfig {
                left: vec![
                    "kylver.workspaces".to_owned(),
                    "kylver.media".to_owned(),
                    "kylver.clock".to_owned(),
                    "kylver.power".to_owned(),
                ],
                center_begin: Vec::new(),
                center: Vec::new(),
                center_end: Vec::new(),
                right: Vec::new(),
            });
        });
        seed_drag_geometry(&mut state);

        let media_rect = state
            .bar_widget_drag
            .row_rect(BarZone::Left, "kylver.media")
            .expect("media rect");
        let start = [media_rect[0] + 40.0, media_rect[1] + 24.0];

        // 1. Sub-threshold jitter (< 4px) does not activate drag or mutate layout.
        state.begin_bar_widget_drag(
            BarZone::Left,
            1,
            "kylver.media".to_owned(),
            "Media".to_owned(),
            start,
            [20.0, 12.0],
            300.0,
        );
        assert!(state.bar_widget_drag.is_active());
        assert!(!state.bar_widget_drag.is_dragging());
        let _ = state.update_bar_widget_drag([start[0] + 2.0, start[1] + 1.0]);
        assert!(!state.bar_widget_drag.is_dragging());
        assert!(!state.finish_bar_widget_drag([start[0] + 2.0, start[1] + 1.0], false));
        assert!(!state.bar_widget_drag.is_active());

        // 2. Drop on own slot (slot 1) or immediately following slot (slot 2) is a no-op and
        //    is_effective_drop() suppresses the insertion indicator.
        state.begin_bar_widget_drag(
            BarZone::Left,
            1,
            "kylver.media".to_owned(),
            "Media".to_owned(),
            start,
            [20.0, 12.0],
            300.0,
        );
        let own_upper = [media_rect[0] + 50.0, media_rect[1] + 10.0];
        assert!(state.update_bar_widget_drag(own_upper));
        let active = state.bar_widget_drag.active.as_ref().expect("active drag");
        assert!(active.dragging);
        assert_eq!(
            active.drop_target,
            Some(BarDropTarget {
                zone: BarZone::Left,
                slot: 1,
            })
        );
        assert!(
            !active.is_effective_drop(),
            "own slot must not show misleading drop indicator"
        );
        assert!(!state.finish_bar_widget_drag(own_upper, false));
        assert_eq!(
            state.effective_bar_layout().zone(BarZone::Left),
            &[
                "kylver.workspaces".to_owned(),
                "kylver.media".to_owned(),
                "kylver.clock".to_owned(),
                "kylver.power".to_owned(),
            ]
        );

        // 3. Move earlier -> later: drag `kylver.media` (idx 1) below `kylver.clock` (idx 2).
        let clock_rect = state
            .bar_widget_drag
            .row_rect(BarZone::Left, "kylver.clock")
            .expect("clock rect");
        let after_clock = [clock_rect[0] + 40.0, clock_rect[1] + clock_rect[3] - 4.0];
        state.begin_bar_widget_drag(
            BarZone::Left,
            1,
            "kylver.media".to_owned(),
            "Media".to_owned(),
            start,
            [20.0, 12.0],
            300.0,
        );
        assert!(state.update_bar_widget_drag(after_clock));
        let active = state.bar_widget_drag.active.as_ref().expect("active drag");
        assert!(active.is_effective_drop());
        assert_eq!(
            active.drop_target,
            Some(BarDropTarget {
                zone: BarZone::Left,
                slot: 3,
            })
        );
        assert!(state.finish_bar_widget_drag(after_clock, false));
        assert_eq!(
            state.effective_bar_layout().zone(BarZone::Left),
            &[
                "kylver.workspaces".to_owned(),
                "kylver.clock".to_owned(),
                "kylver.media".to_owned(),
                "kylver.power".to_owned(),
            ]
        );
        assert_eq!(
            host.shell_config()
                .bar
                .layout
                .expect("persisted layout")
                .zone(BarZone::Left),
            state.effective_bar_layout().zone(BarZone::Left)
        );

        // 4. Move later -> earlier: drag `kylver.power` (idx 3) above `kylver.workspaces` (idx 0).
        seed_drag_geometry(&mut state);
        let power_rect = state
            .bar_widget_drag
            .row_rect(BarZone::Left, "kylver.power")
            .expect("power rect");
        let ws_rect = state
            .bar_widget_drag
            .row_rect(BarZone::Left, "kylver.workspaces")
            .expect("workspaces rect");
        let before_ws = [ws_rect[0] + 40.0, ws_rect[1] + 6.0];
        state.begin_bar_widget_drag(
            BarZone::Left,
            3,
            "kylver.power".to_owned(),
            "Power".to_owned(),
            [power_rect[0] + 40.0, power_rect[1] + 24.0],
            [20.0, 12.0],
            300.0,
        );
        assert!(state.update_bar_widget_drag(before_ws));
        assert!(state.finish_bar_widget_drag(before_ws, false));
        assert_eq!(
            state.effective_bar_layout().zone(BarZone::Left),
            &[
                "kylver.power".to_owned(),
                "kylver.workspaces".to_owned(),
                "kylver.clock".to_owned(),
                "kylver.media".to_owned(),
            ]
        );
    }

    #[test]
    fn bar_widget_drag_cross_zone_across_all_five_zones_and_empty_zone() {
        let host = Arc::new(InMemorySettingsHost::new());
        let trait_host: Arc<dyn KylverSettingsHost> =
            Arc::clone(&host) as Arc<dyn KylverSettingsHost>;
        let mut state = SettingsState::new(trait_host, SettingsPage::Bar);
        state.update_shell_config(|cfg| {
            cfg.bar.layout = Some(BarLayoutConfig {
                left: vec!["kylver.workspaces".to_owned()],
                center_begin: Vec::new(),
                center: vec!["kylver.clock".to_owned()],
                center_end: Vec::new(),
                right: vec!["kylver.tray".to_owned(), "kylver.power".to_owned()],
            });
        });

        // Walk `kylver.workspaces` across all 5 zones:
        // Left -> CenterBegin (empty) -> Center (slot 0) -> CenterEnd (empty) -> Right (slot 1) -> Left (empty).
        let tour: &[(BarZone, Option<usize>)] = &[
            (BarZone::CenterBegin, Some(0)),
            (BarZone::Center, Some(0)),
            (BarZone::CenterEnd, Some(0)),
            (BarZone::Right, Some(1)),
            (BarZone::Left, Some(0)),
        ];

        for &(dest_zone, expected_idx) in tour {
            seed_drag_geometry(&mut state);
            let src_zone = state
                .effective_bar_layout()
                .contains("kylver.workspaces")
                .expect("workspaces placed");
            let src_idx = state
                .effective_bar_layout()
                .zone(src_zone)
                .iter()
                .position(|id| id == "kylver.workspaces")
                .expect("workspaces index");
            let src_rect = state
                .bar_widget_drag
                .row_rect(src_zone, "kylver.workspaces")
                .expect("source row rect");
            let dest_card = state.bar_widget_drag.zone_rects
                [BarWidgetDragState::zone_index(dest_zone)]
            .expect("dest zone card rect");

            let drop_pt = match (dest_zone, expected_idx) {
                (BarZone::Center, Some(0)) => {
                    let clock_rect = state
                        .bar_widget_drag
                        .row_rect(BarZone::Center, "kylver.clock")
                        .expect("clock rect");
                    [clock_rect[0] + 40.0, clock_rect[1] + 6.0]
                }
                (BarZone::Right, Some(1)) => {
                    let tray_rect = state
                        .bar_widget_drag
                        .row_rect(BarZone::Right, "kylver.tray")
                        .expect("tray rect");
                    [tray_rect[0] + 40.0, tray_rect[1] + tray_rect[3] - 4.0]
                }
                _ => [dest_card[0] + 80.0, dest_card[1] + dest_card[3] * 0.5],
            };

            state.begin_bar_widget_drag(
                src_zone,
                src_idx,
                "kylver.workspaces".to_owned(),
                "Workspaces".to_owned(),
                [src_rect[0] + 30.0, src_rect[1] + 20.0],
                [16.0, 12.0],
                280.0,
            );
            assert!(state.update_bar_widget_drag(drop_pt));
            let active = state.bar_widget_drag.active.as_ref().expect("active drag");
            assert!(active.is_effective_drop());
            assert_eq!(active.drop_target.map(|t| t.zone), Some(dest_zone));

            // Headless build during active cross-zone drag produces ghost overlay cleanly.
            let mut menu_layer = Vec::new();
            let sections = build(&state, &mut menu_layer);
            assert!(!sections.is_empty());
            assert!(
                menu_layer
                    .iter()
                    .any(|el| el.key_ref() == Some("bar-widget-drag-ghost")),
                "active drag must render floating ghost overlay"
            );

            assert!(state.finish_bar_widget_drag(drop_pt, false));
            assert!(!state.bar_widget_drag.is_active());
            let persisted = host.shell_config().bar.layout.expect("persisted layout");
            assert_eq!(persisted.contains("kylver.workspaces"), Some(dest_zone));
            if let Some(idx) = expected_idx {
                assert_eq!(persisted.zone(dest_zone)[idx], "kylver.workspaces");
            }
        }
    }

    #[test]
    fn bar_widget_drag_cancels_on_escape_invalid_drop_focus_loss_and_navigation() {
        let host = Arc::new(InMemorySettingsHost::new());
        let trait_host: Arc<dyn KylverSettingsHost> =
            Arc::clone(&host) as Arc<dyn KylverSettingsHost>;
        let mut state = SettingsState::new(trait_host, SettingsPage::Bar);
        let original = state.effective_bar_layout();
        seed_drag_geometry(&mut state);

        let ws_rect = state
            .bar_widget_drag
            .row_rect(BarZone::Left, "kylver.workspaces")
            .expect("workspaces rect");
        let start = [ws_rect[0] + 24.0, ws_rect[1] + 20.0];
        let right_card = state.bar_widget_drag.zone_rects
            [BarWidgetDragState::zone_index(BarZone::Right)]
        .expect("right card");
        let valid_drop = [right_card[0] + 40.0, right_card[1] + 60.0];

        // 1. Escape cancels active drag without closing Settings or mutating layout.
        state.begin_bar_widget_drag(
            BarZone::Left,
            0,
            "kylver.workspaces".to_owned(),
            "Workspaces".to_owned(),
            start,
            [16.0, 12.0],
            280.0,
        );
        assert!(state.update_bar_widget_drag(valid_drop));
        assert!(state.bar_widget_drag.is_dragging());
        let mut tx = rune::Tx::default();
        let esc = rune::KeyEvent {
            key: rune::Key::Escape,
            mods: rune::Mods::default(),
        };
        assert!(state.handle_key(&esc, &mut tx));
        assert!(
            !state.should_close,
            "Escape must cancel drag, not close Settings"
        );
        assert!(!state.bar_widget_drag.is_active());
        assert_eq!(state.effective_bar_layout(), original);

        // 2. Invalid drop outside viewport (over left rail at x = 80.0) cancels cleanly.
        state.begin_bar_widget_drag(
            BarZone::Left,
            0,
            "kylver.workspaces".to_owned(),
            "Workspaces".to_owned(),
            start,
            [16.0, 12.0],
            280.0,
        );
        let outside_pt = [80.0, 200.0];
        assert!(state.update_bar_widget_drag(outside_pt));
        assert_eq!(
            state
                .bar_widget_drag
                .active
                .as_ref()
                .and_then(|a| a.drop_target),
            None
        );
        assert!(!state.finish_bar_widget_drag(outside_pt, false));
        assert!(!state.bar_widget_drag.is_active());
        assert_eq!(state.effective_bar_layout(), original);

        // 3. Explicit cancelled=true on finish leaves layout untouched.
        state.begin_bar_widget_drag(
            BarZone::Left,
            0,
            "kylver.workspaces".to_owned(),
            "Workspaces".to_owned(),
            start,
            [16.0, 12.0],
            280.0,
        );
        assert!(state.update_bar_widget_drag(valid_drop));
        assert!(!state.finish_bar_widget_drag(valid_drop, true));
        assert!(!state.bar_widget_drag.is_active());
        assert_eq!(state.effective_bar_layout(), original);

        // 4. Window focus loss and page navigation clear active drag state.
        state.begin_bar_widget_drag(
            BarZone::Left,
            0,
            "kylver.workspaces".to_owned(),
            "Workspaces".to_owned(),
            start,
            [16.0, 12.0],
            280.0,
        );
        state.set_window_active(false);
        assert!(!state.bar_widget_drag.is_active());
        state.set_window_active(true);

        state.begin_bar_widget_drag(
            BarZone::Left,
            0,
            "kylver.workspaces".to_owned(),
            "Workspaces".to_owned(),
            start,
            [16.0, 12.0],
            280.0,
        );
        state.navigate_to(SettingsPage::Appearance);
        assert!(!state.bar_widget_drag.is_active());
    }

    #[test]
    fn bar_widget_drag_persists_layout_to_shell_toml_on_drop() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let paths = kylver_services::ServicePaths::in_dir(tmp.path());
        let user_shell_toml = paths.shell_config.clone().expect("shell_config path");
        let host = Arc::new(crate::host::LiveSettingsHost::with_service_paths(
            paths,
            Some(tmp.path().join("config/keybinds.toml")),
            tmp.path().join("missing.sock"),
            None,
        ));
        let trait_host: Arc<dyn KylverSettingsHost> =
            Arc::clone(&host) as Arc<dyn KylverSettingsHost>;
        let mut state = SettingsState::new(trait_host, SettingsPage::Bar);
        seed_drag_geometry(&mut state);

        let clock_rect = state
            .bar_widget_drag
            .row_rect(BarZone::Center, "kylver.clock")
            .expect("clock rect");
        let left_rect = state.bar_widget_drag.zone_rects
            [BarWidgetDragState::zone_index(BarZone::Left)]
        .expect("left card");
        let drop_in_left = [left_rect[0] + 40.0, left_rect[1] + left_rect[3] - 4.0];

        state.begin_bar_widget_drag(
            BarZone::Center,
            0,
            "kylver.clock".to_owned(),
            "Clock".to_owned(),
            [clock_rect[0] + 24.0, clock_rect[1] + 20.0],
            [16.0, 12.0],
            280.0,
        );
        assert!(state.update_bar_widget_drag(drop_in_left));
        assert!(state.finish_bar_widget_drag(drop_in_left, false));

        // Verify shell.toml was atomically written on disk and reloads to the exact same layout.
        assert!(
            user_shell_toml.is_file(),
            "shell.toml must be written on drop"
        );
        let reloaded = kylver_services::ShellConfig::load_from_path(&user_shell_toml)
            .expect("reload shell.toml from disk");
        let persisted = reloaded
            .bar
            .layout
            .expect("[bar.layout] must be persisted in shell.toml");
        assert_eq!(
            persisted.zone(BarZone::Left),
            &["kylver.workspaces".to_owned(), "kylver.clock".to_owned()]
        );
        assert!(persisted.zone(BarZone::Center).is_empty());
    }
}
