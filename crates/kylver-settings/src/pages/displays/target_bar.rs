// SPDX-License-Identifier: MIT

use std::rc::Rc;

use kylver_kit::{IconName, KylverLook};
use kylver_protocol::ipc::{OutputSummary, TearingPolicy};
use rune::{Cursor, El, Tx, col, row, text};

use super::{is_independent_output, selected_display};
use crate::controls::{
    BadgeTone, OwnedSegmentChoice, PickHandler, action_button, badge_pill, card_surface,
    panel_border, row_desc_font, row_title_font, segmented_toggles_owned, small_medium_font,
};
use crate::display_identity::{DisplayIdentity, display_identities, format_display_label};
use crate::state::SettingsState;

const HIGH_REFRESH_BADGE_THRESHOLD_MHZ: u32 = 119_500;

struct TargetView<'a> {
    selected: &'a OutputSummary,
    identity: &'a DisplayIdentity,
    all_outputs: &'a [OutputSummary],
    is_identifying: bool,
}

pub(crate) fn target_bar(state: &SettingsState) -> Option<El> {
    if !state.search_query.text.trim().is_empty() {
        return None;
    }
    let selected = selected_display(state)?;
    let outputs = &state.display_draft_outputs;
    let identities = display_identities(outputs);
    let sel_id = identities.iter().find(|id| id.connector == selected.name)?;
    let look = &state.look;
    let is_identifying =
        state.display_canvas_state.identify_target.as_deref() == Some(selected.name.as_str());
    let target = TargetView {
        selected,
        identity: sel_id,
        all_outputs: outputs,
        is_identifying,
    };

    let mut inner = col()
        .key("displays-target-bar-inner")
        .w_full()
        .max_w(crate::view::WIDE_CONTENT_MAX_WIDTH)
        .min_w(0.0)
        .gap(8.0)
        .child(primary_row(look, target));

    if is_identifying {
        inner = inner.child(identify_banner(look, selected, sel_id));
    }

    if outputs.len() >= 2 {
        inner = inner.child(selector_groups(look, selected, outputs, &identities));
    }

    Some(
        col()
            .key("displays-target-bar")
            .w_full()
            .px(20.0)
            .py(10.0)
            .items_center()
            .fill(card_surface(look))
            .border_sides([0.0, 0.0, 1.0, 0.0], panel_border(look))
            .child(inner),
    )
}

fn primary_row(look: &KylverLook, target: TargetView<'_>) -> El {
    let TargetView {
        selected,
        identity,
        all_outputs,
        is_identifying,
    } = target;
    let conn = selected.name.clone();
    let identify_btn = action_button(
        look,
        "displays-identify".to_owned(),
        if is_identifying {
            "Hide Identify"
        } else {
            "Identify"
        },
        Some(IconName::Monitor),
        is_identifying,
        false,
        move |s, _| s.identify_display(&conn),
    );
    let detail = output_detail_line(selected, all_outputs);

    row()
        .key(format!("displays-selected-header-{}", selected.name))
        .w_full()
        .gap(10.0)
        .items_center()
        .child(look.icon_el(IconName::Monitor, 16.0, look.kit.c.icon_accent))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(1.0)
                .child(
                    text(identity.full_label.clone())
                        .key("displays-target-title")
                        .font(row_title_font(look))
                        .color(look.kit.c.text_base)
                        .truncate(),
                )
                .child(
                    text(detail)
                        .font(row_desc_font(look))
                        .color(look.kit.c.text_muted)
                        .truncate(),
                ),
        )
        .child(target_badges(look, selected, all_outputs))
        .child(identify_btn)
}

