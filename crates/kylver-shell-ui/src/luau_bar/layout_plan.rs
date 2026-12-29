// SPDX-License-Identifier: MIT

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use kylver_kit::look::KylverLook;
use kylver_luau::{MonitorCtx, ViewNode};
use kylver_services::BarZone;
use kylver_shell_core::{BarEdge, ShellAction, SurfaceContext, compute_bar_bleed_insets};
use rune::El;

use crate::bar::chrome::{
    BarMetrics, COMPACT_CAPTURE_WIDTH, FiveZoneSlots, PressureBudget, PressureItem, PressurePlan,
    compute_pressure_plan, estimate_widget_width,
};
use crate::bar::overflow::{
    BAR_OVERFLOW_OWNER_ID, OverflowButtonCtx, OverflowItem, OverflowItemContext,
    overflow_item_from_node, render_overflow_button,
};
use crate::bar::status_bar::ZoneIndicatorsBatch;
use crate::luau_renderer::{
    ExtensionActionSink, LuauActionSink, LuauHostTarget, RenderViewCtx, render_view_node_for,
};

use super::{LuauBarExtensions, SectionRender, bar_zone_to_section};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct PlanKey {
    bar_key: String,
    monitor: String,
}

#[derive(Clone, Copy, Debug)]
struct CachedNaturalWidth {
    width: f32,
    font_scale: f32,
    bar_thickness: f32,
    recording: bool,
}

#[derive(Clone, Copy)]
struct WidthQuery {
    font_scale: f32,
    bar_thickness: f32,
    recording: bool,
}

impl CachedNaturalWidth {
    fn matches(self, ext_id: &str, query: WidthQuery) -> bool {
        (self.font_scale - query.font_scale).abs() < 1e-4
            && (self.bar_thickness - query.bar_thickness).abs() < 1e-3
            && (ext_id != "kylver.capture" || self.recording == query.recording)
    }
}

#[derive(Default)]
pub(super) struct LayoutPlanState {
    widths: HashMap<(PlanKey, String), CachedNaturalWidth>,
    modified: HashMap<PlanKey, HashSet<String>>,
    absent: HashMap<PlanKey, HashSet<String>>,
}

impl LayoutPlanState {
    fn is_absent(&self, scope: &PlanKey, ext_id: &str) -> bool {
        self.absent
            .get(scope)
            .is_some_and(|set| set.contains(ext_id))
    }

    fn natural_width(&mut self, scope: &PlanKey, ext_id: &str, query: WidthQuery) -> f32 {
        let key = (scope.clone(), ext_id.to_owned());
        let was_modified = self
            .modified
            .get(scope)
            .is_some_and(|set| set.contains(ext_id));
        if !was_modified && let Some(width) = self.measure_and_store(&key, query) {
            return width;
        }
        if let Some(entry) = self.widths.get(&key).copied()
            && entry.matches(ext_id, query)
        {
            return entry.width;
        }
        estimate_widget_width(ext_id, query.recording, query.font_scale)
    }

    fn measure_and_store(&mut self, key: &(PlanKey, String), query: WidthQuery) -> Option<f32> {
        let anchor_key = format!("luau-bar-anchor:{}", key.1);
        let [width, _] = rune::memo::layout_size(&anchor_key)?;
        if !width.is_finite() || width <= 0.0 {
            return None;
        }
        if is_crushed_capture(&key.1, width, query) {
            return None;
        }
        self.widths.insert(
            key.clone(),
            CachedNaturalWidth {
                width,
                font_scale: query.font_scale,
                bar_thickness: query.bar_thickness,
                recording: query.recording,
            },
        );
        Some(width)
    }

    fn update_frame(
        &mut self,
        scope: &PlanKey,
        modified: HashSet<String>,
        absent: HashSet<String>,
    ) {
        for id in &absent {
            self.widths.remove(&(scope.clone(), id.clone()));
        }
        self.modified.insert(scope.clone(), modified);
        self.absent.insert(scope.clone(), absent);
    }

