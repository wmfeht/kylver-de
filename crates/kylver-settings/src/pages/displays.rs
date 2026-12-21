// SPDX-License-Identifier: MIT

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

mod arrangement;
mod hdr;
mod hdr_capture;
mod hdr_mapping;
mod hdr_window_drawers;
mod hdr_windows;
mod lighting;
mod selected;

use arrangement::arrangement_section;
pub use arrangement::{QuickAlign, compute_quick_align};
pub use lighting::{NightLightSchedule, kelvin_to_rune_color, toggle_night_light};
use lighting::{brightness_section, night_light_section};
use selected::selected_display_section;
pub use selected::{
    SCALE_PRESETS, collect_refresh_rates_for_resolution, collect_sorted_modes, factor_to_scale_120,
    format_mode_label, format_refresh_label, scale_120_to_factor,
};

/// Searchable keywords for global settings search across the Displays & Color page.
pub const SEARCH_KEYWORDS: &str = "displays display monitors monitor arrangement position align snap left right top center resolution refresh rate hz high refresh 120hz 144hz 240hz vrr variable refresh rate adaptive sync freesync gsync scale scaling rotation transform orientation mirror duplicate tearing screen tearing async page flip vsync low latency gaming brightness backlight ddc internal external night light color temperature kelvin warm amber schedule sunset sunrise custom manual ctm hdr high dynamic range pq st2084 bt2020 10-bit sdr white nits gamma 2.2 2.4 eotf tone mapping bt2390 inverse tone map autohdr peak luminance calibration per-window screenshot streaming recording discord";

const SLIDER_PREVIEW_WIDTH: f32 = 176.0;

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
    matches_output(state, needle)
}

fn matches_output(state: &SettingsState, needle: &str) -> bool {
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

/// Builds all visible Displays & Color page sections filtered by `state.search_query`.
#[must_use]
pub fn build(state: &SettingsState, menu_layer: &mut Vec<El>) -> Vec<El> {
    let needle = state.search_query.text.trim().to_ascii_lowercase();
    let mut out = Vec::new();

    if !matches_search(state, &needle) {
        return out;
    }

    append_sections(state, menu_layer, &needle, &mut out);
    out
}

fn append_sections(
    state: &SettingsState,
    menu_layer: &mut Vec<El>,
    needle: &str,
    out: &mut Vec<El>,
) {
    let look = &state.look;
    let output_hit = !needle.is_empty() && matches_output(state, needle);
    let matches = |keywords: &str| needle.is_empty() || keywords.contains(needle);
    let matches_display = |keywords: &str| matches(keywords) || output_hit;

    let selected = state
        .selected_display_draft()
        .or_else(|| state.display_draft_outputs.first());

    let mut sections = DisplaySections {
        out,
        look,
        first: true,
    };
    sections.append(
        "ARRANGEMENT",
        arrangement_section(state, look, selected, &matches_display),
    );
    if let Some(sel) = selected
        && let Some(card) = selected_display_section(state, sel, &matches_display, menu_layer)
    {
        sections.append(&format!("SELECTED DISPLAY ({})", sel.name), Some(card));
    } else if state.display_draft_has_changes() {
        sections.draft_actions();
    }
    sections.append(
        "BRIGHTNESS",
        brightness_section(state, look, selected, &matches_display),
    );
    sections.append(
        "NIGHT LIGHT & COLOR TEMPERATURE",
        night_light_section(state, look, &matches),
    );
    if let Some(sel) = selected {
        sections.append_keyed(
            "displays-hdr-section",
            "HDR OUTPUT & CALIBRATION",
            hdr::calibration_section(state, sel, &matches_display, menu_layer),
        );
        sections.append(
            "DEFAULT SDR \u{2192} HDR MAPPING",
            hdr::sdr_mapping_section(state, sel, &matches_display),
        );
        sections.append(
            "DEFAULT HDR CONTENT OUTPUT",
            hdr::hdr_content_section(state, sel, &matches_display),
        );
    }
    sections.append(
        "HDR CAPTURE & STREAMING",
        hdr::capture_section(state, &matches),
    );
    sections.append(
        "PER-WINDOW HDR PROFILES",
        hdr_windows::windows_section(state, &matches, menu_layer),
    );
}

struct DisplaySections<'a> {
    out: &'a mut Vec<El>,
    look: &'a KylverLook,
    first: bool,
}

impl DisplaySections<'_> {
    fn append(&mut self, title: &str, card: Option<El>) {
        if let Some(card) = card {
            self.out.push(section_heading(self.look, title, self.first));
            self.first = false;
            self.out.push(card);
        }
    }

    fn append_keyed(&mut self, heading_key: &str, title: &str, card: Option<El>) {
        if let Some(card) = card {
            self.out
                .push(section_heading(self.look, title, self.first).key(heading_key.to_owned()));
            self.first = false;
            self.out.push(card);
        }
    }

    fn draft_actions(&mut self) {
        let look = self.look;
        if let Some(card) = group_card(look, vec![Some(draft_actions_footer(look, true))]) {
            self.out.push(
                col()
                    .w_full()
                    .pt(if self.first { 0.0 } else { 12.0 })
                    .child(card),
            );
            self.first = false;
        }
    }
}

pub(crate) fn revert_confirmation_modal(look: &KylverLook, pending: &DisplayRevertPending) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let surface_bg = if look.transparency.enabled {
        look.transparency.overlay_color(look.bg_overlay)
    } else {
        look.bg_overlay
    };
    let border = kit.alpha(c.bg_accent, 0.55);
    let ink = readable_accent_ink(look, card_surface(look), surface_bg, c.text_accent);
    let remaining = format!("{}s", pending.remaining_secs);
    let title = format!(
        "Keep these display settings? Reverting in {}s\u{2026}",
        pending.remaining_secs
    );

    let dialog = col()
        .key("displays-revert-safety-banner")
        .role("alertdialog")
        .label(title)
        .w_full()
        .max_w(460.0)
        .padding(20.0)
        .gap(14.0)
        .radius(look.round(12.0))
        .fill(surface_bg)
        .border(1.0, border)
        .modal_tx(false, |s: &mut SettingsState, _| {
            s.revert_display_changes();
        })
        .child(
            row()
                .w_full()
                .gap(12.0)
                .items_center()
                .child(look.icon_el(IconName::Warning, 20.0, ink))
                .child(
                    text("Keep these display settings?")
                        .font(row_title_font(look))
                        .color(ink)
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .wrap(),
                )
                .child(badge_pill(look, remaining, BadgeTone::Accent)),
        )
        .child(
            text(
                "Confirm to keep the applied configuration, or revert immediately. Press Escape to revert now.",
            )
            .font(row_desc_font(look))
            .color(c.text_muted)
            .wrap(),
        )
        .child(revert_modal_actions(look));

    el().key("displays-revert-modal-overlay")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .center()
        .padding(24.0)
        .fill(look.fill.panel_scrim)
        .child(kit.elevate(dialog, &kit.elevation.overlay))
}

fn revert_modal_actions(look: &KylverLook) -> El {
    row()
        .w_full()
        .pt(2.0)
        .gap(8.0)
        .items_center()
        .child(el().grow(1.0))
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
        ))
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
mod hdr_tests;
#[cfg(test)]
mod tests;
