// SPDX-License-Identifier: MIT

use kylver_core::desktop_widgets::placement::SnapAxis;
use kylver_kit::look::KylverLook;
use kylver_shell_core::WidgetHealthStatus;
use rune::{El, col, el, row, spacer};

use super::editor_modals::{
    UiCtx, build_chooser_modal, build_conflict_banner, build_permission_modal, ui_text,
};
use super::editor_types::{DesktopEditorOverlayModel, PlacementInspectorModel};
use super::theme_util::{DesktopChromePalette, EDITOR_HANDLE_SIZE_PX, MIN_HIT_TARGET_PX};

#[must_use]
pub fn render_desktop_editor_overlay(model: &DesktopEditorOverlayModel, look: &KylverLook) -> El {
    let palette = DesktopChromePalette::from_look(look);
    let ctx = UiCtx {
        look,
        palette: &palette,
    };
    let mut root = col()
        .key("desktop-editor-overlay")
        .padding(look.space.lg)
        .gap(look.space.md)
        .fill(palette.canvas_scrim)
        .w_full()
        .h_full()
        .child(build_editor_toolbar(model, ctx));
    root = append_editor_alerts(root, model, ctx);
    root = root.child(build_editor_body(model, ctx));
    append_editor_modals(root, model, ctx)
}

fn append_editor_alerts(mut root: El, model: &DesktopEditorOverlayModel, ctx: UiCtx<'_>) -> El {
    if let Some(err) = &model.last_save_error {
        root = root.child(
            el().key("desktop-editor-save-error")
                .padding(ctx.look.space.sm)
                .radius(ctx.palette.action_radius)
                .fill(ctx.palette.surface_elevated)
                .border(1.0, ctx.palette.text_danger)
                .child(ui_text(
                    err.clone(),
                    ctx.small_size(),
                    500.0,
                    ctx.palette.text_danger,
                )),
        );
    }
    if let Some(conflict) = &model.conflict_prompt {
        root = root.child(build_conflict_banner(&conflict.conflicting_ids, ctx));
    }
    root
}

fn append_editor_modals(mut root: El, model: &DesktopEditorOverlayModel, ctx: UiCtx<'_>) -> El {
    if model.show_chooser {
        root = root.child(build_chooser_modal(&model.chooser_items, ctx));
    }
    if let Some(perm) = &model.permission_modal {
        root = root.child(build_permission_modal(perm, ctx));
    }
    root
}

fn build_editor_body(model: &DesktopEditorOverlayModel, ctx: UiCtx<'_>) -> El {
    let mut body = row().gap(ctx.look.space.lg).w_full();
    if let Some(selected) = &model.selected {
        body = body
            .child(build_selection_stage(selected, &model.snap_guides, ctx))
            .child(spacer())
            .child(build_inspector_panel(selected, ctx));
    } else if !model.show_chooser {
        body = body.child(build_empty_state(ctx));
    }
    body
}

fn build_empty_state(ctx: UiCtx<'_>) -> El {
    el().key("desktop-editor-empty")
        .padding(ctx.look.space.lg)
        .radius(ctx.palette.panel_radius)
        .fill(ctx.palette.surface_raised)
        .border(1.0, ctx.palette.border_base)
        .child(
            col()
                .gap(ctx.look.space.sm)
                .child(ui_text(
                    "No desktop widgets",
                    ctx.look.base_font_size,
                    600.0,
                    ctx.palette.text_strong,
                ))
                .child(ctx.button("desktop-empty-add".to_owned(), "Add widget", true)),
        )
}

fn build_editor_toolbar(model: &DesktopEditorOverlayModel, ctx: UiCtx<'_>) -> El {
    let title = if model.editing {
        "Edit desktop widgets"
    } else {
        "Desktop widgets"
    };
    el().key("desktop-editor-toolbar")
        .padding(ctx.look.space.sm)
        .radius(ctx.palette.panel_radius)
        .fill(ctx.palette.surface_raised)
        .border(1.0, ctx.palette.border_base)
        .child(
            row()
                .gap(ctx.look.space.sm)
                .child(ui_text(
                    title,
                    ctx.look.base_font_size + 1.0,
                    600.0,
                    ctx.palette.text_strong,
                ))
                .child(spacer())
                .child(ctx.button("desktop-editor-add".to_owned(), "Add widget", false))
                .child(ctx.button("desktop-editor-undo".to_owned(), "Undo", false))
                .child(ctx.button("desktop-editor-redo".to_owned(), "Redo", false))
                .child(ctx.button("desktop-editor-cancel".to_owned(), "Cancel", false))
                .child(ctx.button("desktop-editor-done".to_owned(), "Done", true)),
        )
}