fn output_detail_line(selected: &OutputSummary, all_outputs: &[OutputSummary]) -> String {
    let mut parts = Vec::new();
    if selected.enabled {
        parts.push(format!("{} \u{00D7} {}", selected.width, selected.height));
        if selected.refresh_mhz > 0 {
            parts.push(super::format_refresh_label(selected.refresh_mhz));
        }
        if let Some(target) = mirror_target_name(selected) {
            parts.push(format!(
                "Mirroring {}",
                format_display_label(all_outputs, target)
            ));
        }
    } else {
        parts.push("Disabled".to_owned());
    }
    if !selected.serial.trim().is_empty() {
        parts.push(format!("S/N {}", selected.serial.trim()));
    }
    parts.join(" \u{00B7} ")
}

fn mirror_target_name(output: &OutputSummary) -> Option<&str> {
    output
        .mirror_of
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn identify_banner(look: &KylverLook, selected: &OutputSummary, identity: &DisplayIdentity) -> El {
    let c = &look.kit.c;
    let serial_note = if selected.serial.trim().is_empty() {
        String::new()
    } else {
        format!(" \u{00B7} S/N {}", selected.serial.trim())
    };
    let msg = format!(
        "Identifying {}{serial_note}. Highlighted inside Settings; compositor screen overlays are not yet available.",
        identity.full_label
    );
    row()
        .key("displays-identify-banner")
        .role("status")
        .w_full()
        .px(12.0)
        .py(8.0)
        .gap(8.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(look.kit.alpha(c.bg_accent, 0.14))
        .border(1.0, look.kit.alpha(c.bg_accent, 0.45))
        .child(look.icon_el(IconName::Info, 14.0, c.text_accent))
        .child(
            text(msg)
                .font(row_desc_font(look))
                .color(c.text_accent)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .wrap(),
        )
}

fn selector_groups(
    look: &KylverLook,
    selected: &OutputSummary,
    outputs: &[OutputSummary],
    identities: &[DisplayIdentity],
) -> El {
    let independent: Vec<(&OutputSummary, &DisplayIdentity)> = outputs
        .iter()
        .zip(identities)
        .filter(|(o, _)| is_independent_output(o))
        .collect();
    let other: Vec<(&OutputSummary, &DisplayIdentity)> = outputs
        .iter()
        .zip(identities)
        .filter(|(o, _)| !is_independent_output(o))
        .collect();

    let mut strip = row()
        .w_full()
        .min_w(0.0)
        .gap(12.0)
        .flex_wrap()
        .items_center();

    if !independent.is_empty() {
        let choices: Vec<OwnedSegmentChoice> = independent
            .into_iter()
            .map(|(out, id)| {
                let conn = out.name.clone();
                let active = out.name == selected.name;
                (
                    id.short_label.clone(),
                    active,
                    Rc::new(move |s: &mut SettingsState, _: &mut Tx| {
                        s.select_display(&conn);
                    }) as PickHandler,
                )
            })
            .collect();
        strip = strip.child(segmented_toggles_owned(
            look,
            "displays-selector-pills",
            choices,
        ));
    }

    if !other.is_empty() {
        strip = strip.child(other_output_pills(look, selected, &other, identities));
    }

    strip
}

struct OtherPill<'a> {
    out: &'a OutputSummary,
    label: String,
    a11y_label: String,
    active: bool,
}

fn format_other_status(out: &OutputSummary, identities: &[DisplayIdentity]) -> String {
    if !out.enabled {
        return "Off".to_owned();
    }
    let Some(target) = mirror_target_name(out) else {
        return "Inactive".to_owned();
    };
    let target_label = identities
        .iter()
        .find(|id| id.connector == target)
        .map_or(target, |id| id.short_label.as_str());
    format!("Mirrors {target_label}")
}

fn other_output_pills(
    look: &KylverLook,
    selected: &OutputSummary,
    other: &[(&OutputSummary, &DisplayIdentity)],
    identities: &[DisplayIdentity],
) -> El {
    let mut group = row()
        .key("displays-other-selector-group")
        .gap(6.0)
        .flex_wrap()
        .items_center()
        .child(
            text("Disabled & mirrored:")
                .font(small_medium_font(look))
                .color(look.kit.c.text_muted),
        );

    for &(out, id) in other {
        let active = out.name == selected.name;
        let status = format_other_status(out, identities);
        let label = format!("{} \u{00B7} {status}", id.short_label);
        let a11y_label = format!("{} \u{00B7} {status}", id.full_label);
        group = group.child(other_output_pill(
            look,
            OtherPill {
                out,
                label,
                a11y_label,
                active,
            },
        ));
    }
    group
}

fn other_output_pill(look: &KylverLook, pill: OtherPill<'_>) -> El {
    let OtherPill {
        out,
        label,
        a11y_label,
        active,
    } = pill;
    let kit = &look.kit;
    let c = &kit.c;
    let conn = out.name.clone();
    let (fill, border, ink) = if active {
        (
            kit.alpha(c.bg_accent, 0.18),
            kit.alpha(c.bg_accent, 0.55),
            c.text_accent,
        )
    } else {
        (look.fill.muted, panel_border(look), c.text_muted)
    };
    row()
        .key(format!("displays-other-selector-{}", out.name))
        .role("button")
        .label(a11y_label)
        .checked(active)
        .min_h(26.0)
        .px(10.0)
        .py(3.0)
        .items_center()
        .radius(look.round(6.0))
        .fill(fill)
        .border(1.0, border)
        .hover(c.hover)
        .press(c.pressed)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(move |s: &mut SettingsState, _: &mut Tx| {
            s.select_display(&conn);
        })
        .child(
            text(label)
                .font(small_medium_font(look))
                .color(ink)
                .a11y_hidden(),
        )
}

fn refresh_badge(look: &KylverLook, selected: &OutputSummary, mut badges: El) -> El {
    if selected.enabled && selected.refresh_mhz > 0 {
        let hz_tone = if selected.refresh_mhz >= HIGH_REFRESH_BADGE_THRESHOLD_MHZ {
            BadgeTone::Accent
        } else {
            BadgeTone::Muted
        };
        badges = badges.child(badge_pill(
            look,
            super::format_refresh_label(selected.refresh_mhz),
            hz_tone,
        ));
    }
    badges
}

fn is_vrr_active(selected: &OutputSummary) -> bool {
    selected.enabled && selected.vrr_capable && selected.vrr_active
}

fn target_badges(look: &KylverLook, selected: &OutputSummary, all_outputs: &[OutputSummary]) -> El {
    let (kind_label, kind_tone) = if selected.internal {
        ("Internal", BadgeTone::Accent)
    } else {
        ("External", BadgeTone::Muted)
    };
    let mut badges = row()
        .gap(6.0)
        .items_center()
        .child(badge_pill(look, kind_label, kind_tone));
    if selected.focused {
        badges = badges.child(badge_pill(look, "Focused", BadgeTone::Accent));
    }
    badges = refresh_badge(look, selected, badges);
    if is_vrr_active(selected) {
        badges = badges.child(badge_pill(look, "VRR Active", BadgeTone::Accent));
    }
    append_status_badge(look, selected, all_outputs, badges)
}

fn append_status_badge(
    look: &KylverLook,
    selected: &OutputSummary,
    all_outputs: &[OutputSummary],
    mut badges: El,
) -> El {
    if !selected.enabled {
        badges = badges.child(badge_pill(look, "Disabled", BadgeTone::Danger));
    } else if let Some(target) = mirror_target_name(selected) {
        badges = badges.child(badge_pill(
            look,
            format!("Mirror of {}", format_display_label(all_outputs, target)),
            BadgeTone::Accent,
        ));
    } else if selected.async_flip_capable && selected.tearing != TearingPolicy::Off {
        badges = badges.child(badge_pill(
            look,
            format!("Tearing: {}", selected.tearing.label()),
            BadgeTone::Accent,
        ));
    }
    badges
}
