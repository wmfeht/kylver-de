// SPDX-License-Identifier: MIT

use std::collections::{HashMap, HashSet};

use kylver_core::{
    EMPTY_SECTION_PLACEHOLDER_HEIGHT, OverviewCardGeometry, OverviewItemId,
    OverviewSectionHeaderGeometry, OverviewSectionKind, OverviewSelectionNotice,
    OverviewSelectionNoticeKind, SECTION_HEADER_GAP, SECTION_HEADER_HEIGHT, WindowId,
};
use kylver_gpu::{
    DecorationDrawOutput, DecorationSurfaceId, GpuError, SceneTextureKey, VulkanHostContext,
};
use kylver_ssd::{
    DEFAULT_LABEL_HEIGHT, OverviewEmptyHintKind, OverviewEmptyStateSpec, OverviewFilterBarSpec,
    OverviewGhostCardSpec, OverviewSectionHeaderSpec, OverviewSectionSpec,
    OverviewStashRestoreInfo, OverviewTargetShortcuts, OverviewTargetStripSpec, SsdEngine,
    ThemeRef, WindowLabelSpec,
};
use kylver_tokens::SemanticTokens;
use tracing::warn;

use crate::state::KylverState;

use super::{
    StageBSceneHost,
    ghost_icons::{GHOST_LABEL_KEY_SALT, fnv1a_mix_str, fnv1a_mix_u64},
    types::{OverviewCardRenderPlan, OverviewSectionRenderPlan, WindowDecorationPlan},
};

pub(super) fn compute_overview_sections_hash(
    overview_active: bool,
    sections: &[OverviewSectionHeaderGeometry],
    can_confirm_empty_preview: bool,
) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    if !overview_active {
        return hash;
    }
    fnv1a_mix_u64(&mut hash, u64::from(can_confirm_empty_preview));
    for sec in sections {
        fnv1a_mix_str(&mut hash, &sec.label);
        if let Some(ref b) = sec.badge {
            fnv1a_mix_u64(&mut hash, 1);
            fnv1a_mix_str(&mut hash, b);
        } else {
            fnv1a_mix_u64(&mut hash, 0);
        }
        let is_active = matches!(
            sec.kind,
            OverviewSectionKind::Workspace {
                is_active: true,
                ..
            }
        );
        fnv1a_mix_u64(
            &mut hash,
            u64::from(is_active)
                | (u64::from(sec.is_empty_placeholder) << 1)
                | (u64::from(sec.is_preview) << 2),
        );
        fnv1a_mix_u64(&mut hash, u64::from(sec.rect.width.to_bits()));
        fnv1a_mix_u64(&mut hash, u64::from(sec.rect.y.to_bits()));
    }
    hash
}

#[derive(Debug, Clone, Copy)]
pub(super) struct OverviewViewport {
    pub(super) active: bool,
    pub(super) out_w: u32,
    pub(super) out_h: u32,
    pub(super) origin_y: f32,
    pub(super) scroll_x: f32,
    pub(super) scroll_y: f32,
    pub(super) avail_top: f32,
    pub(super) has_filter_bar: bool,
}

pub(super) struct OverviewSyncContext<'a> {
    pub(super) ctx: &'a VulkanHostContext,
    pub(super) tokens: &'a SemanticTokens,
    pub(super) theme_rev: u64,
    pub(super) viewport: OverviewViewport,
    pub(super) can_confirm_empty_preview: bool,
}

#[derive(Default)]
pub(super) struct OverviewKeepSets {
    pub(super) sections: HashSet<u64>,
    pub(super) ghosts: HashSet<u64>,
}

type SurfacePlanTuple = (DecorationSurfaceId, u32, u32, u32, u32);

fn is_y_span_visible(y: f32, height: f32, viewport: OverviewViewport) -> bool {
    y + height > viewport.avail_top && y < viewport.out_h as f32
}

fn plan_tuple(meta: DecorationDrawOutput, w: u32, h: u32) -> SurfacePlanTuple {
    (meta.surface_id, w, h, meta.target_width, meta.target_height)
}

pub(super) const fn overview_empty_hint_kind(
    is_preview: bool,
    can_confirm_empty_preview: bool,
) -> OverviewEmptyHintKind {
    if is_preview && can_confirm_empty_preview {
        OverviewEmptyHintKind::Preview
    } else {
        OverviewEmptyHintKind::Workspace
    }
}

