// SPDX-License-Identifier: MIT

use kylver_shell_core::WidgetHealthStatus;
use rune::{El, ScrollSpec, col, el, row, spacer};

use super::editor_modals::{UiCtx, ui_text};
use super::editor_types::PlacementInspectorModel;
use super::theme_util::MIN_HIT_TARGET_PX;

pub(super) fn build_inspector_panel(selected: &PlacementInspectorModel, ctx: UiCtx<'_>) -> El {
    let mut panel = build_inspector_header(selected, ctx);
    panel = append_numeric_controls(panel, selected, ctx);
    panel = append_toggle_controls(panel, selected, ctx);
    panel = append_inspector_actions(panel, ctx);
    panel = append_inspector_sections(panel, selected, ctx);
    el().key("desktop-editor-inspector")
        .padding(ctx.look.space.lg)
        .radius(ctx.palette.panel_radius)
        .fill(ctx.palette.surface_raised)
        .border(1.0, ctx.palette.border_base)
        .w(360.0)
        .min_h(0.0)
        .shrink()
        .child(
            col()
                .key("desktop-editor-inspector-scroll")
                .w_full()
                .min_h(0.0)
                .shrink()
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(panel),
        )
}

fn build_inspector_header(selected: &PlacementInspectorModel, ctx: UiCtx<'_>) -> El {
    let p = &selected.placement;
    let small = ctx.small_size();
    col()
        .gap(ctx.look.space.sm)
        .child(
            ui_text(
                p.id.clone(),
                ctx.look.base_font_size + 1.0,
                700.0,
                ctx.palette.text_strong,
            )
            .wrap(),
        )
        .child(
            ui_text(
                format!(
                    "Output: {} · Workspace: {} · Anchor: {:?}",
                    p.output, p.workspace, p.anchor
                ),
                small,
                400.0,
                ctx.palette.text_base,
            )
            .wrap(),
        )
}

fn stepper_row(key_prefix: &str, label: &str, value: String, ctx: UiCtx<'_>) -> El {
    let small = ctx.small_size();
    row()
        .gap(ctx.look.space.xs)
        .child(ui_text(
            format!("{label}: {value}"),
            small,
            400.0,
            ctx.palette.text_base,
        ))
        .child(spacer())
        .child(ctx.button(format!("{key_prefix}-dec"), "-", false))
        .child(ctx.button(format!("{key_prefix}-inc"), "+", false))
}

fn append_numeric_controls(panel: El, selected: &PlacementInspectorModel, ctx: UiCtx<'_>) -> El {
    let p = &selected.placement;
    panel
        .child(stepper_row(
            "desktop-inspector-x",
            "Offset X",
            format!("{:.0} px", p.offset[0]),
            ctx,
        ))
        .child(stepper_row(
            "desktop-inspector-y",
            "Offset Y",
            format!("{:.0} px", p.offset[1]),
            ctx,
        ))
        .child(stepper_row(
            "desktop-inspector-w",
            "Width",
            format!("{:.0} px", p.size[0]),
            ctx,
        ))
        .child(stepper_row(
            "desktop-inspector-h",
            "Height",
            format!("{:.0} px", p.size[1]),
            ctx,
        ))
        .child(stepper_row(
            "desktop-inspector-opacity",
            "Opacity",
            format!("{:.0}%", p.opacity * 100.0),
            ctx,
        ))
        .child(stepper_row(
            "desktop-inspector-z",
            "Layer Z",
            p.z.to_string(),
            ctx,
        ))
}

fn append_toggle_controls(panel: El, selected: &PlacementInspectorModel, ctx: UiCtx<'_>) -> El {
    let p = &selected.placement;
    panel
        .child(
            col()
                .gap(ctx.look.space.xs)
                .w_full()
                .child(ctx.button("desktop-inspector-anchor".to_owned(), "Cycle anchor", false))
                .child(ctx.button("desktop-inspector-workspace".to_owned(), "Workspace", false))
                .child(ctx.button(
                    "desktop-inspector-move-output".to_owned(),
                    "Move to current output",
                    false,
                )),
        )
        .child(
            row()
                .gap(ctx.look.space.xs)
                .child(ctx.button(
                    "desktop-inspector-interactive".to_owned(),
                    &format!("Allow interaction: {}", yes_no(p.interactive)),
                    p.interactive,
                ))
                .child(ctx.button(
                    "desktop-inspector-private".to_owned(),
                    &format!("Private: {}", yes_no(p.private)),
                    p.private,
                )),
        )
}

fn append_inspector_actions(panel: El, ctx: UiCtx<'_>) -> El {
    panel
        .child(
            row()
                .gap(ctx.look.space.xs)
                .child(ctx.button(
                    "desktop-inspector-forward".to_owned(),
                    "Move forward",
                    false,
                ))
                .child(ctx.button("desktop-inspector-back".to_owned(), "Move back", false)),
        )
        .child(
            row()
                .gap(ctx.look.space.xs)
                .child(ctx.button("desktop-inspector-dup".to_owned(), "Duplicate", false))
                .child(ctx.button(
                    "desktop-inspector-reset".to_owned(),
                    "Reset placement",
                    false,
                ))
                .child(ctx.button("desktop-inspector-remove".to_owned(), "Remove", false)),
        )
}

