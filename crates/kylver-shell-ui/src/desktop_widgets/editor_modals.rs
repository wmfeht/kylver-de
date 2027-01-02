// SPDX-License-Identifier: MIT

use kylver_kit::look::KylverLook;
use rune::{El, TextStyle, col, el, row, spacer, text};

use super::editor_types::{PermissionApprovalModalState, PermissionRulePrompt, WidgetChooserItem};
use super::theme_util::{DesktopChromePalette, EDITOR_ACTION_HEIGHT_PX};

#[derive(Clone, Copy)]
pub(super) struct UiCtx<'a> {
    pub(super) look: &'a KylverLook,
    pub(super) palette: &'a DesktopChromePalette,
}

impl UiCtx<'_> {
    pub(super) fn small_size(self) -> f32 {
        (self.look.base_font_size - 1.0).max(11.0)
    }

    pub(super) fn button(self, key: String, label: &str, accent: bool) -> El {
        let border = if accent {
            self.palette.border_focus
        } else {
            self.palette.border_base
        };
        let fg = if accent {
            self.palette.text_strong
        } else {
            self.palette.text_base
        };
        el().key(key)
            .h(EDITOR_ACTION_HEIGHT_PX)
            .pl(self.look.space.md)
            .pr(self.look.space.md)
            .radius(self.palette.action_radius)
            .fill(self.palette.surface_elevated)
            .border(1.0, border)
            .center()
            .child(ui_text(label, self.look.base_font_size, 500.0, fg))
    }
}

pub(super) fn ui_text(value: impl Into<String>, size: f32, weight: f32, color: rune::Color) -> El {
    let lh = (size * 1.35).round().max(size + 2.0);
    text(value.into())
        .font(TextStyle::new(size, weight).lh(lh))
        .color(color)
}

pub(super) fn build_chooser_modal(items: &[WidgetChooserItem], ctx: UiCtx<'_>) -> El {
    let (look, palette) = (ctx.look, ctx.palette);
    let mut list = col().gap(look.space.sm).w_full();
    if items.is_empty() {
        list = list.child(ui_text(
            "No desktop widgets installed",
            look.base_font_size,
            400.0,
            palette.text_muted,
        ));
    } else {
        for item in items {
            list = list.child(build_chooser_row(item, ctx));
        }
    }
    el().key("desktop-editor-chooser")
        .padding(look.space.lg)
        .radius(palette.panel_radius)
        .fill(palette.surface_raised)
        .border(1.0, palette.border_base)
        .w(420.0)
        .child(
            col()
                .gap(look.space.md)
                .child(ui_text(
                    "Add desktop widget",
                    look.base_font_size + 3.0,
                    700.0,
                    palette.text_strong,
                ))
                .child(ui_text(
                    "Installing a widget folder never starts it automatically.",
                    ctx.small_size(),
                    400.0,
                    palette.text_muted,
                ))
                .child(list),
        )
}

fn build_chooser_row(item: &WidgetChooserItem, ctx: UiCtx<'_>) -> El {
    let (look, palette, small) = (ctx.look, ctx.palette, ctx.small_size());
    let perms_label = if item.missing_permissions.is_empty() {
        "Permissions: none required".to_owned()
    } else {
        format!(
            "Missing permissions: {}",
            item.missing_permissions.join(", ")
        )
    };
    el().key(format!("desktop-chooser-{}", item.id))
        .padding(look.space.md)
        .radius(palette.action_radius)
        .fill(palette.surface_elevated)
        .border(1.0, palette.border_base)
        .child(
            col()
                .gap(look.space.xs)
                .child(
                    row()
                        .gap(look.space.sm)
                        .child(ui_text(
                            item.title.clone(),
                            look.base_font_size,
                            600.0,
                            palette.text_strong,
                        ))
                        .child(spacer())
                        .child(ui_text(
                            format!("v{}", item.version),
                            small,
                            400.0,
                            palette.text_muted,
                        )),
                )
                .child(ui_text(
                    format!(
                        "Source: {} · {}",
                        item.author_source, item.fixture_preview_label
                    ),
                    small,
                    400.0,
                    palette.text_base,
                ))
                .child(ui_text(perms_label, small, 400.0, palette.text_muted))
                .child(ctx.button(
                    format!("desktop-chooser-add-{}", item.id),
                    "Add widget",
                    true,
                )),
        )
}