fn notice_target_strip_spec(
    notice: &OverviewSelectionNotice,
    max_width: u32,
) -> OverviewTargetStripSpec {
    let badge = match notice.kind {
        OverviewSelectionNoticeKind::WindowClosed => "CLOSED",
        OverviewSelectionNoticeKind::SelectionChanged => "CHANGED",
    };
    OverviewTargetStripSpec {
        title: notice.title.clone(),
        app_id: notice.app_id.clone(),
        origin_badge: Some(badge.to_owned()),
        stashed: false,
        revealing: None,
        notice: Some(notice.kind),
        launch_failure: None,
        stash_restore: None,
        shortcuts: OverviewTargetShortcuts::default(),
        max_width,
    }
}

pub(crate) fn window_target_strip_spec(
    state: &KylverState,
    win_id: WindowId,
    max_width: u32,
) -> OverviewTargetStripSpec {
    let (app_id, title) = state.windows.get(&win_id).map_or_else(
        || {
            state.core.window(win_id).map_or_else(
                || (String::new(), String::new()),
                |w| (w.app_id.clone(), w.title.clone()),
            )
        },
        crate::state::managed_window_metadata,
    );
    let overview = state.core.overview();
    let card = overview
        .cards
        .iter()
        .find(|c| c.item == OverviewItemId::Window(win_id));
    let stashed = card.map_or_else(|| state.core.is_window_stashed(win_id), |c| c.stashed);
    let restore_plan = stashed
        .then(|| state.core.stash_restore_plan(win_id))
        .flatten();
    let origin_badge = restore_plan
        .as_ref()
        .map(kylver_core::StashRestorePlan::source_label)
        .or_else(|| card.and_then(|c| c.origin_badge.clone()))
        .or_else(|| {
            if stashed {
                Some("STASH".to_owned())
            } else {
                state
                    .core
                    .window(win_id)
                    .map(|w| format!("WS {}", w.workspace))
            }
        });
    let stash_restore = restore_plan.map(|plan| OverviewStashRestoreInfo {
        here_label: plan.here_label(),
        origin_label: plan.origin_label(),
        fallback_note: plan.fallback_note(),
        matches_here: plan.matches_here(),
        destination_missing: plan.destination_missing(),
    });
    OverviewTargetStripSpec {
        title,
        app_id,
        origin_badge,
        stashed,
        revealing: overview.reveal_action,
        notice: None,
        launch_failure: None,
        stash_restore,
        shortcuts: state
            .cached_overview_target_shortcuts()
            .cloned()
            .unwrap_or_else(|| state.overview_target_shortcuts()),
        max_width,
    }
}

impl StageBSceneHost {
    fn finish_overview_deco_pass(
        &mut self,
        res: Result<DecorationDrawOutput, GpuError>,
        kind: &'static str,
        updated: &mut bool,
    ) -> Option<DecorationDrawOutput> {
        let meta = match res {
            Ok(meta) => meta,
            Err(err) => {
                warn!(error = %err, "failed to render {kind} Rune surface");
                return None;
            }
        };
        self.register_decoration_output(meta, updated);
        Some(meta)
    }

