// SPDX-License-Identifier: MIT

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use kylver_kit::look::KylverLook;
use kylver_luau::{MonitorCtx, ViewNode};
use kylver_services::BarZone;
use kylver_shell_core::{BarEdge, BarSection, SurfaceContext};
use rune::El;

use crate::bar::chrome::{
    BarMetrics, COMPACT_CAPTURE_WIDTH, FiveZoneSlots, PressureBudget, PressureItem, PressurePlan,
    compute_pressure_plan, estimate_widget_width,
};
use crate::bar::overflow::{
    BAR_OVERFLOW_OWNER_ID, OverflowButtonCtx, OverflowItem, overflow_item_from_node,
    render_overflow_button,
};
use crate::luau_renderer::{
    ExtensionActionSink, LuauActionSink, LuauHostTarget, RenderViewCtx, render_view_node_for,
};

use super::{LuauBarExtensions, SectionRender, bar_zone_to_section};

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

struct StagedFrame {
    items: Vec<(BarZone, usize, String, ViewNode)>,
    overflow_count: usize,
}

#[derive(Default)]
pub(super) struct LayoutPlanState {
    widths: HashMap<(String, String), CachedNaturalWidth>,
    modified: HashMap<String, HashSet<String>>,
    staged: HashMap<String, StagedFrame>,
}

