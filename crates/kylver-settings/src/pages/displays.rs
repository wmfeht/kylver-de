//! Page 7: Displays & Color — multi-monitor arrangement canvas with snapping & quick alignment,
//! 15-second revert safety banner, mode/scale/rotation/mirroring controls, internal backlight &
//! external DDC/CI brightness, and Night Light color temperature & scheduling.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::rc::Rc;

use kylver_kit::{IconName, KylverLook};
use kylver_protocol::ipc::{OutputModeSummary, OutputSummary, TearingPolicy, VrrMode};
use rune::{Color, El, Tx, col, el, row, text};

use crate::controls::{
    BadgeTone, ChoiceOption, ChoiceSpec, DISABLED_OPACITY, LogicalMonitorRect, OwnedSegmentChoice,
    PickHandler, Range, RowSpec, action_button, badge_pill, card_surface, choice_menu,
    compact_font, control_border, group_card, keyed_number_stepper, keyed_slider_control,
    monitor_arrangement_canvas, option_row, readable_accent_ink, row_desc_font, row_title_font,
    section_heading, segmented_toggles, segmented_toggles_owned, small_medium_font,
    snap_monitor_position, switch_row,
};
use crate::host::NightLightSettings;
use crate::state::{DisplayRevertPending, SettingsState};

/// Searchable keywords for global settings search across the Displays & Color page.
pub const SEARCH_KEYWORDS: &str = "displays display monitors monitor arrangement position align snap left right top center resolution refresh rate hz high refresh 120hz 144hz 240hz vrr variable refresh rate adaptive sync freesync gsync scale scaling rotation transform orientation mirror duplicate tearing screen tearing async page flip vsync low latency gaming brightness backlight ddc internal external night light color temperature kelvin warm amber schedule sunset sunrise custom manual ctm";

/// Quick-pick fractional scale presets (`scale_120`, label) shown above the fine-grained scale
/// slider.
pub const SCALE_PRESETS: &[(u32, &str)] = &[
    (120, "100%"),
    (150, "125%"),
    (180, "150%"),
    (210, "175%"),
    (240, "200%"),
];

const SCALE_MIN_120: u32 = 90;
const SCALE_MAX_120: u32 = 360;
const NIGHT_LIGHT_MIN_KELVIN: u32 = 2500;
const NIGHT_LIGHT_MAX_KELVIN: u32 = 6500;
const SLIDER_PREVIEW_WIDTH: f32 = 176.0;
const HIGH_REFRESH_BADGE_THRESHOLD_MHZ: u32 = 119_500;
const MAX_INLINE_REFRESH_PILLS: usize = 5;

/// Quick alignment action relative to the primary/reference display on the arrangement canvas.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuickAlign {
    /// Place the selected monitor immediately to the left of the reference display.
    SnapLeft,
    /// Place the selected monitor immediately to the right of the reference display.
    SnapRight,
    /// Align the selected monitor's top edge with the reference display's top edge.
    AlignTop,
    /// Vertically center the selected monitor relative to the reference display.
    CenterVertically,
}

/// Scheduling mode exposed by the Night Light segmented selector.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NightLightSchedule {
    /// Always warm while Night Light is enabled (`"manual"`).
    Manual,
    /// Follow local sunset and sunrise transitions (`"auto-solar"`).
    AutoSolar,
    /// Fixed daily start and end schedule (`"schedule"`).
    Custom,
}

impl NightLightSchedule {
    /// Canonical protocol/config mode string accepted by `NightLightCommand::Set`.
    #[must_use]
    pub const fn as_mode_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::AutoSolar => "auto-solar",
            Self::Custom => "schedule",
        }
    }

    /// Parses a protocol/config Night Light mode string into a [`NightLightSchedule`].
    #[must_use]
    pub fn from_mode_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "manual" => Some(Self::Manual),
            "auto-solar" | "solar" => Some(Self::AutoSolar),
            "schedule" | "custom" => Some(Self::Custom),
            _ => None,
        }
    }

    /// Human-readable label shown in the Night Light schedule segmented control.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Manual => "Manual",
            Self::AutoSolar => "Sunset\u{2013}Sunrise",
            Self::Custom => "Custom",
        }
    }
}

/// Returns `true` if `output` is enabled and renders an independent desktop surface (not mirroring
/// another output).
#[must_use]
pub fn is_independent_output(output: &OutputSummary) -> bool {
    output.enabled
        && output
            .mirror_of
            .as_deref()
            .map(str::trim)
            .unwrap_or_default()
            .is_empty()
}

/// Returns `true` if `needle` (already lowercased) matches any setting or connected display on
/// this page.
#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    if needle.is_empty() || SEARCH_KEYWORDS.contains(needle) {
        return true;
    }
    outputs_match_needle(&state.displays.outputs, needle)
        || outputs_match_needle(&state.display_draft_outputs, needle)
}

fn outputs_match_needle(outputs: &[OutputSummary], needle: &str) -> bool {
    outputs.iter().any(|out| {
        out.name.to_ascii_lowercase().contains(needle)
            || out.make.to_ascii_lowercase().contains(needle)
            || out.model.to_ascii_lowercase().contains(needle)
            || out.description.to_ascii_lowercase().contains(needle)
    })
}

/// Formats a refresh rate in millihertz cleanly for display pills and selectors
/// (e.g. `240_000` → `"240 Hz"`, `144_000` → `"144 Hz"`, `59_940` → `"59.94 Hz"`,
/// `59_500` → `"59.5 Hz"`, returning `""` when `refresh_mhz == 0`).
#[must_use]
pub fn format_refresh_label(refresh_mhz: u32) -> String {
    if refresh_mhz == 0 {
        return String::new();
    }
    let centi_hz = (u64::from(refresh_mhz) + 5) / 10;
    let whole = centi_hz / 100;
    let frac = centi_hz % 100;
    if frac == 0 {
        format!("{whole} Hz")
    } else if frac % 10 == 0 {
        format!("{whole}.{} Hz", frac / 10)
    } else {
        format!("{whole}.{frac:02} Hz")
    }
}

/// Formats a physical display mode as `"2560 × 1440 @ 144.0 Hz"` (omitting refresh when `0`).
#[must_use]
pub fn format_mode_label(width: u32, height: u32, refresh_mhz: u32) -> String {
    if refresh_mhz == 0 {
        format!("{width} \u{00D7} {height}")
    } else {
        let hz = f64::from(refresh_mhz) / 1000.0;
        format!("{width} \u{00D7} {height} @ {hz:.1} Hz")
    }
}

/// Collects deduplicated display modes sorted descending by pixel area and refresh rate, always
/// preserving `output`'s active mode even if `available_modes` is empty.
#[must_use]
pub fn collect_sorted_modes(output: &OutputSummary) -> Vec<OutputModeSummary> {
    let mut seen = BTreeSet::new();
    let mut modes = Vec::with_capacity(output.available_modes.len() + 1);

    for mode in &output.available_modes {
        if mode.width > 0
            && mode.height > 0
            && seen.insert((mode.width, mode.height, mode.refresh_mhz))
        {
            modes.push(mode.clone());
        }
    }

    if output.width > 0
        && output.height > 0
        && seen.insert((output.width, output.height, output.refresh_mhz))
    {
        modes.push(OutputModeSummary {
            width: output.width,
            height: output.height,
            refresh_mhz: output.refresh_mhz,
        });
    }

    modes.sort_by(|a, b| {
        let area_a = u64::from(a.width) * u64::from(a.height);
        let area_b = u64::from(b.width) * u64::from(b.height);
        area_b
            .cmp(&area_a)
            .then_with(|| b.width.cmp(&a.width))
            .then_with(|| b.height.cmp(&a.height))
            .then_with(|| b.refresh_mhz.cmp(&a.refresh_mhz))
    });

    modes
}

/// Collects deduplicated non-zero refresh rates (in millihertz) supported by `output` at the
/// requested physical resolution `(width, height)`, sorted descending (highest Hz first).
#[must_use]
pub fn collect_refresh_rates_for_resolution(
    output: &OutputSummary,
    width: u32,
    height: u32,
) -> Vec<u32> {
    collect_sorted_modes(output)
        .into_iter()
        .filter(|m| m.width == width && m.height == height && m.refresh_mhz > 0)
        .map(|m| m.refresh_mhz)
        .collect()
}

/// Converts a 1/120th fractional scale numerator (e.g. `150` → `1.25×`) to a floating-point
/// scale multiplier.
#[must_use]
pub fn scale_120_to_factor(scale_120: u32) -> f64 {
    f64::from(scale_120.max(1)) / 120.0
}

/// Converts a UI scale multiplier (`0.75..=3.00×`) into a clamped `scale_120` numerator
/// (`90..=360`).
#[must_use]
pub fn factor_to_scale_120(factor: f64) -> u32 {
    if !factor.is_finite() {
        return 120;
    }
    ((factor.clamp(0.75, 3.0) * 120.0).round() as u32).clamp(SCALE_MIN_120, SCALE_MAX_120)
}

/// Toggles Night Light on or off while preserving a configured schedule/solar mode cleanly.
#[must_use]
pub fn toggle_night_light(current: &NightLightSettings, enabled: bool) -> NightLightSettings {
    let mut next = current.clone();
    next.enabled = enabled;
    if enabled {
        if NightLightSchedule::from_mode_str(&next.mode).is_none() {
            next.mode = NightLightSchedule::Manual.as_mode_str().to_owned();
        }
    } else if matches!(
        next.mode.trim().to_ascii_lowercase().as_str(),
        "" | "manual" | "off"
    ) {
        next.mode = "off".to_owned();
    }
    next
}

/// Approximates a blackbody color swatch in linear [`rune::Color`] space for a Kelvin color
/// temperature (`2500 K` warm amber → `4500 K` soft neutral → `6500 K` daylight white).
///
/// Red stays saturated (`1.0`) while green and blue increase monotonically across
/// `2500..=6500 K`, with all channels guaranteed finite in `[0.0, 1.0]`.
#[must_use]
pub fn kelvin_to_rune_color(kelvin: u32) -> Color {
    let k = f64::from(kelvin.clamp(1700, 6600));
    let t = k / 100.0;

    let r_srgb = 1.0_f32;
    let g_srgb = ((99.470_802_586_1 * t.ln() - 161.119_568_166_1) / 255.0).clamp(0.0, 1.0) as f32;
    let b_srgb = if t <= 19.0 {
        0.0_f32
    } else {
        ((138.517_731_223_1 * (t - 10.0).ln() - 305.044_792_730_7) / 255.0).clamp(0.0, 1.0) as f32
    };

    Color {
        r: rune::color::srgb_decode(r_srgb),
        g: rune::color::srgb_decode(g_srgb),
        b: rune::color::srgb_decode(b_srgb),
        a: 1.0,
    }
}