pub(super) fn build_permission_modal(modal: &PermissionApprovalModalState, ctx: UiCtx<'_>) -> El {
    let (look, palette) = (ctx.look, ctx.palette);
    let mut rules_col = col().gap(look.space.sm).w_full();
    for rule in &modal.rules {
        rules_col = rules_col.child(build_permission_rule_card(rule, ctx));
    }
    el().key("desktop-permission-modal")
        .padding(look.space.lg)
        .radius(palette.panel_radius)
        .fill(palette.surface_raised)
        .border(1.0, palette.border_focus)
        .w(480.0)
        .child(
            col()
                .gap(look.space.md)
                .child(ui_text(
                    "Review widget permissions",
                    look.base_font_size + 3.0,
                    700.0,
                    palette.text_strong,
                ))
                .child(ui_text(
                    format!("{} ({})", modal.plugin_title, modal.placement_id),
                    look.base_font_size,
                    500.0,
                    palette.text_base,
                ))
                .child(rules_col),
        )
}

fn build_permission_rule_card(rule: &PermissionRulePrompt, ctx: UiCtx<'_>) -> El {
    let (look, palette, small) = (ctx.look, ctx.palette, ctx.small_size());
    let cmd_line = if rule.args_display.is_empty() {
        rule.target_or_command.clone()
    } else {
        format!("{} {}", rule.target_or_command, rule.args_display.join(" "))
    };
    el().key(format!("desktop-perm-rule-{}", rule.rule_id))
        .padding(look.space.md)
        .radius(palette.action_radius)
        .fill(palette.surface_elevated)
        .border(1.0, palette.border_base)
        .child(
            col()
                .gap(look.space.xs)
                .child(ui_text(
                    format!("{} · {}", rule.kind_label, rule.rule_id),
                    look.base_font_size,
                    600.0,
                    palette.text_strong,
                ))
                .child(ui_text(
                    format!("Target: {cmd_line}"),
                    small,
                    400.0,
                    palette.text_base,
                ))
                .child(ui_text(
                    format!(
                        "Trigger: {} · Frequency: {} · Origin: {}",
                        rule.trigger, rule.frequency, rule.plugin_origin
                    ),
                    small,
                    400.0,
                    palette.text_muted,
                ))
                .child(ui_text(
                    format!("Returns: {}", rule.returned_data),
                    small,
                    400.0,
                    palette.text_muted,
                ))
                .children(
                    rule.reason
                        .as_deref()
                        .filter(|r| !r.trim().is_empty())
                        .map(|reason| {
                            ui_text(format!("Reason: {reason}"), small, 400.0, palette.text_base)
                        }),
                )
                .child(
                    row()
                        .gap(look.space.sm)
                        .child(ctx.button(
                            format!("desktop-perm-allow-{}", rule.rule_id),
                            "Allow",
                            true,
                        ))
                        .child(ctx.button(
                            format!("desktop-perm-deny-{}", rule.rule_id),
                            "Deny",
                            false,
                        )),
                ),
        )
}

pub(super) fn build_conflict_banner(conflicting_ids: &[String], ctx: UiCtx<'_>) -> El {
    let (look, palette, small) = (ctx.look, ctx.palette, ctx.small_size());
    let summary = if conflicting_ids.is_empty() {
        "Configuration file changed on disk.".to_owned()
    } else {
        format!(
            "Configuration changed on disk (conflicts: {}).",
            conflicting_ids.join(", ")
        )
    };
    el().key("desktop-editor-conflict")
        .padding(look.space.md)
        .radius(palette.action_radius)
        .fill(palette.surface_elevated)
        .border(1.0, palette.text_danger)
        .child(
            row()
                .gap(look.space.sm)
                .child(ui_text(summary, small, 500.0, palette.text_strong))
                .child(spacer())
                .child(ctx.button("desktop-conflict-reload".to_owned(), "Reload", false))
                .child(ctx.button("desktop-conflict-keep".to_owned(), "Keep draft", true)),
        )
}
