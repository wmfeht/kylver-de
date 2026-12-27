// SPDX-License-Identifier: MIT

use std::collections::HashSet;

use kylver_services::BarZone;

pub const COMPACT_CAPTURE_WIDTH: f32 = 68.0;
pub const MIN_MEDIA_WIDTH: f32 = 104.0;

#[derive(Clone, Debug, PartialEq)]
pub struct PressureItem {
    pub id: String,
    pub zone: BarZone,
    pub width: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PressureBudget {
    pub available: f32,
    pub gap: f32,
    pub overflow_slot: f32,
    pub font_scale: f32,
    pub recording_active: bool,
    pub reserved: f32,
    pub active_window_width: f32,
    pub notch_width: f32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PressurePlan {
    pub hidden: Vec<String>,
    pub compact_capture: bool,
    pub media_max_width: Option<f32>,
    pub hide_active_window: bool,
}

impl PressurePlan {
    #[must_use]
    pub fn is_hidden(&self, id: &str) -> bool {
        self.hidden.iter().any(|entry| entry == id)
    }
}

#[must_use]
pub fn estimate_widget_width(id: &str, recording_active: bool, font_scale: f32) -> f32 {
    let base = match id {
        "kylver.workspaces" => 264.0,
        "kylver.clock" => 118.0,
        "kylver.capture" if recording_active => 132.0,
        "kylver.capture" => 62.0,
        "kylver.perf" => 128.0,
        "kylver.media" => 204.0,
        "kylver.indicators" => 126.0,
        "kylver.stay-awake" => 24.0,
        "kylver.tray" => 28.0,
        "kylver.keyboard-layout" => 26.0,
        "kylver.bluetooth" => 58.0,
        "kylver.audio" => 30.0,
        "kylver.network" => 44.0,
        "kylver.notifications" => 44.0,
        "kylver.power" => 52.0,
        "kylver.monitor" => 30.0,
        _ => 32.0,
    };
    base * safe_scale(font_scale)
}

#[must_use]
pub fn compute_pressure_plan(budget: &PressureBudget, items: &[PressureItem]) -> PressurePlan {
    if !positive_finite(budget.available) {
        return PressurePlan::default();
    }

    let scale = safe_scale(budget.font_scale);
    let mut state = Planner {
        budget,
        items,
        plan: PressurePlan::default(),
        hidden: HashSet::new(),
        min_media: MIN_MEDIA_WIDTH * scale,
        compact_cap: COMPACT_CAPTURE_WIDTH * scale,
    };
    state.solve();
    state.plan
}

struct Planner<'a> {
    budget: &'a PressureBudget,
    items: &'a [PressureItem],
    plan: PressurePlan,
    hidden: HashSet<String>,
    min_media: f32,
    compact_cap: f32,
}

#[derive(Clone, Copy)]
enum LayoutPass {
    Base,
    WithOverflow,
}

impl LayoutPass {
    const fn has_overflow(self) -> bool {
        matches!(self, Self::WithOverflow)
    }
}

impl Planner<'_> {
    fn solve(&mut self) {
        if self.fits(LayoutPass::Base) {
            return;
        }
        self.hide_active_window();
        if self.fits(LayoutPass::Base) || self.try_fit_media(LayoutPass::Base) {
            return;
        }
        self.try_compact_capture();
        if self.fits(LayoutPass::Base) || self.try_fit_media(LayoutPass::Base) {
            return;
        }
        self.displace_until_fit();
    }

    fn effective_available(&self) -> f32 {
        (self.budget.available - finite_non_neg(self.budget.notch_width)).max(0.0)
    }

    fn fits(&self, pass: LayoutPass) -> bool {
        self.excess(pass) <= 0.0
    }

    fn excess(&self, pass: LayoutPass) -> f32 {
        let total_excess = self.total(pass) - self.effective_available();
        if positive_finite(self.budget.notch_width) {
            let right_lane = (self.effective_available() * 0.5).max(0.0);
            let right_excess = self.right_zone_total(pass) - right_lane;
            total_excess.max(right_excess)
        } else {
            total_excess
        }
    }

    fn hide_active_window(&mut self) {
        if self.budget.active_window_width > 0.0 {
            self.plan.hide_active_window = true;
        }
    }

