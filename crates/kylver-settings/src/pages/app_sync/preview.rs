// SPDX-License-Identifier: MIT

use super::tone_label;
use crate::controls::{
    BadgeTone, action_button, badge_pill, card_surface, mono_font, panel_border, row_desc_font,
    row_title_font, section_heading_font, settings_bar_look,
};
use crate::state::SettingsState;
use kylver_kit::{IconName, KylverLook, bounded_scroll_with_bar};
use kylver_protocol::ipc::{SyncFileDiff, SyncPreviewReport, SyncTargetMode, SyncTargetPreview};
use rune::{Color, El, ScrollSpec, col, row, text};

const DIFF_PREVIEW_LINE_LIMIT: usize = 120;

fn panel_header(look: &KylverLook, report: &SyncPreviewReport, sync_enabled: bool) -> El {
    let c = &look.kit.c;

    let heading = row()
        .gap(10.0)
        .items_center()
        .grow(1.0)
        .min_w(160.0)
        .child(look.icon_el(IconName::FileText, 16.0, c.icon_accent))
        .child(
            text("Dry-Run Diff Preview")
                .font(row_title_font(look))
                .color(c.text_base)
                .shrink()
                .min_w(0.0)
                .wrap(),
        );

    let mut trailing = row().min_w(0.0).flex_wrap().gap(8.0).items_center();
    if !sync_enabled {
        trailing = trailing.child(badge_pill(look, "Global sync paused", BadgeTone::Warning));
    }
    trailing = trailing
        .child(badge_pill(
            look,
            format!("Appearance variant: {}", tone_label(report.global_tone)),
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
        ));

    row()
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(12.0)
        .flex_wrap()
        .gaps(8.0, 10.0)
        .items_center()
        .border_sides([0.0, 0.0, 1.0, 0.0], panel_border(look))
        .child(heading)
        .child(trailing)
}

