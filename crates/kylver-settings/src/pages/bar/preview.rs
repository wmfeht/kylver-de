// SPDX-License-Identifier: MIT

use kylver_kit::{IconName, KylverLook};
use kylver_services::{BarLayoutConfig, BarZone};
use rune::{Color, Cursor, El, row, text};

use crate::controls::{
    card_surface, control_border, panel_border, readable_accent_ink, small_medium_font,
};
use crate::state::SettingsState;

const ITEM_GAP: f32 = 4.0;
const CLUSTER_GAP: f32 = 16.0;
const PREVIEW_PAD_X: f32 = 10.0;
const OVERFLOW_CHIP_WIDTH: f32 = 30.0;

pub(super) fn widget_icon(widget_id: &str) -> IconName {
    match widget_id {
        "kylver.workspaces" => IconName::Launcher,
        "kylver.clock" => IconName::Clock,
        "kylver.capture" => IconName::Camera,
        "kylver.indicators" => IconName::Info,
        "kylver.stay-awake" => IconName::Sun,
        "kylver.perf" => IconName::Activity,
        "kylver.media" => IconName::Music,
        "kylver.tray" => IconName::Apps,
        "kylver.keyboard-layout" => IconName::Keyboard,
        "kylver.bluetooth" => IconName::Bluetooth,
        "kylver.audio" => IconName::Volume,
        "kylver.network" => IconName::Wifi,
        "kylver.notifications" => IconName::Bell,
        "kylver.power" => IconName::Power,
        "kylver.monitor" => IconName::Monitor,
        _ => IconName::Puzzle,
    }
}

fn estimated_widget_width(widget_id: &str) -> f32 {
    match widget_id {
        "kylver.workspaces" => 112.0,
        "kylver.clock" => 108.0,
        "kylver.keyboard-layout" => 32.0,
        _ => 26.0,
    }
}

struct OverflowPlan<'a> {
    left: Vec<&'a str>,
    center: Vec<&'a str>,
    right: Vec<&'a str>,
    overflow_count: usize,
}

fn compute_overflow_plan<'a>(
    layout: &'a BarLayoutConfig,
    available_width: f32,
) -> OverflowPlan<'a> {
    let mut left: Vec<&str> = layout
        .zone(BarZone::Left)
        .iter()
        .chain(layout.zone(BarZone::CenterBegin).iter())
        .map(String::as_str)
        .collect();
    let center: Vec<&str> = layout
        .zone(BarZone::Center)
        .iter()
        .map(String::as_str)
        .collect();
    let mut right: Vec<&str> = layout
        .zone(BarZone::CenterEnd)
        .iter()
        .chain(layout.zone(BarZone::Right).iter())
        .map(String::as_str)
        .collect();

    let budget = (available_width - PREVIEW_PAD_X * 2.0).max(120.0);
    let mut overflow_count = 0usize;

    while total_width(&left, &center, &right, overflow_count > 0) > budget {
        if let Some(_removed) = right.pop() {
            overflow_count += 1;
        } else if left.len() > 1 {
            left.pop();
            overflow_count += 1;
        } else {
            break;
        }
    }

    OverflowPlan {
        left,
        center,
        right,
        overflow_count,
    }
}

fn cluster_width(items: &[&str], extra: f32) -> f32 {
    if items.is_empty() {
        return extra;
    }
    let items_sum: f32 = items.iter().map(|id| estimated_widget_width(id)).sum();
    let gaps = (items.len().saturating_sub(1) as f32) * ITEM_GAP;
    let extra_gap = if extra > 0.0 { ITEM_GAP } else { 0.0 };
    items_sum + gaps + extra + extra_gap
}

fn total_width(left: &[&str], center: &[&str], right: &[&str], has_overflow: bool) -> f32 {
    let overflow_w = if has_overflow {
        OVERFLOW_CHIP_WIDTH
    } else {
        0.0
    };
    let clusters = [
        cluster_width(left, 0.0),
        cluster_width(center, 0.0),
        cluster_width(right, overflow_w),
    ];
    let non_empty = clusters.iter().filter(|&&w| w > 0.0).count();
    let gaps = non_empty.saturating_sub(1) as f32 * CLUSTER_GAP;
    clusters.iter().sum::<f32>() + gaps
}

