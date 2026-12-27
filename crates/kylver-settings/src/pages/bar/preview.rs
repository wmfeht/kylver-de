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
const MAX_VISIBLE_WORKSPACES: u32 = 5;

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

fn overflow_priority(widget_id: &str) -> u8 {
    // Match `kylver-shell-ui`'s `pressure.rs::overflow_rank` (idle capture at 14, third-party at 6).
    match widget_id {
        "kylver.perf" => 1,
        "kylver.stay-awake" => 2,
        "kylver.indicators" => 3,
        "kylver.media" => 4,
        "kylver.tray" => 5,
        "kylver.keyboard-layout" => 7,
        "kylver.monitor" => 8,
        "kylver.bluetooth" => 9,
        "kylver.notifications" => 10,
        "kylver.network" => 11,
        "kylver.audio" => 12,
        "kylver.power" => 13,
        "kylver.capture" => 14,
        "kylver.clock" => u8::MAX,
        _ => 6,
    }
}

fn next_eviction_index(items: &[&str]) -> Option<usize> {
    items
        .iter()
        .enumerate()
        .min_by_key(|&(idx, id)| (overflow_priority(id), idx))
        .map(|(idx, _)| idx)
}

#[derive(Clone, Copy)]
struct PreviewMetrics {
    workspace_count: u32,
    font_scale: f32,
    text_scale: f32,
}

impl PreviewMetrics {
    fn from_state(state: &SettingsState) -> Self {
        let font_scale = state.look.font_scale().max(0.5);
        let mono_factor = if is_mono_sans(&state.look) { 1.15 } else { 1.0 };
        Self {
            workspace_count: kylver_services::clamp_workspace_count(
                state.shell_config.workspace_count,
            ),
            font_scale,
            text_scale: font_scale * mono_factor,
        }
    }

    fn workspaces_counts(self) -> (u32, u32) {
        let shown = self.workspace_count.min(MAX_VISIBLE_WORKSPACES);
        (shown, self.workspace_count.saturating_sub(shown))
    }

    fn estimated_widget_width(self, widget_id: &str) -> f32 {
        match widget_id {
            "kylver.workspaces" => self.estimated_workspaces_width(),
            "kylver.clock" => 92.0 * self.text_scale,
            "kylver.keyboard-layout" => 22.0 * self.text_scale + 12.0,
            _ => 26.0,
        }
    }

    fn estimated_workspaces_width(self) -> f32 {
        let (shown, extra) = self.workspaces_counts();
        let pill_w = 22.0 * self.font_scale.max(1.0);
        let pills = shown as f32 * pill_w + shown.saturating_sub(1) as f32 * ITEM_GAP;
        let extra_w = if extra > 0 {
            24.0 * self.text_scale.max(1.0) + ITEM_GAP
        } else {
            0.0
        };
        // Leading launcher icon (14) + gap (4) + chip padding (10).
        18.0 + pills + extra_w + 10.0
    }
}

fn is_mono_sans(look: &KylverLook) -> bool {
    let sans = look.font_families().0.to_ascii_lowercase();
    sans.contains("mono")
        || sans.contains("firacode")
        || sans.contains("fira code")
        || sans.contains("jetbrains")
        || sans.contains("hack")
        || sans.contains("inconsolata")
        || sans.contains("cascadia")
        || sans.contains("source code")
}

struct OverflowPlan<'a> {
    left: Vec<&'a str>,
    center: Vec<&'a str>,
    right: Vec<&'a str>,
    overflow_count: usize,
    center_pinned: bool,
}

struct OverflowPlanner<'a> {
    metrics: PreviewMetrics,
    budget: f32,
    side_budget: Option<f32>,
    left: Vec<&'a str>,
    center: Vec<&'a str>,
    right: Vec<&'a str>,
    overflow_count: usize,
}

impl<'a> OverflowPlanner<'a> {
    fn new(layout: &'a BarLayoutConfig, available_width: f32, metrics: PreviewMetrics) -> Self {
        let left: Vec<&str> = layout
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
        let right: Vec<&str> = layout
            .zone(BarZone::CenterEnd)
            .iter()
            .chain(layout.zone(BarZone::Right).iter())
            .map(String::as_str)
            .collect();
        let budget = (available_width - PREVIEW_PAD_X * 2.0).max(120.0);
        let center_w = cluster_width(metrics, &center, 0.0);
        let side_budget =
            (center_w > 0.0).then(|| ((budget - center_w) * 0.5 - CLUSTER_GAP).max(0.0));
        Self {
            metrics,
            budget,
            side_budget,
            left,
            center,
            right,
            overflow_count: 0,
        }
    }

    fn overflow_width(&self) -> f32 {
        if self.overflow_count > 0 {
            OVERFLOW_CHIP_WIDTH
        } else {
            0.0
        }
    }

    fn total_width(&self) -> f32 {
        let clusters = [
            cluster_width(self.metrics, &self.left, 0.0),
            cluster_width(self.metrics, &self.center, 0.0),
            cluster_width(self.metrics, &self.right, self.overflow_width()),
        ];
        let non_empty = clusters.iter().filter(|&&w| w > 0.0).count();
        let gaps = non_empty.saturating_sub(1) as f32 * CLUSTER_GAP;
        clusters.iter().sum::<f32>() + gaps
    }

    fn right_exceeds(&self) -> bool {
        if self.right.is_empty() {
            return false;
        }
        let right_w = cluster_width(self.metrics, &self.right, self.overflow_width());
        self.side_budget.is_some_and(|side| right_w > side) || self.total_width() > self.budget
    }

    fn left_exceeds(&self) -> bool {
        let left_w = cluster_width(self.metrics, &self.left, 0.0);
        self.side_budget.is_some_and(|side| left_w > side) || self.total_width() > self.budget
    }