fn rects_overlap_logical(a: &LogicalMonitorRect, b: &LogicalMonitorRect) -> bool {
    let ax0 = i64::from(a.x);
    let ay0 = i64::from(a.y);
    let ax1 = ax0 + i64::from(a.width.max(1));
    let ay1 = ay0 + i64::from(a.height.max(1));

    let bx0 = i64::from(b.x);
    let by0 = i64::from(b.y);
    let bx1 = bx0 + i64::from(b.width.max(1));
    let by1 = by0 + i64::from(b.height.max(1));

    ax0 < bx1 && ax1 > bx0 && ay0 < by1 && ay1 > by0
}

fn candidate_overlaps_peers(
    x: i32,
    y: i32,
    selected: &LogicalMonitorRect,
    peers: &[LogicalMonitorRect],
) -> bool {
    let probe = LogicalMonitorRect {
        x,
        y,
        ..selected.clone()
    };
    peers.iter().any(|peer| rects_overlap_logical(&probe, peer))
}

/// Computes a non-overlapping logical `(x, y)` coordinate for `selected_name` using a
/// [`QuickAlign`] operation relative to the primary/reference display in `outputs`.
#[must_use]
pub fn compute_quick_align(
    outputs: &[OutputSummary],
    selected_name: &str,
    align: QuickAlign,
) -> Option<(i32, i32)> {
    let selected_out = outputs.iter().find(|o| o.name == selected_name)?;
    let peers_out: Vec<&OutputSummary> =
        outputs.iter().filter(|o| o.name != selected_name).collect();
    if peers_out.is_empty() {
        return None;
    }

    let anchor_out = peers_out
        .iter()
        .copied()
        .find(|o| o.focused && is_independent_output(o))
        .or_else(|| peers_out.iter().copied().find(|o| is_independent_output(o)))
        .unwrap_or(peers_out[0]);

    let sel = LogicalMonitorRect::from_output(selected_out);
    let anchor = LogicalMonitorRect::from_output(anchor_out);
    let peers: Vec<LogicalMonitorRect> = peers_out
        .iter()
        .map(|o| LogicalMonitorRect::from_output(o))
        .collect();

    let min_peer_x = peers.iter().map(|p| p.x).min().unwrap_or(anchor.x);
    let max_peer_right = peers
        .iter()
        .map(|p| p.x.saturating_add(p.width))
        .max()
        .unwrap_or(anchor.x.saturating_add(anchor.width));

    let vertically_overlapping_anchor = i64::from(sel.y)
        < i64::from(anchor.y) + i64::from(anchor.height)
        && i64::from(sel.y) + i64::from(sel.height) > i64::from(anchor.y);

    let (desired_x, desired_y) = match align {
        QuickAlign::SnapLeft => {
            let ty = if vertically_overlapping_anchor {
                sel.y
            } else {
                anchor.y
            };
            let tx = anchor.x.saturating_sub(sel.width);
            if !candidate_overlaps_peers(tx, ty, &sel, &peers) {
                return Some((tx, ty));
            }
            let outer_x = min_peer_x.saturating_sub(sel.width);
            if !candidate_overlaps_peers(outer_x, ty, &sel, &peers) {
                return Some((outer_x, ty));
            }
            (outer_x, anchor.y)
        }
        QuickAlign::SnapRight => {
            let ty = if vertically_overlapping_anchor {
                sel.y
            } else {
                anchor.y
            };
            let tx = anchor.x.saturating_add(anchor.width);
            if !candidate_overlaps_peers(tx, ty, &sel, &peers) {
                return Some((tx, ty));
            }
            if !candidate_overlaps_peers(max_peer_right, ty, &sel, &peers) {
                return Some((max_peer_right, ty));
            }
            (max_peer_right, anchor.y)
        }
        QuickAlign::AlignTop => {
            let ty = anchor.y;
            if !candidate_overlaps_peers(sel.x, ty, &sel, &peers) {
                return Some((sel.x, ty));
            }
            let right_x = anchor.x.saturating_add(anchor.width);
            let left_x = anchor.x.saturating_sub(sel.width);
            let preferred_order = if sel.x >= anchor.x {
                [
                    right_x,
                    left_x,
                    max_peer_right,
                    min_peer_x.saturating_sub(sel.width),
                ]
            } else {
                [
                    left_x,
                    right_x,
                    min_peer_x.saturating_sub(sel.width),
                    max_peer_right,
                ]
            };
            for cx in preferred_order {
                if !candidate_overlaps_peers(cx, ty, &sel, &peers) {
                    return Some((cx, ty));
                }
            }
            (sel.x, ty)
        }
        QuickAlign::CenterVertically => {
            let delta = (i64::from(anchor.height) - i64::from(sel.height)) / 2;
            let ty = (i64::from(anchor.y) + delta).clamp(i64::from(i32::MIN), i64::from(i32::MAX))
                as i32;
            if !candidate_overlaps_peers(sel.x, ty, &sel, &peers) {
                return Some((sel.x, ty));
            }
            let right_x = anchor.x.saturating_add(anchor.width);
            let left_x = anchor.x.saturating_sub(sel.width);
            let preferred_order = if sel.x >= anchor.x {
                [
                    right_x,
                    left_x,
                    max_peer_right,
                    min_peer_x.saturating_sub(sel.width),
                ]
            } else {
                [
                    left_x,
                    right_x,
                    min_peer_x.saturating_sub(sel.width),
                    max_peer_right,
                ]
            };
            for cx in preferred_order {
                if !candidate_overlaps_peers(cx, ty, &sel, &peers) {
                    return Some((cx, ty));
                }
            }
            (sel.x, ty)
        }
    };

    let candidate = LogicalMonitorRect {
        x: desired_x,
        y: desired_y,
        ..sel
    };
    Some(snap_monitor_position(&candidate, &peers))
}

/// Builds all visible Displays & Color page sections filtered by `state.search_query`.
#[must_use]
pub fn build(state: &SettingsState, menu_layer: &mut Vec<El>) -> Vec<El> {
    let look = &state.look;
    let needle = state.search_query.text.trim().to_ascii_lowercase();
    let mut out = Vec::new();

    if let Some(pending) = &state.display_revert_pending {
        out.push(revert_safety_banner(look, pending));
    }

    if !matches_search(state, &needle) {
        return out;
    }

    let output_hit = !needle.is_empty()
        && (outputs_match_needle(&state.displays.outputs, &needle)
            || outputs_match_needle(&state.display_draft_outputs, &needle));
    let matches = |keywords: &str| needle.is_empty() || keywords.contains(&needle);
    let matches_display = |keywords: &str| matches(keywords) || output_hit;

    let selected = state
        .selected_display_draft()
        .or_else(|| state.display_draft_outputs.first());

    let mut first = true;
    let mut rendered_draft_actions = false;

    // ── ARRANGEMENT ───────────────────────────────────────────────────────────
    if let Some(card) = arrangement_section(state, look, selected, &matches_display) {
        out.push(section_heading(look, "ARRANGEMENT", first));
        first = false;
        out.push(card);
    }

    // ── SELECTED DISPLAY ──────────────────────────────────────────────────────
    if let Some(sel) = selected
        && let Some(card) = selected_display_section(state, look, sel, &matches_display, menu_layer)
    {
        let heading = format!("SELECTED DISPLAY ({})", sel.name);
        out.push(section_heading(look, &heading, first));
        first = false;
        out.push(card);
        rendered_draft_actions = true;
    }

    if !rendered_draft_actions
        && state.display_draft_has_changes()
        && let Some(card) = group_card(look, vec![Some(draft_actions_footer(look, true))])
    {
        out.push(
            col()
                .w_full()
                .pt(if first { 0.0 } else { 12.0 })
                .child(card),
        );
        first = false;
    }

    // ── BRIGHTNESS ────────────────────────────────────────────────────────────
    if let Some(card) = brightness_section(state, look, selected, &matches_display) {
        out.push(section_heading(look, "BRIGHTNESS", first));
        first = false;
        out.push(card);
    }

    // ── NIGHT LIGHT & COLOR TEMPERATURE ───────────────────────────────────────
    if let Some(card) = night_light_section(state, look, &matches) {
        out.push(section_heading(
            look,
            "NIGHT LIGHT & COLOR TEMPERATURE",
            first,
        ));
        out.push(card);
    }

    out
}

fn revert_safety_banner(look: &KylverLook, pending: &DisplayRevertPending) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let fill = kit.alpha(c.bg_accent, 0.14);
    let border = kit.alpha(c.bg_accent, 0.55);
    let ink = readable_accent_ink(look, card_surface(look), fill, c.text_accent);

    let title = format!(
        "Keep these display settings? Reverting in {}s\u{2026}",
        pending.remaining_secs
    );

    row()
        .key("displays-revert-safety-banner")
        .role("alert")
        .label(title.clone())
        .w_full()
        .mb(16.0)
        .px(16.0)
        .py(12.0)
        .gap(14.0)
        .items_center()
        .radius(look.round(10.0))
        .fill(fill)
        .border(1.0, border)
        .child(look.icon_el(IconName::Warning, 18.0, ink))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(2.0)
                .child(text(title).font(row_title_font(look)).color(ink).wrap())
                .child(
                    text("Confirm to keep the applied configuration, or revert immediately.")
                        .font(row_desc_font(look))
                        .color(c.text_muted)
                        .wrap(),
                ),
        )
        .child(
            row()
                .gap(8.0)
                .items_center()
                .child(action_button(
                    look,
                    "displays-revert-keep".to_owned(),
                    "Keep Changes",
                    Some(IconName::Check),
                    true,
                    false,
                    |s, _| s.keep_display_changes(),
                ))
                .child(action_button(
                    look,
                    "displays-revert-now".to_owned(),
                    "Revert Now",
                    Some(IconName::Refresh),
                    false,
                    false,
                    |s, _| s.revert_display_changes(),
                )),
        )
}