    #[cfg(test)]
    pub(super) fn tracked_scopes(&self) -> usize {
        self.modified.len()
    }

    #[cfg(test)]
    pub(super) fn cached_width(&self, bar_key: &str, monitor: &str, ext_id: &str) -> Option<f32> {
        let scope = PlanKey {
            bar_key: bar_key.to_owned(),
            monitor: monitor.to_owned(),
        };
        self.widths
            .get(&(scope, ext_id.to_owned()))
            .map(|entry| entry.width)
    }

    #[cfg(test)]
    pub(super) fn is_marked_modified(&self, bar_key: &str, monitor: &str, ext_id: &str) -> bool {
        let scope = PlanKey {
            bar_key: bar_key.to_owned(),
            monitor: monitor.to_owned(),
        };
        self.modified
            .get(&scope)
            .is_some_and(|set| set.contains(ext_id))
    }
}

pub(super) struct ZoneBatchParams<'a> {
    pub(super) ctx: &'a SurfaceContext,
    pub(super) look: &'a KylverLook,
    pub(super) edge: BarEdge,
    pub(super) metrics: BarMetrics,
    pub(super) has_builtin_launcher: bool,
    pub(super) active_window_width: f32,
    pub(super) notch_width: f32,
}

struct PlannedCandidate {
    ext_id: String,
    zone: BarZone,
    order_idx: usize,
    width: f32,
    assumed_absent: bool,
}

struct PlannedFrame {
    items: Vec<(BarZone, usize, String, Option<ViewNode>)>,
    overflow_count: usize,
    hide_active_window: bool,
}

struct WidgetPlacement {
    zone: BarZone,
    order_idx: usize,
    ext_id: String,
}

struct ResolutionState {
    items: Vec<(BarZone, usize, String, Option<ViewNode>)>,
    overflow: Vec<OverflowItem>,
    modified: HashSet<String>,
    absent: HashSet<String>,
    presence_changed: bool,
}

impl ResolutionState {
    fn with_capacity(cap: usize) -> Self {
        Self {
            items: Vec::with_capacity(cap),
            overflow: Vec::new(),
            modified: HashSet::new(),
            absent: HashSet::new(),
            presence_changed: false,
        }
    }

    fn record_absence(&mut self, candidate: &PlannedCandidate) {
        if !candidate.assumed_absent {
            self.presence_changed = true;
        }
        self.absent.insert(candidate.ext_id.clone());
    }

    fn record_presence(&mut self, candidate: &PlannedCandidate) {
        if candidate.assumed_absent {
            self.presence_changed = true;
        }
    }
}

struct FrameResolver<'a> {
    composer: &'a LuauBarExtensions,
    base: &'a SectionRender<'a>,
    plan: &'a PressurePlan,
    font_scale: f32,
    state: ResolutionState,
}