pub(super) fn bar_preview_strip(
    state: &SettingsState,
    layout: &BarLayoutConfig,
    selected_widget_id: Option<&str>,
    available_width: f32,
) -> El {
    let look = &state.look;
    let plan = compute_overflow_plan(layout, available_width);
    let left_cluster = render_cluster(look, &plan.left, selected_widget_id, None);
    let center_cluster = render_cluster(look, &plan.center, selected_widget_id, None);
    let right_cluster = render_cluster(
        look,
        &plan.right,
        selected_widget_id,
        Some(plan.overflow_count),
    );

    let label = if plan.overflow_count > 0 {
        format!(
            "Bar layout preview with {} overflow items",
            plan.overflow_count
        )
    } else {
        "Bar layout preview".to_owned()
    };

    row()
        .key("bar-layout-preview")
        .role("group")
        .label(label)
        .w_full()
        .min_w(0.0)
        .h(38.0)
        .px(PREVIEW_PAD_X)
        .gap(CLUSTER_GAP)
        .items_center()
        .justify_between()
        .radius(look.round(8.0))
        .fill(card_surface(look))
        .border(1.0, panel_border(look))
        .mb(16.0)
        .child(left_cluster)
        .child(center_cluster)
        .child(right_cluster)
}

fn render_cluster(
    look: &KylverLook,
    items: &[&str],
    selected_widget_id: Option<&str>,
    overflow_count: Option<usize>,
) -> El {
    let mut r = row().gap(ITEM_GAP).items_center().min_w(0.0);
    for &id in items {
        let selected = selected_widget_id == Some(id);
        r = r.child(preview_widget_chip(look, id, selected));
    }
    if let Some(count) = overflow_count
        && count > 0
    {
        r = r.child(overflow_chip(look, count));
    }
    r
}

fn overflow_chip(look: &KylverLook, count: usize) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let fill = kit.alpha(c.bg_accent, 0.22);
    let ink = readable_accent_ink(look, card_surface(look), fill, c.text_accent);
    row()
        .key("bar-layout-preview-overflow")
        .role("img")
        .label(format!("{count} more bar items"))
        .h(26.0)
        .px(7.0)
        .items_center()
        .justify_center()
        .radius(look.round(5.0))
        .fill(fill)
        .border(1.0, kit.alpha(c.bg_accent, 0.55))
        .child(look.icon_el(IconName::MoreHorizontal, 14.0, ink))
}

fn preview_widget_chip(look: &KylverLook, widget_id: &str, selected: bool) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let fill = if selected {
        kit.alpha(c.bg_accent, 0.20)
    } else {
        Color::TRANSPARENT
    };
    let border = if selected {
        kit.alpha(c.bg_accent, 0.65)
    } else {
        Color::TRANSPARENT
    };
    let ink = if selected {
        readable_accent_ink(look, card_surface(look), fill, c.text_accent)
    } else {
        c.text_base
    };
    let target_id = widget_id.to_owned();
    let chip = row()
        .key(format!("bar-preview-widget-{widget_id}"))
        .role("button")
        .label(format!("Select {widget_id} in preview"))
        .h(26.0)
        .px(5.0)
        .gap(5.0)
        .items_center()
        .radius(look.round(5.0))
        .fill(fill)
        .border(1.0, border)
        .hover(if selected {
            kit.alpha(c.bg_accent, 0.26)
        } else {
            c.hover
        })
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut SettingsState| {
            let _ = s.select_bar_widget(&target_id);
        });

    match widget_id {
        "kylver.workspaces" => chip.child(workspaces_preview(look, selected)),
        "kylver.clock" => chip.child(
            text("Thu 10 \u{00B7} 10:42")
                .font(small_medium_font(look))
                .color(ink)
                .a11y_hidden(),
        ),
        "kylver.keyboard-layout" => chip.child(
            text("US")
                .font(small_medium_font(look))
                .color(ink)
                .a11y_hidden(),
        ),
        _ => chip.child(look.icon_el(widget_icon(widget_id), 14.0, ink)),
    }
}

fn workspaces_preview(look: &KylverLook, selected: bool) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let icon_ink = if selected { c.icon_accent } else { c.text_base };
    let mut r = row()
        .gap(4.0)
        .items_center()
        .a11y_hidden()
        .child(look.icon_el(IconName::Launcher, 14.0, icon_ink));
    for ws in 1..=3_u8 {
        let active = ws == 1;
        let pill_fill = if active {
            kit.alpha(c.bg_accent, 0.28)
        } else {
            Color::TRANSPARENT
        };
        let pill_border = if active {
            kit.alpha(c.bg_accent, 0.65)
        } else {
            control_border(look)
        };
        let pill_ink = if active {
            readable_accent_ink(look, card_surface(look), pill_fill, c.text_base)
        } else {
            c.text_muted
        };
        r = r.child(
            row()
                .w(22.0)
                .h(22.0)
                .center()
                .radius(look.round(4.0))
                .fill(pill_fill)
                .border(if active { 1.0 } else { 0.0 }, pill_border)
                .child(
                    text(ws.to_string())
                        .font(small_medium_font(look))
                        .color(pill_ink),
                ),
        );
    }
    r
}
