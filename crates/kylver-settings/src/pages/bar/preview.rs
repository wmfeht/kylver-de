// SPDX-License-Identifier: MIT

use kylver_kit::{IconName, KylverLook};
use kylver_services::{BarBackgroundMode, BarLayoutConfig, BarZone};
use kylver_tokens::resolve_bar_background_color;
use rune::{Color, Cursor, El, el, row, spacer, text};

use crate::controls::{
    card_surface, control_border, panel_border, readable_accent_ink, small_medium_font,
};
use crate::state::SettingsState;

const ITEM_GAP: f32 = 4.0;
const ZONE_DIVIDER_WIDTH: f32 = 1.0;
const DIVIDER_PAD: f32 = 4.0;
const EMPTY_CENTER_GAP: f32 = 4.0;
const OUTER_DIVIDER_SPAN: f32 = DIVIDER_PAD * 2.0 + ZONE_DIVIDER_WIDTH;
const PREVIEW_PAD_X: f32 = 10.0;
const OVERFLOW_CHIP_WIDTH: f32 = 30.0;
const MAX_VISIBLE_WORKSPACES: u32 = 5;
const DIVIDER_LEFT_CB_KEY: &str = "bar-preview-divider-left-center_begin";
const DIVIDER_CB_CENTER_KEY: &str = "bar-preview-divider-center_begin-center";
const DIVIDER_CENTER_CE_KEY: &str = "bar-preview-divider-center-center_end";
const DIVIDER_CE_RIGHT_KEY: &str = "bar-preview-divider-center_end-right";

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

fn next_eviction_target<'a>(
    center_end: &[&'a str],
    right: &[&'a str],
) -> Option<(RightEvictionZone, usize)> {
    let best_ce = center_end
        .iter()
        .enumerate()
        .min_by_key(|&(idx, id)| (overflow_priority(id), idx))
        .map(|(idx, id)| {
            (
                overflow_priority(id),
                0u8,
                idx,
                RightEvictionZone::CenterEnd,
            )
        });
    let best_r = right
        .iter()
        .enumerate()
        .min_by_key(|&(idx, id)| (overflow_priority(id), idx))
        .map(|(idx, id)| (overflow_priority(id), 1u8, idx, RightEvictionZone::Right));
    best_ce
        .into_iter()
        .chain(best_r)
        .min_by_key(|&(prio, zone_order, idx, _)| (prio, zone_order, idx))
        .map(|(_, _, idx, zone)| (zone, idx))
}

#[derive(Clone, Copy)]
enum RightEvictionZone {
    CenterEnd,
    Right,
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
    center_begin: Vec<&'a str>,
    center: Vec<&'a str>,
    center_end: Vec<&'a str>,
    right: Vec<&'a str>,
    overflow_count: usize,
    center_pinned: bool,
}

struct OverflowPlanner<'a> {
    metrics: PreviewMetrics,
    budget: f32,
    side_budget: f32,
    inner_div_w: f32,
    left: Vec<&'a str>,
    center_begin: Vec<&'a str>,
    center: Vec<&'a str>,
    center_end: Vec<&'a str>,
    right: Vec<&'a str>,
    overflow_count: usize,
}

