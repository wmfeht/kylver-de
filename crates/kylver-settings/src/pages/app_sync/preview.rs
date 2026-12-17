// SPDX-License-Identifier: MIT

use super::tone_label;
use crate::controls::{
    BadgeTone, action_button, badge_pill, card_surface, mono_font, panel_border, row_desc_font,
    row_title_font, section_heading_font, settings_bar_look,
};
use crate::state::SettingsState;
use kylver_kit::{IconName, KylverLook, bounded_scroll_with_bar};
use kylver_protocol::ipc::{SyncFileDiff, SyncPreviewReport, SyncTargetPreview};
use rune::{Color, El, ScrollSpec, col, row, text};

fn panel_header(look: &KylverLook, report: &SyncPreviewReport) -> El {
    let c = &look.kit.c;

    row()
        .w_full()
        .px(18.0)
        .py(12.0)
        .gap(10.0)
        .items_center()
        .border_sides([0.0, 0.0, 1.0, 0.0], panel_border(look))
        .child(look.icon_el(IconName::FileText, 16.0, c.icon_accent))
        .child(
            text("Dry-Run Diff Preview")
                .font(row_title_font(look))
                .color(c.text_base)
                .grow(1.0),
        )
        .child(badge_pill(
            look,
            format!("Global tone: {}", tone_label(report.global_tone)),
            BadgeTone::Accent,
        ))
        .child(action_button(
            look,
            "app-sync-preview-close".to_owned(),
            "Close",
            Some(IconName::Close),
            false,
            false,
            |s, _| s.close_sync_preview(),
        ))
}

pub(super) fn panel(state: &SettingsState, look: &KylverLook, report: &SyncPreviewReport) -> El {
    let c = &look.kit.c;
    let header = panel_header(look, report);
    let mut body = col().w_full().min_w(0.0).px(18.0).py(14.0).gap(14.0);
    if report.targets.is_empty() {
        body = body.child(
            text("No active targets produced changes for this preview.")
                .font(row_desc_font(look))
                .color(c.text_muted),
        );
    } else {
        for target_preview in &report.targets {
            body = body.child(preview_target_block(look, target_preview));
        }
    }

    let viewport = col()
        .key("app-sync-preview-scroll")
        .w_full()
        .max_h(340.0)
        .shrink()
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .on_scroll_offset(state.sync_preview_bar.watch())
        .child(body);

    let scroller = bounded_scroll_with_bar::<SettingsState>(
        viewport,
        &state.sync_preview_bar,
        "app-sync-preview-scrollbar",
        "app-sync-preview-scroll",
        settings_bar_look(look, 3.0, 6.0),
    );

    col()
        .key("app-sync-preview-panel")
        .w_full()
        .min_w(0.0)
        .radius(look.round(10.0))
        .fill(card_surface(look))
        .border(1.0, look.kit.alpha(c.bg_accent, 0.45))
        .child(header)
        .child(scroller)
}

fn target_header(look: &KylverLook, preview: &SyncTargetPreview) -> El {
    let c = &look.kit.c;
    row()
        .w_full()
        .gap(8.0)
        .items_center()
        .child(
            text(preview.target_id.clone())
                .font(row_title_font(look))
                .color(c.text_base),
        )
        .child(badge_pill(
            look,
            format!("Tone: {}", tone_label(preview.effective_tone)),
            BadgeTone::Muted,
        ))
        .child(badge_pill(
            look,
            if preview.active { "Active" } else { "Inactive" },
            if preview.active {
                BadgeTone::Success
            } else {
                BadgeTone::Muted
            },
        ))
}