fn arrangement_section(
    state: &SettingsState,
    look: &KylverLook,
    selected: Option<&OutputSummary>,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let mut rows = Vec::new();
    let outputs = &state.display_draft_outputs;

    if matches("displays display monitors monitor arrangement canvas drag snap layout") {
        if outputs.is_empty() {
            let empty_canvas = monitor_arrangement_canvas(
                state,
                look,
                outputs,
                None,
                |_, _, _| {},
                |_, _, _, _, _| {},
            );
            let empty_row = col()
                .key("displays-arrangement-empty-wrapper")
                .w_full()
                .px(18.0)
                .py(16.0)
                .gap(12.0)
                .child(empty_canvas)
                .child(
                    row()
                        .w_full()
                        .gap(12.0)
                        .items_center()
                        .child(
                            text("No connected displays were reported by the compositor.")
                                .font(row_desc_font(look))
                                .color(look.kit.c.text_muted)
                                .grow(1.0)
                                .wrap(),
                        )
                        .child(action_button(
                            look,
                            "displays-refresh-empty".to_owned(),
                            "Refresh Displays",
                            Some(IconName::Refresh),
                            false,
                            false,
                            |s, _| s.refresh_displays(),
                        )),
                );
            rows.push(Some(empty_row));
        } else {
            let selected_name = selected.map(|o| o.name.as_str());
            let canvas = monitor_arrangement_canvas(
                state,
                look,
                outputs,
                selected_name,
                |s, connector, _| {
                    s.select_display(&connector);
                },
                |s, connector, target_x, target_y, _| {
                    let snapped = {
                        let Some(target) =
                            s.display_draft_outputs.iter().find(|o| o.name == connector)
                        else {
                            return;
                        };
                        let mut dragged = LogicalMonitorRect::from_output(target);
                        dragged.x = target_x;
                        dragged.y = target_y;
                        let peers: Vec<LogicalMonitorRect> = s
                            .display_draft_outputs
                            .iter()
                            .filter(|o| o.name != connector)
                            .map(LogicalMonitorRect::from_output)
                            .collect();
                        snap_monitor_position(&dragged, &peers)
                    };
                    s.update_display_draft(&connector, |out| {
                        out.x = snapped.0;
                        out.y = snapped.1;
                    });
                },
            );

            let caption = selected.map_or_else(
                || "Select a monitor tile to edit its geometry and display mode.".to_owned(),
                |sel| {
                    let rect = LogicalMonitorRect::from_output(sel);
                    format!(
                        "{} \u{00B7} {}\u{00D7}{} logical at ({}, {}) \u{00B7} Drag monitors to arrange or use keyboard controls below.",
                        sel.name, rect.width, rect.height, rect.x, rect.y
                    )
                },
            );

            rows.push(Some(
                col()
                    .key("displays-arrangement-canvas-row")
                    .w_full()
                    .px(18.0)
                    .py(16.0)
                    .gap(10.0)
                    .child(canvas)
                    .child(
                        text(caption)
                            .font(row_desc_font(look))
                            .color(look.kit.c.text_muted)
                            .wrap(),
                    ),
            ));
        }
    }

    if let Some(sel) = selected {
        if outputs.len() >= 2
            && matches("displays arrangement quick align snap left right top center vertically")
        {
            let conn = sel.name.clone();
            let make_align_btn = |key: &str, label: &str, align: QuickAlign| {
                let target_conn = conn.clone();
                action_button(
                    look,
                    format!("displays-align-{key}"),
                    label,
                    None,
                    false,
                    false,
                    move |s, _| {
                        if let Some((nx, ny)) =
                            compute_quick_align(&s.display_draft_outputs, &target_conn, align)
                        {
                            s.update_display_draft(&target_conn, |out| {
                                out.x = nx;
                                out.y = ny;
                            });
                        }
                    },
                )
            };

            let toolbar = col()
                .key("displays-quick-align-row")
                .w_full()
                .px(18.0)
                .py(14.0)
                .gap(10.0)
                .child(
                    col()
                        .gap(2.0)
                        .child(
                            text("Quick alignment")
                                .font(row_title_font(look))
                                .color(look.kit.c.text_base),
                        )
                        .child(
                            text("Snap the selected display beside or aligned with the primary monitor without overlap.")
                                .font(row_desc_font(look))
                                .color(look.kit.c.text_muted)
                                .wrap(),
                        ),
                )
                .child(
                    row()
                        .gap(8.0)
                        .items_center()
                        .child(make_align_btn("snap-left", "Snap Left", QuickAlign::SnapLeft))
                        .child(make_align_btn("snap-right", "Snap Right", QuickAlign::SnapRight))
                        .child(make_align_btn("align-top", "Align Top", QuickAlign::AlignTop))
                        .child(make_align_btn(
                            "center-vertically",
                            "Center Vertically",
                            QuickAlign::CenterVertically,
                        )),
                );
            rows.push(Some(toolbar));
        }

        if matches("displays arrangement position x y horizontal vertical coordinates keyboard") {
            let conn_x = sel.name.clone();
            let x_stepper = keyed_number_stepper(
                look,
                format!("displays-pos-x-{}", sel.name),
                format!("{} X position", sel.name),
                f64::from(sel.x),
                Range::new(-16_384.0, 16_384.0, 10.0).page(100.0),
                "px",
                false,
                move |s, val, _| {
                    let nx = val.round() as i32;
                    s.update_display_draft(&conn_x, |out| out.x = nx);
                },
            );
            rows.push(Some(option_row(
                look,
                RowSpec::new(
                    "displays-position-x",
                    "Horizontal position (X)",
                    "Logical X offset of the selected monitor in the multi-monitor desktop.",
                ),
                x_stepper,
            )));

            let conn_y = sel.name.clone();
            let y_stepper = keyed_number_stepper(
                look,
                format!("displays-pos-y-{}", sel.name),
                format!("{} Y position", sel.name),
                f64::from(sel.y),
                Range::new(-16_384.0, 16_384.0, 10.0).page(100.0),
                "px",
                false,
                move |s, val, _| {
                    let ny = val.round() as i32;
                    s.update_display_draft(&conn_y, |out| out.y = ny);
                },
            );
            rows.push(Some(option_row(
                look,
                RowSpec::new(
                    "displays-position-y",
                    "Vertical position (Y)",
                    "Logical Y offset of the selected monitor in the multi-monitor desktop.",
                ),
                y_stepper,
            )));
        }
    }

    group_card(look, rows)
}