impl FrameResolver<'_> {
    fn resolve(mut self, scope: &PlanKey, candidates: Vec<PlannedCandidate>) -> PlannedFrame {
        for candidate in candidates {
            if self.plan.is_hidden(&candidate.ext_id) {
                self.resolve_hidden(&candidate);
            } else {
                self.resolve_visible(candidate);
            }
        }
        self.composer
            .layout_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .update_frame(scope, self.state.modified, self.state.absent);
        if self.state.presence_changed {
            self.composer
                .dispatcher
                .dispatch(ShellAction::RequestRedraw);
        }
        let overflow_count = self
            .composer
            .publish_overflow(&self.base.monitor_name, self.state.overflow);
        PlannedFrame {
            items: self.state.items,
            overflow_count,
            hide_active_window: self.plan.hide_active_window,
        }
    }

    fn resolve_hidden(&mut self, candidate: &PlannedCandidate) {
        self.composer
            .bar_anchors
            .remove_for_owner(&self.base.monitor_name, &candidate.ext_id);
        if let Some(label) = native_bar_overflow_label(&candidate.ext_id) {
            self.state.record_presence(candidate);
            self.state.overflow.push(OverflowItem {
                id: candidate.ext_id.clone(),
                label: label.to_owned(),
                detail: None,
                action: crate::bar::overflow::OverflowActionKind::OpenModal,
            });
            self.state.modified.insert(candidate.ext_id.clone());
            return;
        }
        let mctx = self.base.monitor_context(&candidate.ext_id);
        let Some(node) = self.composer.render_node(&candidate.ext_id, &mctx) else {
            self.state.record_absence(candidate);
            return;
        };
        self.state.record_presence(candidate);
        self.state.overflow.push(overflow_item_from_node(
            &candidate.ext_id,
            &node,
            OverflowItemContext {
                snapshot: &self.base.ctx.snapshot,
                monitor_name: &self.base.monitor_name,
            },
        ));
        self.state.modified.insert(candidate.ext_id.clone());
    }

    fn resolve_visible(&mut self, candidate: PlannedCandidate) {
        if super::is_native_bar_widget(&candidate.ext_id) {
            self.state.record_presence(&candidate);
            self.state
                .items
                .push((candidate.zone, candidate.order_idx, candidate.ext_id, None));
            return;
        }
        let override_span = span_override(&candidate, self.plan, self.font_scale);
        let mut mctx: MonitorCtx = self.base.monitor_context(&candidate.ext_id);
        if let Some(span) = override_span {
            mctx.available_bar_span = Some(span);
        }
        let Some(node) = self.composer.render_node(&candidate.ext_id, &mctx) else {
            self.state.record_absence(&candidate);
            return;
        };
        self.state.record_presence(&candidate);
        if override_span.is_some() {
            self.state.modified.insert(candidate.ext_id.clone());
        }
        self.state.items.push((
            candidate.zone,
            candidate.order_idx,
            candidate.ext_id,
            Some(node),
        ));
    }
}

impl LuauBarExtensions {
    pub(super) fn render_all_zones_for<S: LuauHostTarget>(
        &self,
        params: ZoneBatchParams<'_>,
    ) -> ZoneIndicatorsBatch {
        let base = self.batch_section(&params);
        if params.edge.is_vertical() {
            let [left, center_begin, center, center_end, right] =
                self.render_vertical_zones::<S>(params.ctx, &base);
            return ZoneIndicatorsBatch {
                slots: FiveZoneSlots {
                    left,
                    center_begin,
                    center,
                    center_end,
                    right,
                },
                hide_active_window: false,
            };
        }
        let frame = self.compute_frame(&params, &base);
        let [left, center_begin, center, center_end, right] =
            self.build_horizontal_zones::<S>(&base, frame.items, frame.overflow_count);
        ZoneIndicatorsBatch {
            slots: FiveZoneSlots {
                left,
                center_begin,
                center,
                center_end,
                right,
            },
            hide_active_window: frame.hide_active_window,
        }
    }

    fn plan_key(&self, monitor: &str) -> PlanKey {
        PlanKey {
            bar_key: self.bar_key.as_ref().to_owned(),
            monitor: monitor.to_owned(),
        }
    }

