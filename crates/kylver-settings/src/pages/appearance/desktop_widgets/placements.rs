// SPDX-License-Identifier: MIT

use kylver_kit::{IconName, KylverLook};
use rune::{El, col, row, text};

use super::btn_32;
use crate::controls::{
    BadgeTone, action_button, badge_pill, card_surface, danger_action_button, readable_body_ink,
    row_desc_font, row_title_font,
};
use crate::host::DesktopWidgetPlacementSummary;
use crate::state::SettingsState;

pub(super) fn placement_rows(state: &SettingsState, look: &KylverLook) -> Vec<Option<El>> {
    state
        .desktop_widgets
        .snapshot
        .placements
        .iter()
        .map(|p| Some(placement_row(look, p)))
        .collect()
}

fn placement_row(look: &KylverLook, p: &DesktopWidgetPlacementSummary) -> El {
    let c = &look.kit.c;
    let title_ink = readable_body_ink(look, c.bg_base, card_surface(look), c.text_strong);
    let desc_ink = readable_body_ink(look, c.bg_base, card_surface(look), c.text_base);

    let (status_label, tone) = placement_badge(p);
    let details = format_placement_details(p);

    let mut info = col()
        .grow(1.0)
        .min_w(0.0)
        .gap(look.space.xxs)
        .child(
            row()
                .gap(look.space.sm)
                .items_center()
                .flex_wrap()
                .child(
                    text(p.id.clone())
                        .font(row_title_font(look))
                        .color(title_ink)
                        .wrap(),
                )
                .child(badge_pill(look, status_label, tone)),
        )
        .child(
            text(details)
                .font(row_desc_font(look))
                .color(desc_ink)
                .wrap(),
        );

    if let Some(reason) = &p.parked_reason {
        info = info.child(
            text(format!("Parked: {reason}"))
                .font(row_desc_font(look))
                .color(desc_ink)
                .wrap(),
        );
    }
    if let Some(err) = &p.last_error {
        info = info.child(
            text(format!("Last error: {err}"))
                .font(row_desc_font(look))
                .color(desc_ink)
                .wrap(),
        );
    }

    let actions = placement_actions(look, p);
    row()
        .key(format!("desktop-widget-row-{}", p.id))
        .w_full()
        .min_w(0.0)
        .px(look.space.lg)
        .py(look.space.md)
        .gap(look.space.md)
        .items_center()
        .flex_wrap()
        .child(info)
        .child(actions)
}

fn placement_badge(p: &DesktopWidgetPlacementSummary) -> (&'static str, BadgeTone) {
    if p.health_status == "quarantined" {
        ("Quarantined", BadgeTone::Danger)
    } else if p.health_status == "faulted" {
        ("Faulted", BadgeTone::Warning)
    } else if p.parked {
        ("Parked", BadgeTone::Warning)
    } else if !p.enabled {
        ("Disabled", BadgeTone::Muted)
    } else {
        ("Active", BadgeTone::Success)
    }
}

fn format_placement_details(p: &DesktopWidgetPlacementSummary) -> String {
    let opacity_text = if (p.requested_opacity - p.effective_opacity).abs() > 0.005 {
        format!(
            "opacity {:.0}% (capped from {:.0}%)",
            p.effective_opacity * 100.0,
            p.requested_opacity * 100.0
        )
    } else {
        format!("opacity {:.0}%", p.effective_opacity * 100.0)
    };
    let size_text = if (p.requested_size[0] - p.effective_size[0]).abs() > 0.5
        || (p.requested_size[1] - p.effective_size[1]).abs() > 0.5
    {
        format!(
            "{:.0}\u{00D7}{:.0} (requested {:.0}\u{00D7}{:.0})",
            p.effective_size[0], p.effective_size[1], p.requested_size[0], p.requested_size[1]
        )
    } else {
        format!(
            "{:.0}\u{00D7}{:.0}",
            p.effective_size[0], p.effective_size[1]
        )
    };
    format!(
        "{} \u{00B7} {} \u{00B7} {size_text} \u{00B7} {opacity_text}",
        p.plugin, p.output
    )
}

fn placement_actions(look: &KylverLook, p: &DesktopWidgetPlacementSummary) -> El {
    let mut actions = row()
        .min_w(0.0)
        .gap(look.space.sm)
        .items_center()
        .flex_wrap();
    if p.parked {
        let id = p.id.clone();
        actions = actions.child(btn_32(action_button(
            look,
            format!("desktop-widget-move-output-{}", p.id),
            "Move to current output",
            Some(IconName::Monitor),
            true,
            false,
            move |s, _| s.move_desktop_widget_to_current_output(&id),
        )));
    }
    if matches!(p.health_status.as_str(), "faulted" | "quarantined") {
        actions = append_recovery_actions(actions, look, p);
    }
    let toggle_id = p.id.clone();
    let next_enabled = !p.enabled;
    let export_id = p.id.clone();
    let remove_id = p.id.clone();
    actions
        .child(btn_32(action_button(
            look,
            format!("desktop-widget-toggle-{}", p.id),
            if p.enabled { "Disable" } else { "Enable" },
            None,
            false,
            false,
            move |s, _| s.set_desktop_widget_enabled(&toggle_id, next_enabled),
        )))
        .child(btn_32(action_button(
            look,
            format!("desktop-widget-export-{}", p.id),
            "Export",
            Some(IconName::Download),
            false,
            false,
            move |s, _| s.export_desktop_widget(&export_id),
        )))
        .child(btn_32(danger_action_button(
            look,
            format!("desktop-widget-remove-{}", p.id),
            "Remove",
            Some(IconName::Trash),
            false,
            move |s, _| s.remove_desktop_widget(&remove_id),
        )))
}

fn append_recovery_actions(
    actions: El,
    look: &KylverLook,
    p: &DesktopWidgetPlacementSummary,
) -> El {
    let retry_id = p.id.clone();
    let source_plugin = p.plugin.clone();
    actions
        .child(btn_32(action_button(
            look,
            format!("desktop-widget-retry-{}", p.id),
            "Retry",
            Some(IconName::Refresh),
            true,
            false,
            move |s, _| s.retry_desktop_widget(&retry_id),
        )))
        .child(btn_32(action_button(
            look,
            format!("desktop-widget-open-source-{}", p.id),
            "Open source",
            Some(IconName::Code),
            false,
            false,
            move |s, _| s.open_desktop_widget_source(&source_plugin),
        )))
}