fn build_selection_stage(
    selected: &PlacementInspectorModel,
    guides: &[kylver_core::desktop_widgets::placement::SnapGuide],
    ctx: UiCtx<'_>,
) -> El {
    let mut stage = col().gap(ctx.look.space.xs);
    for (idx, guide) in guides.iter().enumerate() {
        let axis_label = match guide.axis {
            SnapAxis::Vertical => "Vertical snap guide",
            SnapAxis::Horizontal => "Horizontal snap guide",
        };
        stage = stage.child(build_snap_guide_badge(idx, axis_label, guide.position, ctx));
    }
    stage.child(build_selection_frame(selected.resolved_rect, ctx))
}

fn build_snap_guide_badge(idx: usize, axis_label: &str, position: f32, ctx: UiCtx<'_>) -> El {
    el().key(format!("desktop-snap-guide-{idx}"))
        .pl(ctx.look.space.xs)
        .pr(ctx.look.space.xs)
        .pt(2.0)
        .pb(2.0)
        .fill(ctx.palette.surface_elevated)
        .border(1.0, ctx.palette.guide_accent)
        .child(ui_text(
            format!("{axis_label} @ {position:.0} px"),
            ctx.small_size(),
            500.0,
            ctx.palette.text_strong,
        ))
}

fn build_selection_frame(rect: [f32; 4], ctx: UiCtx<'_>) -> El {
    let dims = format!("{} × {} px", rect[2].round() as i32, rect[3].round() as i32);
    let handle_sz = EDITOR_HANDLE_SIZE_PX.max(MIN_HIT_TARGET_PX);
    el().key("desktop-selection-frame")
        .padding(ctx.look.space.sm)
        .radius(ctx.palette.action_radius)
        .border(2.0, ctx.palette.border_focus)
        .child(
            row()
                .gap(ctx.look.space.sm)
                .child(
                    el().key("desktop-dimensions-badge")
                        .pl(ctx.look.space.sm)
                        .pr(ctx.look.space.sm)
                        .pt(ctx.look.space.xs)
                        .pb(ctx.look.space.xs)
                        .radius(ctx.palette.action_radius)
                        .fill(ctx.palette.surface_elevated)
                        .child(ui_text(
                            dims,
                            ctx.small_size(),
                            500.0,
                            ctx.palette.text_strong,
                        )),
                )
                .child(
                    el().key("desktop-resize-handle-se")
                        .size(handle_sz, handle_sz)
                        .radius(ctx.palette.action_radius)
                        .fill(ctx.palette.surface_elevated)
                        .border(1.0, ctx.palette.border_focus),
                ),
        )
}

fn build_inspector_panel(selected: &PlacementInspectorModel, ctx: UiCtx<'_>) -> El {
    let mut panel = build_inspector_header(selected, ctx);
    panel = append_inspector_actions(panel, ctx);
    panel = append_inspector_sections(panel, selected, ctx);
    el().key("desktop-editor-inspector")
        .padding(ctx.look.space.lg)
        .radius(ctx.palette.panel_radius)
        .fill(ctx.palette.surface_raised)
        .border(1.0, ctx.palette.border_base)
        .w(340.0)
        .child(panel)
}

fn build_inspector_header(selected: &PlacementInspectorModel, ctx: UiCtx<'_>) -> El {
    let p = &selected.placement;
    let small = ctx.small_size();
    col()
        .gap(ctx.look.space.sm)
        .child(ui_text(
            p.id.clone(),
            ctx.look.base_font_size + 1.0,
            700.0,
            ctx.palette.text_strong,
        ))
        .child(ui_text(
            format!(
                "Output: {} · Workspace: {} · Z: {}",
                p.output, p.workspace, p.z
            ),
            small,
            400.0,
            ctx.palette.text_base,
        ))
        .child(ui_text(
            format!(
                "Offset: ({:.0}, {:.0}) · Size: ({:.0}, {:.0}) · Opacity: {:.0}%",
                p.offset[0],
                p.offset[1],
                p.size[0],
                p.size[1],
                p.opacity * 100.0
            ),
            small,
            400.0,
            ctx.palette.text_base,
        ))
        .child(ui_text(
            format!(
                "Allow interaction: {} · Private: {}",
                yes_no(p.interactive),
                yes_no(p.private)
            ),
            small,
            400.0,
            ctx.palette.text_muted,
        ))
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
                .gap(ctx.look.space.sm)
                .child(ui_text(
                    format!("{}: {} ({mode})", field.label, field.value_display),
                    small,
                    400.0,
                    ctx.palette.text_base,
                ))
                .child(spacer())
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
                .child(ui_text(
                    format!("Status: {} — {detail}", selected.health.as_str()),
                    small,
                    500.0,
                    ctx.palette.text_danger,
                ))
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
        section = section.child(ui_text(
            format!("{} ({})", act.label, act.role),
            small,
            400.0,
            ctx.palette.text_base,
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
        section = section.child(ui_text(
            format!(
                "{} · {} · {} ms · {} B",
                row_item.rule_id, row_item.outcome, row_item.timing_ms, row_item.byte_count
            ),
            small,
            400.0,
            ctx.palette.text_muted,
        ));
    }
    section
}

const fn yes_no(flag: bool) -> &'static str {
    if flag { "On" } else { "Off" }
}