    fn batch_section<'a>(&'a self, params: &'a ZoneBatchParams<'a>) -> SectionRender<'a> {
        let sink: Arc<dyn LuauActionSink> = Arc::new(ExtensionActionSink::new(
            Arc::clone(&self.extensions),
            self.dispatcher.clone(),
        ));
        self.section_render(
            super::SectionTarget {
                ctx: params.ctx,
                look: params.look,
                edge: params.edge,
                metrics: params.metrics,
            },
            None,
            sink,
        )
    }

    fn build_horizontal_zones<S: LuauHostTarget>(
        &self,
        base: &SectionRender<'_>,
        items: Vec<(BarZone, usize, String, Option<ViewNode>)>,
        overflow_count: usize,
    ) -> [Vec<El>; 5] {
        let mut zones: [Vec<El>; 5] = Default::default();
        // Place overflow at the leading edge of the right zone so stationary status icons
        // (such as the tray chevron under the pointer) do not shift when overflow toggles.
        if overflow_count > 0 {
            zones[zone_idx(BarZone::Right)]
                .push(self.build_overflow_button::<S>(base, overflow_count));
        }
        for (zone, order_idx, ext_id, node) in items {
            let placement = WidgetPlacement {
                zone,
                order_idx,
                ext_id,
            };
            let widget = match node {
                Some(ref luau_node) => self.build_widget_el::<S>(base, placement, luau_node),
                None => {
                    let sec = bar_zone_to_section(placement.zone);
                    let sec_render = SectionRender {
                        filter_section: Some(sec),
                        ..base.clone()
                    };
                    let rendered = self
                        .render_native_bar_widget(
                            &placement.ext_id,
                            super::NativeBarCtx {
                                ctx: base.ctx,
                                look: base.look,
                                vertical: base.edge.is_vertical(),
                            },
                        )
                        .unwrap_or_else(rune::el);
                    sec_render.anchor::<S>(placement.ext_id, placement.order_idx, rendered)
                }
            };
            zones[zone_idx(zone)].push(widget);
        }
        zones
    }

    fn render_vertical_zones<S: LuauHostTarget>(
        &self,
        ctx: &SurfaceContext,
        base: &SectionRender<'_>,
    ) -> [Vec<El>; 5] {
        let mut out: [Vec<El>; 5] = Default::default();
        let layout = ctx.snapshot.config.bar.layout.as_ref();
        for zone in BarZone::ALL {
            let sec = bar_zone_to_section(zone);
            let sec_render = SectionRender {
                filter_section: Some(sec),
                ..base.clone()
            };
            for (idx, ext_id) in self
                .extension_ids_for_section_with_layout(sec, layout)
                .into_iter()
                .enumerate()
            {
                if let Some(widget) = sec_render.widget::<S>(idx, ext_id) {
                    out[zone_idx(zone)].push(widget);
                }
            }
        }
        out
    }

    fn compute_frame(
        &self,
        params: &ZoneBatchParams<'_>,
        base: &SectionRender<'_>,
    ) -> PlannedFrame {
        let scope = self.plan_key(&base.monitor_name);
        let query = WidthQuery {
            font_scale: params.look.font_scale(),
            bar_thickness: params.metrics.bar_thickness(params.edge),
            recording: params.ctx.snapshot.capture.status.recording,
        };
        let candidates = self.collect_candidates(base, &scope, query);
        let plan = build_pressure_plan(params, base, query, &candidates);
        let resolver = FrameResolver {
            composer: self,
            base,
            plan: &plan,
            font_scale: query.font_scale,
            state: ResolutionState::with_capacity(candidates.len()),
        };
        resolver.resolve(&scope, candidates)
    }

    fn collect_candidates(
        &self,
        base: &SectionRender<'_>,
        scope: &PlanKey,
        query: WidthQuery,
    ) -> Vec<PlannedCandidate> {
        let layout = base.ctx.snapshot.config.bar.layout.as_ref();
        let mut out = Vec::new();
        for zone in BarZone::ALL {
            let sec = bar_zone_to_section(zone);
            for (order_idx, ext_id) in self
                .extension_ids_for_section_with_layout(sec, layout)
                .into_iter()
                .enumerate()
            {
                let mut state = self
                    .layout_state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let assumed_absent = state.is_absent(scope, &ext_id);
                let width = if assumed_absent {
                    0.0
                } else {
                    state.natural_width(scope, &ext_id, query)
                };
                drop(state);
                out.push(PlannedCandidate {
                    ext_id,
                    zone,
                    order_idx,
                    width,
                    assumed_absent,
                });
            }
        }
        out
    }

    fn publish_overflow(&self, monitor: &str, mut overflow_items: Vec<OverflowItem>) -> usize {
        let count = overflow_items.len();
        if overflow_items.is_empty() {
            self.overflow.set_items(monitor, Vec::new());
            self.bar_anchors
                .remove_for_owner(monitor, BAR_OVERFLOW_OWNER_ID);
        } else {
            overflow_items.sort_by_key(|item| overflow_display_order(&item.id));
            self.overflow.set_items(monitor, overflow_items);
        }
        count
    }

    fn build_widget_el<S: LuauHostTarget>(
        &self,
        base: &SectionRender<'_>,
        placement: WidgetPlacement,
        node: &ViewNode,
    ) -> El {
        let sec = bar_zone_to_section(placement.zone);
        let sec_render = SectionRender {
            filter_section: Some(sec),
            ..base.clone()
        };
        let mut render_ctx = RenderViewCtx::bar(
            base.look,
            base.edge,
            base.metrics,
            placement.ext_id.clone(),
            Arc::clone(&base.action_sink),
        )
        .with_image_pool(Arc::clone(&self.image_pool))
        .with_monitor(Some(base.monitor_name.clone()), base.monitor_gid)
        .with_bar_geometry(
            base.bar_thickness,
            base.floating_margins,
            base.output_size,
            base.bleed_px,
        )
        .with_tooltip_anchors(Arc::clone(&self.tooltip_anchors));
        render_ctx.output_local_layout = self.output_local_layout;
        let rendered = render_view_node_for::<S>(node, &render_ctx);
        sec_render.anchor::<S>(placement.ext_id, placement.order_idx, rendered)
    }

    fn build_overflow_button<S: LuauHostTarget>(
        &self,
        base: &SectionRender<'_>,
        count: usize,
    ) -> El {
        let popups = self
            .popups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        render_overflow_button::<S>(OverflowButtonCtx {
            monitor_name: base.monitor_name.clone(),
            monitor_gid: base.monitor_gid,
            output_size: base.output_size,
            edge: base.edge,
            metrics: base.metrics,
            bar_thickness: base.bar_thickness,
            floating_margins: base.floating_margins,
            bleed_px: base.bleed_px,
            output_local_layout: self.output_local_layout,
            active: base.ctx.is_popout_owner(BAR_OVERFLOW_OWNER_ID),
            count,
            look: base.look,
            anchors: Arc::clone(&self.bar_anchors),
            popups,
            overflow: Some(self.overflow.clone()),
            dispatcher: self.dispatcher.clone(),
        })
    }
}