fn selected_display_section(
    state: &SettingsState,
    look: &KylverLook,
    selected: &OutputSummary,
    matches: &impl Fn(&str) -> bool,
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    let mut rows = Vec::new();
    let outputs = &state.display_draft_outputs;
    let independent_count = outputs.iter().filter(|o| is_independent_output(o)).count();
    let is_sole_independent = is_independent_output(selected) && independent_count <= 1;
    let has_mirror_dependents = outputs
        .iter()
        .any(|o| o.name != selected.name && o.mirror_of.as_deref() == Some(selected.name.as_str()));

    if matches("displays display monitor selected internal external connector description enable") {
        let subtitle = if !selected.description.trim().is_empty() {
            selected.description.clone()
        } else {
            let parts: Vec<&str> = [selected.make.trim(), selected.model.trim()]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect();
            if parts.is_empty() {
                "Connected display output".to_owned()
            } else {
                parts.join(" ")
            }
        };

        let mut badges = row().gap(6.0).items_center().child(badge_pill(
            look,
            if selected.internal {
                "Internal"
            } else {
                "External"
            },
            if selected.internal {
                BadgeTone::Accent
            } else {
                BadgeTone::Muted
            },
        ));
        if selected.focused {
            badges = badges.child(badge_pill(look, "Focused", BadgeTone::Accent));
        }
        if selected.enabled && selected.refresh_mhz > 0 {
            let hz_tone = if selected.refresh_mhz >= HIGH_REFRESH_BADGE_THRESHOLD_MHZ {
                BadgeTone::Accent
            } else {
                BadgeTone::Muted
            };
            badges = badges.child(badge_pill(
                look,
                format_refresh_label(selected.refresh_mhz),
                hz_tone,
            ));
        }
        if selected.enabled && selected.vrr_capable && selected.vrr_active {
            badges = badges.child(badge_pill(look, "VRR Active", BadgeTone::Accent));
        }
        if !selected.enabled {
            badges = badges.child(badge_pill(look, "Disabled", BadgeTone::Danger));
        } else if let Some(target) = selected
            .mirror_of
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            badges = badges.child(badge_pill(
                look,
                format!("Mirror of {target}"),
                BadgeTone::Accent,
            ));
        } else if selected.async_flip_capable && selected.tearing != TearingPolicy::Off {
            badges = badges.child(badge_pill(
                look,
                format!("Tearing: {}", selected.tearing.label()),
                BadgeTone::Accent,
            ));
        }

        let mut header = col()
            .key(format!("displays-selected-header-{}", selected.name))
            .w_full()
            .px(18.0)
            .py(14.0)
            .gap(10.0)
            .child(
                row()
                    .w_full()
                    .gap(12.0)
                    .items_center()
                    .child(look.icon_el(IconName::Monitor, 16.0, look.kit.c.icon_accent))
                    .child(
                        col()
                            .grow(1.0)
                            .shrink()
                            .min_w(0.0)
                            .gap(2.0)
                            .child(
                                text(selected.name.clone())
                                    .font(row_title_font(look))
                                    .color(look.kit.c.text_base)
                                    .truncate(),
                            )
                            .child(
                                text(subtitle)
                                    .font(row_desc_font(look))
                                    .color(look.kit.c.text_muted)
                                    .wrap(),
                            ),
                    )
                    .child(badges),
            );

        if outputs.len() >= 2 {
            let selector_choices: Vec<OwnedSegmentChoice> = outputs
                .iter()
                .map(|out| {
                    let name = out.name.clone();
                    let active = out.name == selected.name;
                    (
                        out.name.clone(),
                        active,
                        Rc::new(move |s: &mut SettingsState, _: &mut Tx| {
                            s.select_display(&name);
                        }) as PickHandler,
                    )
                })
                .collect();
            header = header.child(segmented_toggles_owned(
                look,
                "displays-selector-pills",
                selector_choices,
            ));
        }

        rows.push(Some(header));
    }

    if matches("displays display monitor enable disable power active") {
        let conn = selected.name.clone();
        let desc = if is_sole_independent {
            "At least one independent display must remain enabled."
        } else {
            "Enable or disable output signal on this display connector."
        };
        rows.push(Some(switch_row(
            look,
            RowSpec::new("displays-enable", "Enable display", desc).disabled(is_sole_independent),
            selected.enabled,
            move |s, on, _| {
                if !on {
                    let indep = s
                        .display_draft_outputs
                        .iter()
                        .filter(|o| is_independent_output(o))
                        .count();
                    let sel_indep = s
                        .display_draft_outputs
                        .iter()
                        .find(|o| o.name == conn)
                        .is_some_and(is_independent_output);
                    if sel_indep && indep <= 1 {
                        return;
                    }
                    for other in &mut s.display_draft_outputs {
                        if other.mirror_of.as_deref() == Some(conn.as_str()) {
                            other.mirror_of = None;
                        }
                    }
                }
                s.update_display_draft(&conn, |out| {
                    out.enabled = on;
                    if !on {
                        out.mirror_of = None;
                    }
                });
            },
        )));
    }

    if matches(
        "displays display monitor resolution refresh rate hz mode high refresh 120hz 144hz 240hz",
    ) {
        let modes = collect_sorted_modes(selected);
        let current_label =
            format_mode_label(selected.width, selected.height, selected.refresh_mhz);
        let conn = selected.name.clone();
        let options: Vec<ChoiceOption> = modes
            .into_iter()
            .map(|mode| {
                let is_cur = mode.width == selected.width
                    && mode.height == selected.height
                    && mode.refresh_mhz == selected.refresh_mhz;
                let target_conn = conn.clone();
                let w = mode.width;
                let h = mode.height;
                let r = mode.refresh_mhz;
                ChoiceOption::new(format_mode_label(w, h, r), is_cur, move |s, _| {
                    s.update_display_draft(&target_conn, |out| {
                        out.width = w;
                        out.height = h;
                        out.refresh_mhz = r;
                    });
                })
            })
            .collect();

        let disabled = !selected.enabled || options.is_empty();
        let picker = choice_menu(
            state,
            look,
            ChoiceSpec {
                id: Cow::Owned(format!("displays-mode-{}", selected.name)),
                title: Cow::Borrowed("Resolution & refresh rate"),
                current: current_label,
                disabled,
                options,
            },
            menu_layer,
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "displays-mode",
                "Resolution & refresh rate",
                "Physical pixel mode and vertical refresh rate advertised by this panel.",
            )
            .disabled(!selected.enabled),
            picker,
        )));

        let refresh_rates =
            collect_refresh_rates_for_resolution(selected, selected.width, selected.height);
        if !refresh_rates.is_empty() {
            let disabled_refresh = !selected.enabled;
            let refresh_control = if refresh_rates.len() == 1 {
                badge_pill(
                    look,
                    format_refresh_label(refresh_rates[0]),
                    BadgeTone::Muted,
                )
            } else if refresh_rates.len() <= MAX_INLINE_REFRESH_PILLS {
                if disabled_refresh {
                    let labels: Vec<String> = refresh_rates
                        .iter()
                        .map(|&r| format_refresh_label(r))
                        .collect();
                    let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
                    let active_idx = refresh_rates
                        .iter()
                        .position(|&r| r == selected.refresh_mhz);
                    disabled_segmented_preview(look, &label_refs, active_idx)
                } else {
                    let choices: Vec<OwnedSegmentChoice> = refresh_rates
                        .iter()
                        .map(|&r| {
                            let target_conn = selected.name.clone();
                            (
                                format_refresh_label(r),
                                selected.refresh_mhz == r,
                                Rc::new(move |s: &mut SettingsState, _: &mut Tx| {
                                    s.update_display_draft(&target_conn, |out| {
                                        out.refresh_mhz = r;
                                    });
                                }) as PickHandler,
                            )
                        })
                        .collect();
                    segmented_toggles_owned(
                        look,
                        &format!("displays-refresh-rate-{}", selected.name),
                        choices,
                    )
                }
            } else {
                let current_hz = format_refresh_label(selected.refresh_mhz);
                let rate_options: Vec<ChoiceOption> = refresh_rates
                    .iter()
                    .map(|&r| {
                        let target_conn = selected.name.clone();
                        ChoiceOption::new(
                            format_refresh_label(r),
                            selected.refresh_mhz == r,
                            move |s, _| {
                                s.update_display_draft(&target_conn, |out| {
                                    out.refresh_mhz = r;
                                });
                            },
                        )
                    })
                    .collect();
                choice_menu(
                    state,
                    look,
                    ChoiceSpec {
                        id: Cow::Owned(format!("displays-refresh-rate-{}", selected.name)),
                        title: Cow::Borrowed("Refresh rate"),
                        current: current_hz,
                        disabled: disabled_refresh,
                        options: rate_options,
                    },
                    menu_layer,
                )
            };

            let desc = format!(
                "Native refresh rates available at {} \u{00D7} {} (highest refresh rate preferred by default).",
                selected.width, selected.height
            );
            rows.push(Some(option_row(
                look,
                RowSpec::new("displays-refresh-rate", "Refresh rate", &desc)
                    .indented()
                    .disabled(disabled_refresh),
                refresh_control,
            )));
        }
    }

    if matches("displays display monitor vrr variable refresh rate adaptive sync freesync gsync") {
        let vrr_modes = [VrrMode::Off, VrrMode::FullscreenOnly, VrrMode::On];
        let vrr_labels = [
            VrrMode::Off.label(),
            VrrMode::FullscreenOnly.label(),
            VrrMode::On.label(),
        ];
        let disabled = !selected.enabled || !selected.vrr_capable;
        let desc = if !selected.vrr_capable {
            "This display or graphics driver does not report Variable Refresh Rate (VRR) capability."
        } else if !selected.enabled {
            "Enable this display to configure Adaptive Sync (VRR)."
        } else if selected.vrr_active {
            "Synchronize panel refresh rate dynamically with frame delivery (VRR currently active)."
        } else {
            "Synchronize panel refresh rate dynamically with frame delivery to eliminate judder without tearing."
        };
        let control = if !selected.vrr_capable {
            badge_pill(look, "Unsupported", BadgeTone::Muted)
        } else if disabled {
            let active_idx = vrr_modes.iter().position(|&m| m == selected.vrr);
            disabled_segmented_preview(look, &vrr_labels, active_idx)
        } else {
            let conn = selected.name.clone();
            let choices: Vec<OwnedSegmentChoice> = vrr_modes
                .iter()
                .zip(vrr_labels)
                .map(|(&mode, label)| {
                    let target_conn = conn.clone();
                    (
                        label.to_owned(),
                        selected.vrr == mode,
                        Rc::new(move |s: &mut SettingsState, _: &mut Tx| {
                            s.update_display_draft(&target_conn, |out| out.vrr = mode);
                        }) as PickHandler,
                    )
                })
                .collect();
            segmented_toggles_owned(look, &format!("displays-vrr-{}", selected.name), choices)
        };

        rows.push(Some(option_row(
            look,
            RowSpec::new("displays-vrr", "Adaptive Sync (VRR)", desc).disabled(disabled),
            control,
        )));
    }

    if matches("displays display monitor scale scaling hidpi dpi fractional percent") {
        let disabled = !selected.enabled;
        let conn_presets = selected.name.clone();
        let preset_control = if disabled {
            let labels: Vec<&str> = SCALE_PRESETS.iter().map(|&(_, label)| label).collect();
            let active_idx = SCALE_PRESETS
                .iter()
                .position(|&(s120, _)| s120 == selected.scale_120);
            disabled_segmented_preview(look, &labels, active_idx)
        } else {
            let choices: Vec<OwnedSegmentChoice> = SCALE_PRESETS
                .iter()
                .map(|&(s120, label)| {
                    let target_conn = conn_presets.clone();
                    (
                        label.to_owned(),
                        selected.scale_120 == s120,
                        Rc::new(move |s: &mut SettingsState, _: &mut Tx| {
                            s.update_display_draft(&target_conn, |out| out.scale_120 = s120);
                        }) as PickHandler,
                    )
                })
                .collect();
            segmented_toggles_owned(
                look,
                &format!("displays-scale-presets-{}", selected.name),
                choices,
            )
        };

        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "displays-scale-presets",
                "Display scale",
                "Quick fractional UI scaling presets (100%–200%).",
            )
            .disabled(disabled),
            preset_control,
        )));

        let scale_range = Range::new(0.75, 3.0, 0.05).page(0.25);
        let current_factor = scale_120_to_factor(selected.scale_120);
        let conn_slider = selected.name.clone();
        let fine_slider = if disabled {
            disabled_slider_preview(look, current_factor, scale_range, "\u{00D7}")
        } else {
            keyed_slider_control(
                state,
                look,
                format!("displays-scale-fine-{}", selected.name),
                format!("{} fine scale", selected.name),
                current_factor,
                scale_range,
                "\u{00D7}",
                move |s, factor, _| {
                    let s120 = factor_to_scale_120(factor);
                    s.update_display_draft(&conn_slider, |out| out.scale_120 = s120);
                },
            )
        };

        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "displays-scale-fine",
                "Fine scale",
                "Fine-grained fractional scale factor (0.75\u{00D7}–3.00\u{00D7}, step 0.05\u{00D7}, 1.00\u{00D7} native).",
            )
            .indented()
            .disabled(disabled),
            fine_slider,
        )));
    }

    if matches("displays display monitor rotation transform orientation portrait landscape degrees")
    {
        let disabled = !selected.enabled;
        let current_t = selected.transform % 4;
        let conn = selected.name.clone();
        let rot_labels = ["0\u{00B0}", "90\u{00B0}", "180\u{00B0}", "270\u{00B0}"];
        let control = if disabled {
            disabled_segmented_preview(look, &rot_labels, Some(usize::from(current_t)))
        } else {
            let choices: Vec<OwnedSegmentChoice> = rot_labels
                .iter()
                .enumerate()
                .map(|(idx, &label)| {
                    let t_val = idx as u8;
                    let target_conn = conn.clone();
                    (
                        label.to_owned(),
                        current_t == t_val,
                        Rc::new(move |s: &mut SettingsState, _: &mut Tx| {
                            s.update_display_draft(&target_conn, |out| out.transform = t_val);
                        }) as PickHandler,
                    )
                })
                .collect();
            segmented_toggles_owned(
                look,
                &format!("displays-rotation-{}", selected.name),
                choices,
            )
        };

        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "displays-rotation",
                "Rotation",
                "Rotate output orientation in 90\u{00B0} clockwise increments.",
            )
            .disabled(disabled),
            control,
        )));
    }

    if matches("displays display monitor mirror duplicate clone output") {
        let current_mirror = selected
            .mirror_of
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let mirror_targets: Vec<String> = outputs
            .iter()
            .filter(|o| o.name != selected.name && is_independent_output(o))
            .map(|o| o.name.clone())
            .collect();

        let can_mirror = selected.enabled
            && !is_sole_independent
            && !has_mirror_dependents
            && (!mirror_targets.is_empty() || current_mirror.is_some());

        let conn_off = selected.name.clone();
        let mut options = vec![ChoiceOption::new(
            "Off",
            current_mirror.is_none(),
            move |s, _| {
                s.update_display_draft(&conn_off, |out| out.mirror_of = None);
            },
        )];
        for target in &mirror_targets {
            let conn_set = selected.name.clone();
            let target_name = target.clone();
            options.push(ChoiceOption::new(
                target.clone(),
                current_mirror == Some(target.as_str()),
                move |s, _| {
                    s.update_display_draft(&conn_set, |out| {
                        out.mirror_of = Some(target_name.clone());
                    });
                },
            ));
        }

        let desc = if is_sole_independent {
            "Cannot mirror the only active independent display."
        } else if has_mirror_dependents {
            "Another display is currently mirroring this output."
        } else if mirror_targets.is_empty() && current_mirror.is_none() {
            "Connect a second enabled display to mirror its desktop surface."
        } else {
            "Duplicate another active display onto this connector."
        };

        let picker = choice_menu(
            state,
            look,
            ChoiceSpec {
                id: Cow::Owned(format!("displays-mirror-{}", selected.name)),
                title: Cow::Borrowed("Mirror display"),
                current: current_mirror.unwrap_or("Off").to_owned(),
                disabled: !can_mirror,
                options,
            },
            menu_layer,
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new("displays-mirror", "Mirror display", desc).disabled(!can_mirror),
            picker,
        )));
    }

    if matches(
        "displays display monitor tearing screen tearing async page flip vsync low latency gaming fullscreen always",
    ) {
        let is_mirrored = selected
            .mirror_of
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());
        let supported = selected.async_flip_capable;
        let disabled = !selected.enabled || is_mirrored || !supported;
        let desc = if !supported {
            "Unavailable on this driver or display backend (requires DRM async page-flip capability)."
        } else if !selected.enabled {
            "Enable this display to configure asynchronous page flips."
        } else if is_mirrored {
            "Asynchronous page flips are unavailable while mirroring another display."
        } else {
            "Allow immediate fullscreen Direct Scanout page flips to reduce latency (Off: VSync, Fullscreen: apps requesting tearing, Always: force fullscreen tearing)."
        };

        let control = if !supported {
            badge_pill(look, "Unsupported", BadgeTone::Muted)
        } else if disabled {
            let labels: Vec<&str> = TearingPolicy::ALL.iter().map(|p| p.label()).collect();
            let active_idx = TearingPolicy::ALL
                .iter()
                .position(|&p| p == selected.tearing);
            disabled_segmented_preview(look, &labels, active_idx)
        } else {
            let conn = selected.name.clone();
            let choices: Vec<OwnedSegmentChoice> = TearingPolicy::ALL
                .iter()
                .map(|&policy| {
                    let target_conn = conn.clone();
                    (
                        policy.label().to_owned(),
                        selected.tearing == policy,
                        Rc::new(move |s: &mut SettingsState, _: &mut Tx| {
                            s.update_display_draft(&target_conn, |out| out.tearing = policy);
                        }) as PickHandler,
                    )
                })
                .collect();
            segmented_toggles_owned(
                look,
                &format!("displays-tearing-{}", selected.name),
                choices,
            )
        };

        rows.push(Some(option_row(
            look,
            RowSpec::new("displays-tearing", "Screen tearing", desc).disabled(disabled),
            control,
        )));
    }

    if !rows.is_empty() {
        rows.push(Some(draft_actions_footer(
            look,
            state.display_draft_has_changes(),
        )));
    }

    group_card(look, rows)
}