pub(super) fn panel(state: &SettingsState, look: &KylverLook, report: &SyncPreviewReport) -> El {
    let c = &look.kit.c;
    let header = panel_header(look, report, state.sync_enabled);
    let mut body = col().w_full().min_w(0.0).px(18.0).py(14.0).gap(14.0);
    if report.targets.is_empty() {
        let empty = if state.sync_enabled {
            "No active targets produced changes for this preview."
        } else {
            "External app sync is paused — preview a specific target to inspect its diffs without writing."
        };
        body = body.child(text(empty).font(row_desc_font(look)).color(c.text_muted));
    } else {
        for target_preview in &report.targets {
            body = body.child(preview_target_block(state, look, target_preview));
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

fn preview_target_status(
    preview: &SyncTargetPreview,
    target_mode: Option<SyncTargetMode>,
    sync_enabled: bool,
) -> (&'static str, BadgeTone) {
    if !preview.active {
        if target_mode == Some(SyncTargetMode::Disabled) || preview.detected {
            ("Target disabled", BadgeTone::Warning)
        } else {
            ("Not detected", BadgeTone::Muted)
        }
    } else if sync_enabled {
        ("Active", BadgeTone::Success)
    } else {
        ("Target active", BadgeTone::Muted)
    }
}

fn target_header(
    look: &KylverLook,
    preview: &SyncTargetPreview,
    target_mode: Option<SyncTargetMode>,
    sync_enabled: bool,
) -> El {
    let c = &look.kit.c;
    let (status_label, status_tone) = preview_target_status(preview, target_mode, sync_enabled);
    row()
        .w_full()
        .min_w(0.0)
        .flex_wrap()
        .gaps(6.0, 8.0)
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
        .child(badge_pill(look, status_label, status_tone))
}

#[derive(Clone, Copy)]
struct DiffSlot<'a> {
    target_id: &'a str,
    idx: usize,
    expanded: bool,
}

impl DiffSlot<'_> {
    fn key(self, prefix: &str) -> String {
        format!("{prefix}-{}-{}", self.target_id, self.idx)
    }
}

fn preview_error_banner(look: &KylverLook, err: &str) -> El {
    let c = &look.kit.c;
    col()
        .w_full()
        .px(10.0)
        .py(8.0)
        .radius(look.round(6.0))
        .fill(c.danger.bg)
        .border(1.0, c.danger.border)
        .child(
            text(err.to_owned())
                .font(mono_font(look))
                .color(c.danger.fg)
                .wrap(),
        )
}

fn preview_target_block(
    state: &SettingsState,
    look: &KylverLook,
    preview: &SyncTargetPreview,
) -> El {
    let c = &look.kit.c;
    let target_mode = state
        .sync_targets
        .iter()
        .find(|t| t.id == preview.target_id)
        .map(|t| t.mode);
    let mut block = col()
        .key(format!("app-sync-preview-target-{}", preview.target_id))
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .child(target_header(
            look,
            preview,
            target_mode,
            state.sync_enabled,
        ));
    if let Some(err) = &preview.error {
        block = block.child(preview_error_banner(look, err));
    }

    for (idx, file) in preview.files.iter().enumerate() {
        let slot = DiffSlot {
            target_id: &preview.target_id,
            idx,
            expanded: state.is_sync_diff_expanded(&preview.target_id, idx),
        };
        block = block.child(preview_file_diff_block(look, slot, file));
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

fn preview_file_diff_block(look: &KylverLook, slot: DiffSlot<'_>, file: &SyncFileDiff) -> El {
    let c = &look.kit.c;
    let (status_label, status_tone) = if file.conflict {
        ("Conflict", BadgeTone::Danger)
    } else if file.changed {
        ("Changed", BadgeTone::Accent)
    } else {
        ("Unchanged", BadgeTone::Muted)
    };

    let badges = row()
        .key(slot.key("app-sync-diff-badges"))
        .min_w(0.0)
        .flex_wrap()
        .gaps(4.0, 6.0)
        .items_center()
        .child(
            badge_pill(look, file.op_kind.clone(), BadgeTone::Muted)
                .key(slot.key("app-sync-diff-op")),
        )
        .child(badge_pill(look, status_label, status_tone).key(slot.key("app-sync-diff-status")));

    let path_row = text(file.path.clone())
        .key(slot.key("app-sync-diff-path"))
        .font(mono_font(look))
        .color(c.text_base)
        .w_full()
        .min_w(0.0)
        .wrap();

    // Stack badges above the path so long unbreakable paths can never overlap pills when wrapping.
    let header = col()
        .key(slot.key("app-sync-diff-header"))
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .child(badges)
        .child(path_row);

    let mut box_col = col()
        .key(slot.key("app-sync-diff"))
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
        box_col = box_col.child(diff_body(look, slot, &file.unified_diff));
    }
    box_col
}

#[derive(Debug, PartialEq, Eq)]
struct DiffWindow<'a> {
    lines: Vec<&'a str>,
    omitted: usize,
    total: usize,
}

fn diff_window<'a>(diff: &'a str, expanded: bool) -> DiffWindow<'a> {
    let mut iter = diff.lines();
    let limit = if expanded {
        usize::MAX
    } else {
        DIFF_PREVIEW_LINE_LIMIT
    };
    let lines: Vec<&str> = iter.by_ref().take(limit).collect();
    let omitted = iter.count();
    let total = lines.len() + omitted;
    DiffWindow {
        lines,
        omitted,
        total,
    }
}

fn diff_body(look: &KylverLook, slot: DiffSlot<'_>, diff: &str) -> El {
    let window = diff_window(diff, slot.expanded);
    let mut diff_lines = col()
        .key(slot.key("app-sync-diff-lines"))
        .w_full()
        .min_w(0.0)
        .gap(2.0);
    for line in window.lines {
        diff_lines = diff_lines.child(diff_line(look, line));
    }
    let container = col().w_full().min_w(0.0).child(diff_lines);
    if window.omitted > 0 {
        return container.child(diff_toggle_footer(
            look,
            slot,
            omitted_lines_label(window.omitted),
            "Show full diff",
        ));
    }
    if slot.expanded && window.total > DIFF_PREVIEW_LINE_LIMIT {
        return container.child(diff_toggle_footer(
            look,
            slot,
            format!("Showing all {} lines", window.total),
            "Collapse diff",
        ));
    }
    container
}

