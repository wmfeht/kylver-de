// SPDX-License-Identifier: MIT

use kylver_kit::KylverLook;
use kylver_kit::panel_ui::scale_text_style;
use kylver_shell_core::ComponentHost;
use kylver_shell_harness::desktop_trace::TraceStepRecord;
use rune::{El, TextStyle, col, el, row, text};

use super::host::DesktopPreviewHost;
use crate::view::dispatch_ui_action;

const INSPECTOR_WIDTH_PX: f32 = 340.0;
const ACTION_HEIGHT_PX: f32 = 32.0;

#[must_use]
pub fn desktop_inspector_panel(host: &DesktopPreviewHost, look: &KylverLook) -> El {
    let mut panel = col()
        .key("desktop-inspector")
        .w(INSPECTOR_WIDTH_PX)
        .h_full()
        .padding(look.space.md)
        .gap(look.space.md)
        .fill(look.bg_raised)
        .border_sides([0.0, 0.0, 0.0, 1.0], look.border_subtle);

    panel = panel
        .child(inspector_header(host, look))
        .child(inspector_metrics(host, look))
        .child(inspector_permissions(host, look))
        .child(inspector_timeline(host.timeline(), look));
    panel
}

fn inspector_header(host: &DesktopPreviewHost, look: &KylverLook) -> El {
    row()
        .w_full()
        .items_center()
        .gap(look.space.sm)
        .child(
            text("Timeline Inspector")
                .font(scaled_font(look.kit.ty.ui, 13.0, 700.0, look.font_scale()))
                .color(look.text_strong),
        )
        .child(el().grow(1.0))
        .child(
            row()
                .key("desktop-export-trace-btn")
                .role("button")
                .label("Export Trace")
                .focusable(true)
                .h(ACTION_HEIGHT_PX)
                .px(look.space.sm)
                .items_center()
                .radius(look.kit.radius.md)
                .fill(look.bg_elevated)
                .hover_fill(look.kit.c.hover)
                .border(1.0, look.border_base)
                .focus_ring(2.0, 1.0, look.border_accent)
                .on_press(|h: &mut ComponentHost| {
                    dispatch_ui_action(h, "desktop_export_trace", None);
                })
                .child(
                    text("Export")
                        .font(ui_font(look, 12.0, 500.0))
                        .color(look.text_strong),
                ),
        )
        .child(
            text(format!("{}ms", host.now_ms()))
                .font(mono_font(look, 11.0))
                .color(look.text_base),
        )
}

fn inspector_metrics(host: &DesktopPreviewHost, look: &KylverLook) -> El {
    let timers = host.instance().map_or(
        0,
        kylver_luau::desktop::DesktopWidgetInstance::live_timer_count,
    );
    let next_due = host
        .next_due_ms()
        .map_or_else(|| "none".to_owned(), |d| format!("{d}ms"));
    col()
        .w_full()
        .padding(look.space.sm)
        .gap(look.space.xs)
        .radius(look.kit.radius.md)
        .fill(look.bg_elevated)
        .border(1.0, look.border_subtle)
        .child(metric_row("Timers", &timers.to_string(), look))
        .child(metric_row("Next deadline", &next_due, look))
        .child(metric_row(
            "Mesh tiles",
            &host.cache().raster_count().to_string(),
            look,
        ))
        .child(metric_row(
            "Backdrop",
            host.fixture.wallpaper.as_str(),
            look,
        ))
}