fn draft_actions_footer(look: &KylverLook, dirty: bool) -> El {
    let mut actions = row().gap(8.0).items_center();
    if dirty {
        actions = actions.child(action_button(
            look,
            "displays-reset-draft".to_owned(),
            "Reset Draft",
            Some(IconName::Refresh),
            false,
            false,
            |s, _| s.reset_display_draft(),
        ));
    }
    actions = actions.child(action_button(
        look,
        "displays-apply-changes".to_owned(),
        "Apply Display Changes",
        Some(IconName::Check),
        true,
        !dirty,
        |s, _| s.apply_display_draft(),
    ));

    row()
        .key("displays-draft-actions")
        .w_full()
        .px(18.0)
        .py(13.0)
        .gap(12.0)
        .items_center()
        .child(row().grow(1.0).items_center().child(if dirty {
            badge_pill(look, "Unapplied changes", BadgeTone::Accent)
        } else {
            badge_pill(look, "Matches live layout", BadgeTone::Muted)
        }))
        .child(actions)
}

fn brightness_section(
    state: &SettingsState,
    look: &KylverLook,
    selected: Option<&OutputSummary>,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    if !matches("displays display monitor brightness backlight ddc luminance internal external") {
        return None;
    }

    let mut rows = Vec::new();
    let backlight = &state.displays.backlight;

    if let Some(sel) = selected {
        if sel.internal {
            rows.push(Some(internal_backlight_row(
                state,
                look,
                &sel.name,
                backlight.available,
                backlight.percent,
                backlight.device.as_deref(),
                false,
            )));
        } else if let Some(&pct) = state.displays.ddc_brightness.get(&sel.name) {
            rows.push(Some(external_ddc_row(state, look, &sel.name, pct, false)));
        } else {
            let unavail_key = format!("displays-ddc-unavailable-{}", sel.name);
            rows.push(Some(option_row(
                look,
                RowSpec::new(
                    &unavail_key,
                    "Display brightness",
                    "External monitor brightness requires hardware DDC/CI support over DisplayPort or HDMI.",
                ),
                badge_pill(
                    look,
                    "DDC/CI unavailable on this display",
                    BadgeTone::Muted,
                ),
            )));
        }

        // Compact overview for other connected outputs that support brightness control.
        for other in &state.display_draft_outputs {
            if other.name == sel.name {
                continue;
            }
            if other.internal && backlight.available {
                rows.push(Some(internal_backlight_row(
                    state,
                    look,
                    &other.name,
                    true,
                    backlight.percent,
                    backlight.device.as_deref(),
                    true,
                )));
            } else if !other.internal
                && let Some(&pct) = state.displays.ddc_brightness.get(&other.name)
            {
                rows.push(Some(external_ddc_row(state, look, &other.name, pct, true)));
            }
        }
    } else if backlight.available {
        rows.push(Some(internal_backlight_row(
            state,
            look,
            "Built-in",
            true,
            backlight.percent,
            backlight.device.as_deref(),
            false,
        )));
    }

    group_card(look, rows)
}

fn internal_backlight_row(
    state: &SettingsState,
    look: &KylverLook,
    connector: &str,
    available: bool,
    percent: u32,
    device: Option<&str>,
    indented: bool,
) -> El {
    let row_key = format!("displays-backlight-{connector}");
    let title = format!("{connector} brightness (Built-in)");
    let desc = match (available, device) {
        (true, Some(dev)) => format!("Internal panel backlight via {dev} (1–100%)."),
        (true, None) => "Internal panel sysfs backlight brightness (1–100%).".to_owned(),
        (false, _) => "No kernel sysfs backlight interface detected for this panel.".to_owned(),
    };
    let control = if available {
        keyed_slider_control(
            state,
            look,
            row_key.clone(),
            format!("{connector} backlight brightness"),
            f64::from(percent.clamp(1, 100)),
            Range::new(1.0, 100.0, 1.0).page(10.0),
            "%",
            |s, val, _| {
                s.set_display_backlight((val.round() as u32).clamp(1, 100));
            },
        )
    } else {
        badge_pill(look, "Backlight unavailable", BadgeTone::Muted)
    };
    let mut spec = RowSpec::new(&row_key, &title, &desc);
    if indented {
        spec = spec.indented();
    }
    option_row(look, spec, control)
}

fn external_ddc_row(
    state: &SettingsState,
    look: &KylverLook,
    connector: &str,
    percent: u32,
    indented: bool,
) -> El {
    let row_key = format!("displays-ddc-brightness-{connector}");
    let title = format!("{connector} brightness (DDC/CI)");
    let target_conn = connector.to_owned();
    let slider = keyed_slider_control(
        state,
        look,
        format!("displays-ddc-{connector}"),
        format!("{connector} DDC/CI brightness"),
        f64::from(percent.min(100)),
        Range::new(0.0, 100.0, 1.0).page(10.0),
        "%",
        move |s, val, _| {
            s.set_display_ddc_brightness(&target_conn, (val.round() as u32).min(100));
        },
    );
    let mut spec = RowSpec::new(
        &row_key,
        &title,
        "External monitor hardware luminance controlled via DDC/CI (0–100%).",
    );
    if indented {
        spec = spec.indented();
    }
    option_row(look, spec, slider)
}

fn night_light_section(
    state: &SettingsState,
    look: &KylverLook,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let mut rows = Vec::new();
    let nl = &state.displays.night_light;
    let schedule =
        NightLightSchedule::from_mode_str(&nl.mode).unwrap_or(NightLightSchedule::Manual);

    if matches("night light color temperature warm amber ctm filter eye strain") {
        let mut status_badges = row().gap(8.0).items_center();
        if nl.enabled && nl.active {
            status_badges = status_badges.child(badge_pill(
                look,
                format!("Active \u{00B7} {} K", nl.effective_kelvin),
                BadgeTone::Accent,
            ));
        }
        if nl.hardware_ctm_active {
            status_badges = status_badges.child(badge_pill(look, "Hardware CTM", BadgeTone::Muted));
        }

        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "displays-night-light-enabled",
                "Night Light",
                "Shift display colors warmer in the evening using hardware CRTC color-temperature matrices.",
            ),
            nl.enabled,
            |s, on, _| {
                let next = toggle_night_light(&s.displays.night_light, on);
                s.set_night_light(next);
            },
        )));

        if nl.enabled && (nl.active || nl.hardware_ctm_active || !nl.yielded_outputs.is_empty()) {
            let mut status_row = row()
                .key("displays-night-light-status")
                .w_full()
                .pl(28.0)
                .pr(18.0)
                .py(10.0)
                .gap(8.0)
                .items_center()
                .child(look.icon_el(IconName::Moon, 14.0, look.kit.c.icon_accent))
                .child(
                    text("Color pipeline status")
                        .font(row_desc_font(look))
                        .color(look.kit.c.text_muted)
                        .grow(1.0),
                )
                .child(status_badges);
            if !nl.yielded_outputs.is_empty() {
                status_row = status_row.child(badge_pill(
                    look,
                    format!("Yielded: {}", nl.yielded_outputs.join(", ")),
                    BadgeTone::Muted,
                ));
            }
            rows.push(Some(status_row));
        }
    }

    if matches("night light schedule manual sunset sunrise solar custom auto") {
        let disabled = !nl.enabled;
        let control = if disabled {
            let labels = [
                NightLightSchedule::Manual.label(),
                NightLightSchedule::AutoSolar.label(),
                NightLightSchedule::Custom.label(),
            ];
            let active_idx = match schedule {
                NightLightSchedule::Manual => Some(0),
                NightLightSchedule::AutoSolar => Some(1),
                NightLightSchedule::Custom => Some(2),
            };
            disabled_segmented_preview(look, &labels, active_idx)
        } else {
            segmented_toggles(
                look,
                "displays-night-light-schedule",
                vec![
                    (
                        NightLightSchedule::Manual.label(),
                        schedule == NightLightSchedule::Manual,
                        Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                            let mut next = s.displays.night_light.clone();
                            next.enabled = true;
                            next.mode = NightLightSchedule::Manual.as_mode_str().to_owned();
                            s.set_night_light(next);
                        }) as PickHandler,
                    ),
                    (
                        NightLightSchedule::AutoSolar.label(),
                        schedule == NightLightSchedule::AutoSolar,
                        Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                            let mut next = s.displays.night_light.clone();
                            next.enabled = true;
                            next.mode = NightLightSchedule::AutoSolar.as_mode_str().to_owned();
                            s.set_night_light(next);
                        }),
                    ),
                    (
                        NightLightSchedule::Custom.label(),
                        schedule == NightLightSchedule::Custom,
                        Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                            let mut next = s.displays.night_light.clone();
                            next.enabled = true;
                            next.mode = NightLightSchedule::Custom.as_mode_str().to_owned();
                            s.set_night_light(next);
                        }),
                    ),
                ],
            )
        };

        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "displays-night-light-schedule",
                "Schedule",
                "Apply warmth manually, automatically from sunset to sunrise, or on custom hours.",
            )
            .indented()
            .disabled(disabled),
            control,
        )));
    }

    if nl.enabled
        && schedule == NightLightSchedule::Custom
        && matches("night light schedule custom start end hour time")
    {
        let start_hour = (nl.start_minute / 60).min(23);
        let start_stepper = keyed_number_stepper(
            look,
            "displays-night-light-start-hour".to_owned(),
            "Night Light start hour".to_owned(),
            f64::from(start_hour),
            Range::new(0.0, 23.0, 1.0).page(4.0),
            ":00",
            false,
            |s, hour, _| {
                let mut next = s.displays.night_light.clone();
                let h = (hour.round().clamp(0.0, 23.0) as u16) % 24;
                next.start_minute = h * 60;
                s.set_night_light(next);
            },
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "displays-night-light-start",
                "Start hour",
                "Local 24-hour time when Night Light begins warming the display.",
            )
            .indented(),
            start_stepper,
        )));

        let end_hour = (nl.end_minute / 60).min(23);
        let end_stepper = keyed_number_stepper(
            look,
            "displays-night-light-end-hour".to_owned(),
            "Night Light end hour".to_owned(),
            f64::from(end_hour),
            Range::new(0.0, 23.0, 1.0).page(4.0),
            ":00",
            false,
            |s, hour, _| {
                let mut next = s.displays.night_light.clone();
                let h = (hour.round().clamp(0.0, 23.0) as u16) % 24;
                next.end_minute = h * 60;
                s.set_night_light(next);
            },
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "displays-night-light-end",
                "End hour",
                "Local 24-hour time when Night Light returns to daylight white.",
            )
            .indented(),
            end_stepper,
        )));
    }

    if matches("night light color temperature kelvin warm amber daylight") {
        let disabled = !nl.enabled;
        let clamped_k = nl
            .target_night_kelvin
            .clamp(NIGHT_LIGHT_MIN_KELVIN, NIGHT_LIGHT_MAX_KELVIN);
        let temp_range = Range::new(
            f64::from(NIGHT_LIGHT_MIN_KELVIN),
            f64::from(NIGHT_LIGHT_MAX_KELVIN),
            100.0,
        )
        .page(500.0);

        let swatch_color = kelvin_to_rune_color(clamped_k);
        let mut swatch = el()
            .key("displays-night-light-kelvin-swatch")
            .size(28.0, 22.0)
            .radius(look.round(6.0))
            .fill(swatch_color)
            .border(1.0, control_border(look))
            .a11y_hidden();
        if disabled {
            swatch = swatch.layer_opacity(DISABLED_OPACITY);
        }

        let slider = if disabled {
            disabled_slider_preview(look, f64::from(clamped_k), temp_range, " K")
        } else {
            keyed_slider_control(
                state,
                look,
                "displays-night-light-kelvin".to_owned(),
                "Night Light color temperature".to_owned(),
                f64::from(clamped_k),
                temp_range,
                " K",
                |s, val, _| {
                    let mut next = s.displays.night_light.clone();
                    next.target_night_kelvin =
                        (val.round() as u32).clamp(NIGHT_LIGHT_MIN_KELVIN, NIGHT_LIGHT_MAX_KELVIN);
                    s.set_night_light(next);
                },
            )
        };

        let control = row().gap(10.0).items_center().child(swatch).child(slider);

        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "displays-night-light-kelvin",
                "Color temperature",
                "Target warmth from 2500 K (warm amber) to 6500 K (daylight white; 4000 K balanced).",
            )
            .indented()
            .disabled(disabled),
            control,
        )));
    }

    group_card(look, rows)
}