impl<'a> OverflowPlanner<'a> {
    fn new(layout: &'a BarLayoutConfig, available_width: f32, metrics: PreviewMetrics) -> Self {
        let collect = |zone: BarZone| -> Vec<&'a str> {
            layout.zone(zone).iter().map(String::as_str).collect()
        };
        let center = collect(BarZone::Center);
        let center_w = cluster_width(metrics, &center, 0.0);
        let (center_block_w, inner_div_w) = if center_w > 0.0 {
            (center_w, OUTER_DIVIDER_SPAN)
        } else {
            (EMPTY_CENTER_GAP, DIVIDER_PAD + ZONE_DIVIDER_WIDTH)
        };
        let budget = (available_width - PREVIEW_PAD_X * 2.0).max(120.0);
        let side_budget = ((budget - center_block_w) * 0.5).max(0.0);
        Self {
            metrics,
            budget,
            side_budget,
            inner_div_w,
            left: collect(BarZone::Left),
            center_begin: collect(BarZone::CenterBegin),
            center,
            center_end: collect(BarZone::CenterEnd),
            right: collect(BarZone::Right),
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

    fn left_slot_width(&self) -> f32 {
        cluster_width(self.metrics, &self.left, 0.0)
            + OUTER_DIVIDER_SPAN
            + cluster_width(self.metrics, &self.center_begin, 0.0)
            + self.inner_div_w
    }

    fn right_slot_width(&self) -> f32 {
        self.inner_div_w
            + cluster_width(self.metrics, &self.center_end, 0.0)
            + OUTER_DIVIDER_SPAN
            + cluster_width(self.metrics, &self.right, self.overflow_width())
    }

    fn center_block_width(&self) -> f32 {
        if self.center.is_empty() {
            EMPTY_CENTER_GAP
        } else {
            cluster_width(self.metrics, &self.center, 0.0)
        }
    }

    fn total_width(&self) -> f32 {
        self.left_slot_width() + self.center_block_width() + self.right_slot_width()
    }

    fn left_exceeds(&self) -> bool {
        self.left_slot_width() > self.side_budget || self.total_width() > self.budget
    }

    fn evict_right(&mut self) -> bool {
        let Some((zone, idx)) = next_eviction_target(&self.center_end, &self.right) else {
            return false;
        };
        match zone {
            RightEvictionZone::CenterEnd => {
                self.center_end.remove(idx);
            }
            RightEvictionZone::Right => {
                self.right.remove(idx);
            }
        }
        self.overflow_count += 1;
        true
    }

    fn evict_left(&mut self) -> bool {
        if !self.center_begin.is_empty() && self.left.len() + self.center_begin.len() > 1 {
            self.center_begin.pop();
            self.overflow_count += 1;
            return true;
        }
        if self.left.len() > 1 {
            self.left.pop();
            self.overflow_count += 1;
            return true;
        }
        false
    }

    fn solve(mut self) -> OverflowPlan<'a> {
        while self.right_slot_width() > self.side_budget && self.evict_right() {}
        while self.left_exceeds() && self.evict_left() {}
        while self.total_width() > self.budget && self.evict_right() {}
        let center_pinned = self.left_slot_width() <= self.side_budget
            && self.right_slot_width() <= self.side_budget;
        OverflowPlan {
            left: self.left,
            center_begin: self.center_begin,
            center: self.center,
            center_end: self.center_end,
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
    look: &'a KylverLook,
    bg_fill: Color,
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
            r = r.child(overflow_chip(self.look, self.bg_fill, count));
        }
        for &id in items {
            let selected = self.selected_widget_id == Some(id);
            r = r.child(self.widget_chip(id, selected));
        }
        r
    }

    fn widget_chip(&self, widget_id: &str, selected: bool) -> El {
        let look = self.look;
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
            readable_accent_ink(look, self.bg_fill, fill, c.text_accent)
        } else {
            c.text_base
        };
        let friendly = self.state.bar_widget_label(widget_id);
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
            "kylver.workspaces" => chip.child(self.workspaces(selected)),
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

