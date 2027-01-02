// SPDX-License-Identifier: MIT

use std::collections::{HashMap, HashSet};

use kylver_core::{
    OVERVIEW_FILTER_HUD_INSET, OutputId, OverviewCardGeometry, StashSuspendState, TabStripSpec,
    WindowDecorationContext, WindowId, WindowPose,
};
use kylver_gpu::{
    BorderFxKind as GpuBorderFxKind, BorderOverlayEffects, DecorationDrawOutput,
    DecorationSurfaceId, GradientRingDraw, PlasmaBorderDraw, SceneTextureKey, VulkanHostContext,
    WindowFullFrameDraw,
};
use kylver_ssd::{
    BorderFxKind as SsdBorderFxKind, CompiledPass, CompiledTabIndicator, CompiledWindowLabel,
    DEFAULT_LABEL_HEIGHT, DecorationPass, RenderMode, SsdEngine, WindowLabelSpec,
};
use kylver_tokens::SemanticTokens;
use tracing::warn;

use crate::{
    state::{KylverState, managed_window_metadata, overview_can_confirm_empty_preview},
    xwayland::ManagedWindow,
};

use super::{
    StageBSceneHost,
    decorations_overview::{OverviewKeepSets, OverviewSyncContext, OverviewViewport},
    ghost_icons::{
        fnv1a_hash_str, fnv1a_mix_str, fnv1a_mix_u64, hash_overview_item,
        hash_overview_selection_notice,
    },
    types::{DecorationSyncKey, FROZEN_CAPTURE_VIEW_ID, WindowDecorationPlan},
};

pub(super) use super::decorations_overview::compute_overview_sections_hash;

struct SyncWindowEntry {
    id: WindowId,
    vis_w: u32,
    vis_h: u32,
    in_overview: bool,
    outgoing: bool,
    title: String,
    app_id: String,
    icon_path: Option<String>,
    badge: Option<String>,
    tab_strip: Option<TabStripSpec>,
}

struct WindowPlanBuildCtx<'a> {
    ctx: &'a VulkanHostContext,
    tokens: &'a SemanticTokens,
    theme_rev: u64,
    animations_enabled: bool,
    overview: &'a OverviewViewport,
    overview_selected: Option<WindowId>,
    overview_hovered: Option<WindowId>,
    overview_cards: &'a [OverviewCardGeometry],
    overview_card_by_win: &'a HashMap<WindowId, usize>,
}

fn compute_overview_cards_hash(overview_active: bool, cards: &[OverviewCardGeometry]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    if !overview_active {
        return hash;
    }
    for card in cards {
        fnv1a_mix_u64(&mut hash, hash_overview_item(Some(&card.item)));
        fnv1a_mix_u64(&mut hash, u64::from(card.cell_rect.width.to_bits()));
        fnv1a_mix_u64(&mut hash, u64::from(card.cell_rect.x.to_bits()));
        fnv1a_mix_u64(&mut hash, u64::from(card.cell_rect.y.to_bits()));
        let suspend_bits: u64 = match card.suspend_state {
            StashSuspendState::Active => 0,
            StashSuspendState::StashedExempt => 1,
            StashSuspendState::WaylandSuspended => 2,
            StashSuspendState::ProcessFrozen => 3,
        };
        let flags = u64::from(card.selected)
            | (u64::from(card.hovered) << 1)
            | (u64::from(card.stashed) << 2)
            | (suspend_bits << 3);
        fnv1a_mix_u64(&mut hash, flags);
        if let Some(ref origin) = card.origin_badge {
            fnv1a_mix_u64(&mut hash, 1);
            fnv1a_mix_str(&mut hash, origin);
        } else {
            fnv1a_mix_u64(&mut hash, 0);
        }
    }
    hash
}

fn hash_opt_str(hash: &mut u64, value: Option<&str>) {
    match value {
        Some(s) => {
            fnv1a_mix_u64(hash, 1);
            fnv1a_mix_str(hash, s);
        }
        None => fnv1a_mix_u64(hash, 0),
    }
}

fn hash_overview_launch_failure(state: &KylverState) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let Some(ref failure) = state.core.overview().launch_failure else {
        fnv1a_mix_u64(&mut hash, 0);
        return hash;
    };
    fnv1a_mix_u64(&mut hash, failure.attempt.request_id);
    fnv1a_mix_str(&mut hash, &failure.attempt.app_label);
    fnv1a_mix_str(&mut hash, &failure.error);
    let hover = match state.overview_launch_button_hovered {
        None => 0,
        Some(kylver_ssd::OverviewLaunchFailureAction::Retry) => 1,
        Some(kylver_ssd::OverviewLaunchFailureAction::EditSearch) => 2,
    };
    fnv1a_mix_u64(&mut hash, hover);
    hash
}

fn hash_overview_shortcuts(shortcuts: &kylver_ssd::OverviewTargetShortcuts) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    hash_opt_str(&mut hash, shortcuts.stash.as_deref());
    hash_opt_str(&mut hash, shortcuts.close.as_deref());
    hash
}