    fn render_overview_section_header(
        &mut self,
        sec_and_preview: (&OverviewSectionHeaderGeometry, bool),
        ssd_and_ov: (&mut SsdEngine, &OverviewSyncContext<'_>),
        keep_and_updated: (&mut HashSet<u64>, &mut bool),
    ) -> Option<SurfacePlanTuple> {
        let (sec, has_preview) = sec_and_preview;
        let (ssd_engine, ov) = ssd_and_ov;
        let (keep_section_keys, updated) = keep_and_updated;
        let hy = sec.rect.y - ov.viewport.origin_y - ov.viewport.scroll_y;
        if !is_y_span_visible(hy, sec.rect.height, ov.viewport) {
            return None;
        }
        let accent = sec.is_preview
            || (!has_preview
                && matches!(
                    sec.kind,
                    OverviewSectionKind::Workspace {
                        is_active: true,
                        ..
                    }
                ));
        let spec = OverviewSectionHeaderSpec {
            label: sec.label.clone(),
            badge: sec.badge.clone(),
            width: sec.rect.width.round().max(1.0) as u32,
            accent,
            is_empty_placeholder: sec.is_empty_placeholder,
        };
        let compiled = ssd_engine.compile_overview_section(
            OverviewSectionSpec::Header(&spec),
            ThemeRef::new(ov.tokens, ov.theme_rev),
        );
        keep_section_keys.insert(compiled.cache_key);
        let res = self.decoration_host.render_overview_section_header(
            ov.ctx,
            compiled.cache_key,
            compiled.width,
            compiled.height,
            &compiled.instances,
            ssd_engine.glyph_atlas(),
        );
        self.finish_overview_deco_pass(res, "overview section header", updated)
            .map(|m| plan_tuple(m, compiled.width, compiled.height))
    }

    fn render_overview_empty_hint(
        &mut self,
        sec: &OverviewSectionHeaderGeometry,
        ssd_and_ov: (&mut SsdEngine, &OverviewSyncContext<'_>),
        keep_and_updated: (&mut HashSet<u64>, &mut bool),
    ) -> Option<SurfacePlanTuple> {
        let (ssd_engine, ov) = ssd_and_ov;
        let (keep_section_keys, updated) = keep_and_updated;
        let hint_y = sec.rect.y - ov.viewport.origin_y - ov.viewport.scroll_y
            + SECTION_HEADER_HEIGHT
            + SECTION_HEADER_GAP;
        if !sec.is_empty_placeholder
            || !is_y_span_visible(hint_y, EMPTY_SECTION_PLACEHOLDER_HEIGHT, ov.viewport)
        {
            return None;
        }
        let width_px = sec.rect.width.round().max(1.0) as u32;
        let hint_kind = overview_empty_hint_kind(sec.is_preview, ov.can_confirm_empty_preview);
        let compiled = ssd_engine.compile_overview_section(
            OverviewSectionSpec::EmptyHint {
                width: width_px,
                kind: hint_kind,
            },
            ThemeRef::new(ov.tokens, ov.theme_rev),
        );
        keep_section_keys.insert(compiled.cache_key);
        let res = self.decoration_host.render_overview_section_header(
            ov.ctx,
            compiled.cache_key,
            compiled.width,
            compiled.height,
            &compiled.instances,
            ssd_engine.glyph_atlas(),
        );
        self.finish_overview_deco_pass(res, "overview empty workspace hint", updated)
            .map(|m| plan_tuple(m, compiled.width, compiled.height))
    }

    fn sync_single_overview_section(
        &mut self,
        sec_and_preview: (&OverviewSectionHeaderGeometry, bool),
        ssd_and_ov: (&mut SsdEngine, &OverviewSyncContext<'_>),
        keep_and_updated: (&mut HashSet<u64>, &mut bool),
    ) -> OverviewSectionRenderPlan {
        let (sec, _) = sec_and_preview;
        let (ssd_engine, ov) = ssd_and_ov;
        let (keep_section_keys, updated) = keep_and_updated;
        let header = self.render_overview_section_header(
            sec_and_preview,
            (ssd_engine, ov),
            (keep_section_keys, updated),
        );
        let empty_hint =
            self.render_overview_empty_hint(sec, (ssd_engine, ov), (keep_section_keys, updated));
        OverviewSectionRenderPlan { header, empty_hint }
    }

    pub(super) fn load_ghost_icon_for_path(
        &mut self,
        ctx: &VulkanHostContext,
        icon_path: Option<&str>,
    ) -> Option<(u64, u32, u32)> {
        let path = icon_path?;
        let (loaded, evicted) =
            self.ghost_icon_cache
                .get_or_load(ctx, path, &mut self.next_deco_view_id);
        for evicted_view_id in evicted {
            let _ = self
                .compositor
                .evict_texture(SceneTextureKey::ExternalView(evicted_view_id));
        }
        loaded
    }

    pub(super) fn evict_window_icon_path_if_unused(&mut self, old_path: &str) {
        if self.window_icon_paths.values().any(|p| p == old_path) {
            return;
        }
        if let Some(view_id) = self.window_icon_cache.remove_key(old_path) {
            let _ = self
                .compositor
                .evict_texture(SceneTextureKey::ExternalView(view_id));
        }
    }

    pub(super) fn prune_window_icons(&mut self, live_ids: &HashSet<WindowId>) {
        let removed_paths: Vec<String> = self
            .window_icon_paths
            .iter()
            .filter(|(id, _)| !live_ids.contains(id))
            .map(|(_, path)| path.clone())
            .collect();
        self.window_icon_paths.retain(|id, _| live_ids.contains(id));
        for old_path in removed_paths {
            self.evict_window_icon_path_if_unused(&old_path);
        }
    }

    pub(super) fn load_window_icon_for_window(
        &mut self,
        ctx: &VulkanHostContext,
        window_id: WindowId,
        icon_path: Option<&str>,
    ) -> Option<(u64, u32, u32)> {
        let next_path = icon_path.map(str::trim).filter(|s| !s.is_empty());
        let prev_path = match next_path {
            Some(path) => {
                let prev = self.window_icon_paths.insert(window_id, path.to_owned());
                prev.filter(|old| old != path)
            }
            None => self.window_icon_paths.remove(&window_id),
        };
        if let Some(old_path) = prev_path {
            self.evict_window_icon_path_if_unused(&old_path);
        }
        let path = next_path?;
        let (loaded, evicted) =
            self.window_icon_cache
                .get_or_load(ctx, path, &mut self.next_deco_view_id);
        for evicted_view_id in evicted {
            let _ = self
                .compositor
                .evict_texture(SceneTextureKey::ExternalView(evicted_view_id));
        }
        loaded
    }

    fn sync_ghost_card_label(
        &mut self,
        card_and_meta: (&OverviewCardGeometry, String, u32),
        ssd_and_ov: (&mut SsdEngine, &OverviewSyncContext<'_>),
        keep_and_updated: (&mut HashSet<u64>, &mut bool),
    ) -> Option<SurfacePlanTuple> {
        let (card, title, origin_workspace) = card_and_meta;
        let (ssd_engine, ov) = ssd_and_ov;
        let (keep_ghost_keys, updated) = keep_and_updated;
        let label_spec = WindowLabelSpec {
            window_id: WindowId(0),
            title,
            app_id: String::new(),
            badge: None,
            origin_badge: Some(format!("Launch on Workspace {origin_workspace}")),
            stash_status: None,
            max_width: card.label_rect.width.round().max(1.0) as u32,
            height: card
                .label_rect
                .height
                .round()
                .max(DEFAULT_LABEL_HEIGHT as f32) as u32,
            selected: card.selected,
            hovered: card.hovered,
            protected: false,
            has_external_icon_texture: false,
        };
        let compiled = ssd_engine.compile_window_label(&label_spec, ov.tokens, ov.theme_rev);
        let label_surface_key = compiled.cache_key ^ GHOST_LABEL_KEY_SALT;
        keep_ghost_keys.insert(label_surface_key);
        let res = self.decoration_host.render_overview_ghost_card(
            ov.ctx,
            label_surface_key,
            compiled.width,
            compiled.height,
            &compiled.instances,
            ssd_engine.glyph_atlas(),
        );
        self.finish_overview_deco_pass(res, "overview ghost card label", updated)
            .map(|m| plan_tuple(m, compiled.width, compiled.height))
    }

    fn sync_ghost_overview_card(
        &mut self,
        card_and_id: (&OverviewCardGeometry, &str),
        state_and_ov: (&mut KylverState, &OverviewSyncContext<'_>),
        keep_and_updated: (&mut HashSet<u64>, &mut bool),
    ) -> OverviewCardRenderPlan {
        let (card, desktop_id) = card_and_id;
        let (state, ov) = state_and_ov;
        let (keep_ghost_keys, updated) = keep_and_updated;
        let cy = card.cell_rect.y - ov.viewport.origin_y - ov.viewport.scroll_y;
        if !is_y_span_visible(cy, card.cell_rect.height, ov.viewport) {
            return OverviewCardRenderPlan {
                frame: None,
                ghost_icon_view: None,
                label: None,
                label_icon_view: None,
            };
        }

        let meta = state.ghost_app_meta(desktop_id);
        let name = meta
            .as_ref()
            .map_or_else(|| desktop_id.to_owned(), |m| m.name.clone());
        let app_id = meta
            .as_ref()
            .map_or_else(|| desktop_id.to_owned(), |m| m.app_id.clone());
        let icon_name = meta
            .as_ref()
            .map_or_else(String::new, |m| m.icon_name.clone());
        let ghost_icon_view = self
            .load_ghost_icon_for_path(ov.ctx, meta.as_ref().and_then(|m| m.icon_path.as_deref()));

        let ghost_spec = OverviewGhostCardSpec {
            cell_size: card.cell_rect.width.round().max(1.0) as u32,
            app_id,
            icon_name,
            name: name.clone(),
            selected: card.selected,
            hovered: card.hovered,
            has_external_icon_texture: ghost_icon_view.is_some(),
        };
        let compiled = state
            .ssd_engine
            .compile_overview_ghost_card(&ghost_spec, ThemeRef::new(ov.tokens, ov.theme_rev));
        keep_ghost_keys.insert(compiled.cache_key);
        let res = self.decoration_host.render_overview_ghost_card(
            ov.ctx,
            compiled.cache_key,
            compiled.width,
            compiled.height,
            &compiled.instances,
            state.ssd_engine.glyph_atlas(),
        );
        let frame = self
            .finish_overview_deco_pass(res, "overview ghost card", updated)
            .map(|m| plan_tuple(m, compiled.width, compiled.height));

        let origin_ws = state.core.overview().origin_workspace.max(1);
        let label = self.sync_ghost_card_label(
            (card, name, origin_ws),
            (&mut state.ssd_engine, ov),
            (keep_ghost_keys, updated),
        );

        OverviewCardRenderPlan {
            frame,
            ghost_icon_view,
            label,
            label_icon_view: None,
        }
    }

    fn finish_overview_hud_bar(
        &mut self,
        state: &mut KylverState,
        ov: &OverviewSyncContext<'_>,
        hud_args: (OverviewFilterBarSpec, bool, &mut bool),
    ) {
        let (filter_spec, show_empty, updated) = hud_args;
        let compiled = state.ssd_engine.compile_overview_hud(
            kylver_ssd::OverviewHudSpec::FilterBar(&filter_spec),
            ThemeRef::new(ov.tokens, ov.theme_rev),
        );
        let res = self.decoration_host.render_overview_filter_bar(
            ov.ctx,
            compiled.cache_key,
            compiled.width,
            compiled.height,
            &compiled.instances,
            state.ssd_engine.glyph_atlas(),
        );
        self.overview_filter_bar = self
            .finish_overview_deco_pass(res, "overview filter bar", updated)
            .map(|m| plan_tuple(m, compiled.width, compiled.height));

        if !show_empty {
            self.overview_empty_state = None;
            return;
        }
        let empty_spec = OverviewEmptyStateSpec {
            query: filter_spec.query,
            stash_only: filter_spec.stash_only,
            workspace: filter_spec.workspace,
            max_width: filter_spec.max_width,
        };
        let compiled_empty = state.ssd_engine.compile_overview_hud(
            kylver_ssd::OverviewHudSpec::EmptyState(&empty_spec),
            ThemeRef::new(ov.tokens, ov.theme_rev),
        );
        let res_empty = self.decoration_host.render_overview_empty_state(
            ov.ctx,
            compiled_empty.cache_key,
            compiled_empty.width,
            compiled_empty.height,
            &compiled_empty.instances,
            state.ssd_engine.glyph_atlas(),
        );
        self.overview_empty_state = self
            .finish_overview_deco_pass(res_empty, "overview empty-state", updated)
            .map(|m| plan_tuple(m, compiled_empty.width, compiled_empty.height));
    }

    fn sync_overview_hud_bars(
        &mut self,
        state: &mut KylverState,
        ov: &OverviewSyncContext<'_>,
        updated: &mut bool,
    ) {
        if !ov.viewport.has_filter_bar {
            self.overview_filter_bar = None;
            self.overview_empty_state = None;
            return;
        }
        let max_hud_width = ov.viewport.out_w.saturating_sub(48).max(1);
        let overview = state.core.overview();
        let show_empty = overview.is_filtered() && overview.filtered_items.is_empty();
        let filter_spec =
            crate::state::overview::build_overview_filter_bar_spec(state, max_hud_width);
        self.finish_overview_hud_bar(state, ov, (filter_spec, show_empty, updated));
    }

    fn sync_overview_target_strip(
        &mut self,
        state: &mut KylverState,
        ov: &OverviewSyncContext<'_>,
        updated: &mut bool,
    ) {
        let max_width = ov.viewport.out_w.saturating_sub(48).max(1);
        let scroll = (ov.viewport.scroll_x, ov.viewport.scroll_y);
        let selected_stashed = state
            .core
            .overview()
            .selected_item
            .as_ref()
            .and_then(OverviewItemId::window_id)
            .filter(|&win_id| state.core.is_window_stashed(win_id));
        let spec = if let Some(ref failure) = state.core.overview().launch_failure {
            crate::state::overview::build_overview_launch_failure_spec(state, failure, max_width)
        } else if let Some(ref notice) = state.core.overview().selection_notice {
            notice_target_strip_spec(notice, max_width)
        } else if let Some(win_id) = state
            .core
            .overview_offscreen_selected_window(scroll)
            .or(selected_stashed)
        {
            window_target_strip_spec(state, win_id, max_width)
        } else {
            self.overview_target_strip = None;
            return;
        };
        let compiled = state.ssd_engine.compile_overview_hud(
            kylver_ssd::OverviewHudSpec::TargetStrip(&spec),
            ThemeRef::new(ov.tokens, ov.theme_rev),
        );
        let res = self.decoration_host.render_overview_target_strip(
            ov.ctx,
            kylver_gpu::OverviewTextSurface {
                cache_key: compiled.cache_key,
                size: (compiled.width, compiled.height),
                instances: &compiled.instances,
                atlas: state.ssd_engine.glyph_atlas(),
            },
        );
        self.overview_target_strip = self
            .finish_overview_deco_pass(res, "overview target strip", updated)
            .map(|m| plan_tuple(m, compiled.width, compiled.height));
    }

    fn sync_overview_cards_list(
        &mut self,
        state: &mut KylverState,
        ov_and_plans: (
            &OverviewSyncContext<'_>,
            &HashMap<WindowId, WindowDecorationPlan>,
        ),
        keep_and_updated: (&mut OverviewKeepSets, &mut bool),
    ) {
        let (ov, next_plans) = ov_and_plans;
        let (keep, updated) = keep_and_updated;
        let cards_snapshot = state.core.overview().cards.clone();
        let mut next_card_plans = Vec::with_capacity(cards_snapshot.len());
        for card in &cards_snapshot {
            let plan = match &card.item {
                // The preview already has its own outline. Its square grid cell is layout only.
                OverviewItemId::Window(win_id) => OverviewCardRenderPlan {
                    frame: None,
                    ghost_icon_view: None,
                    label: next_plans.get(win_id).and_then(|p| p.label),
                    label_icon_view: next_plans.get(win_id).and_then(|p| p.label_icon_view),
                },
                OverviewItemId::GhostApp(desktop_id) => self.sync_ghost_overview_card(
                    (card, desktop_id),
                    (state, ov),
                    (&mut keep.ghosts, updated),
                ),
            };
            next_card_plans.push(plan);
        }
        self.overview_card_plans = next_card_plans;
    }

    pub(super) fn sync_overview_decorations(
        &mut self,
        state: &mut KylverState,
        ov_and_plans: (
            &OverviewSyncContext<'_>,
            &HashMap<WindowId, WindowDecorationPlan>,
        ),
        updated: &mut bool,
    ) -> OverviewKeepSets {
        let (ov, _) = ov_and_plans;
        let mut keep = OverviewKeepSets::default();
        if !ov.viewport.active {
            for removed in self.decoration_host.clear_overview_huds() {
                self.evict_decoration_view_id(removed);
            }
            self.overview_section_plans.clear();
            self.overview_card_plans.clear();
            self.overview_filter_bar = None;
            self.overview_empty_state = None;
            self.overview_target_strip = None;
            return keep;
        }

        let sections_snapshot = state.core.overview().sections.clone();
        let has_preview = sections_snapshot.iter().any(|sec| sec.is_preview);
        self.overview_section_plans = sections_snapshot
            .iter()
            .map(|sec| {
                self.sync_single_overview_section(
                    (sec, has_preview),
                    (&mut state.ssd_engine, ov),
                    (&mut keep.sections, updated),
                )
            })
            .collect();

        self.sync_overview_cards_list(state, ov_and_plans, (&mut keep, updated));

        for removed in self.decoration_host.prune_overview_surfaces(
            &keep.sections,
            &HashSet::new(),
            &keep.ghosts,
        ) {
            self.evict_decoration_view_id(removed);
        }

        self.sync_overview_hud_bars(state, ov, updated);
        self.sync_overview_target_strip(state, ov, updated);
        keep
    }
}