fn append_inspector_sections(
    mut panel: El,
    selected: &PlacementInspectorModel,
    ctx: UiCtx<'_>,
) -> El {
    if !selected.settings.is_empty() {
        panel = panel.child(build_settings_section(selected, ctx));
    }
    if !matches!(selected.health, WidgetHealthStatus::Healthy) {
        panel = panel.child(build_health_recovery(selected, ctx));
    }
    if !selected.accessible_actions.is_empty() {
        panel = panel.child(build_accessible_actions(selected, ctx));
    }
    if !selected.audit_summary.is_empty() {
        panel = panel.child(build_audit_summary(selected, ctx));
    }
    panel
}

fn build_settings_section(selected: &PlacementInspectorModel, ctx: UiCtx<'_>) -> El {
    let small = ctx.small_size();
    let mut section = col().gap(ctx.look.space.xs).child(ui_text(
        "Plugin settings",
        small,
        600.0,
        ctx.palette.text_strong,
    ));
    for field in &selected.settings {
        let mode = if field.has_override {
            "Override"
        } else if field.follow_theme {
            "Follow theme"
        } else {
            "Default"
        };
        section = section.child(
            row()
                .gap(ctx.look.space.xs)
                .child(
                    ui_text(
                        format!("{}: {} ({mode})", field.label, field.value_display),
                        small,
                        400.0,
                        ctx.palette.text_base,
                    )
                    .wrap(),
                )
                .child(spacer())
                .child(ctx.button(
                    format!("desktop-setting-follow-{}", field.key),
                    "Follow theme",
                    field.follow_theme && !field.has_override,
                ))
                .child(
                    el().key(format!("desktop-setting-reset-{}", field.key))
                        .min_h(MIN_HIT_TARGET_PX)
                        .min_w(MIN_HIT_TARGET_PX)
                        .pl(ctx.look.space.xs)
                        .pr(ctx.look.space.xs)
                        .center()
                        .child(ui_text("Reset", small, 500.0, ctx.palette.text_muted)),
                ),
        );
    }
    section
}

fn build_health_recovery(selected: &PlacementInspectorModel, ctx: UiCtx<'_>) -> El {
    let small = ctx.small_size();
    let detail = selected
        .last_error
        .as_deref()
        .unwrap_or("Widget requires attention.");
    el().key("desktop-health-recovery")
        .padding(ctx.look.space.sm)
        .radius(ctx.palette.action_radius)
        .fill(ctx.palette.surface_elevated)
        .border(1.0, ctx.palette.text_danger)
        .child(
            col()
                .gap(ctx.look.space.xs)
                .child(
                    ui_text(
                        format!("Status: {} — {detail}", selected.health.as_str()),
                        small,
                        500.0,
                        ctx.palette.text_danger,
                    )
                    .wrap(),
                )
                .child(
                    row()
                        .gap(ctx.look.space.xs)
                        .child(ctx.button("desktop-health-retry".to_owned(), "Retry", true))
                        .child(ctx.button(
                            "desktop-health-open-source".to_owned(),
                            "Open source",
                            false,
                        ))
                        .child(ctx.button("desktop-health-disable".to_owned(), "Disable", false)),
                ),
        )
}

fn build_accessible_actions(selected: &PlacementInspectorModel, ctx: UiCtx<'_>) -> El {
    let small = ctx.small_size();
    let mut section = col().gap(ctx.look.space.xs).child(ui_text(
        "Accessible actions",
        small,
        600.0,
        ctx.palette.text_strong,
    ));
    for act in &selected.accessible_actions {
        section = section.child(ctx.button(
            format!("desktop-a11y-action-{}", act.key),
            &format!("{} ({})", act.label, act.role),
            act.pressed,
        ));
    }
    section
}

fn build_audit_summary(selected: &PlacementInspectorModel, ctx: UiCtx<'_>) -> El {
    let small = ctx.small_size();
    let mut section = col().gap(ctx.look.space.xs).child(ui_text(
        "Recent activity (redacted)",
        small,
        600.0,
        ctx.palette.text_strong,
    ));
    for row_item in &selected.audit_summary {
        section = section.child(
            ui_text(
                format!(
                    "{} · {} · {} ms · {} B",
                    row_item.rule_id, row_item.outcome, row_item.timing_ms, row_item.byte_count
                ),
                small,
                400.0,
                ctx.palette.text_muted,
            )
            .wrap(),
        );
    }
    section
}

const fn yes_no(flag: bool) -> &'static str {
    if flag { "On" } else { "Off" }
}