fn hash_overview_stash_restore(state: &KylverState) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let Some(win_id) = state
        .core
        .overview()
        .selected_item
        .as_ref()
        .and_then(kylver_core::OverviewItemId::window_id)
    else {
        return hash;
    };
    let Some(plan) = state.core.stash_restore_plan(win_id) else {
        return hash;
    };
    fnv1a_mix_str(&mut hash, &plan.source_label());
    if let Some(here) = plan.here_label() {
        fnv1a_mix_u64(&mut hash, 1);
        fnv1a_mix_str(&mut hash, &here);
    }
    if let Some(origin) = plan.origin_label() {
        fnv1a_mix_u64(&mut hash, 2);
        fnv1a_mix_str(&mut hash, &origin);
    }
    if let Some(note) = plan.fallback_note() {
        fnv1a_mix_u64(&mut hash, 3);
        fnv1a_mix_str(&mut hash, &note);
    }
    fnv1a_mix_u64(
        &mut hash,
        u64::from(plan.matches_here()) | (u64::from(plan.destination_missing()) << 1),
    );
    hash
}

fn compute_outputs_hash(state: &KylverState) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for out in state.core.outputs().values() {
        if !out.is_independent() {
            continue;
        }
        fnv1a_mix_u64(&mut hash, u64::from(out.id.0));
        fnv1a_mix_u64(&mut hash, u64::from(out.active_workspace));
        fnv1a_mix_u64(&mut hash, u64::from(out.logical_rect.width.to_bits()));
        fnv1a_mix_u64(
            &mut hash,
            state.core.windows_back_to_front_on_output(out.id).len() as u64,
        );
    }
    hash
}

fn resolve_overview_viewport(state: &KylverState, overview_active: bool) -> OverviewViewport {
    let overview_output_id = state.core.focused_output();
    let (raw_w, raw_h, origin_y) = state
        .core
        .output(overview_output_id)
        .map(|out| {
            (
                out.logical_rect.width.round().max(1.0) as u32,
                out.logical_rect.height.round().max(1.0) as u32,
                out.logical_rect.y,
            )
        })
        .unwrap_or_else(|| {
            let sz = state.core.output_size();
            (
                u32::try_from(sz.width.max(1)).unwrap_or(1),
                u32::try_from(sz.height.max(1)).unwrap_or(1),
                0.0,
            )
        });
    let overview_insets = state
        .core
        .effective_overview_insets(overview_output_id)
        .clamped();
    let (out_w, out_h) = if overview_active {
        let horiz = overview_insets
            .left
            .max(0)
            .saturating_add(overview_insets.right.max(0)) as u32;
        let bottom = overview_insets.bottom.max(0) as u32;
        (
            raw_w.saturating_sub(horiz).max(1),
            raw_h.saturating_sub(bottom).max(1),
        )
    } else {
        (raw_w, raw_h)
    };
    let (scroll_x, scroll_y) = if overview_active {
        state.reconciler.overview_scroll_offset()
    } else {
        (0.0, 0.0)
    };
    let has_filter_bar = overview_active;
    let top_hud_inset = if has_filter_bar {
        OVERVIEW_FILTER_HUD_INSET
    } else {
        0.0
    };
    OverviewViewport {
        active: overview_active,
        out_w,
        out_h,
        origin_y,
        scroll_x,
        scroll_y,
        avail_top: overview_insets.top.max(0) as f32 + top_hud_inset,
        has_filter_bar,
    }
}

fn build_decoration_sync_key(
    state: &KylverState,
    ctx_gen: u64,
    theme_rev_and_anim: (u64, bool),
    viewport_and_shortcuts: (&OverviewViewport, u64),
) -> DecorationSyncKey {
    let (theme_rev, animations_enabled) = theme_rev_and_anim;
    let (viewport, overview_shortcuts_hash) = viewport_and_shortcuts;
    let overview = state.core.overview();
    let ghost_count = overview
        .filtered_items
        .iter()
        .filter(|item| item.ghost_app_id().is_some())
        .count();
    DecorationSyncKey {
        ctx_gen,
        ssd_revision: state.ssd_engine.revision(),
        geometry_revision: state.reconciler.geometry_revision(),
        metadata_revision: state.metadata_revision(),
        theme_rev,
        animations_enabled,
        out_w: viewport.out_w,
        out_h: viewport.out_h,
        outputs_hash: compute_outputs_hash(state),
        live_window_count: state.windows.len(),
        overview_active: viewport.active,
        overview_selected_hash: hash_overview_item(overview.selected_item.as_ref()),
        overview_hovered_hash: hash_overview_item(overview.hovered_item.as_ref()),
        overview_reveal_action: match overview.reveal_action {
            None => 0,
            Some(kylver_core::OverviewTargetAction::Close) => 1,
            Some(kylver_core::OverviewTargetAction::Stash) => 2,
        },
        overview_selection_notice_hash: hash_overview_selection_notice(
            overview.selection_notice.as_ref(),
        ) ^ hash_overview_launch_failure(state).rotate_left(17),
        overview_stash_restore_hash: if viewport.active {
            hash_overview_stash_restore(state)
        } else {
            0
        },
        overview_shortcuts_hash,
        overview_workspace: overview.workspace,
        overview_origin_workspace: overview.origin_workspace.max(1),
        overview_filter_hash: fnv1a_hash_str(&overview.filter_query),
        overview_matched_count: overview.items.len(),
        overview_ghost_count: ghost_count,
        overview_total_count: overview.all_items.len(),
        overview_stash_count: state.core.stash_len(),
        overview_stash_flags: u8::from(overview.stash_only)
            | (u8::from(state.overview_stash_hovered) << 1),
        overview_sections_hash: compute_overview_sections_hash(
            viewport.active,
            &overview.sections,
            overview_can_confirm_empty_preview(overview),
        ),
        overview_cards_hash: compute_overview_cards_hash(viewport.active, &overview.cards),
        overview_scroll_x_bits: viewport.scroll_x.to_bits(),
        overview_scroll_y_bits: viewport.scroll_y.to_bits(),
    }
}