    fn solve(mut self) -> OverflowPlan<'a> {
        while self.right_exceeds() {
            let Some(idx) = next_eviction_index(&self.right) else {
                break;
            };
            self.right.remove(idx);
            self.overflow_count += 1;
        }
        while self.left.len() > 1 && self.left_exceeds() {
            self.left.pop();
            self.overflow_count += 1;
        }
        let left_w = cluster_width(self.metrics, &self.left, 0.0);
        let right_w = cluster_width(self.metrics, &self.right, self.overflow_width());
        let center_pinned = self
            .side_budget
            .is_some_and(|side| left_w <= side && right_w <= side);
        OverflowPlan {
            left: self.left,
            center: self.center,
            right: self.right,
            overflow_count: self.overflow_count,
            center_pinned,
        }
    }
}

fn compute_overflow_plan<'a>(
    layout: &'a BarLayoutConfig,
    available_width: f32,
    metrics: PreviewMetrics,
) -> OverflowPlan<'a> {
    OverflowPlanner::new(layout, available_width, metrics).solve()
}

fn cluster_width(metrics: PreviewMetrics, items: &[&str], extra: f32) -> f32 {
    if items.is_empty() {
        return extra;
    }
    let items_sum: f32 = items
        .iter()
        .map(|id| metrics.estimated_widget_width(id))
        .sum();
    let gaps = items.len().saturating_sub(1) as f32 * ITEM_GAP;
    let extra_gap = if extra > 0.0 { ITEM_GAP } else { 0.0 };
    items_sum + gaps + extra + extra_gap
}

struct PreviewRender<'a> {
    state: &'a SettingsState,
    metrics: PreviewMetrics,
    selected_widget_id: Option<&'a str>,
}

impl PreviewRender<'_> {
    fn cluster(&self, items: &[&str], overflow_count: Option<usize>) -> El {
        let mut r = row().gap(ITEM_GAP).items_center().min_w(0.0);
        // Match the real bar: place overflow at the leading edge of Right so stationary icons do not shift.
        if let Some(count) = overflow_count
            && count > 0
        {
            r = r.child(overflow_chip(&self.state.look, count));
        }
        for &id in items {
            let selected = self.selected_widget_id == Some(id);
            r = r.child(preview_widget_chip(self.state, self.metrics, id, selected));
        }
        r
    }
}

pub(super) fn bar_preview_strip(
    state: &SettingsState,
    layout: &BarLayoutConfig,
    selected_widget_id: Option<&str>,
    available_width: f32,
) -> El {
    let look = &state.look;
    let metrics = PreviewMetrics::from_state(state);
    let plan = compute_overflow_plan(layout, available_width, metrics);
    let renderer = PreviewRender {
        state,
        metrics,
        selected_widget_id,
    };
    let left_cluster = renderer.cluster(&plan.left, None);
    let center_cluster = renderer.cluster(&plan.center, None);
    let right_cluster = renderer.cluster(&plan.right, Some(plan.overflow_count));

    let label = if plan.overflow_count > 0 {
        format!(
            "Bar layout preview with {} overflow items",
            plan.overflow_count
        )
    } else {
        "Bar layout preview".to_owned()
    };

    let base = row()
        .key("bar-layout-preview")
        .role("group")
        .label(label)
        .w_full()
        .min_w(0.0)
        .h(38.0)
        .px(PREVIEW_PAD_X)
        .gap(CLUSTER_GAP)
        .items_center()
        .radius(look.round(8.0))
        .fill(card_surface(look))
        .border(1.0, panel_border(look))
        .mb(16.0);

    if plan.center_pinned {
        let left_slot = row()
            .grow(1.0)
            .w(0.0)
            .min_w(0.0)
            .justify_start()
            .items_center()
            .child(left_cluster);
        let right_slot = row()
            .grow(1.0)
            .w(0.0)
            .min_w(0.0)
            .justify_end()
            .items_center()
            .child(right_cluster);
        base.child(left_slot)
            .child(center_cluster)
            .child(right_slot)
    } else {
        base.justify_between()
            .child(left_cluster)
            .child(center_cluster)
            .child(right_cluster)
    }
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

fn preview_widget_chip(
    state: &SettingsState,
    metrics: PreviewMetrics,
    widget_id: &str,
    selected: bool,
) -> El {
    let look = &state.look;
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
    let friendly = state.bar_widget_label(widget_id);
    let target_id = widget_id.to_owned();
    let chip = row()
        .key(format!("bar-preview-widget-{widget_id}"))
        .role("button")
        .label(format!("Select {friendly} in preview"))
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
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut SettingsState| {
            let _ = s.select_bar_widget(&target_id);
        });

    match widget_id {
        "kylver.workspaces" => chip.child(workspaces_preview(look, metrics, selected)),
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

fn workspaces_preview(look: &KylverLook, metrics: PreviewMetrics, selected: bool) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let (shown, extra) = metrics.workspaces_counts();
    let icon_ink = if selected { c.icon_accent } else { c.text_base };
    let pill_w = 22.0 * metrics.font_scale.max(1.0);
    let mut r = row()
        .gap(ITEM_GAP)
        .items_center()
        .a11y_hidden()
        .child(look.icon_el(IconName::Launcher, 14.0, icon_ink));
    for ws in 1..=shown {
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
                .w(pill_w)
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
    if extra > 0 {
        r = r.child(
            row()
                .min_w(24.0 * metrics.text_scale.max(1.0))
                .h(22.0)
                .px(4.0)
                .center()
                .radius(look.round(4.0))
                .child(
                    text(format!("+{extra}"))
                        .font(small_medium_font(look))
                        .color(c.text_muted),
                ),
        );
    }
    r
}
