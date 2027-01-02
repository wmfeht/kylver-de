// SPDX-License-Identifier: MIT

use kylver_kit::KylverLook;
use rune::{El, col, row, text};

use super::btn_32;
use crate::controls::{
    BadgeTone, action_button, badge_pill, card_surface, danger_action_button, mono_font,
    readable_body_ink, row_desc_font, row_title_font,
};
use crate::host::{DesktopPermissionAction, DesktopWidgetAuditEntry, DesktopWidgetPermissionRule};
use crate::state::SettingsState;

pub(super) fn subview_rows(state: &SettingsState, look: &KylverLook) -> Vec<Option<El>> {
    let snap = &state.desktop_widgets.snapshot;
    let mut rows = Vec::new();
    if snap.permission_rules.is_empty() {
        rows.push(Some(empty_note(
            look,
            "No desktop widget permission rules require review yet.",
        )));
    } else {
        for rule in &snap.permission_rules {
            rows.push(Some(rule_row(look, rule)));
        }
    }
    rows.push(Some(audit_section(look, &snap.audit_entries)));
    rows
}

fn empty_note(look: &KylverLook, msg: &str) -> El {
    let c = &look.kit.c;
    let ink = readable_body_ink(look, c.bg_base, card_surface(look), c.text_base);
    row()
        .key("settings-row-desktop-widgets-permissions")
        .w_full()
        .min_w(0.0)
        .px(look.space.lg)
        .py(look.space.md)
        .child(
            text(msg.to_owned())
                .font(row_desc_font(look))
                .color(ink)
                .wrap(),
        )
}

fn rule_row(look: &KylverLook, rule: &DesktopWidgetPermissionRule) -> El {
    let c = &look.kit.c;
    let title_ink = readable_body_ink(look, c.bg_base, card_surface(look), c.text_strong);
    let desc_ink = readable_body_ink(look, c.bg_base, card_surface(look), c.text_base);

    let tone = match rule.decision.as_str() {
        "granted" => BadgeTone::Success,
        "denied" | "revoked" => BadgeTone::Danger,
        _ => BadgeTone::Warning,
    };
    let mut info = col()
        .grow(1.0)
        .min_w(0.0)
        .gap(look.space.xxs)
        .child(
            row()
                .min_w(0.0)
                .gap(look.space.sm)
                .items_center()
                .flex_wrap()
                .child(
                    text(format!("{} \u{00B7} {}", rule.placement_id, rule.rule_id))
                        .font(row_title_font(look))
                        .color(title_ink)
                        .wrap(),
                )
                .child(badge_pill(look, rule.decision.clone(), tone)),
        )
        .child(
            text(format!(
                "Origin: {} \u{00B7} Revision: {}",
                rule.origin, rule.grant_revision
            ))
            .font(row_desc_font(look))
            .color(desc_ink)
            .wrap(),
        );
    if !rule.detail.is_empty() {
        info = info.child(
            text(rule.detail.clone())
                .font(mono_font(look))
                .color(desc_ink)
                .wrap(),
        );
    }

    row()
        .key(format!(
            "desktop-perm-row-{}-{}",
            rule.placement_id, rule.rule_id
        ))
        .w_full()
        .min_w(0.0)
        .px(look.space.lg)
        .py(look.space.md)
        .gap(look.space.md)
        .items_center()
        .flex_wrap()
        .child(info)
        .child(rule_actions(look, rule))
}

fn rule_actions(look: &KylverLook, rule: &DesktopWidgetPermissionRule) -> El {
    let p_allow = rule.placement_id.clone();
    let r_allow = rule.rule_id.clone();
    let p_deny = rule.placement_id.clone();
    let r_deny = rule.rule_id.clone();
    let p_revoke = rule.placement_id.clone();
    let r_revoke = rule.rule_id.clone();
    let is_granted = rule.decision == "granted";

    row()
        .min_w(0.0)
        .gap(look.space.sm)
        .items_center()
        .flex_wrap()
        .child(btn_32(action_button(
            look,
            format!("desktop-perm-allow-{}-{}", rule.placement_id, rule.rule_id),
            "Allow",
            None,
            !is_granted,
            false,
            move |s, _| {
                s.set_desktop_widget_permission(&p_allow, &r_allow, DesktopPermissionAction::Grant)
            },
        )))
        .child(btn_32(action_button(
            look,
            format!("desktop-perm-deny-{}-{}", rule.placement_id, rule.rule_id),
            "Deny",
            None,
            false,
            false,
            move |s, _| {
                s.set_desktop_widget_permission(&p_deny, &r_deny, DesktopPermissionAction::Deny)
            },
        )))
        .child(btn_32(danger_action_button(
            look,
            format!("desktop-perm-revoke-{}-{}", rule.placement_id, rule.rule_id),
            "Revoke",
            None,
            !is_granted,
            move |s, _| {
                s.set_desktop_widget_permission(
                    &p_revoke,
                    &r_revoke,
                    DesktopPermissionAction::Revoke,
                )
            },
        )))
}

fn audit_section(look: &KylverLook, entries: &[DesktopWidgetAuditEntry]) -> El {
    let c = &look.kit.c;
    let title_ink = readable_body_ink(look, c.bg_base, card_surface(look), c.text_strong);
    let desc_ink = readable_body_ink(look, c.bg_base, card_surface(look), c.text_base);

    let mut box_col = col()
        .key("settings-row-desktop-widgets-audit")
        .w_full()
        .min_w(0.0)
        .px(look.space.lg)
        .py(look.space.md)
        .gap(look.space.xs)
        .child(
            text("Redacted audit log")
                .font(row_title_font(look))
                .color(title_ink)
                .wrap(),
        )
        .child(
            text("Records outcome, rule ID, timing (ms), and byte counts only. Arguments, outputs, and IPC payloads are omitted.")
                .font(row_desc_font(look))
                .color(desc_ink)
                .wrap(),
        );

    if entries.is_empty() {
        box_col = box_col.child(
            text("No permission executions recorded.")
                .font(row_desc_font(look))
                .color(desc_ink)
                .wrap(),
        );
        return box_col;
    }

    for entry in entries.iter().rev().take(12) {
        let line = format!(
            "{} \u{00B7} {} \u{00B7} {} \u{00B7} {} ms \u{00B7} {} B",
            entry.placement_id, entry.rule_id, entry.outcome, entry.timing_ms, entry.byte_count
        );
        box_col = box_col.child(text(line).font(mono_font(look)).color(desc_ink).wrap());
    }
    box_col
}