fn build_window_entry_metadata(
    state: &KylverState,
    win_id: WindowId,
    fallback: (String, String),
    want_overview_meta: bool,
) -> (String, String, Option<String>) {
    if !want_overview_meta {
        return (String::new(), String::new(), None);
    }
    let (app_id, title) = state
        .windows
        .get(&win_id)
        .map(managed_window_metadata)
        .unwrap_or(fallback);
    let badge = state.overview_badge_for_window(win_id);
    (app_id, title, badge)
}

fn is_sync_entry_visible(
    state: &KylverState,
    overview_active: bool,
    entry: &kylver_core::ReconciledWindow,
) -> bool {
    if entry.pose.hidden {
        return false;
    }
    let active_card =
        overview_active && entry.in_overview && state.core.overview().items.contains(&entry.id);
    active_card || entry.pose.opacity > 0.01
}

fn decoration_compile_size(pose: &WindowPose) -> (u32, u32) {
    if pose.has_non_uniform_or_3d_transform() || pose.rotation.abs() > 1e-4 {
        (
            pose.rect.width.round().max(1.0) as u32,
            pose.rect.height.round().max(1.0) as u32,
        )
    } else {
        (
            (pose.rect.width * pose.scale).round().max(1.0) as u32,
            (pose.rect.height * pose.scale).round().max(1.0) as u32,
        )
    }
}

fn collect_primary_sync_entries(
    state: &mut KylverState,
    overview_active: bool,
    seen_ids: &mut HashSet<WindowId>,
) -> Vec<SyncWindowEntry> {
    let mut entries = Vec::new();
    for entry in state.reconciler.visible_windows(&state.core) {
        if !is_sync_entry_visible(state, overview_active, &entry) {
            continue;
        }
        let Some(win) = state.core.window(entry.id) else {
            continue;
        };
        seen_ids.insert(entry.id);
        let (vis_w, vis_h) = decoration_compile_size(&entry.pose);
        let (app_id, title, badge) = build_window_entry_metadata(
            state,
            entry.id,
            (win.app_id.clone(), win.title.clone()),
            overview_active && entry.in_overview,
        );
        let tab_strip = (!entry.in_overview)
            .then(|| entry.pose.tab_strip.clone())
            .flatten();
        entries.push(SyncWindowEntry {
            id: entry.id,
            vis_w,
            vis_h,
            in_overview: entry.in_overview,
            outgoing: entry.outgoing,
            title,
            app_id,
            icon_path: None,
            badge,
            tab_strip,
        });
    }
    for entry in &mut entries {
        entry.icon_path = state.toplevel_icon.overview_icon_path(entry.id);
    }
    entries
}

struct SecondaryOutputWindow {
    id: WindowId,
    output: OutputId,
    workspace: u32,
    floating: bool,
    fullscreen: bool,
    app_id: String,
    title: String,
    pose: WindowPose,
}

fn collect_secondary_output_windows(
    state: &KylverState,
    output_id: OutputId,
    use_pre_overview: bool,
    seen_ids: &HashSet<WindowId>,
) -> Vec<SecondaryOutputWindow> {
    state
        .core
        .windows_back_to_front_on_output(output_id)
        .into_iter()
        .filter(|win| !seen_ids.contains(&win.id))
        .map(|win| {
            let pose = if use_pre_overview {
                state
                    .core
                    .pre_overview_pose(win.id)
                    .cloned()
                    .unwrap_or_else(|| win.desired_pose.clone())
            } else {
                state
                    .visual_pose(win.id)
                    .unwrap_or_else(|| win.desired_pose.clone())
            };
            SecondaryOutputWindow {
                id: win.id,
                output: win.output,
                workspace: win.workspace,
                floating: win.floating,
                fullscreen: win.fullscreen,
                app_id: win.app_id.clone(),
                title: win.title.clone(),
                pose,
            }
        })
        .collect()
}