fn build_pressure_plan(
    params: &ZoneBatchParams<'_>,
    base: &SectionRender<'_>,
    query: WidthQuery,
    candidates: &[PlannedCandidate],
) -> PressurePlan {
    let raw_w = if params.ctx.logical_size.0.is_finite() && params.ctx.logical_size.0 > 0.0 {
        params.ctx.logical_size.0
    } else {
        params.ctx.output_size().0
    };
    let side_bleed = horizontal_bleed_side(base);
    let gap = 4.0 * params.metrics.font_scale;
    let reserved = if params.has_builtin_launcher {
        params.metrics.icon_slot + gap
    } else {
        0.0
    };
    let items: Vec<PressureItem> = candidates
        .iter()
        .filter(|c| !c.assumed_absent)
        .map(|c| PressureItem {
            id: c.ext_id.clone(),
            zone: c.zone,
            width: c.width,
        })
        .collect();
    let has_center_begin = items.iter().any(|item| item.zone == BarZone::CenterBegin);
    let active_window_width = if params.active_window_width > 0.0 {
        params.active_window_width + if has_center_begin { gap } else { 0.0 }
    } else {
        0.0
    };
    compute_pressure_plan(
        &PressureBudget {
            available: (raw_w - 2.0 * params.metrics.edge_margin - 2.0 * side_bleed).max(0.0),
            gap,
            overflow_slot: params.metrics.status_slot,
            font_scale: query.font_scale,
            recording_active: query.recording,
            reserved,
            active_window_width,
            notch_width: params.notch_width,
        },
        &items,
    )
}