    fn workspaces(&self, selected: bool) -> El {
        let look = self.look;
        let kit = &look.kit;
        let c = &kit.c;
        let (shown, extra) = self.metrics.workspaces_counts();
        let icon_ink = if selected { c.icon_accent } else { c.text_base };
        let pill_w = 22.0 * self.metrics.font_scale.max(1.0);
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
                readable_accent_ink(look, self.bg_fill, pill_fill, c.text_base)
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
                    .min_w(24.0 * self.metrics.text_scale.max(1.0))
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

    fn divider_tick(&self, key: &'static str) -> El {
        let look = self.look;
        let color = look.kit.alpha(look.border_base, look.border_base.a * 0.65);
        el().key(key)
            .w(ZONE_DIVIDER_WIDTH)
            .h(18.0)
            .radius(look.round(0.5))
            .fill(color)
            .a11y_hidden()
    }

    fn padded_divider(&self, key: &'static str, pad_left: f32, pad_right: f32) -> El {
        row()
            .pl(pad_left)
            .pr(pad_right)
            .items_center()
            .child(self.divider_tick(key))
    }

    fn center_block(&self, center: &[&str]) -> El {
        if center.is_empty() {
            el().key("bar-preview-center-empty")
                .w(EMPTY_CENTER_GAP)
                .h(18.0)
                .a11y_hidden()
        } else {
            self.cluster(center, None)
        }
    }

    fn left_parts(&self, plan: &OverflowPlan<'_>) -> [El; 6] {
        let inner_right_pad = if plan.center.is_empty() {
            0.0
        } else {
            DIVIDER_PAD
        };
        [
            self.cluster(&plan.left, None),
            spacer(),
            self.padded_divider(DIVIDER_LEFT_CB_KEY, DIVIDER_PAD, DIVIDER_PAD),
            spacer(),
            self.cluster(&plan.center_begin, None),
            self.padded_divider(DIVIDER_CB_CENTER_KEY, DIVIDER_PAD, inner_right_pad),
        ]
    }

    fn right_parts(&self, plan: &OverflowPlan<'_>) -> [El; 6] {
        let inner_left_pad = if plan.center.is_empty() {
            0.0
        } else {
            DIVIDER_PAD
        };
        [
            self.padded_divider(DIVIDER_CENTER_CE_KEY, inner_left_pad, DIVIDER_PAD),
            self.cluster(&plan.center_end, None),
            spacer(),
            self.padded_divider(DIVIDER_CE_RIGHT_KEY, DIVIDER_PAD, DIVIDER_PAD),
            spacer(),
            self.cluster(&plan.right, Some(plan.overflow_count)),
        ]
    }
}

pub(super) fn resolve_preview_surface(state: &SettingsState) -> (Option<KylverLook>, Color, Color) {
    let base_look = &state.look;
    let mode = state.shell_config.bar.background;
    if mode == BarBackgroundMode::Transparent {
        return (None, Color::TRANSPARENT, panel_border(base_look));
    }
    let custom_bg = resolve_bar_background_color(&state.theme_snapshot.tokens);
    let override_look = custom_bg.map(|bg| base_look.clone().with_bar_background(bg));
    let active_look = override_look.as_ref().unwrap_or(base_look);
    let fill = match mode {
        BarBackgroundMode::Opaque => {
            if custom_bg.is_some() {
                Color {
                    a: 1.0,
                    ..active_look.bg_bar
                }
            } else {
                card_surface(base_look)
            }
        }
        BarBackgroundMode::Glassy => {
            let glass_alpha = if active_look.transparency.enabled
                && active_look.transparency.surface_opacity.is_finite()
            {
                active_look.transparency.surface_opacity.clamp(0.45, 0.90)
            } else {
                0.72
            };
            let base = if custom_bg.is_some() {
                active_look.bg_bar
            } else {
                card_surface(base_look)
            };
            active_look.kit.alpha(base, glass_alpha)
        }
        BarBackgroundMode::Transparent => Color::TRANSPARENT,
    };
    let border = if custom_bg.is_some() {
        active_look.border_base
    } else {
        panel_border(base_look)
    };
    (override_look, fill, border)
}

pub(super) fn bar_preview_strip(
    state: &SettingsState,
    layout: &BarLayoutConfig,
    selected_widget_id: Option<&str>,
    available_width: f32,
) -> El {
    let (override_look, bg_fill, border_color) = resolve_preview_surface(state);
    let look = override_look.as_ref().unwrap_or(&state.look);
    let metrics = PreviewMetrics::from_state(state);
    let plan = compute_overflow_plan(layout, available_width, metrics);
    let renderer = PreviewRender {
        state,
        look,
        bg_fill,
        metrics,
        selected_widget_id,
    };
    let left_parts = renderer.left_parts(&plan);
    let center_block = renderer.center_block(&plan.center);
    let right_parts = renderer.right_parts(&plan);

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
        .items_center()
        .radius(look.round(8.0))
        .fill(bg_fill)
        .border(1.0, border_color)
        .mb(16.0);

    if plan.center_pinned {
        let left_slot = row()
            .grow(1.0)
            .w(0.0)
            .min_w(0.0)
            .items_center()
            .children(left_parts);
        let right_slot = row()
            .grow(1.0)
            .w(0.0)
            .min_w(0.0)
            .items_center()
            .children(right_parts);
        base.child(left_slot).child(center_block).child(right_slot)
    } else {
        base.children(left_parts)
            .child(center_block)
            .children(right_parts)
    }
}

fn overflow_chip(look: &KylverLook, bg_fill: Color, count: usize) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let fill = kit.alpha(c.bg_accent, 0.22);
    let ink = readable_accent_ink(look, bg_fill, fill, c.text_accent);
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