fn update_secondary_window_ssd(
    state: &mut KylverState,
    win: &SecondaryOutputWindow,
    tokens_and_rev: (&SemanticTokens, u64),
    output_meta: (usize, bool),
) {
    let (tokens, theme_rev) = tokens_and_rev;
    let (window_count, output_in_overview) = output_meta;
    let overview = state.core.overview();
    let grabbed = state.core.move_grabbed_window() == Some(win.id);
    let moving = !grabbed && state.moving_drag_windows.contains(&win.id);
    let deco_ctx = WindowDecorationContext {
        window_id: win.id,
        focused: state.core.focused_window() == Some(win.id),
        moving,
        grabbed,
        drop_target: !moving && state.core.active_drop_target() == Some(win.id),
        floating: win.floating,
        fullscreen: win.fullscreen,
        urgent: false,
        xwayland: matches!(state.windows.get(&win.id), Some(ManagedWindow::X11(_))),
        is_light: tokens.is_light,
        chrome_mode: win.pose.chrome_mode(),
        layout_id: state.core.workspace_layout_id_on(win.output, win.workspace),
        workspace: win.workspace,
        window_count,
        app_id: &win.app_id,
        title: &win.title,
        in_overview: output_in_overview,
        overview_selected: output_in_overview && overview.selected == Some(win.id),
        overview_hovered: output_in_overview && overview.hovered == Some(win.id),
        scale: win.pose.scale,
        tab_strip: win.pose.tab_strip.as_ref(),
    };
    state.ssd_engine.update_window(&deco_ctx, tokens, theme_rev);
}

fn collect_entries_for_secondary_output(
    state: &mut KylverState,
    output_id: OutputId,
    tokens_and_rev: (&SemanticTokens, u64),
    seen_and_entries: (&mut HashSet<WindowId>, &mut Vec<SyncWindowEntry>),
) {
    let (seen_ids, entries) = seen_and_entries;
    let overview_active = state.core.is_overview_active();
    let output_in_overview = overview_active && output_id == state.core.focused_output();
    let output_wins = collect_secondary_output_windows(
        state,
        output_id,
        overview_active && !output_in_overview,
        seen_ids,
    );
    let window_count = state.core.windows_back_to_front_on_output(output_id).len();

    for win in output_wins {
        if win.pose.hidden || win.pose.opacity <= 0.01 {
            continue;
        }
        seen_ids.insert(win.id);
        update_secondary_window_ssd(
            state,
            &win,
            tokens_and_rev,
            (window_count, output_in_overview),
        );
        let (vis_w, vis_h) = decoration_compile_size(&win.pose);
        let (app_id, title, badge) =
            build_window_entry_metadata(state, win.id, (win.app_id, win.title), output_in_overview);
        let tab_strip = (!output_in_overview)
            .then_some(win.pose.tab_strip)
            .flatten();
        entries.push(SyncWindowEntry {
            id: win.id,
            vis_w,
            vis_h,
            in_overview: output_in_overview,
            outgoing: false,
            title,
            app_id,
            icon_path: state.toplevel_icon.overview_icon_path(win.id),
            badge,
            tab_strip,
        });
    }
}

fn collect_secondary_output_entries(
    state: &mut KylverState,
    tokens_and_rev: (&SemanticTokens, u64),
    seen_ids: &mut HashSet<WindowId>,
    entries: &mut Vec<SyncWindowEntry>,
) {
    if state.core.outputs().len() <= 1 {
        return;
    }
    let focused_output = state.core.focused_output();
    let sliding = state.reconciler.is_workspace_sliding();
    let independent_outputs: Vec<OutputId> = state
        .core
        .outputs()
        .values()
        .filter(|out| out.is_independent() && !(sliding && out.id == focused_output))
        .map(|out| out.id)
        .collect();
    for output_id in independent_outputs {
        collect_entries_for_secondary_output(state, output_id, tokens_and_rev, (seen_ids, entries));
    }
}

fn collect_live_window_ids(state: &KylverState) -> HashSet<WindowId> {
    state
        .windows
        .keys()
        .copied()
        .chain(state.core.window_order().iter().copied())
        .chain(state.core.minimized_window_order().iter().copied())
        .chain(state.core.stashed_window_order().iter().copied())
        .collect()
}

fn build_gradient_draws(pass: &CompiledPass) -> Vec<GradientRingDraw> {
    pass.gradient_effects
        .iter()
        .map(|eff| GradientRingDraw {
            rect: eff.rect,
            radii: eff.radii,
            widths: eff.widths,
            is_conic: eff.kind == kylver_ssd::GradientKind::Conic,
            angle_rad: eff.angle_rad,
            stop_count: eff.stop_count,
            stops: eff.stops,
        })
        .collect()
}

fn build_plasma_draws(window_id: WindowId, pass: &CompiledPass) -> Vec<PlasmaBorderDraw> {
    let base_seed = (window_id.0 as u32).wrapping_mul(2654435761).max(1);
    pass.plasma_effects
        .iter()
        .enumerate()
        .map(|(idx, eff)| PlasmaBorderDraw {
            kind: match eff.kind {
                SsdBorderFxKind::PlasmaLightning => GpuBorderFxKind::PlasmaLightning,
                SsdBorderFxKind::Fire => GpuBorderFxKind::Fire,
                SsdBorderFxKind::LiquidMetal => GpuBorderFxKind::LiquidMetal,
            },
            rect: eff.rect,
            radii: eff.radii,
            color: eff.color,
            thickness: eff.thickness,
            opacity: eff.opacity,
            intensity: eff.intensity,
            time: eff.time,
            seed: base_seed.wrapping_add(idx as u32).max(1),
            is_light: eff.is_light,
        })
        .collect()
}