impl LayoutPlanState {
    fn natural_width(&mut self, bar_key: &str, ext_id: &str, query: WidthQuery) -> f32 {
        let key = (bar_key.to_owned(), ext_id.to_owned());
        let was_modified = self
            .modified
            .get(bar_key)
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

    fn measure_and_store(&mut self, key: &(String, String), query: WidthQuery) -> Option<f32> {
        let anchor_key = format!("luau-bar-anchor:{}", key.1);
        let [width, _] = rune::memo::layout_size(&anchor_key)?;
        if !width.is_finite() || width <= 0.0 {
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

    fn set_modified(&mut self, bar_key: &str, modified: HashSet<String>) {
        self.modified.insert(bar_key.to_owned(), modified);
    }

    fn store_staged(&mut self, bar_key: &str, frame: StagedFrame) {
        self.staged.insert(bar_key.to_owned(), frame);
    }

    fn staged_zone(&self, bar_key: &str, zone: BarZone) -> (Vec<(usize, String, ViewNode)>, usize) {
        let Some(frame) = self.staged.get(bar_key) else {
            return (Vec::new(), 0);
        };
        let items = frame
            .items
            .iter()
            .filter(|(z, _, _, _)| *z == zone)
            .map(|(_, idx, id, node)| (*idx, id.clone(), node.clone()))
            .collect();
        (items, frame.overflow_count)
    }
}

pub(super) struct ZoneBatchParams<'a> {
    pub(super) ctx: &'a SurfaceContext,
    pub(super) look: &'a KylverLook,
    pub(super) edge: BarEdge,
    pub(super) metrics: BarMetrics,
    pub(super) has_builtin_launcher: bool,
}

struct RenderedCandidate {
    ext_id: String,
    zone: BarZone,
    order_idx: usize,
    node: ViewNode,
    width: f32,
}

struct WidgetPlacement {
    zone: BarZone,
    order_idx: usize,
    ext_id: String,
}

impl LuauBarExtensions {
    pub(super) fn render_all_zones_for<S: LuauHostTarget>(
        &self,
        params: ZoneBatchParams<'_>,
    ) -> FiveZoneSlots {
        let [left, center_begin, center, center_end, right] =
            self.plan_and_render_zones::<S>(&params);
        FiveZoneSlots {
            left,
            center_begin,
            center,
            center_end,
            right,
        }
    }

    pub(super) fn render_zone_batched<S: LuauHostTarget>(
        &self,
        params: ZoneBatchParams<'_>,
        section: BarSection,
    ) -> Vec<El> {
        if params.edge.is_vertical() {
            return self.render_section_for::<S>(
                params.ctx,
                params.look,
                params.edge,
                params.metrics,
                Some(section),
            );
        }
        let base = self.batch_section(&params, Some(section));
        if section == BarSection::Left {
            let frame = self.compute_frame(&params, &base);
            self.layout_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .store_staged(self.bar_key.as_ref(), frame);
        }
        let zone = super::section_to_bar_zone(section);
        let (items, overflow_count) = self
            .layout_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .staged_zone(self.bar_key.as_ref(), zone);
        let mut out: Vec<El> = items
            .into_iter()
            .map(|(order_idx, ext_id, node)| {
                let placement = WidgetPlacement {
                    zone,
                    order_idx,
                    ext_id,
                };
                self.build_widget_el::<S>(&base, placement, &node)
            })
            .collect();
        if zone == BarZone::Right && overflow_count > 0 {
            out.push(self.build_overflow_button::<S>(&base, overflow_count));
        }
        out
    }

    fn batch_section<'a>(
        &'a self,
        params: &'a ZoneBatchParams<'a>,
        filter_section: Option<BarSection>,
    ) -> SectionRender<'a> {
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
            filter_section,
            sink,
        )
    }

    fn plan_and_render_zones<S: LuauHostTarget>(
        &self,
        params: &ZoneBatchParams<'_>,
    ) -> [Vec<El>; 5] {
        let base = self.batch_section(params, None);
        if params.edge.is_vertical() {
            return self.render_vertical_zones::<S>(params.ctx, &base);
        }
        let frame = self.compute_frame(params, &base);
        let mut zones: [Vec<El>; 5] = Default::default();
        for (zone, order_idx, ext_id, node) in frame.items {
            let placement = WidgetPlacement {
                zone,
                order_idx,
                ext_id,
            };
            zones[zone_idx(zone)].push(self.build_widget_el::<S>(&base, placement, &node));
        }
        if frame.overflow_count > 0 {
            zones[zone_idx(BarZone::Right)]
                .push(self.build_overflow_button::<S>(&base, frame.overflow_count));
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

    fn compute_frame(&self, params: &ZoneBatchParams<'_>, base: &SectionRender<'_>) -> StagedFrame {
        let query = WidthQuery {
            font_scale: params.look.font_scale(),
            bar_thickness: params.metrics.bar_thickness(params.edge),
            recording: params.ctx.snapshot.capture.status.recording,
        };
        let candidates = self.collect_candidates(base, query);
        let plan = self.build_pressure_plan(params, query, &candidates);
        self.resolve_frame(base, candidates, &plan)
    }

    fn collect_candidates(
        &self,
        base: &SectionRender<'_>,
        query: WidthQuery,
    ) -> Vec<RenderedCandidate> {
        let layout = base.ctx.snapshot.config.bar.layout.as_ref();
        let bar_key = self.bar_key.as_ref();
        let mut out = Vec::new();
        for zone in BarZone::ALL {
            let sec = bar_zone_to_section(zone);
            for (order_idx, ext_id) in self
                .extension_ids_for_section_with_layout(sec, layout)
                .into_iter()
                .enumerate()
            {
                let monitor_ctx = base.monitor_context(&ext_id);
                let Some(node) = self.render_node(&ext_id, &monitor_ctx) else {
                    continue;
                };
                let width = self
                    .layout_state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .natural_width(bar_key, &ext_id, query);
                out.push(RenderedCandidate {
                    ext_id,
                    zone,
                    order_idx,
                    node,
                    width,
                });
            }
        }
        out
    }

    fn build_pressure_plan(
        &self,
        params: &ZoneBatchParams<'_>,
        query: WidthQuery,
        candidates: &[RenderedCandidate],
    ) -> PressurePlan {
        let raw_w = if params.ctx.logical_size.0.is_finite() && params.ctx.logical_size.0 > 0.0 {
            params.ctx.logical_size.0
        } else {
            params.ctx.output_size().0
        };
        let gap = 4.0 * params.metrics.font_scale;
        let reserved = if params.has_builtin_launcher {
            params.metrics.icon_slot + gap
        } else {
            0.0
        };
        let items: Vec<PressureItem> = candidates
            .iter()
            .map(|c| PressureItem {
                id: c.ext_id.clone(),
                zone: c.zone,
                width: c.width,
            })
            .collect();
        compute_pressure_plan(
            &PressureBudget {
                available: (raw_w - 2.0 * params.metrics.edge_margin).max(0.0),
                gap,
                overflow_slot: params.metrics.status_slot,
                font_scale: query.font_scale,
                recording_active: query.recording,
                reserved,
                active_window_width: 0.0,
            },
            &items,
        )
    }

    fn resolve_frame(
        &self,
        base: &SectionRender<'_>,
        candidates: Vec<RenderedCandidate>,
        plan: &PressurePlan,
    ) -> StagedFrame {
        let mut items = Vec::with_capacity(candidates.len());
        let mut overflow_items: Vec<OverflowItem> = Vec::new();
        let mut modified = HashSet::new();

        for candidate in candidates {
            if plan.is_hidden(&candidate.ext_id) {
                self.bar_anchors
                    .remove_for_owner(&base.monitor_name, &candidate.ext_id);
                overflow_items.push(overflow_item_from_node(
                    &candidate.ext_id,
                    &candidate.node,
                    &base.ctx.snapshot,
                ));
                modified.insert(candidate.ext_id);
                continue;
            }
            let node = self.resolve_candidate_node(base, &candidate, plan);
            if span_override(&candidate, plan, base.look.font_scale()).is_some() {
                modified.insert(candidate.ext_id.clone());
            }
            items.push((candidate.zone, candidate.order_idx, candidate.ext_id, node));
        }

        self.layout_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .set_modified(self.bar_key.as_ref(), modified);
        let overflow_count = self.publish_overflow(&base.monitor_name, overflow_items);
        StagedFrame {
            items,
            overflow_count,
        }
    }

    fn resolve_candidate_node(
        &self,
        base: &SectionRender<'_>,
        candidate: &RenderedCandidate,
        plan: &PressurePlan,
    ) -> ViewNode {
        let Some(span) = span_override(candidate, plan, base.look.font_scale()) else {
            return candidate.node.clone();
        };
        let mut mctx: MonitorCtx = base.monitor_context(&candidate.ext_id);
        mctx.available_bar_span = Some(span);
        self.render_node(&candidate.ext_id, &mctx)
            .unwrap_or_else(|| candidate.node.clone())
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
            dispatcher: self.dispatcher.clone(),
        })
    }
}

fn span_override(
    candidate: &RenderedCandidate,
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
        "kylver.perf" => 1,
        "kylver.media" => 2,
        "kylver.capture" => 3,
        "kylver.indicators" => 4,
        "kylver.stay-awake" => 5,
        "kylver.tray" => 6,
        "kylver.keyboard-layout" => 7,
        "kylver.bluetooth" => 8,
        "kylver.audio" => 9,
        "kylver.network" => 10,
        "kylver.notifications" => 11,
        "kylver.power" => 12,
        "kylver.monitor" => 13,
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