    fn try_compact_capture(&mut self) {
        if !self.budget.recording_active {
            return;
        }
        let wide = self
            .items
            .iter()
            .any(|item| item.id == "kylver.capture" && item.width > self.compact_cap);
        if wide {
            self.plan.compact_capture = true;
        }
    }

    fn try_fit_media(&mut self, pass: LayoutPass) -> bool {
        let Some(media_w) = self.visible_right_media_width() else {
            return false;
        };
        let min_w = self.min_media.min(media_w);
        let prev = self.plan.media_max_width;
        self.plan.media_max_width = None;
        let excess = self.excess(pass);
        if excess <= 0.0 {
            return true;
        }
        let fitted = (media_w - excess).floor();
        if fitted >= min_w {
            self.plan.media_max_width = Some(fitted);
            return true;
        }
        self.plan.media_max_width = prev;
        false
    }

    fn displace_until_fit(&mut self) {
        let mut candidates: Vec<(u8, usize, &PressureItem)> = self
            .items
            .iter()
            .enumerate()
            .filter_map(|(idx, item)| {
                let rank = overflow_rank(item, self.budget.recording_active)?;
                Some((rank, idx, item))
            })
            .collect();
        candidates.sort_by_key(|(rank, idx, _)| (*rank, *idx));

        for (_, _, item) in candidates {
            self.hide_item(&item.id);
            if self.fits(LayoutPass::WithOverflow) || self.try_fit_media(LayoutPass::WithOverflow) {
                return;
            }
        }
    }

    fn hide_item(&mut self, id: &str) {
        self.hidden.insert(id.to_owned());
        self.plan.hidden.push(id.to_owned());
        if id == "kylver.media" {
            self.plan.media_max_width = None;
        }
    }

    fn visible_right_media_width(&self) -> Option<f32> {
        if self.hidden.contains("kylver.media") {
            return None;
        }
        self.items
            .iter()
            .find(|item| is_right_media(item))
            .map(|item| item.width)
    }

    fn total(&self, pass: LayoutPass) -> f32 {
        let mut zone_counts = [0usize; 5];
        let mut sum = self.base_width();
        for item in self.items {
            if self.hidden.contains(&item.id) {
                continue;
            }
            zone_counts[zone_index(item.zone)] += 1;
            sum += self.effective_width(item);
        }
        if pass.has_overflow() {
            zone_counts[zone_index(BarZone::Right)] += 1;
            sum += finite_non_neg(self.budget.overflow_slot);
        }
        sum + gap_overhead(zone_counts, finite_non_neg(self.budget.gap), pass)
    }

    fn right_zone_total(&self, pass: LayoutPass) -> f32 {
        let mut count = 0usize;
        let mut sum = 0.0;
        for item in self.items {
            if item.zone != BarZone::Right || self.hidden.contains(&item.id) {
                continue;
            }
            count += 1;
            sum += self.effective_width(item);
        }
        if pass.has_overflow() {
            count += 1;
            sum += finite_non_neg(self.budget.overflow_slot);
        }
        sum + count.saturating_sub(1) as f32 * finite_non_neg(self.budget.gap)
    }

    fn base_width(&self) -> f32 {
        let active = if self.plan.hide_active_window {
            0.0
        } else {
            self.budget.active_window_width
        };
        self.budget.reserved + active
    }

    fn effective_width(&self, item: &PressureItem) -> f32 {
        let raw = finite_non_neg(item.width);
        if self.plan.compact_capture && item.id == "kylver.capture" {
            return raw.min(self.compact_cap);
        }
        match self.plan.media_max_width {
            Some(max_w) if is_right_media(item) => raw.min(max_w),
            _ => raw,
        }
    }
}

fn is_right_media(item: &PressureItem) -> bool {
    item.id == "kylver.media" && item.zone == BarZone::Right
}

fn gap_overhead(zone_counts: [usize; 5], gap: f32, pass: LayoutPass) -> f32 {
    let intra: usize = zone_counts
        .into_iter()
        .map(|count| count.saturating_sub(1))
        .sum();
    let inter = if pass.has_overflow() {
        let non_empty = zone_counts.into_iter().filter(|&count| count > 0).count();
        non_empty.saturating_sub(1) as f32 * gap * 1.5
    } else {
        0.0
    };
    intra as f32 * gap + inter
}