fn is_stale_decoration_surface(
    host: &StageBSceneHost,
    surf_id: DecorationSurfaceId,
    next_plans: &HashMap<WindowId, WindowDecorationPlan>,
    overview_and_keep: (bool, &OverviewKeepSets),
) -> bool {
    let (overview_active, keep) = overview_and_keep;
    match surf_id {
        DecorationSurfaceId::WindowLabel { window_id } => !next_plans
            .get(&window_id)
            .and_then(|plan| plan.label)
            .is_some_and(|(id, _, _, _, _)| id == surf_id),
        DecorationSurfaceId::TabIndicator { window_id } => !next_plans
            .get(&window_id)
            .and_then(|plan| plan.tab_indicator)
            .is_some_and(|(id, _, _, _, _, _, _)| id == surf_id),
        DecorationSurfaceId::OverviewFilterBar => !host
            .overview_filter_bar
            .is_some_and(|(id, _, _, _, _)| id == surf_id),
        DecorationSurfaceId::OverviewEmptyState => !host
            .overview_empty_state
            .is_some_and(|(id, _, _, _, _)| id == surf_id),
        DecorationSurfaceId::OverviewTargetStrip => !host
            .overview_target_strip
            .is_some_and(|(id, _, _, _, _)| id == surf_id),
        DecorationSurfaceId::OverviewSectionHeader(key) => {
            !overview_active || !keep.sections.contains(&key)
        }
        DecorationSurfaceId::OverviewCardFrame(_) => true,
        DecorationSurfaceId::OverviewGhostCard(key) => {
            !overview_active || !keep.ghosts.contains(&key)
        }
        DecorationSurfaceId::NineSlicePatch(_)
        | DecorationSurfaceId::WindowNineSlice { .. }
        | DecorationSurfaceId::WindowFullFrame { .. } => {
            host.decoration_host.sampleable_view(surf_id).is_none()
        }
    }
}

struct EntryLabelPlan {
    label: Option<(DecorationSurfaceId, u32, u32, u32, u32)>,
    icon_view: Option<(u64, u32, u32)>,
}