fn preview_target_block(look: &KylverLook, preview: &SyncTargetPreview) -> El {
    let c = &look.kit.c;
    let mut block = col()
        .key(format!("app-sync-preview-target-{}", preview.target_id))
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .child(target_header(look, preview));
    if let Some(err) = &preview.error {
        block = block.child(
            col()
                .w_full()
                .px(10.0)
                .py(8.0)
                .radius(look.round(6.0))
                .fill(c.danger.bg)
                .border(1.0, c.danger.border)
                .child(
                    text(err.clone())
                        .font(mono_font(look))
                        .color(c.danger.fg)
                        .wrap(),
                ),
        );
    }

    for (idx, file) in preview.files.iter().enumerate() {
        block = block.child(preview_file_diff_block(look, &preview.target_id, idx, file));
    }

    if !preview.gsettings.is_empty() {
        block = block.child(planned_operations(
            look,
            "PLANNED GSETTINGS MUTATIONS",
            &preview.gsettings,
            c.text_base,
        ));
    }
    if !preview.reloads.is_empty() {
        block = block.child(planned_operations(
            look,
            "PLANNED RELOAD HOOKS",
            &preview.reloads,
            c.text_accent,
        ));
    }
    if no_operations(preview) && preview.error.is_none() {
        block = block.child(
            text("No file, GSettings, or reload operations planned.")
                .font(row_desc_font(look))
                .color(c.text_muted),
        );
    }

    block
}

fn no_operations(preview: &SyncTargetPreview) -> bool {
    preview.files.is_empty() && preview.gsettings.is_empty() && preview.reloads.is_empty()
}

fn planned_operations(
    look: &KylverLook,
    title: &'static str,
    items: &[String],
    color: Color,
) -> El {
    let mut list = col()
        .w_full()
        .px(10.0)
        .py(8.0)
        .gap(4.0)
        .radius(look.round(6.0))
        .fill(look.fill.muted)
        .border(1.0, panel_border(look))
        .child(
            text(title)
                .font(section_heading_font(look))
                .color(look.kit.c.text_muted),
        );
    for item in items {
        list = list.child(text(item.clone()).font(mono_font(look)).color(color).wrap());
    }
    list
}

fn preview_file_diff_block(
    look: &KylverLook,
    target_id: &str,
    idx: usize,
    file: &SyncFileDiff,
) -> El {
    let c = &look.kit.c;
    let mut header = row()
        .w_full()
        .gap(6.0)
        .wrap()
        .items_center()
        .child(
            text(file.path.clone())
                .font(mono_font(look))
                .color(c.text_base)
                .grow(1.0)
                .wrap(),
        )
        .child(badge_pill(look, file.op_kind.clone(), BadgeTone::Muted));

    if file.conflict {
        header = header.child(badge_pill(look, "Conflict", BadgeTone::Danger));
    } else if file.changed {
        header = header.child(badge_pill(look, "Changed", BadgeTone::Accent));
    } else {
        header = header.child(badge_pill(look, "Unchanged", BadgeTone::Muted));
    }

    let mut box_col = col()
        .key(format!("app-sync-diff-{target_id}-{idx}"))
        .w_full()
        .min_w(0.0)
        .px(10.0)
        .py(8.0)
        .gap(6.0)
        .radius(look.round(6.0))
        .fill(look.fill.muted)
        .border(
            1.0,
            if file.conflict {
                c.warning.border
            } else {
                panel_border(look)
            },
        )
        .child(header);

    if !file.unified_diff.is_empty() {
        box_col = box_col.child(diff_body(look, &file.unified_diff));
    }
    box_col
}

fn diff_body(look: &KylverLook, diff: &str) -> El {
    let c = &look.kit.c;
    let mut diff_lines = col().w_full().min_w(0.0).gap(2.0);
    for line in diff.lines().take(120) {
        let color = if line.starts_with("+++") || line.starts_with("---") {
            c.text_muted
        } else if line.starts_with('+') {
            c.success.fg
        } else if line.starts_with('-') {
            c.danger.fg
        } else if line.starts_with("@@") {
            c.text_accent
        } else {
            c.text_muted
        };
        diff_lines = diff_lines.child(
            text(line.to_owned())
                .font(mono_font(look))
                .color(color)
                .wrap(),
        );
    }
    diff_lines
}