fn disabled_segmented_preview(look: &KylverLook, labels: &[&str], active_idx: Option<usize>) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let mut strip = row()
        .padding(2.0)
        .gap(2.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(c.surface_disabled)
        .border(1.0, c.border_disabled)
        .disabled(true)
        .layer_opacity(DISABLED_OPACITY);

    for (idx, &label) in labels.iter().enumerate() {
        let active = active_idx == Some(idx);
        let (fill, border, ink) = if active {
            (
                kit.alpha(c.bg_accent, 0.14),
                c.border_disabled,
                c.text_muted,
            )
        } else {
            (Color::TRANSPARENT, Color::TRANSPARENT, c.text_muted)
        };
        strip = strip.child(
            row()
                .px(10.0)
                .py(4.0)
                .center()
                .radius(look.round(6.0))
                .fill(fill)
                .border(1.0, border)
                .child(
                    text(label.to_owned())
                        .font(small_medium_font(look))
                        .color(ink),
                ),
        );
    }

    strip
}

fn disabled_slider_preview(look: &KylverLook, value: f64, range: Range, unit: &str) -> El {
    let c = &look.kit.c;
    let clamped = range.clamp(value);
    let frac = range.fraction(clamped) as f32;
    let knob = 16.0_f32;
    let track_h = 4.0_f32;
    let fill_w =
        (frac * (SLIDER_PREVIEW_WIDTH - knob) + knob / 2.0).clamp(0.0, SLIDER_PREVIEW_WIDTH);
    let knob_x = frac * (SLIDER_PREVIEW_WIDTH - knob);

    let track = el()
        .size(SLIDER_PREVIEW_WIDTH, 24.0)
        .disabled(true)
        .child(
            el().absolute(0.0, (24.0 - track_h) / 2.0)
                .size(SLIDER_PREVIEW_WIDTH, track_h)
                .radius(track_h / 2.0)
                .fill(c.surface_disabled)
                .border(1.0, c.border_disabled)
                .a11y_hidden(),
        )
        .child(
            el().absolute(0.0, (24.0 - track_h) / 2.0)
                .size(fill_w, track_h)
                .radius(track_h / 2.0)
                .fill(c.text_muted)
                .a11y_hidden(),
        )
        .child(
            el().absolute(knob_x, (24.0 - knob) / 2.0)
                .size(knob, knob)
                .radius(knob / 2.0)
                .fill(c.text_muted)
                .border(1.5, c.bg_base)
                .a11y_hidden(),
        );

    let readout = if unit.is_empty() {
        range.format(clamped)
    } else {
        format!("{}{}", range.format(clamped), unit)
    };

    row()
        .gap(look.space.md)
        .items_center()
        .disabled(true)
        .layer_opacity(DISABLED_OPACITY)
        .child(track)
        .child(
            row()
                .min_w(58.0)
                .h(30.0)
                .px(8.0)
                .center()
                .radius(look.round(8.0))
                .fill(c.surface_disabled)
                .border(1.0, c.border_disabled)
                .child(text(readout).font(compact_font(look)).color(c.text_muted)),
        )
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Instant;

    use kylver_protocol::shm_ring::PanelGlassSpec;
    use kylver_shell_core::CpuPanelRuntime;
    use rune::FontSmoothing;

    use super::*;
    use crate::host::{InMemorySettingsHost, KylverSettingsHost};
    use crate::state::{DISPLAY_REVERT_TIMEOUT_SECS, SettingsPage};
    use crate::{APP_ID, SETTINGS_HEIGHT, SETTINGS_WIDTH, view};

    fn make_output(
        name: &str,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        scale_120: u32,
        focused: bool,
    ) -> OutputSummary {
        OutputSummary {
            name: name.to_owned(),
            width,
            height,
            refresh_mhz: 60_000,
            scale_120,
            focused,
            x,
            y,
            transform: 0,
            physical_width_mm: 520,
            physical_height_mm: 300,
            internal: name.starts_with("eDP"),
            make: "Test".to_owned(),
            model: name.to_owned(),
            serial: String::new(),
            description: format!("Test {name}"),
            mirror_of: None,
            available_modes: vec![OutputModeSummary {
                width,
                height,
                refresh_mhz: 60_000,
            }],
            enabled: true,
            active_workspace: 1,
            gamma_controlled: false,
            vrr: VrrMode::Off,
            vrr_capable: false,
            vrr_active: false,
            tearing: TearingPolicy::Off,
            async_flip_capable: false,
        }
    }

    #[test]
    fn quick_alignment_produces_non_overlapping_logical_coords() {
        let primary = make_output("eDP-1", 0, 0, 1920, 1080, 120, true);
        let secondary = make_output("DP-1", 0, 1080, 2560, 1440, 120, false);
        let outputs = vec![primary.clone(), secondary.clone()];
        let primary_rect = LogicalMonitorRect::from_output(&primary);

        for align in [
            QuickAlign::SnapLeft,
            QuickAlign::SnapRight,
            QuickAlign::AlignTop,
            QuickAlign::CenterVertically,
        ] {
            let (nx, ny) =
                compute_quick_align(&outputs, "DP-1", align).expect("quick align should succeed");
            let mut moved = LogicalMonitorRect::from_output(&secondary);
            moved.x = nx;
            moved.y = ny;
            assert!(
                !rects_overlap_logical(&moved, &primary_rect),
                "{align:?} overlapped primary: moved={moved:?}, primary={primary_rect:?}"
            );
            match align {
                QuickAlign::SnapLeft => assert_eq!(nx, -2560),
                QuickAlign::SnapRight => assert_eq!(nx, 1920),
                QuickAlign::AlignTop => assert_eq!(ny, 0),
                QuickAlign::CenterVertically => assert_eq!(ny, (1080 - 1440) / 2),
            }
        }

        // Three-monitor layout must also remain strictly non-overlapping.
        let third = make_output("HDMI-A-1", -1920, 0, 1920, 1080, 120, false);
        let three = vec![primary, secondary, third];
        for align in [
            QuickAlign::SnapLeft,
            QuickAlign::SnapRight,
            QuickAlign::AlignTop,
            QuickAlign::CenterVertically,
        ] {
            let (nx, ny) =
                compute_quick_align(&three, "DP-1", align).expect("3-monitor align succeeds");
            let mut moved = LogicalMonitorRect::from_output(&three[1]);
            moved.x = nx;
            moved.y = ny;
            for peer in [&three[0], &three[2]] {
                let peer_rect = LogicalMonitorRect::from_output(peer);
                assert!(
                    !rects_overlap_logical(&moved, &peer_rect),
                    "3-monitor {align:?} overlapped {}: moved={moved:?}, peer={peer_rect:?}",
                    peer.name
                );
            }
        }
    }

    #[test]
    fn kelvin_to_rune_color_is_monotonic_and_finite_across_2500_to_6500() {
        let mut prev = kelvin_to_rune_color(2500);
        assert!(prev.r.is_finite() && prev.g.is_finite() && prev.b.is_finite());
        assert!((prev.a - 1.0).abs() < 1e-6);
        assert!(
            prev.r > prev.g && prev.g > prev.b,
            "2500K should be warm amber"
        );

        for kelvin in (2600..=6500).step_by(100) {
            let cur = kelvin_to_rune_color(kelvin);
            assert!(cur.r.is_finite() && cur.g.is_finite() && cur.b.is_finite());
            assert!((0.0..=1.0).contains(&cur.r));
            assert!((0.0..=1.0).contains(&cur.g));
            assert!((0.0..=1.0).contains(&cur.b));
            assert!(cur.g >= prev.g, "green must be monotonic at {kelvin}K");
            assert!(cur.b >= prev.b, "blue must be monotonic at {kelvin}K");
            prev = cur;
        }

        let daylight = kelvin_to_rune_color(6500);
        assert!(
            daylight.g > 0.95 && daylight.b > 0.90,
            "6500K should be near white"
        );
    }

    #[test]
    fn mode_formatting_scale_conversion_and_night_light_modes() {
        assert_eq!(
            format_mode_label(2560, 1440, 144_000),
            "2560 \u{00D7} 1440 @ 144.0 Hz"
        );
        assert_eq!(
            format_mode_label(1920, 1080, 59_940),
            "1920 \u{00D7} 1080 @ 59.9 Hz"
        );
        assert_eq!(format_mode_label(1920, 1080, 0), "1920 \u{00D7} 1080");

        let mut empty_modes = make_output("DP-1", 0, 0, 3840, 2160, 180, true);
        empty_modes.available_modes.clear();
        let collected = collect_sorted_modes(&empty_modes);
        assert_eq!(collected.len(), 1);
        assert_eq!(collected[0].width, 3840);
        assert_eq!(collected[0].height, 2160);

        assert_eq!(factor_to_scale_120(1.0), 120);
        assert_eq!(factor_to_scale_120(1.25), 150);
        assert_eq!(factor_to_scale_120(1.5), 180);
        assert_eq!(factor_to_scale_120(1.75), 210);
        assert_eq!(factor_to_scale_120(2.0), 240);
        assert_eq!(factor_to_scale_120(0.75), 90);
        assert_eq!(factor_to_scale_120(3.0), 360);
        assert_eq!(factor_to_scale_120(f64::NAN), 120);
        assert!((scale_120_to_factor(180) - 1.5).abs() < 1e-6);

        assert_eq!(NightLightSchedule::Manual.as_mode_str(), "manual");
        assert_eq!(NightLightSchedule::AutoSolar.as_mode_str(), "auto-solar");
        assert_eq!(NightLightSchedule::Custom.as_mode_str(), "schedule");
        assert_eq!(
            NightLightSchedule::from_mode_str("manual"),
            Some(NightLightSchedule::Manual)
        );
        assert_eq!(
            NightLightSchedule::from_mode_str("auto-solar"),
            Some(NightLightSchedule::AutoSolar)
        );
        assert_eq!(
            NightLightSchedule::from_mode_str("schedule"),
            Some(NightLightSchedule::Custom)
        );
        assert_eq!(NightLightSchedule::from_mode_str("off"), None);

        let off = NightLightSettings::default();
        let on = toggle_night_light(&off, true);
        assert!(on.enabled);
        assert_eq!(on.mode, "manual");
        let off_again = toggle_night_light(&on, false);
        assert!(!off_again.enabled);
        assert_eq!(off_again.mode, "off");

        let custom = NightLightSettings {
            enabled: true,
            mode: "schedule".to_owned(),
            ..NightLightSettings::default()
        };
        let disabled_custom = toggle_night_light(&custom, false);
        assert!(!disabled_custom.enabled);
        assert_eq!(disabled_custom.mode, "schedule");
        let reenabled_custom = toggle_night_light(&disabled_custom, true);
        assert!(reenabled_custom.enabled);
        assert_eq!(reenabled_custom.mode, "schedule");
    }

    #[test]
    fn search_matches_static_keywords_and_connected_connectors() {
        let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
        let state = SettingsState::new(host, SettingsPage::Displays);

        for query in [
            "night light",
            "ddc",
            "edp-1",
            "dp-1",
            "kelvin",
            "rotation",
            "mirror",
            "arrangement",
            "backlight",
            "schedule",
            "tearing",
            "async page flip",
            "vsync",
        ] {
            assert!(
                matches_search(&state, query),
                "expected displays search to match `{query}`"
            );
        }
        assert!(!matches_search(&state, "bluetooth-pairing-pin"));
    }

    #[test]
    fn headless_cpu_runtime_renders_displays_page_normal_and_with_revert_banner() {
        let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
        let state = SettingsState::new(host, SettingsPage::Displays);

        let mut rt =
            CpuPanelRuntime::new(APP_ID, state, view, (SETTINGS_WIDTH, SETTINGS_HEIGHT), 1.0)
                .expect("create displays settings runtime");
        assert_eq!(rt.font_smoothing(), FontSmoothing::Off);

        let normal_meta = rt
            .step_frame(0.0, PanelGlassSpec::default())
            .expect("render normal displays page")
            .expect("initial frame commits");
        assert!(
            normal_meta.instance_count > 20,
            "expected > 20 rendered instances on normal Displays page, got {}",
            normal_meta.instance_count
        );

        // Activate 15-second revert safety banner and verify clean re-render.
        let host_revert: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
        let mut revert_state = SettingsState::new(host_revert, SettingsPage::Displays);
        let prev_outputs = revert_state.displays.outputs.clone();
        revert_state.display_revert_pending = Some(DisplayRevertPending {
            previous_outputs: prev_outputs,
            remaining_secs: DISPLAY_REVERT_TIMEOUT_SECS,
            last_tick: Instant::now(),
        });

        let mut rt_revert = CpuPanelRuntime::new(
            APP_ID,
            revert_state,
            view,
            (SETTINGS_WIDTH, SETTINGS_HEIGHT),
            1.0,
        )
        .expect("create displays revert runtime");
        assert_eq!(rt_revert.font_smoothing(), FontSmoothing::Off);

        let revert_meta = rt_revert
            .step_frame(0.0, PanelGlassSpec::default())
            .expect("render displays page with revert banner")
            .expect("revert banner frame commits");
        assert!(
            revert_meta.instance_count > 20,
            "expected > 20 rendered instances with revert banner active, got {}",
            revert_meta.instance_count
        );
        assert!(
            revert_meta.instance_count > normal_meta.instance_count,
            "revert safety banner should emit additional instances ({} vs {})",
            revert_meta.instance_count,
            normal_meta.instance_count
        );
    }

    #[test]
    fn headless_cpu_runtime_handles_empty_displays_and_external_without_ddc() {
        let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
        let mut empty_state = SettingsState::new(host, SettingsPage::Displays);
        empty_state.displays.outputs.clear();
        empty_state.display_draft_outputs.clear();
        empty_state.selected_display_connector = None;

        let mut rt_empty = CpuPanelRuntime::new(
            APP_ID,
            empty_state,
            view,
            (SETTINGS_WIDTH, SETTINGS_HEIGHT),
            1.0,
        )
        .expect("create empty displays runtime");
        assert_eq!(rt_empty.font_smoothing(), FontSmoothing::Off);
        let empty_meta = rt_empty
            .step_frame(0.0, PanelGlassSpec::default())
            .expect("render empty displays page")
            .expect("empty displays frame commits");
        assert!(empty_meta.instance_count > 20);

        // External display without DDC/CI and Night Light off.
        let host_ext: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
        let mut ext_state = SettingsState::new(host_ext, SettingsPage::Displays);
        ext_state.displays.ddc_brightness.clear();
        ext_state.select_display("DP-1");
        ext_state.displays.night_light.enabled = false;
        ext_state.displays.night_light.mode = "off".to_owned();

        let mut rt_ext = CpuPanelRuntime::new(
            APP_ID,
            ext_state,
            view,
            (SETTINGS_WIDTH, SETTINGS_HEIGHT),
            1.0,
        )
        .expect("create external no-ddc runtime");
        assert_eq!(rt_ext.font_smoothing(), FontSmoothing::Off);
        let ext_meta = rt_ext
            .step_frame(0.0, PanelGlassSpec::default())
            .expect("render external no-ddc page")
            .expect("external no-ddc frame commits");
        assert!(ext_meta.instance_count > 20);
    }

    #[test]
    fn quick_alignment_handles_rotated_transforms_and_fractional_scale() {
        let mut primary = make_output("eDP-1", 0, 0, 2560, 1600, 180, true); // 1.5x -> 1707x1067
        primary.transform = 1; // 90 deg -> logical 1067x1707
        let mut portrait_ext = make_output("DP-1", 0, 2000, 3840, 2160, 150, false); // 1.25x -> 3072x1728
        portrait_ext.transform = 3; // 270 deg -> logical 1728x3072

        let outputs = vec![primary.clone(), portrait_ext.clone()];
        let primary_rect = LogicalMonitorRect::from_output(&primary);
        let sel_rect = LogicalMonitorRect::from_output(&portrait_ext);
        assert_eq!((primary_rect.width, primary_rect.height), (1067, 1707));
        assert_eq!((sel_rect.width, sel_rect.height), (1728, 3072));

        for align in [
            QuickAlign::SnapLeft,
            QuickAlign::SnapRight,
            QuickAlign::AlignTop,
            QuickAlign::CenterVertically,
        ] {
            let (nx, ny) = compute_quick_align(&outputs, "DP-1", align)
                .expect("rotated fractional quick align succeeds");
            let moved = LogicalMonitorRect {
                x: nx,
                y: ny,
                ..sel_rect.clone()
            };
            assert!(
                !rects_overlap_logical(&moved, &primary_rect),
                "rotated {align:?} overlapped primary: moved={moved:?}, primary={primary_rect:?}"
            );
            match align {
                QuickAlign::SnapLeft => assert_eq!(nx, -sel_rect.width),
                QuickAlign::SnapRight => assert_eq!(nx, primary_rect.width),
                QuickAlign::AlignTop => assert_eq!(ny, 0),
                QuickAlign::CenterVertically => {
                    assert_eq!(ny, (primary_rect.height - sel_rect.height) / 2);
                }
            }
        }
    }

    #[test]
    fn headless_cpu_runtime_renders_multiple_external_ddc_monitors_and_dirty_search_footer() {
        let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
        let mut state = SettingsState::new(host, SettingsPage::Displays);
        let hdmi = make_output("HDMI-A-1", 3840, 0, 2560, 1440, 120, false);
        state.displays.outputs.push(hdmi.clone());
        state.display_draft_outputs.push(hdmi);
        state.displays.ddc_brightness.insert("DP-1".to_owned(), 75);
        state
            .displays
            .ddc_brightness
            .insert("HDMI-A-1".to_owned(), 60);
        state.select_display("DP-1");

        let mut rt_ddc =
            CpuPanelRuntime::new(APP_ID, state, view, (SETTINGS_WIDTH, SETTINGS_HEIGHT), 1.0)
                .expect("create multi-ddc runtime");
        assert_eq!(rt_ddc.font_smoothing(), FontSmoothing::Off);
        let ddc_meta = rt_ddc
            .step_frame(0.0, PanelGlassSpec::default())
            .expect("render multi-ddc displays page")
            .expect("multi-ddc frame commits");
        assert!(
            ddc_meta.instance_count > 20,
            "expected > 20 instances for multi-DDC page, got {}",
            ddc_meta.instance_count
        );

        // Searching arrangement-only keywords ("position" / "snap") must still surface the
        // Apply/Reset draft actions footer whenever display_draft_outputs is dirty.
        let host_clean: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
        let mut clean_state = SettingsState::new(host_clean, SettingsPage::Displays);
        clean_state.search_query.replace_text("position");
        let mut clean_menus = Vec::new();
        let clean_sections = build(&clean_state, &mut clean_menus);

        let host_dirty: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
        let mut dirty_state = SettingsState::new(host_dirty, SettingsPage::Displays);
        dirty_state.update_display_draft("DP-1", |o| o.x += 40);
        assert!(dirty_state.display_draft_has_changes());
        dirty_state.search_query.replace_text("position");
        let mut dirty_menus = Vec::new();
        let dirty_sections = build(&dirty_state, &mut dirty_menus);
        assert!(
            dirty_sections.len() > clean_sections.len(),
            "dirty arrangement-only search should include standalone draft-actions card ({} vs {})",
            dirty_sections.len(),
            clean_sections.len()
        );

        let mut rt_dirty = CpuPanelRuntime::new(
            APP_ID,
            dirty_state,
            view,
            (SETTINGS_WIDTH, SETTINGS_HEIGHT),
            1.0,
        )
        .expect("create dirty search runtime");
        assert_eq!(rt_dirty.font_smoothing(), FontSmoothing::Off);
        let dirty_meta = rt_dirty
            .step_frame(0.0, PanelGlassSpec::default())
            .expect("render dirty search page")
            .expect("dirty search frame commits");
        assert!(dirty_meta.instance_count > 20);
    }

    #[test]
    fn high_refresh_mode_sorting_deduplication_and_formatting() {
        assert_eq!(format_refresh_label(240_000), "240 Hz");
        assert_eq!(format_refresh_label(144_000), "144 Hz");
        assert_eq!(format_refresh_label(120_000), "120 Hz");
        assert_eq!(format_refresh_label(60_000), "60 Hz");
        assert_eq!(format_refresh_label(143_998), "144 Hz");
        assert_eq!(format_refresh_label(59_500), "59.5 Hz");
        assert_eq!(format_refresh_label(59_940), "59.94 Hz");
        assert_eq!(format_refresh_label(239_760), "239.76 Hz");
        assert_eq!(format_refresh_label(0), "");

        let mut output = make_output("DP-1", 0, 0, 3840, 2160, 180, true);
        output.refresh_mhz = 240_000;
        output.available_modes = vec![
            OutputModeSummary {
                width: 3840,
                height: 2160,
                refresh_mhz: 60_000,
            },
            OutputModeSummary {
                width: 1920,
                height: 1080,
                refresh_mhz: 360_000,
            },
            OutputModeSummary {
                width: 3840,
                height: 2160,
                refresh_mhz: 144_000,
            },
            OutputModeSummary {
                width: 3840,
                height: 2160,
                refresh_mhz: 240_000,
            },
            OutputModeSummary {
                width: 3840,
                height: 2160,
                refresh_mhz: 144_000, // duplicate
            },
            OutputModeSummary {
                width: 3840,
                height: 2160,
                refresh_mhz: 120_000,
            },
            OutputModeSummary {
                width: 2560,
                height: 1440,
                refresh_mhz: 144_000,
            },
            OutputModeSummary {
                width: 2560,
                height: 1440,
                refresh_mhz: 240_000,
            },
        ];

        let sorted = collect_sorted_modes(&output);
        let tuples: Vec<(u32, u32, u32)> = sorted
            .iter()
            .map(|m| (m.width, m.height, m.refresh_mhz))
            .collect();
        assert_eq!(
            tuples,
            vec![
                (3840, 2160, 240_000),
                (3840, 2160, 144_000),
                (3840, 2160, 120_000),
                (3840, 2160, 60_000),
                (2560, 1440, 240_000),
                (2560, 1440, 144_000),
                (1920, 1080, 360_000),
            ]
        );

        assert_eq!(
            collect_refresh_rates_for_resolution(&output, 3840, 2160),
            vec![240_000, 144_000, 120_000, 60_000]
        );
        assert_eq!(
            collect_refresh_rates_for_resolution(&output, 2560, 1440),
            vec![240_000, 144_000]
        );
        assert_eq!(
            collect_refresh_rates_for_resolution(&output, 1920, 1080),
            vec![360_000]
        );
    }

    #[test]
    fn headless_cpu_runtime_surfaces_and_applies_high_refresh_rate_controls() {
        // 1. Default DP-1 fixture (4 native rates: 240, 144, 120, 60 Hz) renders inline segmented
        //    refresh pills and applies high-refresh transitions cleanly.
        let host = Arc::new(InMemorySettingsHost::new());
        let host_dyn: Arc<dyn KylverSettingsHost> =
            Arc::clone(&host) as Arc<dyn KylverSettingsHost>;
        let mut state = SettingsState::new(host_dyn, SettingsPage::Displays);
        state.select_display("DP-1");
        assert_eq!(
            state.selected_display_draft().map(|o| o.refresh_mhz),
            Some(240_000)
        );

        let mut rt =
            CpuPanelRuntime::new(APP_ID, state, view, (SETTINGS_WIDTH, SETTINGS_HEIGHT), 1.0)
                .expect("create high-refresh displays runtime");
        assert_eq!(rt.font_smoothing(), FontSmoothing::Off);
        let meta = rt
            .step_frame(0.0, PanelGlassSpec::default())
            .expect("render high-refresh displays page")
            .expect("initial high-refresh frame commits");
        assert!(meta.instance_count > 20);
        assert!(
            rt.runtime()
                .find("settings-row-displays-refresh-rate")
                .is_some()
        );
        for idx in 0..4 {
            assert!(
                rt.runtime()
                    .find(&format!("displays-refresh-rate-DP-1-{idx}"))
                    .is_some(),
                "expected segmented refresh button {idx} for DP-1 (240/144/120/60 Hz)"
            );
        }

        // Stage switch from 240 Hz -> 144 Hz and apply cleanly.
        let _ = rt.update_state(|s, _| {
            s.update_display_draft("DP-1", |out| out.refresh_mhz = 144_000);
            assert!(s.display_draft_has_changes());
            s.apply_display_draft();
            s.keep_display_changes();
            true
        });
        let applied = host
            .load_displays()
            .outputs
            .into_iter()
            .find(|o| o.name == "DP-1")
            .expect("DP-1 after applying 144 Hz");
        assert_eq!(applied.refresh_mhz, 144_000);

        // 2. Output with > 5 refresh rates at native resolution switches cleanly to a choice menu.
        let many_host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
        let mut many_state = SettingsState::new(many_host, SettingsPage::Displays);
        many_state.select_display("DP-1");
        many_state.update_display_draft("DP-1", |out| {
            out.available_modes = [240_000, 165_000, 144_000, 120_000, 100_000, 60_000]
                .into_iter()
                .map(|refresh_mhz| OutputModeSummary {
                    width: 3840,
                    height: 2160,
                    refresh_mhz,
                })
                .collect();
        });
        let mut rt_many = CpuPanelRuntime::new(
            APP_ID,
            many_state,
            view,
            (SETTINGS_WIDTH, SETTINGS_HEIGHT),
            1.0,
        )
        .expect("create many-refresh displays runtime");
        let many_meta = rt_many
            .step_frame(0.0, PanelGlassSpec::default())
            .expect("render many-refresh displays page")
            .expect("many-refresh frame commits");
        assert!(many_meta.instance_count > 20);
        assert!(
            rt_many
                .runtime()
                .find("settings-choice-displays-refresh-rate-DP-1-toggle")
                .is_some()
        );
    }

    #[test]
    fn headless_cpu_runtime_renders_and_applies_screen_tearing_for_capable_and_unsupported_outputs()
    {
        // 1. Default eDP-1 fixture (`async_flip_capable = false`) renders the tearing row in its
        //    clean unsupported state without interactive segmented buttons or live-only warnings.
        let host = Arc::new(InMemorySettingsHost::new());
        let host_dyn: Arc<dyn KylverSettingsHost> =
            Arc::clone(&host) as Arc<dyn KylverSettingsHost>;
        let mut state = SettingsState::new(host_dyn, SettingsPage::Displays);
        state.select_display("eDP-1");
        assert!(
            !state
                .selected_display_draft()
                .expect("eDP-1 selected")
                .async_flip_capable
        );

        let mut rt =
            CpuPanelRuntime::new(APP_ID, state, view, (SETTINGS_WIDTH, SETTINGS_HEIGHT), 1.0)
                .expect("create displays tearing runtime");
        let meta = rt
            .step_frame(0.0, PanelGlassSpec::default())
            .expect("render unsupported tearing state")
            .expect("initial frame commits");
        assert!(meta.instance_count > 20);
        assert!(
            rt.runtime().live_only_warnings().is_empty(),
            "unexpected live_only_warnings on unsupported tearing output: {:?}",
            rt.runtime().live_only_warnings()
        );
        assert!(rt.runtime().find("settings-row-displays-tearing").is_some());
        assert!(
            rt.runtime().find("displays-tearing-eDP-1-0").is_none(),
            "unsupported output must not expose interactive tearing toggle buttons"
        );

        // 2. Switching to DP-1 (`async_flip_capable = true`) renders all three segmented options
        //    (Off / Fullscreen / Always), applies cleanly, and preserves zero live_only_warnings.
        let _ = rt.update_state(|s, _| {
            s.select_display("DP-1");
            true
        });
        let _ = rt
            .step_frame(0.016, PanelGlassSpec::default())
            .expect("render capable tearing state");
        assert!(
            rt.runtime().live_only_warnings().is_empty(),
            "unexpected live_only_warnings on capable tearing output: {:?}",
            rt.runtime().live_only_warnings()
        );
        for idx in 0..3 {
            assert!(
                rt.runtime()
                    .find(&format!("displays-tearing-DP-1-{idx}"))
                    .is_some(),
                "expected tearing segmented option {idx} on capable output DP-1"
            );
        }

        // Stage Fullscreen tearing -> apply -> confirm -> verify persisted in host.
        let _ = rt.update_state(|s, _| {
            s.update_display_draft("DP-1", |out| out.tearing = TearingPolicy::Fullscreen);
            assert!(s.display_draft_has_changes());
            s.apply_display_draft();
            s.keep_display_changes();
            true
        });
        let _ = rt
            .step_frame(0.032, PanelGlassSpec::default())
            .expect("render active fullscreen tearing badge");
        assert!(
            rt.runtime().live_only_warnings().is_empty(),
            "unexpected live_only_warnings after applying tearing policy: {:?}",
            rt.runtime().live_only_warnings()
        );
        let applied = host
            .load_displays()
            .outputs
            .into_iter()
            .find(|o| o.name == "DP-1")
            .expect("DP-1 after applying tearing");
        assert_eq!(applied.tearing, TearingPolicy::Fullscreen);
    }
}