impl StageBSceneHost {
    fn sync_entry_label(
        &mut self,
        entry: SyncWindowEntry,
        ssd_and_build: (&mut SsdEngine, &WindowPlanBuildCtx<'_>),
        updated: &mut bool,
    ) -> EntryLabelPlan {
        let (ssd_engine, build) = ssd_and_build;
        if !build.overview.active || !entry.in_overview {
            return EntryLabelPlan {
                label: None,
                icon_view: None,
            };
        }
        let card_opt = build
            .overview_card_by_win
            .get(&entry.id)
            .and_then(|&idx| build.overview_cards.get(idx));
        let label_in_viewport = card_opt.is_none_or(|card| {
            let ly = card.label_rect.y - build.overview.origin_y - build.overview.scroll_y;
            let lh = card.label_rect.height;
            ly + lh > build.overview.avail_top && ly < build.overview.out_h as f32
        });
        if !label_in_viewport {
            return EntryLabelPlan {
                label: None,
                icon_view: None,
            };
        }
        let label_max_w = card_opt
            .map(|card| card.cell_rect.width.round().max(1.0) as u32)
            .unwrap_or(entry.vis_w)
            .min(build.overview.out_w)
            .max(1);
        let label_icon_view =
            self.load_window_icon_for_window(build.ctx, entry.id, entry.icon_path.as_deref());
        let spec = WindowLabelSpec {
            window_id: entry.id,
            title: entry.title,
            app_id: entry.app_id,
            badge: entry.badge,
            origin_badge: card_opt.and_then(|card| card.origin_badge.clone()),
            stash_status: card_opt
                .filter(|card| card.stashed)
                .map(|card| card.suspend_state),
            max_width: label_max_w,
            height: DEFAULT_LABEL_HEIGHT,
            selected: !entry.outgoing && build.overview_selected == Some(entry.id),
            hovered: !entry.outgoing && build.overview_hovered == Some(entry.id),
            protected: false,
            has_external_icon_texture: label_icon_view.is_some(),
        };
        let compiled_label = ssd_engine.compile_window_label(&spec, build.tokens, build.theme_rev);
        let label = self
            .sync_window_label_pass(build.ctx, (entry.id, &compiled_label, ssd_engine), updated)
            .map(|meta| {
                (
                    meta.surface_id,
                    compiled_label.width,
                    compiled_label.height,
                    meta.target_width,
                    meta.target_height,
                )
            });
        EntryLabelPlan {
            label,
            icon_view: label_icon_view,
        }
    }

    fn sync_entry_tab_indicator(
        &mut self,
        entry: &SyncWindowEntry,
        ssd_and_build: (&mut SsdEngine, &WindowPlanBuildCtx<'_>),
        updated: &mut bool,
    ) -> Option<(DecorationSurfaceId, i32, i32, u32, u32, u32, u32)> {
        let (ssd_engine, build) = ssd_and_build;
        if entry.in_overview {
            return None;
        }
        let tab_spec = entry.tab_strip.as_ref()?;
        let compiled_tab = ssd_engine.compile_tab_indicator(
            tab_spec,
            entry.vis_w,
            entry.vis_h,
            build.tokens,
            build.theme_rev,
        )?;
        self.sync_tab_indicator_pass(build.ctx, (entry.id, &compiled_tab), updated)
            .map(|meta| {
                (
                    meta.surface_id,
                    compiled_tab.offset_x,
                    compiled_tab.offset_y,
                    compiled_tab.width,
                    compiled_tab.height,
                    meta.target_width,
                    meta.target_height,
                )
            })
    }

    fn sync_window_decoration_entry(
        &mut self,
        entry: SyncWindowEntry,
        ssd_and_build: (&mut SsdEngine, &WindowPlanBuildCtx<'_>),
        updated: &mut bool,
    ) -> (WindowId, WindowDecorationPlan) {
        let (ssd_engine, build) = ssd_and_build;
        let win_id = entry.id;
        let is_transitioning = ssd_engine.is_window_transitioning(win_id, build.animations_enabled);
        let compiled =
            ssd_engine.compile_window(win_id, entry.vis_w, entry.vis_h, build.animations_enabled);
        let underlay = compiled.underlay.as_ref().and_then(|pass| {
            self.sync_single_decoration_pass(build.ctx, (win_id, pass, is_transitioning), updated)
                .map(|m| (m.surface_id, pass.mode, m.target_width, m.target_height))
        });
        let overlay = compiled.overlay.as_ref().and_then(|pass| {
            self.sync_single_decoration_pass(build.ctx, (win_id, pass, is_transitioning), updated)
                .map(|m| (m.surface_id, pass.mode, m.target_width, m.target_height))
        });
        let tab_indicator = self.sync_entry_tab_indicator(&entry, (ssd_engine, build), updated);
        let label_plan = self.sync_entry_label(entry, (ssd_engine, build), updated);
        (
            win_id,
            WindowDecorationPlan {
                client_radii: compiled.client_radii,
                underlay_hole_inset: compiled.underlay_hole_inset,
                underlay,
                overlay,
                label: label_plan.label,
                label_icon_view: label_plan.icon_view,
                tab_indicator,
            },
        )
    }

    fn handle_deco_gpu_reset_if_needed(&mut self, ctx: &VulkanHostContext, ctx_gen: u64) -> bool {
        if self.deco_ctx_generation != 0 && self.deco_ctx_generation != ctx_gen {
            if let Err(err) = self.decoration_host.handle_gpu_reset(ctx) {
                warn!(error = %err, "failed to rebuild DecorationRenderHost after GPU reset");
                return false;
            }
            self.clear_decorations();
        }
        self.deco_ctx_generation = ctx_gen;
        true
    }

    fn evict_stale_decorations(
        &mut self,
        next_plans: &HashMap<WindowId, WindowDecorationPlan>,
        overview_and_keep: (bool, &OverviewKeepSets),
    ) {
        let stale_ids: Vec<DecorationSurfaceId> = self
            .deco_view_ids
            .keys()
            .copied()
            .filter(|&surf_id| {
                is_stale_decoration_surface(self, surf_id, next_plans, overview_and_keep)
            })
            .collect();
        for stale in stale_ids {
            self.evict_decoration_view_id(stale);
        }
    }

    fn run_window_decorations_sync(
        &mut self,
        ctx: &VulkanHostContext,
        state: &mut KylverState,
        sync_params: (&SemanticTokens, u64, OverviewViewport),
    ) -> bool {
        let (tokens, theme_rev, viewport) = sync_params;
        let overview_selected = state.core.overview().selected;
        let overview_hovered = state.core.overview().hovered;
        let overview_cards_snapshot = if viewport.active {
            state.core.overview().cards.clone()
        } else {
            Vec::new()
        };
        let overview_card_by_win: HashMap<WindowId, usize> = overview_cards_snapshot
            .iter()
            .enumerate()
            .filter_map(|(idx, card)| card.window_id().map(|id| (id, idx)))
            .collect();

        self.decoration_host.begin_frame();
        let live_ids = collect_live_window_ids(state);
        for removed in self.decoration_host.prune_windows(&live_ids) {
            self.evict_decoration_view_id(removed);
        }
        self.prune_window_icons(&live_ids);
        self.window_icon_cache.begin_pass();
        self.ghost_icon_cache.begin_pass();

        let mut seen_ids = HashSet::new();
        let mut entries = collect_primary_sync_entries(state, viewport.active, &mut seen_ids);
        let needs_primary_sync = state.decorations_dirty
            || state.ssd_engine.theme_revision() != theme_rev
            || entries.iter().any(|e| !state.ssd_engine.has_window(e.id));
        if needs_primary_sync {
            let snap = state.theme_store.snapshot();
            state.sync_window_decorations_state(&snap);
        }
        collect_secondary_output_entries(state, (tokens, theme_rev), &mut seen_ids, &mut entries);

        let build_ctx = WindowPlanBuildCtx {
            ctx,
            tokens,
            theme_rev,
            animations_enabled: tokens.motion.animations_enabled,
            overview: &viewport,
            overview_selected,
            overview_hovered,
            overview_cards: &overview_cards_snapshot,
            overview_card_by_win: &overview_card_by_win,
        };
        let mut updated = false;
        let mut next_plans = HashMap::new();
        for entry in entries {
            let (id, plan) = self.sync_window_decoration_entry(
                entry,
                (&mut state.ssd_engine, &build_ctx),
                &mut updated,
            );
            next_plans.insert(id, plan);
        }

        let ov_ctx = OverviewSyncContext {
            ctx,
            tokens,
            theme_rev,
            viewport,
            can_confirm_empty_preview: overview_can_confirm_empty_preview(state.core.overview()),
        };
        let keep = self.sync_overview_decorations(state, (&ov_ctx, &next_plans), &mut updated);
        self.window_icon_cache.end_pass();
        self.ghost_icon_cache.end_pass();
        self.evict_stale_decorations(&next_plans, (viewport.active, &keep));
        self.window_decorations = next_plans;
        updated
    }

    fn compute_decoration_sync_key(
        ctx_gen: u64,
        state: &mut KylverState,
    ) -> (
        std::sync::Arc<kylver_tokens::ThemeSnapshot>,
        u64,
        OverviewViewport,
        DecorationSyncKey,
    ) {
        let snap = state.theme_store.snapshot();
        let theme_rev = snap.revision ^ state.decoration_registry.revision().rotate_left(32);
        let animations_enabled = snap.tokens.motion.animations_enabled;
        let viewport = resolve_overview_viewport(state, state.core.is_overview_active());
        let overview_shortcuts_hash = if viewport.active {
            hash_overview_shortcuts(state.refresh_overview_target_shortcuts())
        } else {
            0
        };
        let sync_key = build_decoration_sync_key(
            state,
            ctx_gen,
            (theme_rev, animations_enabled),
            (&viewport, overview_shortcuts_hash),
        );
        (snap, theme_rev, viewport, sync_key)
    }

    #[must_use]
    pub fn needs_window_decorations_sync(&self, ctx_gen: u64, state: &mut KylverState) -> bool {
        // Locked and frozen-capture frames return early from `render_frame` before syncing
        // window decorations; suppress scheduling until normal compositing resumes.
        if state.core.is_locked() {
            return false;
        }
        if state.capture.is_frozen() && self.has_frozen_frames() {
            return false;
        }
        if self.deco_ctx_generation != 0 && self.deco_ctx_generation != ctx_gen {
            return true;
        }
        if state.decorations_dirty {
            return true;
        }
        let (_, _, _, sync_key) = Self::compute_decoration_sync_key(ctx_gen, state);
        self.last_deco_sync_key != Some(sync_key)
    }

    pub fn sync_window_decorations(
        &mut self,
        ctx: &VulkanHostContext,
        ctx_gen: u64,
        state: &mut KylverState,
    ) -> bool {
        if ctx.gpu_lost() || !self.handle_deco_gpu_reset_if_needed(ctx, ctx_gen) {
            return false;
        }

        let (snap, theme_rev, viewport, mut sync_key) =
            Self::compute_decoration_sync_key(ctx_gen, state);

        if !state.decorations_dirty && self.last_deco_sync_key == Some(sync_key) {
            return false;
        }

        #[cfg(test)]
        {
            self.deco_sync_full_runs += 1;
        }

        let updated =
            self.run_window_decorations_sync(ctx, state, (&snap.tokens, theme_rev, viewport));
        sync_key.ssd_revision = state.ssd_engine.revision();
        self.last_deco_sync_key = (!state.decorations_dirty).then_some(sync_key);
        updated
    }

    pub(super) fn register_decoration_output(
        &mut self,
        meta: DecorationDrawOutput,
        updated: &mut bool,
    ) {
        if meta.rendered {
            *updated = true;
        }
        let next_id = &mut self.next_deco_view_id;
        let mut inserted_new = false;
        let entry = self
            .deco_view_ids
            .entry(meta.surface_id)
            .or_insert_with(|| {
                inserted_new = true;
                let id = *next_id;
                *next_id = next_id.wrapping_add(1).max(FROZEN_CAPTURE_VIEW_ID + 1);
                (id, meta.target_generation)
            });
        let view_id = entry.0;
        let gen_changed = entry.1 != meta.target_generation;
        entry.1 = meta.target_generation;
        let content_changed = inserted_new || meta.rendered;
        if content_changed || gen_changed {
            let rev = self.next_deco_content_rev;
            self.next_deco_content_rev = self.next_deco_content_rev.wrapping_add(1).max(1);
            self.deco_content_revs.insert(view_id, rev);
        }
    }

    pub(super) fn evict_decoration_view_id(&mut self, id: DecorationSurfaceId) {
        if let Some((view_id, _)) = self.deco_view_ids.remove(&id) {
            self.deco_content_revs.remove(&view_id);
            let _ = self
                .compositor
                .evict_texture(SceneTextureKey::ExternalView(view_id));
        }
    }

    fn render_nine_slice_pass(
        &mut self,
        ctx: &VulkanHostContext,
        pass_info: (WindowId, u8, &CompiledPass, bool),
        gradient_draws: &[GradientRingDraw],
    ) -> Option<DecorationDrawOutput> {
        let (window_id, pass_tag, pass, is_transitioning) = pass_info;
        let RenderMode::NineSlice {
            patch_width,
            patch_height,
            cache_key,
            ..
        } = pass.mode
        else {
            return None;
        };
        if is_transitioning {
            return self
                .decoration_host
                .render_window_nine_slice(
                    ctx,
                    window_id,
                    pass_tag,
                    cache_key,
                    patch_width,
                    patch_height,
                    &pass.instances,
                    gradient_draws,
                )
                .map_err(|err| {
                    warn!(error = %err, "failed to render transient per-window 9-slice Rune decoration");
                })
                .ok();
        }
        match self.decoration_host.ensure_nine_slice_patch(
            ctx,
            cache_key,
            patch_width,
            patch_height,
            &pass.instances,
            gradient_draws,
        ) {
            Ok((meta, evicted)) => {
                for id in evicted {
                    self.evict_decoration_view_id(id);
                }
                Some(meta)
            }
            Err(err) => {
                warn!(error = %err, "failed to render 9-slice Rune decoration patch");
                None
            }
        }
    }

    fn render_decoration_pass_mode(
        &mut self,
        ctx: &VulkanHostContext,
        pass_info: (WindowId, &CompiledPass, bool),
        effects: BorderOverlayEffects<'_>,
    ) -> Option<DecorationDrawOutput> {
        let (window_id, pass, is_transitioning) = pass_info;
        let pass_tag = match pass.pass {
            DecorationPass::Underlay => 0_u8,
            DecorationPass::Overlay => 1_u8,
        };
        match pass.mode {
            RenderMode::NineSlice { .. } => self.render_nine_slice_pass(
                ctx,
                (window_id, pass_tag, pass, is_transitioning),
                effects.gradients,
            ),
            RenderMode::FullFrame {
                width,
                height,
                cache_key,
                ..
            } => self
                .decoration_host
                .render_window_full_frame_with_effects(
                    ctx,
                    WindowFullFrameDraw {
                        window_id,
                        pass_tag,
                        cache_key,
                        size: (width, height),
                        instances: &pass.instances,
                        effects,
                    },
                )
                .map_err(|err| {
                    warn!(error = %err, "failed to render full-frame Rune window decoration");
                })
                .ok(),
        }
    }

    fn sync_single_decoration_pass(
        &mut self,
        ctx: &VulkanHostContext,
        pass_info: (WindowId, &CompiledPass, bool),
        updated: &mut bool,
    ) -> Option<DecorationDrawOutput> {
        let gradient_draws = build_gradient_draws(pass_info.1);
        let plasma_draws = build_plasma_draws(pass_info.0, pass_info.1);
        let effects = BorderOverlayEffects {
            gradients: &gradient_draws,
            plasma: &plasma_draws,
        };
        let meta = self.render_decoration_pass_mode(ctx, pass_info, effects)?;
        self.register_decoration_output(meta, updated);
        Some(meta)
    }

    fn sync_window_label_pass(
        &mut self,
        ctx: &VulkanHostContext,
        label_info: (WindowId, &CompiledWindowLabel, &SsdEngine),
        updated: &mut bool,
    ) -> Option<DecorationDrawOutput> {
        let (window_id, compiled, ssd_engine) = label_info;
        let meta = match self.decoration_host.render_window_label(
            ctx,
            window_id,
            compiled.cache_key,
            compiled.width,
            compiled.height,
            &compiled.instances,
            ssd_engine.glyph_atlas(),
        ) {
            Ok(meta) => meta,
            Err(err) => {
                warn!(error = %err, "failed to render overview Rune window label pill");
                return None;
            }
        };
        self.register_decoration_output(meta, updated);
        Some(meta)
    }

    fn sync_tab_indicator_pass(
        &mut self,
        ctx: &VulkanHostContext,
        tab_info: (WindowId, &CompiledTabIndicator),
        updated: &mut bool,
    ) -> Option<DecorationDrawOutput> {
        let (window_id, compiled) = tab_info;
        let meta = match self.decoration_host.render_tab_indicator(
            ctx,
            window_id,
            compiled.cache_key,
            compiled.width,
            compiled.height,
            &compiled.instances,
        ) {
            Ok(meta) => meta,
            Err(err) => {
                warn!(error = %err, "failed to render Rune tab strip indicator");
                return None;
            }
        };
        self.register_decoration_output(meta, updated);
        Some(meta)
    }
}