fn diff_line(look: &KylverLook, line: &str) -> El {
    let c = &look.kit.c;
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
    text(line.to_owned())
        .font(mono_font(look))
        .color(color)
        .wrap()
}

fn omitted_lines_label(omitted: usize) -> String {
    let noun = if omitted == 1 { "line" } else { "lines" };
    format!("{omitted} more {noun} omitted")
}

fn diff_toggle_footer(
    look: &KylverLook,
    slot: DiffSlot<'_>,
    label: String,
    button_label: &'static str,
) -> El {
    let toggle_target = slot.target_id.to_owned();
    let idx = slot.idx;
    row()
        .key(slot.key("app-sync-diff-footer"))
        .w_full()
        .min_w(0.0)
        .mt(4.0)
        .pt(6.0)
        .flex_wrap()
        .gaps(6.0, 8.0)
        .items_center()
        .border_sides([1.0, 0.0, 0.0, 0.0], panel_border(look))
        .child(
            text(label)
                .font(row_desc_font(look))
                .color(look.kit.c.text_muted)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .wrap(),
        )
        .child(action_button(
            look,
            slot.key("app-sync-diff-toggle"),
            button_label,
            None,
            false,
            false,
            move |s, _| s.toggle_sync_diff_expanded(&toggle_target, idx),
        ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Write as _;

    fn make_diff(line_count: usize) -> String {
        let mut out = String::new();
        for i in 1..=line_count {
            writeln!(out, "+line {i}").ok();
        }
        out
    }

    #[test]
    fn diff_window_keeps_short_and_exact_limit_diffs_untruncated() {
        for count in [0, 1, 12, DIFF_PREVIEW_LINE_LIMIT] {
            let diff = make_diff(count);
            let collapsed = diff_window(&diff, false);
            assert_eq!(collapsed.lines.len(), count);
            assert_eq!(collapsed.omitted, 0);
            assert_eq!(collapsed.total, count);

            let expanded = diff_window(&diff, true);
            assert_eq!(expanded, collapsed);
        }
    }

    #[test]
    fn diff_window_reports_omitted_count_and_reveals_final_line_when_expanded() {
        let total = DIFF_PREVIEW_LINE_LIMIT + 25;
        let diff = make_diff(total);

        let collapsed = diff_window(&diff, false);
        assert_eq!(collapsed.lines.len(), DIFF_PREVIEW_LINE_LIMIT);
        assert_eq!(collapsed.omitted, 25);
        assert_eq!(collapsed.total, total);
        assert!(!collapsed.lines.contains(&"+line 145"));

        let expanded = diff_window(&diff, true);
        assert_eq!(expanded.lines.len(), total);
        assert_eq!(expanded.omitted, 0);
        assert_eq!(expanded.total, total);
        assert_eq!(expanded.lines.last(), Some(&"+line 145"));
    }

    #[test]
    fn omitted_lines_label_handles_singular_and_plural() {
        assert_eq!(omitted_lines_label(1), "1 more line omitted");
        assert_eq!(omitted_lines_label(2), "2 more lines omitted");
        assert_eq!(omitted_lines_label(25), "25 more lines omitted");
    }

    #[test]
    fn preview_target_status_treats_disabled_undetected_target_as_disabled() {
        let preview = SyncTargetPreview {
            target_id: "kylver.zed".to_owned(),
            detected: false,
            active: false,
            effective_tone: kylver_tokens::ThemeTone::Default,
            files: Vec::new(),
            gsettings: Vec::new(),
            reloads: Vec::new(),
            error: None,
        };
        assert_eq!(
            preview_target_status(&preview, Some(SyncTargetMode::Disabled), true),
            ("Target disabled", BadgeTone::Warning)
        );
        assert_eq!(
            preview_target_status(&preview, Some(SyncTargetMode::Auto), true),
            ("Not detected", BadgeTone::Muted)
        );
    }
}