fn overflow_rank(item: &PressureItem, recording_active: bool) -> Option<u8> {
    if !matches!(item.zone, BarZone::CenterEnd | BarZone::Right) {
        return None;
    }
    match item.id.as_str() {
        "kylver.clock" => None,
        "kylver.capture" if recording_active => None,
        "kylver.perf" => Some(1),
        "kylver.stay-awake" => Some(2),
        "kylver.indicators" => Some(3),
        "kylver.media" => Some(4),
        "kylver.tray" => Some(5),
        "kylver.keyboard-layout" => Some(7),
        "kylver.monitor" => Some(8),
        "kylver.bluetooth" => Some(9),
        "kylver.notifications" => Some(10),
        "kylver.network" => Some(11),
        "kylver.audio" => Some(12),
        "kylver.power" => Some(13),
        "kylver.capture" => Some(14),
        _ => Some(6),
    }
}

const fn zone_index(zone: BarZone) -> usize {
    match zone {
        BarZone::Left => 0,
        BarZone::CenterBegin => 1,
        BarZone::Center => 2,
        BarZone::CenterEnd => 3,
        BarZone::Right => 4,
    }
}

const fn positive_finite(value: f32) -> bool {
    value.is_finite() && value > 0.0
}

const fn safe_scale(scale: f32) -> f32 {
    if positive_finite(scale) { scale } else { 1.0 }
}