fn horizontal_bleed_side(base: &SectionRender<'_>) -> f32 {
    if base.floating_margins.is_none() {
        return 0.0;
    }
    compute_bar_bleed_insets(
        base.edge,
        base.output_size,
        base.floating_margins,
        base.bleed_px,
    )
    .side
}

pub(super) struct NativeBarCtx<'a> {
    pub(super) ctx: &'a SurfaceContext,
    pub(super) look: &'a KylverLook,
    pub(super) vertical: bool,
}

pub(super) fn is_native_bar_widget(id: &str) -> bool {
    matches!(
        id,
        crate::theme_picker::THEME_PICKER_MODAL_ID
            | crate::clipboard_modal::CLIPBOARD_MODAL_ID
            | crate::emoji_picker::EMOJI_PICKER_MODAL_ID
    )
}

pub(super) fn native_bar_overflow_label(id: &str) -> Option<&'static str> {
    match id {
        crate::theme_picker::THEME_PICKER_MODAL_ID => Some("Theme Picker"),
        crate::clipboard_modal::CLIPBOARD_MODAL_ID => Some("Clipboard History"),
        crate::emoji_picker::EMOJI_PICKER_MODAL_ID => Some("Emoji Picker"),
        _ => None,
    }
}

impl LuauBarExtensions {
    pub(super) fn render_native_bar_widget(
        &self,
        ext_id: &str,
        bar: NativeBarCtx<'_>,
    ) -> Option<El> {
        let open = self.is_native_modal_open(ext_id);
        match ext_id {
            crate::theme_picker::THEME_PICKER_MODAL_ID => Some(
                crate::theme_picker::theme_picker_bar_widget(bar.ctx, bar.look, bar.vertical, open),
            ),
            crate::clipboard_modal::CLIPBOARD_MODAL_ID => Some(
                crate::clipboard_modal::clipboard_bar_widget(bar.ctx, bar.look, bar.vertical, open),
            ),
            crate::emoji_picker::EMOJI_PICKER_MODAL_ID => Some(
                crate::emoji_picker::emoji_bar_widget(bar.ctx, bar.look, bar.vertical, open),
            ),
            _ => None,
        }
    }
}

fn is_crushed_capture(ext_id: &str, width: f32, query: WidthQuery) -> bool {
    ext_id == "kylver.capture"
        && query.recording
        && width < COMPACT_CAPTURE_WIDTH * query.font_scale - 0.5
}

fn span_override(
    candidate: &PlannedCandidate,
    plan: &PressurePlan,
    font_scale: f32,
) -> Option<f32> {
    if plan.compact_capture && candidate.ext_id == "kylver.capture" {
        return Some(COMPACT_CAPTURE_WIDTH * font_scale);
    }
    if candidate.ext_id == "kylver.media" && candidate.zone == BarZone::Right {
        return plan.media_max_width;
    }
    None
}

fn overflow_display_order(id: &str) -> u8 {
    match id {
        "kylver.keyboard-layout" => 1,
        "kylver.bluetooth" => 2,
        "kylver.monitor" => 3,
        "kylver.media" => 4,
        "kylver.perf" => 5,
        "kylver.stay-awake" => 6,
        "kylver.tray" => 7,
        "kylver.indicators" => 8,
        "kylver.notifications" => 9,
        "kylver.network" => 10,
        "kylver.audio" => 11,
        "kylver.power" => 12,
        "kylver.capture" => 13,
        _ => 20,
    }
}

const fn zone_idx(zone: BarZone) -> usize {
    match zone {
        BarZone::Left => 0,
        BarZone::CenterBegin => 1,
        BarZone::Center => 2,
        BarZone::CenterEnd => 3,
        BarZone::Right => 4,
    }
}