fn inspector_permissions(host: &DesktopPreviewHost, look: &KylverLook) -> El {
    let mut section = col().w_full().gap(look.space.xs).child(
        text("PERMISSIONS (SIMULATED)")
            .font(ui_font(look, 11.0, 700.0))
            .color(look.text_base),
    );
    if host.fixture.permissions.is_empty() {
        return section.child(
            text("No privileged rules declared")
                .font(ui_font(look, 12.0, 400.0))
                .color(look.text_base),
        );
    }
    for (rule_id, outcome) in &host.fixture.permissions {
        let id = rule_id.clone();
        section = section.child(
            row()
                .key(format!("desktop-perm-{rule_id}"))
                .role("button")
                .label(format!("{rule_id}: {}", outcome.as_str()))
                .focusable(true)
                .w_full()
                .h(ACTION_HEIGHT_PX)
                .px(look.space.sm)
                .items_center()
                .radius(look.kit.radius.sm)
                .fill(look.bg_elevated)
                .hover_fill(look.kit.c.hover)
                .border(1.0, look.border_subtle)
                .focus_ring(2.0, 1.0, look.border_accent)
                .on_press(move |h: &mut ComponentHost| {
                    dispatch_ui_action(h, "desktop_cycle_perm", Some(id.clone()));
                })
                .child(
                    text(rule_id)
                        .font(mono_font(look, 11.0))
                        .color(look.text_strong),
                )
                .child(el().grow(1.0))
                .child(
                    text(outcome.as_str())
                        .font(ui_font(look, 11.0, 600.0))
                        .color(look.text_base),
                ),
        );
    }
    section
}

fn inspector_timeline(timeline: &[TraceStepRecord], look: &KylverLook) -> El {
    let mut section = col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(look.space.xs)
        .child(
            text("RECENT EVENTS")
                .font(ui_font(look, 11.0, 700.0))
                .color(look.text_base),
        );
    if timeline.is_empty() {
        return section.child(
            text("Press Step or +1s to advance the widget clock.")
                .font(ui_font(look, 12.0, 400.0))
                .color(look.text_base)
                .wrap(),
        );
    }
    for entry in timeline.iter().rev().take(8) {
        section = section.child(timeline_entry_row(entry, look));
    }
    section
}

fn timeline_entry_row(entry: &TraceStepRecord, look: &KylverLook) -> El {
    let changed = if entry.changed_properties.is_empty() {
        "none".to_owned()
    } else {
        entry.changed_properties.join(", ")
    };
    let track_summary = entry.tracks.first().map_or_else(
        || "no tracks".to_owned(),
        |t| {
            format!(
                "{} {} -> {} ({})",
                t.field,
                t.current,
                t.target,
                t.stop_reason.as_str()
            )
        },
    );
    col()
        .w_full()
        .padding(look.space.sm)
        .gap(look.space.xxs)
        .radius(look.kit.radius.sm)
        .fill(look.bg_elevated)
        .border(1.0, look.border_subtle)
        .child(
            row()
                .w_full()
                .items_center()
                .child(
                    text(format!("#{} {}", entry.seq, entry.event_kind))
                        .font(ui_font(look, 12.0, 600.0))
                        .color(look.text_strong),
                )
                .child(el().grow(1.0))
                .child(
                    text(format!("{}ms", entry.at_ms))
                        .font(mono_font(look, 11.0))
                        .color(look.text_base),
                ),
        )
        .child(
            text(format!(
                "changed: {changed} | skipped: {}",
                entry.skipped_samples
            ))
            .font(mono_font(look, 11.0))
            .color(look.text_base)
            .wrap(),
        )
        .child(
            text(track_summary)
                .font(mono_font(look, 11.0))
                .color(look.text_base)
                .wrap(),
        )
}

fn metric_row(label: &str, value: &str, look: &KylverLook) -> El {
    row()
        .w_full()
        .items_center()
        .child(
            text(label)
                .font(ui_font(look, 12.0, 400.0))
                .color(look.text_base),
        )
        .child(el().grow(1.0))
        .child(
            text(value)
                .font(mono_font(look, 12.0))
                .color(look.text_strong),
        )
}

fn ui_font(look: &KylverLook, size: f32, weight: f32) -> TextStyle {
    scaled_font(look.kit.ty.ui, size, weight, look.font_scale())
}

fn mono_font(look: &KylverLook, size: f32) -> TextStyle {
    scaled_font(look.kit.ty.mono, size, 400.0, look.font_scale())
}

fn scaled_font(base: TextStyle, size: f32, weight: f32, scale: f32) -> TextStyle {
    scale_text_style(
        TextStyle {
            size,
            weight,
            ..base
        }
        .lh((size + 5.0).round()),
        scale,
    )
}