const fn finite_non_neg(value: f32) -> f32 {
    if positive_finite(value) { value } else { 0.0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stress_items() -> Vec<PressureItem> {
        vec![
            item("kylver.workspaces", BarZone::Left, 264.5),
            item("kylver.clock", BarZone::Center, 118.1),
            item("kylver.capture", BarZone::CenterEnd, 130.9),
            item("kylver.indicators", BarZone::CenterEnd, 125.2),
            item("kylver.stay-awake", BarZone::CenterEnd, 24.0),
            item("kylver.perf", BarZone::Right, 126.3),
            item("kylver.media", BarZone::Right, 204.0),
            item("kylver.tray", BarZone::Right, 26.0),
            item("kylver.keyboard-layout", BarZone::Right, 25.0),
            item("kylver.bluetooth", BarZone::Right, 58.0),
            item("kylver.audio", BarZone::Right, 30.0),
            item("kylver.network", BarZone::Right, 43.8),
            item("kylver.notifications", BarZone::Right, 43.6),
            item("kylver.power", BarZone::Right, 51.5),
            item("kylver.monitor", BarZone::Right, 30.0),
        ]
    }

    fn item(id: &str, zone: BarZone, width: f32) -> PressureItem {
        PressureItem {
            id: id.to_owned(),
            zone,
            width,
        }
    }

    fn budget(available: f32) -> PressureBudget {
        PressureBudget {
            available,
            gap: 4.0,
            overflow_slot: 24.0,
            font_scale: 1.0,
            recording_active: true,
            reserved: 0.0,
            active_window_width: 0.0,
            notch_width: 0.0,
        }
    }

    fn assert_visible(plan: &PressurePlan, ids: &[&str]) {
        for id in ids {
            assert!(!plan.is_hidden(id), "expected `{id}` visible: {plan:?}");
        }
    }

    fn assert_hidden(plan: &PressurePlan, ids: &[&str]) {
        for id in ids {
            assert!(plan.is_hidden(id), "expected `{id}` hidden: {plan:?}");
        }
    }

    #[test]
    fn spacious_bar_keeps_everything_unchanged() {
        let plan = compute_pressure_plan(&budget(1424.0), &stress_items());
        assert_eq!(plan, PressurePlan::default());
    }

    #[test]
    fn width_1280_shortens_media_without_compacting_or_overflow() {
        let plan = compute_pressure_plan(&budget(1264.0), &stress_items());
        assert!(plan.hidden.is_empty() && !plan.compact_capture);
        assert!(
            plan.media_max_width
                .is_some_and(|w| (MIN_MEDIA_WIDTH..204.0).contains(&w))
        );
    }

    #[test]
    fn width_1024_compacts_capture_and_overflows_perf_before_clock_or_media() {
        let plan = compute_pressure_plan(&budget(1008.0), &stress_items());
        assert!(plan.compact_capture);
        assert_hidden(&plan, &["kylver.perf"]);
        assert_visible(&plan, &["kylver.capture", "kylver.clock", "kylver.media"]);
        assert!(plan.media_max_width.is_some_and(|w| w >= MIN_MEDIA_WIDTH));
    }

    #[test]
    fn width_800_preserves_recording_and_clock_and_overflows_secondary_items() {
        let plan = compute_pressure_plan(&budget(784.0), &stress_items());
        assert!(plan.compact_capture);
        assert_visible(&plan, &["kylver.capture", "kylver.clock"]);
        assert_hidden(
            &plan,
            &[
                "kylver.perf",
                "kylver.media",
                "kylver.indicators",
                "kylver.stay-awake",
            ],
        );
    }

    #[test]
    fn center_begin_media_is_never_displaced_by_overflow_planner() {
        let items = vec![
            item("kylver.workspaces", BarZone::Left, 264.0),
            item("kylver.media", BarZone::CenterBegin, 204.0),
            item("kylver.clock", BarZone::Center, 118.0),
            item("kylver.capture", BarZone::CenterEnd, 132.0),
            item("kylver.indicators", BarZone::CenterEnd, 94.0),
            item("kylver.power", BarZone::Right, 52.0),
        ];
        let plan = compute_pressure_plan(&budget(664.0), &items);
        assert_visible(&plan, &["kylver.media", "kylver.capture"]);
        assert_hidden(&plan, &["kylver.indicators"]);
    }

    #[test]
    fn idle_bar_under_pressure_still_protects_essential_widgets() {
        let mut idle = budget(784.0);
        idle.recording_active = false;
        let plan = compute_pressure_plan(&idle, &stress_items());
        assert!(!plan.compact_capture);
        assert_visible(&plan, &["kylver.workspaces", "kylver.clock"]);
        assert_hidden(&plan, &["kylver.perf", "kylver.media"]);
    }

    #[test]
    fn narrow_640_bar_protects_essentials_and_overflows_secondary_items() {
        let mut items = stress_items();
        if let Some(ws) = items.iter_mut().find(|it| it.id == "kylver.workspaces") {
            ws.width = 154.0;
        }
        let plan = compute_pressure_plan(&budget(624.0), &items);
        assert!(plan.compact_capture);
        assert_visible(
            &plan,
            &[
                "kylver.workspaces",
                "kylver.clock",
                "kylver.capture",
                "kylver.audio",
                "kylver.network",
                "kylver.power",
            ],
        );
        assert_hidden(
            &plan,
            &[
                "kylver.perf",
                "kylver.media",
                "kylver.indicators",
                "kylver.stay-awake",
                "kylver.tray",
                "kylver.keyboard-layout",
                "kylver.bluetooth",
                "kylver.monitor",
            ],
        );
    }

    #[test]
    fn notch_exclusion_routes_overflow_around_cutout() {
        let mut b = budget(1424.0);
        b.notch_width = 220.0;
        let plan = compute_pressure_plan(&b, &stress_items());
        assert_visible(
            &plan,
            &["kylver.workspaces", "kylver.clock", "kylver.capture"],
        );
        assert!(
            plan.media_max_width.is_some() || !plan.hidden.is_empty(),
            "notch exclusion should constrain media or overflow items: {plan:?}"
        );
    }

    #[test]
    fn scaled_text_increases_pressure_and_keeps_clock_visible() {
        let mut b = budget(1008.0);
        b.font_scale = 1.25;
        let items: Vec<PressureItem> = stress_items()
            .into_iter()
            .map(|it| PressureItem {
                width: it.width * 1.25,
                ..it
            })
            .collect();
        let plan = compute_pressure_plan(&b, &items);
        assert_visible(
            &plan,
            &["kylver.workspaces", "kylver.clock", "kylver.capture"],
        );
        assert_hidden(&plan, &["kylver.perf", "kylver.media", "kylver.indicators"]);
    }

    #[test]
    fn active_window_hides_before_perf_or_capture() {
        let mut b = budget(1264.0);
        b.reserved = 34.0;
        b.active_window_width = 140.0;
        let plan = compute_pressure_plan(&b, &stress_items());
        assert!(plan.hide_active_window);
        assert_visible(&plan, &["kylver.perf", "kylver.capture"]);
        assert!(plan.media_max_width.is_some_and(|w| w >= MIN_MEDIA_WIDTH));
    }
}
